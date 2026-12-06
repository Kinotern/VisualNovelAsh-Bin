//! `vnab params scr …`：脚本反汇编与回编。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::Subcommand;
use rayon::prelude::*;
use vnab_core::Task;

use super::game::GameCtx;
use crate::link::Archive;
use crate::scr::{Op, Script, asm, disasm};
use crate::text::{self, Codepage};
use vnab_core::log::{Cat, Line, count, noun, ratio, verb};
use vnab_core::workplace::{ARCHIVE_OUT, SCR_OUT, Text};
use vnab_kit::cli::{Back, undecodable};

#[derive(Subcommand)]
pub enum ScrCmd {
    /// 反汇编：每个脚本一个 .txt（指令带语义名，资源/变量写名字，文本指令上方有原文注释）
    Export {
        /// scr.arc、.scr 文件或装 .scr 的目录；默认游戏目录的 scr.arc
        input: Option<PathBuf>,
        /// 输出目录，默认 <工作目录>\scr\txt\scr
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// 标题文本（title 指令）的编码；默认 auto：每个脚本试 cp932、gbk、utf-8，几种都解得开时取和 message.dat 一样的
        #[arg(long, default_value = "auto", value_name = "编码")]
        encoding: String,
        /// 注释里原文的来源 message.dat，默认游戏目录的；写 none 不加注释
        #[arg(long, value_name = "文件")]
        message: Option<PathBuf>,
        /// 注释里 message.dat 的编码；auto = 试出来的（用 params.dat 核对）
        #[arg(long, default_value = "auto", value_name = "编码")]
        message_encoding: String,
        /// 只反汇编这些脚本（条目名，如 a01.scr，可多个；不分大小写，可不带扩展名）
        #[arg(long, value_name = "名字", num_args = 1..)]
        only: Vec<String>,
    },
    /// 回编：.txt → .scr；加 --pack 直接生成新的 scr.arc
    Import {
        /// .txt 文件或目录，默认 <工作目录>\scr\wk\scr（工作稿里没有的先从 scr\txt\scr 复制）
        input: Option<PathBuf>,
        /// 输出目录，默认 <工作目录>\scr\out\scr
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// 以游戏目录的 scr.arc 为模板，把回编结果替换进去，输出新的封包（默认 <工作目录>\archive\out\scr.arc）
        #[arg(long, value_name = "文件", num_args = 0..=1)]
        pack: Option<Option<PathBuf>>,
        /// 强制按这个编码回编 title 等文本（任何编码名或代码页号，如 cp932、gbk、utf-8、936），忽略 txt 里的 .encoding 行
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

/// 读入要反汇编的脚本：(条目名, 字节)。
pub fn load_scripts(game: &mut GameCtx, input: Option<PathBuf>, task: &Task) -> Result<Vec<(String, Vec<u8>)>> {
    let input = match input {
        Some(p) => p,
        None => game.path("scr.arc")?,
    };
    if input.is_dir() {
        let files: Vec<PathBuf> = super::game::entries(&input)?.into_iter().filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("scr"))).collect();
        return files.iter().map(|f| Ok((f.file_name().unwrap_or_default().to_string_lossy().into_owned(), crate::fsx::read(f)?))).collect();
    }
    let bytes = crate::fsx::read(&input)?;
    if bytes.starts_with(b"LINK") {
        let arc = Archive::parse_partial(&bytes)?;
        if let Some(at) = arc.truncated {
            // 前面完整的脚本照样读，命令最后算失败。
            task.item_failed(
                input.display(),
                &anyhow::anyhow!(
                    "{}",
                    tr!(
                        format!("封包不完整：条目表在 0x{at:X} 处断掉，只读前面完整的 {} 个脚本", arc.entries.len()),
                        format!(
                            "incomplete archive: the entry table breaks off at 0x{at:X}; only the {} {} before it {} read",
                            arc.entries.len(),
                            noun(arc.entries.len(), "complete scripts"),
                            verb(arc.entries.len(), "is", "are")
                        )
                    )
                ),
            )?;
        }
        let key = game.key()?.map(<[u8]>::to_vec);
        return arc.entries.iter().map(|e| Ok((e.name.clone(), e.decode(arc.payload(&bytes, e), arc.version, key.as_deref())?))).collect();
    }
    Ok(vec![(input.file_name().unwrap_or_default().to_string_lossy().into_owned(), bytes)])
}

