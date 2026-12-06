//! 反汇编文本 → 脚本。与 [`super::disasm`] 互逆：未修改的文本回编后与原文件逐字节相同。
//!
//! 两遍：先逐行解析指令并按编码长度排布偏移，再把 `@标签` 换成偏移。

use std::collections::HashMap;

use anyhow::{Context as _, Result, bail};

use super::disasm::{ASSIGN_OPS, COMPARE_OPS, Resources, WAIT_MODES};
use super::syntax::{int_as, list_items, strip_comment, tokens, unquote};
use super::{Instruction, LayerData, LayerGroup, LayerRecord, Op, Script, SoundLayout, Text, UpdateTail, ops};
use crate::text::{self, Codepage};
use crate::vars::Variables;

/// 回编需要的游戏数据：资源名和变量名。
pub struct Context<'a> {
    pub resources: &'a Resources,
    pub vars: &'a Variables,
    /// 强制使用的编码；None 时按 txt 里的 `.encoding` 行（没有就报错）。
    pub encoding: Option<Codepage>,
}

/// 跳转目标：标签或绝对偏移。
enum Target {
    Label(String),
    Absolute(i32),
}

/// 一行的参数：位置参数与 `键=值`。
struct Args<'a> {
    positional: Vec<&'a str>,
    keyed: Vec<(&'a str, &'a str)>,
    used: Vec<bool>,
}

impl<'a> Args<'a> {
    fn new(items: &[&'a str]) -> Self {
        let mut positional = Vec::new();
        let mut keyed = Vec::new();
        for &t in items {
            match t.split_once('=') {
                Some((k, v)) if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => keyed.push((k, v)),
                _ => positional.push(t),
            }
        }
        let used = vec![false; keyed.len()];
        Self { positional, keyed, used }
    }

    fn get(&mut self, key: &str) -> Option<&'a str> {
        let i = self.keyed.iter().position(|(k, _)| *k == key)?;
        self.used[i] = true;
        Some(self.keyed[i].1)
    }

    fn need(&mut self, key: &str) -> Result<&'a str> {
        self.get(key).with_context(|| trf!("缺少参数 {key}=", "Missing argument {key}="))
    }

    fn flag(&mut self, word: &str) -> bool {
        if let Some(i) = self.positional.iter().position(|p| *p == word) {
            self.positional.remove(i);
            true
        } else {
            false
        }
    }

    fn pos(&self, n: usize) -> Result<&'a str> {
        self.positional.get(n).copied().with_context(|| trf!("缺少第 {} 个参数", "Missing argument #{}", n + 1))
    }

    /// 检查没有多余的参数。
    fn done(&self, positional: usize) -> Result<()> {
        if self.positional.len() > positional {
            bail!("{}", trf!("多余的参数“{}”", "Extra argument \"{}\"", self.positional[positional]));
        }
        if let Some(i) = self.used.iter().position(|u| !u) {
            bail!("{}", trf!("未知参数“{}=”", "Unknown argument \"{}=\"", self.keyed[i].0));
        }
        Ok(())
    }
}

struct Asm<'a> {
    ctx: &'a Context<'a>,
    /// 上一条 text / menu 的 msg、save：没写 `msg=` / `save=` 时取它加 1（见 [`super::disasm::next_in_sequence`]）。
    prev_msg: std::cell::Cell<Option<i32>>,
    prev_save: std::cell::Cell<Option<i32>>,
}

