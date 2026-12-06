//! `vnab params link …`：LINK 封包列表、解包与回封。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use vnab_core::Task;

use super::game::{GameCtx, archives};
use crate::archive::{self, NewArchive, PackInput};
use crate::link::{Archive, PackOptions};
use vnab_core::log::{Cat, Group, Line, Table, count, items, noun, size, verb};
use vnab_core::workplace::{ARCHIVE_OUT, ARCHIVE_UNPACK};

#[derive(Subcommand)]
pub enum LinkCmd {
    /// 列出封包里的文件
    List {
        /// .arc 的路径；不带目录的名字（如 bgd、bgd.arc）是游戏目录里的封包，当前目录的文件写成 .\bgd.arc
        arc: PathBuf,
    },
    /// 解包：加密条目用游戏 params.dat 的密钥解密，压缩条目解压，旁边写 _link.toml 清单
    Extract {
        /// .arc 的路径，可多个；不带目录的名字（如 bgd、bgd.arc）是游戏目录里的封包，当前目录的文件写成 .\bgd.arc；默认解包游戏目录里全部 .arc
        arcs: Vec<PathBuf>,
        /// 输出目录，默认 <工作目录>\archive\unpack\<封包名>
        #[arg(short, long, value_name = "目录")]
        out: Option<PathBuf>,
        /// 不解密、不解压，原样导出载荷（用于逐字节回封测试）
        #[arg(long)]
        raw: bool,
        /// 跳过音频包（成员全是 OGG / WAV 的封包），它们最大最慢，汉化用不到
        #[arg(long)]
        no_audio: bool,
        /// 封包不完整（被截断）时，也解出前面完整的成员；这样解出的目录不能回封
        #[arg(long)]
        partial: bool,
    },
    /// 按 _link.toml 回封：没改的压缩条目沿用原数据，改过的重新压缩，加密条目重新加密；清单、文件、原封包不匹配就报错
    Pack {
        /// 解包目录（里面有 _link.toml），可多个；不带目录的名字（如 bgd）是 <工作目录>\archive\unpack 里的，当前目录的写成 .\bgd；默认那里的全部目录
        dirs: Vec<PathBuf>,
        /// 输出 .arc（只回封一个目录时可用），默认 <工作目录>\archive\out\<目录名>.arc
        #[arg(short, long, value_name = "文件")]
        out: Option<PathBuf>,
        #[command(flatten)]
        opts: PackArgs,
        /// 不沿用原封包里的压缩数据，压缩条目全部重新压缩（原封包没有了或换过时用）
        #[arg(long)]
        recompress: bool,
        /// 把目录里清单没有的文件追加进封包，flags 用这个值（1 LZSS、2 BMR、4 图片加密，相加）；不给时有这样的文件就报错
        #[arg(long, value_name = "flags")]
        add_flags: Option<u16>,
        /// 目录里没有 _link.toml 时打成新的封包：LINK 版本（3～6）；要同时给 --arc-name、--arc-flags、--add-flags
        #[arg(long, value_name = "版本", value_parser = clap::value_parser!(u8).range(3..=6), requires_all = ["arc_name", "arc_flags", "add_flags"])]
        new: Option<u8>,
        /// 新封包头里的名字（ASCII；LINK3～5 正好 3 字节；LINK6 为封包名）
        #[arg(long, value_name = "名字", requires = "new")]
        arc_name: Option<String>,
        /// 新封包头里的 flags
        #[arg(long, value_name = "flags", requires = "new")]
        arc_flags: Option<u16>,
    },
}

/// 回封时是否压缩、加密（`pak pack` 与 `pic import` 共用）。
#[derive(Args, Clone, Copy, Default)]
pub struct PackArgs {
    /// 不压缩：原来压缩的条目改为不压缩存储（封包变大，游戏读得更快）
    #[arg(long)]
    pub no_compress: bool,
    /// 不加密：原来加密的图片改为不加密存放
    #[arg(long)]
    pub no_encrypt: bool,
}

impl PackArgs {
    pub fn options(self) -> PackOptions {
        PackOptions { compress: !self.no_compress, encrypt: !self.no_encrypt }
    }

    /// 给汇总行用的说明。
    pub fn describe(self) -> &'static str {
        match (self.no_compress, self.no_encrypt) {
            (false, false) => tr!("按原 flags 压缩和加密", "compress and encrypt per original flags"),
            (true, false) => tr!("不压缩，按原 flags 加密", "no compression, encrypt per original flags"),
            (false, true) => tr!("按原 flags 压缩，不加密", "compress per original flags, no encryption"),
            (true, true) => tr!("不压缩，不加密", "no compression, no encryption"),
        }
    }
}