/// 脚本都在 scr.arc 里：工作目录里按封包分的那一层（`scr\txt\scr\<脚本>.txt`、`scr\out\scr\<脚本>.scr`）。
pub const SCR_ARC: &str = "scr";

/// 反汇编原稿目录 `scr\txt\scr`。
pub fn txt_dir(work: &Path) -> PathBuf {
    Text::Scr.txt().under(work).join(SCR_ARC)
}

/// 反汇编工作稿目录 `scr\wk\scr`。
pub fn wk_dir(work: &Path) -> PathBuf {
    Text::Scr.wk().under(work).join(SCR_ARC)
}

/// 编回的脚本目录 `scr\out\scr`。
pub fn out_dir(work: &Path) -> PathBuf {
    SCR_OUT.under(work).join(SCR_ARC)
}

fn strip_scr(name: &str) -> &str {
    name.rsplit_once('.').filter(|(_, e)| e.eq_ignore_ascii_case("scr")).map_or(name, |(s, _)| s)
}

pub fn txt_name(entry: &str) -> String {
    format!("{}.txt", strip_scr(entry))
}

pub fn run(game: &mut GameCtx, cmd: ScrCmd, task: &Task) -> Result<()> {
    match cmd {
        ScrCmd::Export { input, out, encoding, message, message_encoding, only } => {
            let cp = text::codepage(&encoding)?;
            let mut scripts = load_scripts(game, input, task)?;
            if !only.is_empty() {
                let missing: Vec<&str> =
                    only.iter().filter(|o| !scripts.iter().any(|(n, _)| crate::pic::work::wanted(std::slice::from_ref(*o), n))).map(String::as_str).collect();
                if !missing.is_empty() {
                    bail!(trf!("没有名为 {} 的脚本", "No script named {}", missing.join(", ")));
                }
                scripts.retain(|(n, _)| crate::pic::work::wanted(&only, n));
            }
            let explicit_msg = message.is_some();
            let msg = match message {
                Some(p) if p.as_os_str() == "none" => None,
                Some(p) => Some(std::sync::Arc::new(crate::msg::MessageFile::parse(&crate::fsx::read(&p)?)?)),
                None if game.root.is_some() => game.message().with_context(|| {
                    tr!("注释里的原文取自 message.dat；不要注释就加 --message none", "comments quote message.dat; add --message none to skip them")
                })?,
                None => None,
            };
            let cfg = game.config()?;
            let mcp = match (text::codepage(&message_encoding)?, &msg) {
                (Some(c), _) => Some(c),
                (None, Some(_)) if !explicit_msg => game.text_cp(None)?,
                (None, Some(m)) => Some(m.probe(Some(game.params()?), &cfg.placeholders)?),
                (None, None) => None,
            };
            let mut names = std::collections::HashMap::new();
            for (n, _) in &scripts {
                if let Some(other) = names.insert(txt_name(n).to_lowercase(), n) {
                    bail!(trf!(
                        "脚本“{other}”和“{n}”会写到同一个文件（不分大小写）",
                        "scripts \"{other}\" and \"{n}\" would be written to the same file (case-insensitively)"
                    ));
                }
            }
            game.prepare_scripts()?;
            let (params, vars, resources) = game.parts()?;
            let message = msg.as_deref().zip(mcp).map(|(m, c)| (m, c, &cfg.placeholders));
            let ctx = disasm::Context { params, resources, vars, message, encoding: cp.unwrap_or(text::ENGINE) };
            let scr_cp_str = match cp {
                Some(c) => c.name().to_owned(),
                None => tr!("自动探测", "auto").to_owned(),
            };
            let enc_line = match mcp.filter(|_| msg.is_some()) {
                Some(c) => trf!("脚本：{scr_cp_str} · 注释（message.dat）：{}", "script: {scr_cp_str} · comments (message.dat): {}", c.name()),
                None => trf!("脚本：{scr_cp_str}", "script: {scr_cp_str}"),
            };
            task.info(Cat::Encoding, enc_line);
            let sounds = ctx.sounds()?;
            let out = out.unwrap_or_else(|| txt_dir(&game.work));
            crate::fsx::create_dir(&out)?;
            task.stage(tr!("反汇编", "Disassemble"), scripts.len() as u64);
            let results: Vec<_> = scripts
                .par_iter()
                .map(|(name, data)| {
                    let r = (|| -> Result<(usize, usize, Codepage)> {
                        task.check()?;
                        let s = Script::parse(data, sounds).with_context(|| trf!("解析 {name} 失败", "Failed to parse {name}"))?;
                        let tcp = match cp {
                            Some(c) => c,
                            None => s.title_codepage(mcp)?,
                        };
                        let text = disasm::disassemble(&s, name, &disasm::Context { encoding: tcp, ..ctx })?;
                        crate::fsx::write(&out.join(txt_name(name)), text.as_bytes())?;
                        Ok((s.code.len(), s.undecodable(tcp), tcp))
                    })();
                    task.advance(1);
                    (name, r)
                })
                .collect();
            task.check()?;
            let (mut instructions, mut done, mut bad) = (0, 0, 0);
            let mut bad_list = Vec::new();
            let mut bad_cps: Vec<&str> = Vec::new();
            for (name, r) in results {
                match r {
                    Ok((n, b, tcp)) => {
                        instructions += n;
                        done += 1;
                        if b > 0 {
                            bad += b;
                            bad_list.push(trf!("{name} {} 处", "{name} {}", count(b)));
                            if !bad_cps.contains(&tcp.name()) {
                                bad_cps.push(tcp.name());
                            }
                        }
                    }
                    Err(e) => task.item_failed(name, &e)?,
                }
            }
            task.end(
                Line::ok(Cat::Export, trf!("scr（{}）", "scr ({})", crate::cmd::qty(instructions, "指令", "instructions")))
                    .to(&out, &game.bases())
                    .value(crate::cmd::qty(done, "脚本", "scripts")),
            );
            if vars.names.is_empty() {
                task.warn(Cat::Note, tr!("游戏目录里没有主程序，变量写成 v编号", "No main program in the game directory; variables are written as v<number>"));
            }
            if bad > 0 {
                // 回编（scr import）用同一编码时还原原字节；换编码时会因解不出的字节报错。
                undecodable(task, bad, &bad_cps.join(tr!("，", ", ")), Back::SameEncoding, "--encoding", &bad_list);
            }
            task.summary()?;
        }
        ScrCmd::Import { input, out, pack, encoding } => {
            let input = match input {
                Some(p) => game.resolve_wk(Text::Scr, p, task)?,
                None => game.wk_dir(Text::Scr, SCR_ARC, task)?,
            };
            let files: Vec<PathBuf> = if input.is_dir() {
                super::game::entries(&input)?.into_iter().filter(|p| p.extension().is_some_and(|x| x.eq_ignore_ascii_case("txt"))).collect()
            } else {
                vec![input.clone()]
            };
            if files.is_empty() {
                bail!(trf!("{} 里没有 .txt 反汇编文件", "No .txt disassembly files in {}", input.display()));
            }
            game.prepare_scripts()?;
            let (_, vars, resources) = game.parts()?;
            let ctx = asm::Context { resources, vars, encoding: encoding.as_deref().map(text::codepage).transpose()?.flatten() };
            match ctx.encoding {
                Some(c) => task.info(Cat::Encoding, trf!("写回编码：{}（--encoding）", "output encoding: {} (--encoding)", c.name())),
                None => task.info(Cat::Encoding, tr!("写回编码：按各脚本 .encoding 声明", "output encoding: per script .encoding directive")),
            }
            let out = out.unwrap_or_else(|| out_dir(&game.work));
            task.stage(tr!("回编", "Assemble"), files.len() as u64);
            type Built = Result<(String, Vec<u8>)>;
            let results: Vec<(&PathBuf, Built)> = files
                .par_iter()
                .map(|f| {
                    let r = (|| -> Result<(String, Vec<u8>)> {
                        task.check()?;
                        let text = crate::fsx::read_text(f)?;
                        let (s, sounds) = asm::assemble(&text, &ctx).with_context(|| trf!("回编 {} 失败", "Failed to assemble {}", f.display()))?;
                        let bytes = s.build(sounds)?;
                        let name = format!("{}.scr", f.file_stem().unwrap_or_default().to_string_lossy());
                        Ok((name, bytes))
                    })();
                    task.advance(1);
                    (f, r)
                })
                .collect();
            task.check()?;
            let mut built = Vec::with_capacity(results.len());
            for (f, r) in results {
                match r {
                    Ok(b) => built.push(b),
                    Err(e) => task.item_failed(f.display(), &e)?,
                }
            }
            // 有一个回编失败就都不写（不然混着旧脚本）。
            let failed = task.errors().len();
            if failed > 0 {
                task.end_quiet();
                task.error(Cat::Build, vnab_kit::cli::nothing_written(failed));
                task.succeeded(built.len() as u64);
                return task.summary();
            }
            // 需要 --pack 时先验证并组装好封包，失败则单个 .scr 和封包一律不写。
            let packed = match pack {
                Some(target) => {
                    let target = target.unwrap_or_else(|| ARCHIVE_OUT.under(&game.work).join("scr.arc"));
                    Some(build_packed_scripts(game, &built, target)?)
                }
                None => None,
            };
            for (name, bytes) in &built {
                crate::fsx::write(&out.join(name), bytes)?;
            }
            task.end(Line::ok(Cat::Build, game.shown(&input)).to(&out, &game.bases()).value(crate::cmd::qty(built.len(), "脚本", "scripts")));
            if let Some((orig, name, target, bytes, replaced, total)) = packed {
                vnab_kit::incremental::atomic_write(&target, |tmp| crate::fsx::write(tmp, &bytes))?;
                vnab_kit::incremental::record_base_stamp(&orig, &target)?;
                task.put(Line::ok(Cat::Pack, format!("{name}.arc")).to(&target, &game.bases()).value(trf!("替换 {}", "replaced {}", ratio(replaced, total))));
            }
            task.summary()?;
        }
    }
    Ok(())
}