impl Asm<'_> {
    fn res(&self, s: &str) -> Result<i32> {
        if let Some(n) = s.strip_prefix('#') {
            return int_as(n);
        }
        if s.starts_with(['"', '\'']) {
            let name = unquote(s)?;
            return self.ctx.resources.lookup(&name).map(|i| i as i32).with_context(|| {
                trf!(
                    "资源“{name}”在 params.dat 的 Pattern 里不存在或不唯一（可改用 #编号）",
                    "Resource \"{name}\" is missing or not unique in the params.dat Pattern (use #index instead)"
                )
            });
        }
        int_as(s).with_context(|| trf!("“{s}”不是资源（应写 '名字'、#编号 或 -1）", "\"{s}\" is not a resource (write 'name', #index or -1)"))
    }

    fn var(&self, s: &str) -> Result<u16> {
        if let Some(n) = s.strip_prefix('v')
            && !n.is_empty()
            && n.chars().all(|c| c.is_ascii_digit())
        {
            return int_as(n);
        }
        self.ctx.vars.lookup(s).with_context(|| trf!("变量“{s}”不存在（可改用 v编号）", "Variable \"{s}\" does not exist (use v<index> instead)"))
    }

    fn var_i32(&self, s: &str) -> Result<i32> {
        if s.starts_with('-') || s.starts_with(|c: char| c.is_ascii_digit()) { int_as(s) } else { Ok(i32::from(self.var(s)?)) }
    }

    fn group(&self, s: &str) -> Result<i32> {
        match s.strip_prefix('G') {
            Some(n) => int_as(n),
            None => int_as(s),
        }
    }

    fn res_list(&self, s: &str, n: usize) -> Result<Vec<i32>> {
        let items = list_items(s)?;
        if items.len() != n {
            bail!(
                "{}",
                tr!(format!("应有 {n} 项，写了 {} 项", items.len()), format!("Expected {n} {}, got {}", vnab_core::log::noun(n, "items"), items.len()))
            );
        }
        items.iter().map(|i| self.res(i)).collect()
    }

    fn target(&self, s: &str) -> Result<Target> {
        Ok(match s.strip_prefix('@') {
            Some(l) => Target::Label(l.to_owned()),
            // 负数 = 不跳转；正的偏移改过脚本后就不对了，只能写标签。
            None => {
                let v: i32 = int_as(s)?;
                if v >= 0 {
                    bail!("{}", trf!("跳转目标“{s}”要写成 @标签", "jump target \"{s}\" must be written as @label"));
                }
                Target::Absolute(v)
            }
        })
    }

    /// 赋值/比较的操作数 → (种类, 值)。
    fn operand(&self, s: &str) -> Result<(u8, i32)> {
        Ok(if s == "_" {
            (8, 0)
        } else if let Some(n) = s.strip_prefix("msg#") {
            (8, int_as(n)?)
        } else if s.starts_with(['"', '\'', '#']) {
            (4, self.res(s)?)
        } else if s.starts_with('-') || s.starts_with(|c: char| c.is_ascii_digit()) {
            (1, int_as(s)?)
        } else {
            (2, i32::from(self.var(s)?))
        })
    }

    fn text(&self, a: &mut Args<'_>, s: SoundLayout) -> Result<Text> {
        let sounds = |a: &mut Args<'_>, key: &str, n: usize| -> Result<Vec<i32>> {
            a.get(key).map_or(Ok(vec![-1; n]), |v| self.res_list(v, n).with_context(|| key.to_owned()))
        };
        // 没写的 msg / save 是上一条的加 1；文件里第一条必须写。
        let sequential = |a: &mut Args<'_>, key: &str, prev: &std::cell::Cell<Option<i32>>| -> Result<i32> {
            let v = match a.get(key) {
                Some(v) => int_as(v)?,
                None => super::disasm::next_in_sequence(prev.get()).with_context(|| {
                    trf!("缺少参数 {key}=（文件里第一条 text / menu 要写）", "Missing argument {key}= (required on the first text / menu of the file)")
                })?,
            };
            prev.set(Some(v));
            Ok(v)
        };
        let message = sequential(a, "msg", &self.prev_msg)?;
        let layers = self.group(a.need("layers")?)?;
        let music = self.res(a.need("bgm")?)?;
        let sounds1 = sounds(a, "se1", s.first)?;
        let sounds2 = sounds(a, "se2", s.second)?;
        let effect = a.get("effect").map_or(Ok(-1), int_as)?;
        let save = sequential(a, "save", &self.prev_save)?;
        Ok(Text { message, layers, music, sounds1, sounds2, effect, save })
    }

    fn flags(&self, a: &mut Args<'_>, derived: u8) -> Result<u8> {
        a.get("flags").map_or(Ok(derived), int_as)
    }

    /// 一行指令 → (Op, 需要回填的跳转标签)。
    fn instruction(&self, mnemonic: &str, rest: &[&str], s: SoundLayout, from_cp: Option<Codepage>, cp: Codepage) -> Result<(Op, Option<Target>)> {
        let mut a = Args::new(rest);
        let mut target = None;
        let mut positional = 0;
        let op = match mnemonic {
            "calc" | "compare" => {
                let compare = mnemonic == "compare";
                if rest.get(1) == Some(&"=") {
                    let dest = self.var(rest[0])?;
                    let (op, lhs, rhs) = match &rest[2..] {
                        [r] => (0, (8, 0), self.operand(r)?),
                        ["~", r] if !compare => (9, (8, 0), self.operand(r)?),
                        [l, sym, r] => {
                            let table: &[&str] = if compare { &COMPARE_OPS } else { &ASSIGN_OPS };
                            let op = table.iter().position(|t| t == sym).with_context(|| trf!("未知运算符“{sym}”", "Unknown operator \"{sym}\""))?;
                            (op as u8, self.operand(l)?, self.operand(r)?)
                        }
                        _ => bail!(
                            "{}",
                            trf!(
                                "表达式应写成 目标 = 值、目标 = ~ 值 或 目标 = 左 运算符 右",
                                "Expression must be target = value, target = ~ value, or target = left op right"
                            )
                        ),
                    };
                    let flags = lhs.0 | rhs.0 << 4;
                    let (lhs, rhs) = (lhs.1, rhs.1);
                    return Ok((if compare { Op::Compare { flags, op, dest, lhs, rhs } } else { Op::Assign { flags, op, dest, lhs, rhs } }, None));
                }
                let (flags, op, dest) = (int_as(a.need("flags")?)?, int_as(a.need("op")?)?, self.var(a.need("dest")?)?);
                let (lhs, rhs) = (int_as(a.need("lhs")?)?, int_as(a.need("rhs")?)?);
                if compare { Op::Compare { flags, op, dest, lhs, rhs } } else { Op::Assign { flags, op, dest, lhs, rhs } }
            }
            "flag_on" => {
                positional = 1;
                Op::SetFlag(self.var(a.pos(0)?)?)
            }
            "flag_off" => {
                positional = 1;
                Op::ClearFlag(self.var(a.pos(0)?)?)
            }
            "end" => Op::End,
            "wait" => {
                positional = 1;
                let v = a.pos(0)?;
                let is_var = !(v.starts_with(|c: char| c.is_ascii_digit()));
                let value = if is_var { self.var(v)? } else { int_as(v)? };
                let mode = match a.get("until") {
                    Some(m) => {
                        WAIT_MODES.iter().find(|(_, n)| *n == m).map(|(f, _)| *f).with_context(|| trf!("未知等待对象“{m}”", "Unknown wait target \"{m}\""))?
                    }
                    None => 0,
                };
                let flags = self.flags(&mut a, mode | if is_var { 0x02 } else { 0 })?;
                let aux = a.get("aux").map(int_as).transpose()?;
                Op::Wait { flags, value, aux }
            }
            "update" => {
                let layers = self.group(a.need("layers")?)?;
                let effect = a.get("effect").map_or(Ok(-1), int_as)?;
                let (tail, derived) = if let Some(v) = a.get("status") {
                    (UpdateTail::Status(int_as(v)?), 0x01)
                } else if let Some(v) = a.get("res") {
                    (UpdateTail::Resource(self.res(v)?), 0x04)
                } else if let Some(v) = a.get("res_var") {
                    (UpdateTail::Resource(self.var_i32(v)?), 0x02)
                } else if let Some(v) = a.get("move") {
                    let list = list_items(v)?
                        .iter()
                        .map(|t| {
                            let inner = t
                                .strip_prefix('(')
                                .and_then(|t| t.strip_suffix(')'))
                                .with_context(|| trf!("“{t}”应写成 (图层, x, y)", "\"{t}\" must be written as (layer, x, y)"))?;
                            let p: Vec<&str> = inner.split(',').map(str::trim).collect();
                            let [l, x, y] = p[..] else { bail!("{}", trf!("“{t}”应写成 (图层, x, y)", "\"{t}\" must be written as (layer, x, y)")) };
                            Ok((int_as(l)?, int_as(x)?, int_as(y)?))
                        })
                        .collect::<Result<_>>()?;
                    (UpdateTail::Positions(list), 0x08)
                } else {
                    (UpdateTail::None, 0)
                };
                let flags = self.flags(&mut a, derived)?;
                Op::Update { layers, effect, flags, tail }
            }
            "text" => Op::Text(self.text(&mut a, s)?),
            "menu" => {
                let mode = int_as(a.need("mode")?)?;
                let choices = list_items(a.need("choices")?)?.iter().map(|c| int_as(c)).collect::<Result<_>>()?;
                Op::Menu { mode, choices, text: self.text(&mut a, s)? }
            }
            "sound" => Op::Sound { port: int_as(a.need("port")?)?, resource: self.res(a.need("res")?)? },
            "music" => {
                positional = 1;
                Op::Music(self.res(a.pos(0)?)?)
            }
            "jump" | "call" => {
                positional = 1;
                target = Some(self.target(a.pos(0)?)?);
                if mnemonic == "jump" { Op::Jump(0) } else { Op::Call(0) }
            }
            "file_jump" => {
                let (script, mut derived) = self.script(&mut a, &mut positional)?;
                let entry = if let Some(e) = a.get("entry_var") {
                    derived |= 0x50;
                    Some(self.var_i32(e)?)
                } else if let Some(e) = a.get("entry") {
                    derived |= 0x30;
                    Some(int_as(e)?)
                } else {
                    None
                };
                if a.flag("clear") {
                    derived |= 0x80;
                }
                Op::FileJump { flags: self.flags(&mut a, derived)?, script, entry }
            }
            "jump_if" | "jump_unless" => {
                positional = 2;
                let c = a.pos(0)?;
                let (cond, derived) = if c.starts_with(|ch: char| ch.is_ascii_digit()) { (int_as(c)?, 0x01) } else { (self.var(c)?, 0x02) };
                target = Some(self.target(a.pos(1)?)?);
                Op::JumpIf { when: mnemonic == "jump_if", flags: self.flags(&mut a, derived)?, cond, target: 0 }
            }
            "file_call" | "follow_jump" => {
                let (script, derived) = self.script(&mut a, &mut positional)?;
                let flags = self.flags(&mut a, derived)?;
                if mnemonic == "file_call" { Op::FileCall { flags, script } } else { Op::FollowJump { flags, script } }
            }
            "file_return" => Op::FileReturn,
            "return" => Op::Return,
            "program" => {
                positional = 1;
                let c = a.pos(0)?;
                let (command, derived) = if c.starts_with(|ch: char| ch.is_ascii_digit()) { (int_as(c)?, 0x01) } else { (self.var(c)?, 0x02) };
                Op::Program { flags: self.flags(&mut a, derived)?, command }
            }
            "title" => {
                positional = 1;
                let raw = unquote(a.pos(0)?)?;
                let title = match from_cp {
                    Some(from) if from != cp => text::recode(&raw, from, cp).context(tr!("标题", "title"))?,
                    _ => raw,
                };
                Op::Title(text::encode(&title, cp).context(tr!("标题", "title"))?)
            }
            "scene" => {
                positional = 1;
                Op::Scene(int_as(a.pos(0)?)?)
            }
            "date_window" => Op::DateWindow,
            "date_reset" => Op::DatePlaceReset,
            "save_point" => {
                positional = 1;
                Op::SavePoint(int_as(a.pos(0)?)?)
            }
            "voice" => {
                positional = 1;
                Op::Voice(list_items(a.pos(0)?)?.iter().map(|v| int_as(v)).collect::<Result<_>>()?)
            }
            "nop" => Op::Nop(a.get("hex").map_or(Ok(Vec::new()), crate::io::unhex)?),
            other => bail!("{}", trf!("未知指令“{other}”", "Unknown instruction \"{other}\"")),
        };
        a.done(positional)?;
        Ok((op, target))
    }

    /// file_jump / file_call / follow_jump 的目标脚本：资源或 `var=变量`。
    fn script(&self, a: &mut Args<'_>, positional: &mut usize) -> Result<(i32, u8)> {
        if let Some(v) = a.get("var") {
            return Ok((self.var_i32(v)?, 0x02));
        }
        *positional = 1;
        Ok((self.res(a.pos(0)?)?, 0x04))
    }
}