/// 音频包：成员全是 OGG / WAV（看文件头）。流式逐条检查，遇到首个非音频条目立即返回 `Ok(false)`。
pub fn is_audio(arc: &Path) -> Result<bool> {
    let map = crate::link::map(arc)?;
    Archive::is_audio_bytes(&map).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", arc.display()))
}

/// 只是一个名字（不带目录、盘符，也没写 `.\`）。
fn bare(p: &Path) -> bool {
    let mut parts = p.components();
    matches!((parts.next(), parts.next()), (Some(std::path::Component::Normal(_)), None)) && p.as_os_str() == p.file_name().unwrap_or_default()
}

/// 封包参数：不带目录的名字是游戏目录里的 `<名字>.arc`（`.arc` 可写可不写），带目录的是路径。
pub fn resolve_arc(game: &GameCtx, p: PathBuf) -> Result<PathBuf> {
    let full = match game.root.as_ref() {
        Some(root) if bare(&p) => {
            let has_ext = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("arc"));
            if has_ext { root.join(&p) } else { root.join(format!("{}.arc", p.display())) }
        }
        _ => p,
    };
    if !full.is_file() {
        bail!(trf!("没有封包 {}", "No archive {}", full.display()));
    }
    Ok(full)
}

/// 解包目录参数：不带目录的名字是 `<工作目录>\archive\unpack` 里的，带目录的是路径。
fn resolve_dir(game: &GameCtx, p: PathBuf) -> Result<PathBuf> {
    let full = if bare(&p) { game.dir(ARCHIVE_UNPACK).join(&p) } else { p };
    if !full.is_dir() {
        bail!(trf!("没有解包目录 {}", "No extracted folder {}", full.display()));
    }
    Ok(full)
}