/// 增量把回编好的脚本打进 `target`（默认 `archive\out\scr.arc`），若已有对应当前原 `scr.arc` 的产物则在其上叠加。
pub fn pack_scripts(game: &mut GameCtx, built: &[(String, Vec<u8>)], target: PathBuf) -> Result<(PathBuf, usize, usize)> {
    let (orig, _, target, bytes, replaced, total) = build_packed_scripts(game, built, target)?;
    vnab_kit::incremental::atomic_write(&target, |tmp| crate::fsx::write(tmp, &bytes))?;
    vnab_kit::incremental::record_base_stamp(&orig, &target)?;
    Ok((target, replaced, total))
}

/// 以游戏的 scr.arc（或可增量复用的 `target`）为模板，先验证并组装好封包字节，不写磁盘。
fn build_packed_scripts(game: &mut GameCtx, built: &[(String, Vec<u8>)], target: PathBuf) -> Result<(PathBuf, String, PathBuf, Vec<u8>, usize, usize)> {
    let orig = game.path("scr.arc")?;
    let base = vnab_kit::incremental::base_archive(&orig, &target, |p| Ok(crate::link::is_valid_archive(p)))?;
    let bytes = crate::fsx::read(&base)?;
    let arc = Archive::parse(&bytes)?;
    let key = game.key()?.map(<[u8]>::to_vec);
    let missing: Vec<&str> = built.iter().map(|(n, _)| n.as_str()).filter(|n| !arc.entries.iter().any(|e| e.name.eq_ignore_ascii_case(n))).collect();
    if !missing.is_empty() {
        bail!(trf!(
            "{} 里没有这些脚本，没有打包：{} — 把不属于它的 .txt 移走，或改成封包里的名字",
            "{} has no such scripts, nothing was packed: {} — move away the .txt files that do not belong to it, or use the names in the archive",
            base.display(),
            missing.join(tr!("，", ", "))
        ));
    }
    let lookup: std::collections::HashMap<String, &Vec<u8>> = built.iter().map(|(n, b)| (n.to_lowercase(), b)).collect();
    let mut replaced = 0;
    let payloads: Vec<Vec<u8>> = arc
        .entries
        .iter()
        .map(|e| match lookup.get(&e.name.to_lowercase()) {
            Some(b) => {
                replaced += 1;
                e.encode(b, arc.version, key.as_deref())
            }
            None => Ok(arc.payload(&bytes, e).to_vec()),
        })
        .collect::<Result<_>>()?;
    let refs: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
    let out = arc.build(&refs)?;
    let name = orig.file_name().unwrap_or_default().to_string_lossy().into_owned();
    Ok((orig, name, target, out, replaced, arc.entries.len()))
}