/// 回编。出错时报告行号。
pub fn assemble(source: &str, ctx: &Context<'_>) -> Result<(Script, SoundLayout)> {
    let asm = Asm { ctx, prev_msg: Default::default(), prev_save: Default::default() };
    let mut header = None;
    let mut sounds = None;
    let mut from_cp = None;
    let mut cp = ctx.encoding;
    let mut code: Vec<(Op, Option<Target>, usize)> = Vec::new();
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut saves: Vec<(Target, usize)> = Vec::new();
    let mut layers: Option<LayerData> = None;
    let mut in_layers = false;

    for (n, line) in source.lines().enumerate() {
        let line_no = n + 1;
        let fail = |e: anyhow::Error| e.context(trf!("第 {line_no} 行：{}", "line {line_no}: {}", line.trim()));
        let body = strip_comment(line).trim();
        if body.is_empty() {
            continue;
        }
        let toks = tokens(body).map_err(fail)?;
        let result: Result<()> = (|| {
            // 指示行的参数个数是固定的，多写的词不能当没看见。
            let exact = |n: usize| -> Result<()> {
                if toks.len() > n + 1 {
                    bail!("{}", trf!("多余的参数“{}”", "Extra argument \"{}\"", toks[n + 1]));
                }
                Ok(())
            };
            match toks[0] {
                ".header" => {
                    let h = toks.get(1).context(tr!("缺少版本", "Missing version"))?;
                    if !super::HEADERS.contains(h) {
                        bail!("{}", trf!("未知脚本头 {h}（仅支持 {}）", "unknown script header {h} (only {})", super::HEADERS.join(" ")));
                    }
                    exact(1)?;
                    header = Some((*h).to_owned());
                }
                ".sounds" => {
                    sounds = Some(SoundLayout {
                        first: int_as(toks.get(1).context(tr!("缺少数量", "Missing count"))?)?,
                        second: int_as(toks.get(2).context(tr!("缺少数量", "Missing count"))?)?,
                    });
                    exact(2)?;
                }
                ".encoding" => {
                    let named = Codepage::parse(toks.get(1).context(tr!("缺少编码", "Missing encoding"))?)?;
                    exact(1)?;
                    from_cp = Some(named);
                    if ctx.encoding.is_none() {
                        cp = Some(named);
                    }
                }
                ".save" => {
                    saves.push((asm.target(toks.get(1).context(tr!("缺少存档点", "Missing save point"))?)?, line_no));
                    exact(1)?;
                }
                ".layers" => {
                    if layers.is_some() {
                        bail!("{}", tr!(".layers 写了两次", ".layers appears twice"));
                    }
                    exact(0)?;
                    in_layers = true;
                    layers = Some(LayerData::default());
                }
                t if t.ends_with(':') && toks.len() == 1 => {
                    let name = &t[..t.len() - 1];
                    if in_layers {
                        let groups = &mut layers.get_or_insert_default().groups;
                        if name != format!("G{}", groups.len()) {
                            bail!(
                                "{}",
                                trf!(
                                    "图层组必须按 G0、G1、G2 … 顺序定义，这里应是 G{}",
                                    "Layer groups must be defined in order G0, G1, G2 …; expected G{} here",
                                    groups.len()
                                )
                            );
                        }
                        groups.push(LayerGroup::default());
                    } else if labels.insert(name.to_owned(), code.len()).is_some() {
                        bail!("{}", trf!("标签 {name} 重复定义", "Label {name} is defined more than once"));
                    }
                }
                _ if in_layers => {
                    let groups = &mut layers.get_or_insert_default().groups;
                    let group = groups.last_mut().context(tr!("图层记录前面要先写 G编号:", "A layer record must be preceded by G<index>:"))?;
                    let mut a = Args::new(&toks);
                    let record = LayerRecord {
                        item: int_as(a.need("set")?)?,
                        layer: int_as(a.need("layer")?)?,
                        x: int_as(a.need("x")?)?,
                        y: int_as(a.need("y")?)?,
                        flags: a.get("flags").map(int_as).transpose()?,
                        filter: a.get("filter").map_or(Ok(-1), int_as)?,
                        args: a.get("args").map_or(Ok(Vec::new()), |v| list_items(v)?.iter().map(|x| int_as(x)).collect())?,
                    };
                    a.done(0)?;
                    group.records.push(record);
                }
                mnemonic => {
                    let s = sounds.context(tr!("指令之前缺少 .sounds", "Missing .sounds before instructions"))?;
                    let cp = cp.context(tr!("指令之前缺少 .encoding（或用 --encoding 指定）", "Missing .encoding before instructions (or give --encoding)"))?;
                    let (op, target) = asm.instruction(mnemonic, &toks[1..], s, from_cp, cp)?;
                    code.push((op, target, line_no));
                }
            }
            Ok(())
        })();
        result.map_err(fail)?;
    }

    let header = header.context(tr!("缺少 .header", "Missing .header"))?;
    let sounds = sounds.context(tr!("缺少 .sounds", "Missing .sounds"))?;
    // 第一遍：按编码长度排布偏移。
    let mut offset = header.len() as u32 + 4;
    let mut offsets = Vec::with_capacity(code.len() + 1);
    for (op, _, line) in &code {
        offsets.push(offset);
        let len = ops::encoded_len(op, sounds).with_context(|| trf!("第 {line} 行", "line {line}"))? + 4;
        offset += len as u32;
    }
    offsets.push(offset);
    let resolve = |t: &Target, line: usize| -> Result<i32> {
        match t {
            Target::Absolute(v) => Ok(*v),
            Target::Label(l) => {
                labels.get(l).map(|&i| offsets[i] as i32).with_context(|| trf!("第 {line} 行：标签 {l} 没有定义", "line {line}: label {l} is not defined"))
            }
        }
    };
    // 第二遍：回填跳转。
    let mut instructions = Vec::with_capacity(code.len());
    for (i, (mut op, target, line)) in code.into_iter().enumerate() {
        if let Some(t) = &target {
            let v = resolve(t, line)?;
            match &mut op {
                Op::Jump(x) | Op::Call(x) | Op::JumpIf { target: x, .. } => *x = v,
                _ => bail!("{}", trf!("第 {line} 行：这条指令不该有跳转目标", "line {line}: this instruction takes no jump target")),
            }
        }
        instructions.push(Instruction { offset: offsets[i], op });
    }
    let saves = saves.iter().map(|(t, line)| resolve(t, *line).map(|v| v as u32)).collect::<Result<_>>()?;
    let layers = layers.context(tr!("缺少 .layers 段", "Missing the .layers section"))?;
    let (layer_offsets, layer_data) = layers.build()?;
    Ok((Script { header, code: instructions, saves, layer_offsets, layer_data }, sounds))
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = ".header [SCR-Ver5.3]\n.sounds 1 1\n.encoding cp932\n";

    fn asm(text: &str, encoding: Option<Codepage>) -> Result<(Script, SoundLayout)> {
        let (resources, vars) = (Resources::default(), Variables::default());
        assemble(text, &Context { resources: &resources, vars: &vars, encoding })
    }

    fn err(text: &str) -> String {
        format!("{:#}", asm(text, None).unwrap_err())
    }

    #[test]
    fn whole_file() {
        let (s, _) =
            asm(&format!("{HEAD}L1:\n    title \"あ\"\n    jump @L1\n    jump -1\n.save @L1\n.layers\nG0:\n    set=1 layer=0 x=0 y=0\n"), None).unwrap();
        assert_eq!((s.code.len(), s.saves.len(), s.layer_offsets.len()), (3, 1, 1));
        assert!(matches!(s.code[2].op, Op::Jump(-1)));
    }

    /// 少一段、多一个词、不认识的头、绝对偏移：都报错（有行号的带行号），不补默认值。
    #[test]
    fn missing_or_extra_parts_are_errors() {
        assert!(err(&format!("{HEAD}    end\n")).contains(".layers"));
        assert!(err(".sounds 1 1\n.encoding cp932\n    end\n.layers\n").contains(".header"));
        assert!(err(".header [SCR-Ver5.3]\n.encoding cp932\n    end\n.layers\n").contains(".sounds"));
        assert!(err(".header [SCR-Ver5.3]\n.sounds 1 1\n    end\n.layers\n").contains(".encoding"));
        assert!(err(".header [SCR-Ver9]\n.layers\n").contains("[SCR-Ver9]"));
        // 只认现行的 `.layers` 段（以前的 `.layers raw` 原始字节写法不再读）。
        assert!(err(&format!("{HEAD}    end\n.layers raw\n")).contains("raw"));
        assert!(err(&format!("{HEAD}    jump 0x10\n.layers\n")).contains("0x10"));
        assert!(err(&format!("{HEAD}.save 16\n.layers\n")).contains("16"));
        assert!(err(&format!("{HEAD}    raw opcode=99 hex=00\n.layers\n")).contains("raw"));
        assert!(err(&format!("{HEAD}    end\n.layers\n.layers\n")).contains(".layers"));
        // 给了 --encoding 就不要求 .encoding 行。
        assert!(asm(".header [SCR-Ver5.3]\n.sounds 1 1\n    end\n.layers\n", Some(Codepage::Gbk)).is_ok());
    }

    /// 换编码回编 title：重码转义经 text::recode 转成目标编码；解不出的原字节同编码还原、换编码报错。
    #[test]
    fn cross_encoding_recodes_title() {
        let src = format!("{HEAD}    title \"{{\\\\xFA40}}\"\n.layers\n");
        let (s, _) = asm(&src, Some(Codepage::Utf8)).unwrap();
        assert!(matches!(&s.code[0].op, Op::Title(b) if b == "ⅰ".as_bytes()));
        let bad = format!("{HEAD}    title \"{{\\\\x81}}\"\n.layers\n");
        assert!(asm(&bad, Some(Codepage::Gbk)).is_err());
        let (same, _) = asm(&bad, Some(Codepage::Cp932)).unwrap();
        assert!(matches!(&same.code[0].op, Op::Title(b) if b == b"\x81"));
    }
}