fn arc_list(game: &GameCtx, arcs: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    if !arcs.is_empty() {
        return arcs.into_iter().map(|a| resolve_arc(game, a)).collect();
    }
    let list = archives(game.root()?)?;
    if list.is_empty() {
        bail!(tr!("游戏目录里没有 .arc 文件", "No .arc files in the game directory"));
    }
    Ok(list)
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

pub fn run(game: &mut GameCtx, cmd: LinkCmd, task: &Task) -> Result<()> {
    match cmd {
        LinkCmd::List { arc } => {
            let arc = resolve_arc(game, arc)?;
            let bytes = crate::link::map(&arc)?;
            let a = Archive::parse_partial(&bytes).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", arc.display()))?;
            let name = arc.file_name().unwrap_or_default().to_string_lossy().into_owned();
            if let Some(at) = a.truncated {
                task.warn(
                    Cat::Read,
                    trf!(
                        "{name} 不完整 — 条目表在 0x{at:X} 处断掉，只列出前面完整的成员",
                        "{name} is incomplete — the entry table breaks off at 0x{at:X}; only the complete members before it are listed"
                    ),
                );
            }
            // 游戏目录里的封包：和资源浏览器一样标出引用情况；算不出的不标。
            let tags = match game.root() {
                Ok(root) if arc.parent() == Some(root) => crate::browse::ParamsGame::open(&crate::ENGINE, root).and_then(|g| g.member_tags(&arc)).ok(),
                _ => None,
            };
            let refs = |i: usize| match tags.as_ref().and_then(|t| t.get(i)) {
                Some(t) if t.refs == vnab_core::browse::Refs::Unused => tr!("未引用", "unreferenced"),
                _ => "",
            };
            let any_unused = (0..a.entries.len()).any(|i| !refs(i).is_empty());
            let mut cols: Vec<&str> =
                vec![tr!("成员", "Member"), tr!("大小>", "Size>"), tr!("压缩", "Compression"), tr!("加密", "Encryption"), tr!("修改时间", "Modified")];
            if any_unused {
                cols.push(tr!("引用", "Refs"));
            }
            let mut table = Table::new(&cols);
            for (i, e) in a.entries.iter().enumerate() {
                let mut row = vec![
                    e.name.clone(),
                    size(e.len as u64),
                    e.compression_label(a.version).to_owned(),
                    e.encryption_label(a.version).to_owned(),
                    e.time.to_string(),
                ];
                if any_unused {
                    row.push(refs(i).to_owned());
                }
                table.row(row);
            }
            let head = Line::info(Cat::List, format!("{name}（LINK{}）", a.version)).value(crate::cmd::qty(a.entries.len(), "成员", "members")).full_path(&arc);
            task.put(Group::new(head).open().with(table));
        }
        LinkCmd::Extract { arcs, out, raw, no_audio, partial } => {
            let all = arcs.is_empty();
            let mut arcs = arc_list(game, arcs)?;
            if no_audio {
                let mut skipped = Vec::new();
                let mut kept = Vec::with_capacity(arcs.len());
                for a in arcs {
                    // 看不了的（坏了）留着，解包时会报出来。
                    if is_audio(&a).unwrap_or(false) { skipped.push(stem(&a)) } else { kept.push(a) }
                }
                arcs = kept;
                if !skipped.is_empty() {
                    let head = Line::info(Cat::Skip, trf!("跳过 {}", "Skipped {}", items(skipped.len(), "音频包", "audio archives")));
                    task.put(Group::new(head).list(&skipped));
                }
            }
            let key = if raw { None } else { game.key()?.map(<[u8]>::to_vec) };
            if out.is_some() && arcs.len() > 1 {
                bail!(tr!(
                    "一次解多个封包时不能用 --out — 每个封包解到 archive\\unpack 下自己的目录",
                    "--out can't be used when extracting several archives — each goes to its own folder under archive\\unpack"
                ));
            }
            let (mut done, mut members) = (0, 0);
            for arc in &arcs {
                task.check()?;
                let dest = out.clone().unwrap_or_else(|| game.dir(ARCHIVE_UNPACK).join(stem(arc)));
                task.stage(&stem(arc), 0);
                let s = match archive::extract(arc, &dest, key.as_deref(), raw, partial, task) {
                    Ok(s) => s,
                    // 解全部封包时，打不开的（坏了、不是这个游戏的）记下来跳过，不影响别的封包。
                    Err(e) if all => {
                        task.end_quiet();
                        task.item_failed(stem(arc), &e)?;
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                if let Some(at) = s.truncated {
                    task.warn(
                        Cat::Unpack,
                        tr!(
                            format!("{} 不完整 — 条目表在 0x{at:X} 处断掉，文件可能被截断了，只解出前面完整的 {} 个成员", stem(arc), count(s.files)),
                            format!(
                                "{} is incomplete — the entry table breaks off at 0x{at:X}, the file was probably truncated; only the {} {} before it {} extracted",
                                stem(arc),
                                count(s.files),
                                noun(s.files, "complete members"),
                                verb(s.files, "was", "were")
                            )
                        ),
                    );
                }
                let arc_name = arc.file_name().unwrap_or_default().to_string_lossy().into_owned();
                task.end(Line::ok(Cat::Unpack, arc_name).to(&dest, &game.bases()).value(crate::cmd::qty(s.files, "成员", "members")));
                done += 1;
                members += s.files;
            }
            task.total(Line::ok(Cat::Unpack, format!("{} · {}", crate::cmd::qty(done, "封包", "archives"), crate::cmd::qty(members, "成员", "members"))));
            task.summary()?;
        }
        LinkCmd::Pack { dirs, out, opts, recompress, add_flags, new, arc_name, arc_flags } => {
            let new = match (new, arc_name, arc_flags) {
                (Some(version), Some(name), Some(flags)) => Some(NewArchive { version, name, flags }),
                _ => None,
            };
            let input = PackInput { options: opts.options(), recompress, add_flags, new };
            let dirs = if dirs.is_empty() { unpacked_dirs(game)? } else { dirs.into_iter().map(|d| resolve_dir(game, d)).collect::<Result<_>>()? };
            if dirs.is_empty() {
                bail!(trf!("{} 下没有解包目录，先解包", "No extracted folders under {}; extract first", game.dir(ARCHIVE_UNPACK).display()));
            }
            if out.is_some() && dirs.len() > 1 {
                bail!(tr!(
                    "一次回封多个目录时不能用 --out — 每个目录回封到 archive\\out\\<目录名>.arc",
                    "--out can't be used when packing several folders — each goes to archive\\out\\<folder>.arc"
                ));
            }
            // 解包目录里是解密后的文件，不加密时用不到密钥。
            let key = if opts.no_encrypt { None } else { game.key()?.map(<[u8]>::to_vec) };
            task.info(Cat::Config, opts.describe());
            // 先全部校验并暂存到同目录临时文件，全部成功才统一替换并记录增量底包指纹；有一个失败就全部清理、一个不写。
            struct TempArcs(Vec<(Option<PathBuf>, PathBuf, PathBuf)>);
            impl Drop for TempArcs {
                fn drop(&mut self) {
                    for (_, tmp, _) in &self.0 {
                        let _ = std::fs::remove_file(tmp);
                    }
                }
            }
            let mut staged = TempArcs(Vec::new());
            let mut built: Vec<(String, PathBuf, archive::PackStats)> = Vec::new();
            for (idx, dir) in dirs.iter().enumerate() {
                task.check()?;
                let name = dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                let target = out.clone().unwrap_or_else(|| game.dir(ARCHIVE_OUT).join(format!("{name}.arc")));
                let tmp = target.with_file_name(format!(".{name}.arc.vnab-part-{}-{idx}", std::process::id()));
                let orig_source =
                    archive::manifest(dir, input.new.as_ref()).ok().filter(|m| !m.source.is_empty()).map(|m| PathBuf::from(m.source)).filter(|p| p.is_file());
                task.stage(&name, 0);
                match archive::pack(dir, &tmp, key.as_deref(), &input, task) {
                    Ok(s) => {
                        task.end_quiet();
                        staged.0.push((orig_source, tmp, target.clone()));
                        built.push((name, target, s));
                    }
                    Err(e) => {
                        let _ = std::fs::remove_file(&tmp);
                        task.end_quiet();
                        task.item_failed(&name, &e)?;
                    }
                }
            }
            let failed = task.errors().len();
            if failed > 0 {
                drop(staged);
                task.error(Cat::Pack, vnab_kit::cli::nothing_written(failed));
                task.succeeded(built.len() as u64);
                return task.summary();
            }
            for (orig_source, tmp, target) in staged.0.drain(..) {
                std::fs::rename(&tmp, &target).map_err(|e| {
                    let _ = std::fs::remove_file(&tmp);
                    anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", target.display()))
                })?;
                if let Some(orig) = orig_source {
                    vnab_kit::incremental::record_base_stamp(&orig, &target)?;
                }
            }
            let (mut done, mut members) = (0, 0);
            for (name, target, s) in built {
                let summary = trf!(
                    "复用 {} · 重压 {} · 加密 {} · 新增 {}",
                    "reused {} · recompressed {} · encrypted {} · added {}",
                    count(s.reused),
                    count(s.recompressed),
                    count(s.encrypted),
                    count(s.added)
                );
                let head = Line::ok(Cat::Pack, name).to(&target, &game.bases()).value(crate::cmd::qty(s.files, "成员", "members"));
                task.put(Group::new(head).with(Line::plain(summary)));
                done += 1;
                members += s.files;
            }
            task.total(Line::ok(Cat::Pack, format!("{} · {}", crate::cmd::qty(done, "封包", "archives"), crate::cmd::qty(members, "成员", "members"))));
            task.summary()?;
        }
    }
    Ok(())
}

/// `<工作目录>\archive\unpack` 下的全部解包目录，按名字排序。
pub fn unpacked_dirs(game: &GameCtx) -> Result<Vec<PathBuf>> {
    Ok(super::game::entries_or_empty(&game.dir(ARCHIVE_UNPACK))?.into_iter().filter(|p| p.is_dir()).collect())
}

#[cfg(test)]
mod tests {
    use super::{ARCHIVE_UNPACK, GameCtx, is_audio, resolve_arc, resolve_dir};

    /// 菜单的答案只是名字（bgd.arc、bgd）：封包是游戏目录里的（可不带 .arc），解包目录是 archive\unpack 里的；
    /// 带目录的当路径；找不到报错，不换地方再找。
    #[test]
    fn bare_names_resolve() {
        let dir = std::env::temp_dir().join(format!("vnab-params-bare-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let work = dir.join("w");
        std::fs::create_dir_all(ARCHIVE_UNPACK.under(&work).join("bgd")).unwrap();
        std::fs::write(dir.join("bgd.arc"), b"LINK").unwrap();
        std::fs::write(dir.join("params.dat"), b"").unwrap();
        let game = GameCtx::new(Some(dir.clone()), Some(work.clone())).unwrap();
        assert_eq!(resolve_arc(&game, "bgd.arc".into()).unwrap(), dir.join("bgd.arc"));
        assert_eq!(resolve_arc(&game, "bgd".into()).unwrap(), dir.join("bgd.arc"));
        assert!(resolve_arc(&game, "nope".into()).is_err());
        assert!(resolve_arc(&game, "./bgd.arc".into()).is_err(), "带目录的不在游戏目录里找");
        assert_eq!(resolve_arc(&game, dir.join("bgd.arc")).unwrap(), dir.join("bgd.arc"));
        assert_eq!(resolve_dir(&game, "bgd".into()).unwrap(), ARCHIVE_UNPACK.under(&work).join("bgd"));
        assert!(resolve_dir(&game, "nope".into()).is_err());
        // 音频包看成员的文件头，不看名字。
        let mut arc = crate::link::Archive { version: 6, flags: 0, name_raw: Vec::new(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        let name_raw = arc.encode_name("a.ogg").unwrap();
        arc.entries.push(crate::link::Entry { name: "a.ogg".into(), name_raw, reserved: [0; 2], flags: 0, time: Default::default(), offset: 0, len: 0 });
        std::fs::write(dir.join("x.arc"), arc.build(&[b"OggS...."]).unwrap()).unwrap();
        std::fs::write(dir.join("bgm.arc"), arc.build(&[b"BM......"]).unwrap()).unwrap();
        assert!(is_audio(&dir.join("x.arc")).unwrap());
        assert!(!is_audio(&dir.join("bgm.arc")).unwrap());
        assert!(is_audio(&dir.join("bgd.arc")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