/// 游戏参数下标 → [(脚本名, 读, 写)]。
pub type ParamUses = std::collections::BTreeMap<usize, Vec<(String, bool, bool)>>;

/// 脚本对 global.ini 第 i 个数（“游戏参数”）的读写：program 12 读、13 写（下标取 prog_param00），program 1 写第 0 个。
/// 返回 下标 → [(脚本名, 读, 写)]；按解析出的指令判断。下标只认同一个基本块里前面的 `prog_param00 = 立即数`
/// （中间没有跳转目标、存档点、别的脚本调用，一定是它）；其余运行时才知道，记在 usize::MAX 下。
pub fn game_param_uses(game: &mut GameCtx) -> Result<ParamUses> {
    let mut uses = ParamUses::new();
    let scripts = load_scripts(game, None, &Task::silent())?;
    let sounds = game.sounds()?;
    let param00 = game.vars()?.lookup("prog_param00");
    for (name, data) in &scripts {
        let s = Script::parse(data, sounds).with_context(|| trf!("解析 {name} 失败", "Failed to parse {name}"))?;
        let stem = strip_scr(name).to_owned();
        for (i, read, write) in param_uses(&s, param00) {
            let list = uses.entry(i).or_default();
            match list.iter_mut().find(|(n, _, _)| *n == stem) {
                Some(e) => {
                    e.1 |= read;
                    e.2 |= write;
                }
                None => list.push((stem.clone(), read, write)),
            }
        }
    }
    Ok(uses)
}

/// 一个脚本里的读写：(下标或 usize::MAX, 读, 写)。
fn param_uses(s: &Script, param00: Option<u16>) -> Vec<(usize, bool, bool)> {
    let mut leaders: std::collections::HashSet<u32> = s.saves.iter().copied().collect();
    for ins in &s.code {
        if let Op::Jump(t) | Op::Call(t) | Op::JumpIf { target: t, .. } = &ins.op
            && let Ok(t) = u32::try_from(*t)
        {
            leaders.insert(t);
        }
    }
    let mut out = Vec::new();
    let mut index: Option<usize> = None;
    for ins in &s.code {
        if leaders.contains(&ins.offset) {
            index = None;
        }
        match ins.op {
            Op::Assign { flags, op, dest, lhs, rhs } if Some(dest) == param00 => {
                index = (op == 0 && flags == 0x18 && lhs == 0).then(|| usize::try_from(rhs).ok()).flatten();
            }
            Op::Compare { dest, .. } | Op::SetFlag(dest) | Op::ClearFlag(dest) if Some(dest) == param00 => index = None,
            // 流程离开这里（回来时变量可能变了）。
            Op::Jump(_)
            | Op::JumpIf { .. }
            | Op::Call(_)
            | Op::Return
            | Op::FileJump { .. }
            | Op::FileCall { .. }
            | Op::FileReturn
            | Op::FollowJump { .. }
            | Op::Menu { .. }
            | Op::End => index = None,
            Op::Program { flags, command } if flags & 0x02 == 0 => match command {
                1 => out.push((0, false, true)),
                12 => out.push((index.unwrap_or(usize::MAX), true, false)),
                13 => out.push((index.unwrap_or(usize::MAX), false, true)),
                _ => {}
            },
            _ => {}
        }
    }
    out
}

/// 资源浏览用：反汇编一个脚本，返回 (文本, 每条指令的偏移, 解不出的字节数, title 的编码)。注释里的原文来自游戏的 message.dat。
/// `cp` 为 None 时 title 编码按脚本试出；`msg_cp` 为 None 时优先用 `cp`，再没有则试出 message.dat 编码。
pub fn preview(game: &mut GameCtx, name: &str, bytes: &[u8], cp: Option<Codepage>, msg_cp: Option<Codepage>) -> Result<(String, Vec<u32>, usize, Codepage)> {
    let msg = game.message()?;
    let cfg = game.config()?;
    let mcp = match (msg_cp.or(cp), &msg) {
        (Some(c), _) => Some(c),
        (None, Some(_)) => game.text_cp(None)?,
        (None, None) => None,
    };
    game.prepare_scripts()?;
    let (params, vars, resources) = game.parts()?;
    let s = Script::parse(bytes, params.text_sounds()?).with_context(|| trf!("解析 {name} 失败", "Failed to parse {name}"))?;
    let cp = match cp {
        Some(c) => c,
        None => s.title_codepage(mcp)?,
    };
    let message = msg.as_deref().zip(mcp).map(|(m, c)| (m, c, &cfg.placeholders));
    let ctx = disasm::Context { params, resources, vars, message, encoding: cp };
    let shown = disasm::disassemble(&s, name, &ctx)?;
    Ok((shown, s.code.iter().map(|i| i.offset).collect(), s.undecodable(cp), cp))
}

/// 资源浏览用：回编一份反汇编文本，返回 .scr 字节。出错信息带行号。
/// `cp` 为 None 时按文本里的 .encoding 行（即读取时的编码）。
pub fn assemble_text(game: &mut GameCtx, text: &str, cp: Option<Codepage>) -> Result<Vec<u8>> {
    game.prepare_scripts()?;
    let (_, vars, resources) = game.parts()?;
    let ctx = asm::Context { resources, vars, encoding: cp };
    let (s, sounds) = asm::assemble(text, &ctx)?;
    s.build(sounds)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scr::Instruction;

    /// 下标只认同一个基本块里的赋值：中间有跳转目标、或隔着调用 / 跳转的，当作运行时才知道。
    #[test]
    fn param_index_within_a_block() {
        let set = |v: i32| Op::Assign { flags: 0x18, op: 0, dest: 7, lhs: 0, rhs: v };
        let read = || Op::Program { flags: 1, command: 12 };
        let code = vec![
            set(3),
            read(),
            Op::Call(0),
            read(),
            set(4),
            Op::Nop(vec![]),
            read(),
            Op::JumpIf { when: true, flags: 2, cond: 1, target: 5 },
            set(6),
            Op::Program { flags: 1, command: 13 },
        ];
        let script = Script {
            header: "[SCR-Ver5.3]".into(),
            // 偏移就用序号；第 5 条是跳转目标。
            code: code.into_iter().enumerate().map(|(i, op)| Instruction { offset: i as u32, op }).collect(),
            saves: Vec::new(),
            layer_offsets: Vec::new(),
            layer_data: Vec::new(),
        };
        assert_eq!(param_uses(&script, Some(7)), [(3, true, false), (usize::MAX, true, false), (usize::MAX, true, false), (6, false, true)]);
    }
}
