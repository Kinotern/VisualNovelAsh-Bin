//! 预览内容：读出文件、按内容认出种类、解码成 [`vnab_core::browse::Content`]。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, Frame, Loc, MovieSource, Row, Table, TableKind, info_line};
use vnab_core::encoding::{self, Codepage};
use vnab_core::log;
use vnab_core::workplace::Text;
use vnab_kit::preview::{clock, video_body_inspect};

use super::tree::{ArcRef, YurisLoc};
use crate::game::{Game, stem};
use crate::ops::{self, Kind};
use crate::ypf::Archive;
use crate::{images, movies, tables};

/// 修改记录的种类：游戏封包里的脚本 / 表（存进工作稿 `wk`，编回并回封）、散落脚本 / 表、工作目录里的文本（原地保存）。
const EDIT_SCRIPT: &str = "script";
const EDIT_LOOSE_SCRIPT: &str = "loose_script";
const EDIT_FILE: &str = "file";
const EDIT_SAVE: &str = "save";
const EDIT_CONFIG: &str = "config";

/// 超过这么大的文件不整份读进内存，只显示开头的十六进制（影片除外：边读边解）。
const PREVIEW_MAX: u64 = 1 << 30;

/// 预览用的选项（来自全局设置）。
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// 读取编码；None = 引擎自己的。
    pub read: Option<Codepage>,
}

/// 成员在封包里怎么存：压缩了的是封包的压缩算法（引擎编译时选定，整个游戏一种），没压缩是空。
fn storage(src: &Source<'_>) -> String {
    let Source::Entry { opened, index, .. } = src else { return String::new() };
    match (opened.entry(*index).map(|e| e.packed), opened.codec) {
        (Ok(true), Some(c)) => trf!("{}（封包里）", "{} (in the archive)", c.label()),
        _ => String::new(),
    }
}

/// 几种压缩接在一起（内容自己的、封包里的）。
fn both(a: &str, b: &str) -> String {
    [a, b].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" + ")
}

/// `Edit::kind` 里记的封包。
pub fn edit_archive(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_SCRIPT)?.strip_prefix(':').map(PathBuf::from)
}

/// `Edit::kind` 里记的散落脚本或数据表路径。
pub fn edit_loose_script(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_LOOSE_SCRIPT)?.strip_prefix(':').map(PathBuf::from)
}

/// `Edit::kind` 里记的存档。
pub fn edit_save(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_SAVE)?.strip_prefix(':').map(PathBuf::from)
}

/// `Edit::kind` 里记的设置文件。
pub fn edit_config(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_CONFIG)?.strip_prefix(':').map(PathBuf::from)
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

use vnab_kit::preview::hex_dump;

/// 一个位置：磁盘文件，或已打开的封包成员（非常驻 `ArcRef` 只打开一次并复用）。
enum Source<'a> {
    File(&'a Path),
    Entry { arc: &'a ArcRef, opened: Arc<Archive>, index: usize, name: &'a str, shown: &'a str },
    Other(&'a YurisLoc),
}

impl<'a> Source<'a> {
    fn open(loc: &'a Loc) -> Result<(Self, String)> {
        match loc {
            Loc::Path(p) => Ok((Source::File(p), loc.file_name())),
            Loc::Engine(_) => match loc.engine::<YurisLoc>() {
                Some(YurisLoc::Entry { arc, index, name, shown }) => {
                    let opened = arc.open()?;
                    Ok((Source::Entry { arc, opened, index: *index, name, shown }, loc.file_name()))
                }
                Some(l) => Ok((Source::Other(l), loc.file_name())),
                None => anyhow::bail!("{}", tr!("不是 YU-RIS 的位置", "not a YU-RIS location")),
            },
        }
    }

    fn len(&self) -> u64 {
        match self {
            Source::File(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
            Source::Entry { opened, index, .. } => opened.index.entries.get(*index).map_or(0, |e| u64::from(e.size)),
            Source::Other(_) => 0,
        }
    }

    fn is_packed(&self) -> bool {
        match self {
            Source::Entry { opened, index, .. } => opened.index.entries.get(*index).is_some_and(|e| e.packed),
            _ => false,
        }
    }

    fn head(&self, n: usize) -> Result<Vec<u8>> {
        match self {
            Source::File(p) => {
                use std::io::Read as _;
                let mut buf = Vec::new();
                std::fs::File::open(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?.take(n as u64).read_to_end(&mut buf)?;
                Ok(buf)
            }
            Source::Entry { opened, index, .. } => opened.head(*index, n),
            Source::Other(_) => Ok(Vec::new()),
        }
    }

    fn read_checked(&self) -> Result<(Vec<u8>, Option<bool>)> {
        match self {
            Source::File(p) => Ok((crate::fsx::read(p)?, None)),
            Source::Entry { opened, index, .. } => {
                let (bytes, ok) = opened.read_checked(*index)?;
                Ok((bytes, Some(ok)))
            }
            Source::Other(l) => Ok((vnab_core::browse::EngineLoc::read(*l)?, None)),
        }
    }

    fn read_raw(&self) -> Result<Vec<u8>> {
        match self {
            Source::File(p) => crate::fsx::read(p),
            Source::Entry { opened, index, .. } => opened.read(*index),
            Source::Other(l) => vnab_core::browse::EngineLoc::read(*l),
        }
    }

    /// 影片：没压缩的成员直接读封包里的那一段。
    fn movie(&self) -> Result<MovieSource> {
        Ok(match self {
            Source::File(p) => MovieSource::File(p.to_path_buf()),
            Source::Entry { arc, opened, index, .. } => {
                let e = opened.entry(*index)?;
                if e.packed {
                    MovieSource::Bytes(Arc::new(opened.read(*index)?))
                } else {
                    MovieSource::Range { path: arc.path.clone(), offset: e.offset, len: u64::from(e.stored) }
                }
            }
            Source::Other(_) => MovieSource::Bytes(Arc::new(Vec::new())),
        })
    }
}

/// 读出并识别。
pub fn load(g: &Game, loc: &Loc, o: Options, task: &Task) -> Result<Content> {
    task.check()?;
    let (src, name) = Source::open(loc)?;
    let len = src.len();
    let key = loc.cache_key();
    let stored = storage(&src);
    let binary = tr!("二进制", "Binary");
    if len > PREVIEW_MAX {
        // 超大文件：未压缩影片走流式播放；已压缩成员绝不整包解压进内存，直接流式取前 64 KB 十六进制。
        if !src.is_packed() {
            let head = src.head(512)?;
            if ops::detect(&head) == Kind::Video {
                let notes = member_notes(g, &src, None)?;
                let (info, body, inspect) = video_body_inspect(src.movie()?, len);
                return Ok(Content {
                    key,
                    name,
                    bytes: Arc::new(Vec::new()),
                    info,
                    notes,
                    body,
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: inspect.map(Box::new),
                });
            }
        }
        let notes = member_notes(g, &src, None)?;
        let head = src.head(64 << 10)?;
        let info =
            info_line(binary, "", "", &stored, Some(len), &[tr!("太大，只显示前 64 KB 的十六进制", "too large; hex of the first 64 KB only").to_owned()]);
        let body = Body::text(hex_dump(&head), None);
        return Ok(Content { key, name, bytes: Arc::new(head), info, notes, body, edit: None, merged: None, diff: None, inspect: None });
    }
    let head = src.head(512)?;
    if let Source::File(p) = &src {
        let preview = |bytes, info, notes, body| Content {
            key: key.clone(),
            name: name.clone(),
            bytes: Arc::new(bytes),
            info,
            notes,
            body,
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        if head.starts_with(super::rar::MAGIC) {
            let files = super::rar::list(p, o.read.unwrap_or(Codepage::Gbk))?;
            let info = info_line("RAR4", "", "", "", Some(len), &[log::items(files.len(), "成员", "entries")]);
            let text = files.iter().map(|(name, raw, _)| format!("{name} · {raw} B")).collect();
            let rows = files.into_iter().enumerate().map(|(i, (name, raw, packed))| (i + 1, vec![name, raw.to_string(), packed.to_string()])).collect();
            let table = Table::grid(vec![tr!("文件名", "Name").into(), tr!("原始字节", "Bytes").into(), tr!("存储字节", "Stored bytes").into()], rows);
            let note = tr!("只读成员清单；此处不展开 RAR 内容。", "Read-only member list; RAR payloads are not expanded here.");
            return Ok(preview(Vec::new(), info, vec![note.into()], Body::text(text, Some(table))));
        }
        if head.starts_with(b"MZ") {
            let bytes = src.head(64 << 10)?;
            let info = info_line(tr!("EXE/DLL 静态预览", "EXE/DLL static preview"), "", "", "", Some(len), &[]);
            let body = Body::text(hex_dump(&bytes), None);
            return Ok(preview(if len == bytes.len() as u64 { bytes } else { Vec::new() }, info, Vec::new(), body));
        }
        if len > 256 << 10 && matches!(crate::game::ext_of(&name).as_str(), "asm" | "c" | "bat") {
            let mut bytes = src.head(256 << 10)?;
            if let Some(end) = bytes.iter().rposition(|&b| b == b'\n') {
                bytes.truncate(end + 1);
            }
            if let Some((text, encoding)) = as_text(&bytes, &name, || Ok(text_codepage(&bytes, o.read, crate::game::ENCODING)))? {
                let note = tr!("只显示文件开头，未载入全文。", "Shows the beginning of the file; the full text is not loaded.");
                let info = info_line(tr!("文本预览", "Text preview"), encoding, "", "", Some(len), &[]);
                return Ok(preview(Vec::new(), info, vec![note.into()], Body::text(lines(&text), None)));
            }
            let hex = hex_dump(bytes.get(..bytes.len().min(64 << 10)).unwrap_or_default());
            return Ok(preview(Vec::new(), info_line(binary, "", "", "", Some(len), &[]), Vec::new(), Body::text(hex, None)));
        }
    }
    let kind = ops::detect(&head);
    if kind == Kind::Video {
        let notes = member_notes(g, &src, None)?;
        let (info, body, inspect) = video_body_inspect(src.movie()?, len);
        return Ok(Content { key, name, bytes: Arc::new(Vec::new()), info, notes, body, edit: None, merged: None, diff: None, inspect: inspect.map(Box::new) });
    }
    // 图与 YSMV 影片：pic\new 里有汉化后的替换文件就优先显示它。
    let localized = match (&src, kind) {
        (Source::Entry { arc, name, .. }, Kind::Image(_) | Kind::Ymv) if g.index_of(&arc.path).is_some() => {
            vnab_core::workplace::localized(&g.work, &stem(&arc.path), name)?
        }
        _ => None,
    };
    let shown_new = localized.is_some();
    let (bytes, kind, verified) = match localized {
        Some(b) => {
            let k = ops::detect(&b);
            (b, k, None)
        }
        None => match &src {
            // 小磁盘文件已在 head(512) 完整读入，直接复用。
            Source::File(_) if head.len() as u64 == len && len < 512 => (head, kind, None),
            _ => {
                let (b, ok) = src.read_checked()?;
                (b, kind, ok)
            }
        },
    };
    task.check()?;
    let notes = member_notes(g, &src, verified)?;
    let mk = |bytes: Vec<u8>, info: String, body: Body| Content {
        key: key.clone(),
        name: name.clone(),
        bytes: Arc::new(bytes),
        info,
        notes: notes.clone(),
        body,
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    };
    let b = bytes.as_slice();
    if let Source::File(p) = &src
        && crate::config::is_config(p)
    {
        return config_content(g, p, bytes, mk);
    }
    let sound = |a: &vnab_core::browse::Audio| vec![format!("{} Hz", a.rate), trf!("{} 声道", "{} ch", a.channels.len()), clock(a.seconds())];
    match kind {
        Kind::Image(f) => {
            let i = images::decode(b)?;
            let method = images::ycg_method(b).unwrap_or_default();
            let inspect = images::inspect(&name, b).map(Box::new);
            let (shown_len, compress, extra) = if shown_new {
                (
                    bytes.len() as u64,
                    method.to_owned(),
                    vec![format!("{}×{}", i.width, i.height), tr!("本地替换（pic\\new）", "localized (pic\\new)").to_owned()],
                )
            } else {
                (len, both(method, &stored), vec![format!("{}×{}", i.width, i.height)])
            };
            let info = info_line(f.name(), "", "", &compress, Some(shown_len), &extra);
            let frame = Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 };
            let mut c = mk(bytes, info, Body::Image(vec![frame]));
            c.inspect = inspect;
            if shown_new {
                c.notes.push(vnab_core::workplace::localized_note());
            }
            Ok(c)
        }
        Kind::Ogg => {
            let (a, format, inspect) = vnab_core::media::decode_audio_inspect(b)?;
            let info = info_line(&format, "", "", &stored, Some(len), &sound(&a));
            Ok(Content { inspect: inspect.filter(|r| !r.is_empty()).map(Box::new), ..mk(bytes, info, Body::Audio(Arc::new(a))) })
        }
        Kind::Wav => {
            let (a, format, inspect) = vnab_core::media::decode_audio_inspect(b)?;
            let info = info_line(&format!("WAV {format}"), "", "", &stored, Some(len), &sound(&a));
            Ok(Content { inspect: inspect.filter(|r| !r.is_empty()).map(Box::new), ..mk(bytes, info, Body::Audio(Arc::new(a))) })
        }
        Kind::Ymv => {
            let m = movies::Movie::parse(b)?;
            let (frames, anim) = m.preview(b, task)?;
            let inspect = m.inspect(b, frames.len());
            let mut extra = vec![format!("{}×{}", m.width, m.height), log::items(m.len(), "帧", "frames"), format!("{} fps", m.rate)];
            if frames.len() < m.len() {
                extra.push(if vnab_core::i18n::zh() {
                    format!("预览前 {} 帧", log::count(frames.len()))
                } else {
                    format!("first {} shown", log::items(frames.len(), "", "frames"))
                });
            }
            let (shown_len, compress) = if shown_new {
                extra.push(tr!("本地替换（pic\\new）", "localized (pic\\new)").to_owned());
                (bytes.len() as u64, String::new())
            } else {
                (len, stored.clone())
            };
            let crypt = tr!("每个 JPEG 逐字节异或 (i & 15) + 0x10", "every JPEG XORed byte by byte with (i & 15) + 0x10");
            let info = info_line(tr!("YSMV（JPEG 帧序列）", "YSMV (JPEG frame sequence)"), "", crypt, &compress, Some(shown_len), &extra);
            let mut c = mk(bytes, info, Body::Animation { frames, anim });
            c.inspect = Some(Box::new(inspect));
            if shown_new {
                c.notes.push(vnab_core::workplace::localized_note());
            }
            Ok(c)
        }
        Kind::Save => save_content(g, &src, bytes, &o, mk),
        Kind::Script | Kind::Table => script_content(g, &src, bytes, kind, &o, &stored, task, mk),
        Kind::Video | Kind::Other => match as_text(b, &name, || {
            let default = g.encoding_with(o.read, &crate::game::KeyOverride::Default)?;
            Ok(text_codepage(b, o.read, default))
        })? {
            Some((text, e)) => {
                let edit = match &src {
                    Source::File(p) if (p.starts_with(&g.work) || !p.starts_with(&g.root)) && e == "UTF-8" => {
                        Some(Edit { saved: p.to_path_buf(), kind: EDIT_FILE.to_owned(), game: Some(g.root.clone()) })
                    }
                    _ => None,
                };
                let lines = lines(&text);
                let mut extra_notes = Vec::new();
                let diff = match update_diff_text(g, &src, &lines, &o) {
                    Ok(d) => d,
                    Err(e) => {
                        extra_notes.push(vnab_core::browse::prop(tr!("差异对比失败", "Update diff failed"), format!("{e:#}")));
                        None
                    }
                };
                let tree = if name.to_ascii_lowercase().ends_with(".toml") {
                    match vnab_core::tree::from_toml(&text) {
                        Ok(tr) => Some(tr),
                        Err(err) => {
                            extra_notes.push(format!("{err:#}"));
                            None
                        }
                    }
                } else {
                    None
                };
                let table = tree.is_some().then(|| Table::new(TableKind::Kv, kv_rows(&lines)));
                let body = Body::text_with_tree(lines, table, tree);
                let mut c = mk(bytes, info_line(tr!("文本", "Text"), e, "", &stored, Some(len), &[]), body);
                c.edit = edit;
                c.diff = diff;
                c.notes.extend(extra_notes);
                Ok(c)
            }
            None => {
                let info = info_line(binary, "", "", &stored, Some(len), &[tr!("显示前 64 KB 的十六进制", "hex of the first 64 KB").to_owned()]);
                let hex = hex_dump(b.get(..b.len().min(64 << 10)).unwrap_or_default());
                Ok(mk(bytes, info, Body::text(hex, None)))
            }
        },
    }
}

/// 封包成员的说明：偏移、压缩、校验、来源封包或 update 覆盖链。
fn member_notes(g: &Game, src: &Source<'_>, verified: Option<bool>) -> Result<Vec<String>> {
    use vnab_core::browse::prop;
    let Source::Entry { arc, opened, index, name, shown } = src else { return Ok(Vec::new()) };
    let e = opened.entry(*index)?;
    let mut out = Vec::new();
    if shown != name {
        out.push(prop(tr!("封包内名称", "Name in the archive"), *name));
    }
    out.push(prop(tr!("偏移", "Offset"), format!("0x{:X}", e.offset)));
    let storage = match (e.packed, opened.codec) {
        (true, Some(c)) => trf!("{}，{} → {}", "{}, {} → {}", c.label(), log::size(u64::from(e.size)), log::size(u64::from(e.stored))),
        (true, None) => trf!("{} → {}", "{} → {}", log::size(u64::from(e.size)), log::size(u64::from(e.stored))),
        (false, _) => tr!("未压缩", "None").to_owned(),
    };
    out.push(prop(tr!("压缩", "Compression"), storage));
    let check_line = match verified {
        Some(true) => format!("{} = {:08X}（{}）", opened.index.layout.checks.label(), e.check, tr!("一致", "match")),
        Some(false) => format!("{} = {:08X}（{}）", opened.index.layout.checks.label(), e.check, tr!("不一致", "mismatch")),
        None => format!("{} = {:08X}", opened.index.layout.checks.label(), e.check),
    };
    out.push(prop(tr!("校验", "Checksum"), check_line));
    let cur_arc = vnab_core::log::path(&arc.path, &[&g.root]);
    let mut update_chain = None;
    if let Some(k) = g.index_of(&arc.path) {
        let mut chain = g.assets.overrides(k, *index);
        if !chain.is_empty() {
            chain.push(arc.name());
            update_chain = Some(chain.join(" → "));
        } else if g.assets.shadowed(k, *index)
            && let Some(s) = g.assets.find(name)
        {
            update_chain = Some(format!("{cur_arc} → {}", g.assets.describe(&s)));
        }
    }
    match update_chain {
        Some(chain) => out.push(prop("update", chain)),
        None => out.push(prop(tr!("所在封包", "Archive"), cur_arc)),
    }
    Ok(out)
}

/// 存档：变量的文本（与 `save export` 的 save.toml 相同），说明里列出图片和内存存档；开启缩略图预览时直接显示内嵌图片。
fn save_content(g: &Game, src: &Source<'_>, bytes: Vec<u8>, o: &Options, mk: impl Fn(Vec<u8>, String, Body) -> Content) -> Result<Content> {
    let s = crate::save::Save::parse(&bytes)?;
    let cp = g.encoding_with(o.read, &crate::game::KeyOverride::Default)?;
    let var_count = s.variable_count();
    let (pics, slots) = (s.pictures(), s.slots());
    let codecs: Vec<&str> = s.codecs().into_iter().map(crate::ypf::Codec::label).collect();
    let extra = [
        log::items(s.blocks.len(), "块", "blocks"),
        log::items(var_count, "变量", "variables"),
        log::items(pics.len(), "图", "pictures"),
        log::items(slots.len(), "内存存档", "memory saves"),
    ];
    let info = info_line(tr!("YSSD 存档", "YSSD save"), cp.name(), "", &codecs.join(" + "), Some(bytes.len() as u64), &extra);
    let mut notes = Vec::new();
    for (n, name) in &pics {
        notes.push(match s.picture_size(*n) {
            Ok((w, h)) => trf!("编号 {name}：图片 {w}×{h} — save export 导出成 PNG", "block {name}: picture {w}×{h} — save export writes a PNG"),
            Err(e) => trf!("编号 {name}：图片无法读取：{e:#}", "block {name}: unreadable picture: {e:#}"),
        });
    }
    if !slots.is_empty() {
        notes.push(tr!("内存存档由 save export 导出到 mem 目录", "memory saves are written to mem by save export").to_owned());
    }
    let text = s.to_text(cp)?;
    let lines = lines(&text);
    let edit = match src {
        Source::File(p) if !p.starts_with(&g.work) => {
            let saved = crate::cmd::sav::dir_of(g, Text::Save.wk(), p).join("save.toml");
            Some(Edit { saved, kind: format!("{EDIT_SAVE}:{}", p.display()), game: Some(g.root.clone()) })
        }
        _ => None,
    };
    let tree = Some(vnab_core::tree::from_toml(&text)?);
    let table = Table::new(TableKind::Kv, kv_rows(&lines));
    Ok(Content { edit, notes, ..mk(bytes, info, Body::text_with_tree(lines, Some(table), tree)) })
}

/// 设置文件：与 `cfg export` 相同的文本；游戏目录里的可以改了（存进 cfg\wk）写到 cfg\out。
fn config_content(g: &Game, p: &Path, bytes: Vec<u8>, mk: impl Fn(Vec<u8>, String, Body) -> Content) -> Result<Content> {
    let text = crate::config::to_text(&crate::game::file_name(p), &bytes)?;
    let lines = lines(&text);
    let info = info_line(tr!("引擎设置（32 个 u32）", "engine configuration (32 u32 values)"), "", "", "", Some(bytes.len() as u64), &[]);
    let edit = (!p.starts_with(&g.work)).then(|| Edit {
        saved: g.at(Text::Cfg.wk()).join(crate::cmd::cfg::text_name(p)),
        kind: format!("{EDIT_CONFIG}:{}", p.display()),
        game: Some(g.root.clone()),
    });
    let table = Table::new(TableKind::Kv, kv_rows(&lines));
    let tree = Some(vnab_core::tree::from_toml(&text)?);
    Ok(Content { edit, ..mk(bytes, info, Body::text_with_tree(lines, Some(table), tree)) })
}

/// 脚本 / 数据表：与 `scr export` 相同的文本；游戏封包里及散落文件都可以改了（存进 scr\wk、data\wk）回编。
#[allow(clippy::too_many_arguments, reason = "browse content builder helper")]
fn script_content(
    g: &Game, src: &Source<'_>, bytes: Vec<u8>, kind: Kind, o: &Options, stored: &str, task: &Task, mk: impl Fn(Vec<u8>, String, Body) -> Content,
) -> Result<Content> {
    let len = bytes.len() as u64;
    let (arc, path) = match src {
        Source::Entry { arc, name, .. } => (g.index_of(&arc.path), (*name).to_owned()),
        Source::File(p) => (None, format!("ysbin\\{}", crate::game::file_name(p))),
        Source::Other(_) => (None, String::new()),
    };
    let scripts = match arc {
        Some(a) => g.scripts_of_with_task(a, o.read, &crate::game::KeyOverride::Default, task)?,
        None => g.scripts_with_task(o.read, &crate::game::KeyOverride::Default, task)?,
    };
    let text = ops::to_text_preview(&path, &bytes, &scripts, &g.assets, true)?;
    let lines = lines(&text);
    let cp = scripts.cp;
    let mut extra_notes = Vec::new();
    let diff = match update_diff_script(g, src, &lines, o, task) {
        Ok(d) => d,
        Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
        Err(e) => {
            extra_notes.push(vnab_core::browse::prop(tr!("差异对比失败", "Update diff failed"), format!("{e:#}")));
            None
        }
    };
    let (info, body) = if kind == Kind::Script {
        let id = crate::assets::script_id(&path);
        let source = id.map(|id| scripts.source(id).to_owned()).unwrap_or_default();
        let version = crate::io::u32_at(&bytes, 4).unwrap_or_default();
        let k = scripts.key;
        let crypt = if k == [0; 4] {
            String::new()
        } else {
            trf!(
                "四段各自循环异或，密钥 0x{:02X}{:02X}{:02X}{:02X}（产品名的 CRC32）",
                "four sections XORed cyclically, key 0x{:02X}{:02X}{:02X}{:02X} (CRC32 of the product name)",
                k[0],
                k[1],
                k[2],
                k[3]
            )
        };
        let info =
            info_line(&format!("YSTB v{version}"), cp.name(), &crypt, stored, Some(len), &[source].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>());
        let table = Table::new(TableKind::Script, script_rows(&lines));
        (info, Body::text(lines, Some(table)))
    } else {
        let what = tables::describe(&bytes).unwrap_or_default();
        let magic = String::from_utf8_lossy(bytes.get(..4).unwrap_or_default()).into_owned();
        let info = info_line(&trf!("{magic} 数据表（{what}）", "{magic} table ({what})"), cp.name(), "", stored, Some(len), &[]);
        let tree = Some(vnab_core::tree::from_toml(&text)?);
        let table = Table::new(TableKind::Kv, kv_rows(&lines));
        (info, Body::text_with_tree(lines, Some(table), tree))
    };
    let edit = match (src, arc) {
        (Source::Entry { arc, name, .. }, Some(a)) => {
            let text = if kind == Kind::Script { Text::Scr } else { Text::Data };
            let saved = crate::cmd::member_path(&g.at(text.wk()).join(stem(&arc.path)), &g.sources(Some(a))?.text(name))?;
            Some(Edit { saved, kind: format!("{EDIT_SCRIPT}:{}", arc.path.display()), game: Some(g.root.clone()) })
        }
        (Source::File(p), None) if !p.starts_with(&g.work) => {
            let text = if kind == Kind::Script { Text::Scr } else { Text::Data };
            let saved = g.at(text.wk()).join("_loose").join(format!("{}.txt", crate::game::file_name(p)));
            Some(Edit { saved, kind: format!("{EDIT_LOOSE_SCRIPT}:{}", p.display()), game: Some(g.root.clone()) })
        }
        _ => None,
    };
    let mut c = mk(bytes, info, body);
    c.edit = edit;
    c.diff = diff;
    c.notes.extend(extra_notes);
    Ok(c)
}

/// 文本 / 脚本 update 相对被替换原版的行级差异（传播取消，保留底层错误以便界面提示）。
fn update_diff_script(g: &Game, src: &Source<'_>, new_lines: &[String], o: &Options, task: &Task) -> Result<Option<Box<vnab_core::diff::TextDiff>>> {
    task.check()?;
    let Source::Entry { arc, index, .. } = src else { return Ok(None) };
    let Some(k) = g.index_of(&arc.path) else { return Ok(None) };
    let Some((oa, oi, base_name)) = g.assets.overridden_base(k, *index) else { return Ok(None) };
    let Some(old_arc) = g.assets.archives.get(oa) else { return Ok(None) };
    let Some(old_entry) = old_arc.index.entries.get(oi) else { return Ok(None) };
    let old_path = old_entry.path();
    let old_bytes = old_arc.read(oi)?;
    let old_scripts = g.scripts_of_with_task(oa, o.read, &crate::game::KeyOverride::Default, task)?;
    let old_text = ops::to_text_preview(old_path, &old_bytes, &old_scripts, &g.assets, true)?;
    Ok(Some(Box::new(vnab_core::diff::diff_lines(&lines(&old_text), new_lines, base_name))))
}

fn update_diff_text(g: &Game, src: &Source<'_>, new_lines: &[String], o: &Options) -> Result<Option<Box<vnab_core::diff::TextDiff>>> {
    let Source::Entry { arc, index, .. } = src else { return Ok(None) };
    let Some(k) = g.index_of(&arc.path) else { return Ok(None) };
    let Some((oa, oi, base_name)) = g.assets.overridden_base(k, *index) else { return Ok(None) };
    let Some(old_arc) = g.assets.archives.get(oa) else { return Ok(None) };
    let Some(old_entry) = old_arc.index.entries.get(oi) else { return Ok(None) };
    let old_path = old_entry.path();
    let old_bytes = old_arc.read(oi)?;
    let Some((old_text, _)) = as_text(&old_bytes, old_path, || g.encoding_with(o.read, &crate::game::KeyOverride::Default))? else { return Ok(None) };
    Ok(Some(Box::new(vnab_core::diff::diff_lines(&lines(&old_text), new_lines, base_name))))
}

/// 脚本文本 → 表格行：行号、标签、指令、参数、正文 / 注释。
fn script_rows(lines: &[String]) -> Vec<Row> {
    let mut out = Vec::new();
    let mut label = String::new();
    for (n, l) in lines.iter().enumerate() {
        let t = l.trim_start();
        if t.is_empty() || t.starts_with(';') || t.starts_with('.') {
            continue;
        }
        if let Some(x) = t.strip_prefix("LABEL ") {
            x.clone_into(&mut label);
            continue;
        }
        let digits = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
        if digits == 0 {
            // 跳转标号。
            if let Some(x) = t.strip_suffix(':') {
                if !label.is_empty() {
                    label.push(' ');
                }
                label.push_str(x);
            }
            continue;
        }
        let (pos, rest) = t.split_at(digits);
        let rest = rest.trim_start();
        let (op, args, comment) = match rest.split_once("| ").filter(|(h, _)| !h.contains(' ')) {
            Some((op, text)) => (op, String::new(), text.to_owned()),
            None => {
                let (op, args) = rest.split_once(' ').unwrap_or((rest, ""));
                // 行尾的资源注释（引号外的 `  ; `）。
                let cut = args.rfind("  ; ").filter(|&i| args.get(..i).is_some_and(|h| h.matches('"').count().is_multiple_of(2)));
                match cut {
                    Some(i) => (op, args.get(..i).unwrap_or_default().to_owned(), args.get(i + 4..).unwrap_or_default().to_owned()),
                    None => (op, args.to_owned(), String::new()),
                }
            }
        };
        out.push(Row {
            pos: pos.to_owned(),
            label: std::mem::take(&mut label),
            op: op.strip_suffix('|').unwrap_or(op).to_owned(),
            args,
            comment,
            line: n,
            ..Row::default()
        });
    }
    out
}

/// TOML 文本 → 节、键、值、注释。
fn kv_rows(lines: &[String]) -> Vec<Row> {
    let mut out = Vec::new();
    for (n, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        let mut r = Row { pos: (n + 1).to_string(), line: n, ..Row::default() };
        if let Some(c) = t.strip_prefix('#') {
            c.trim().clone_into(&mut r.comment);
        } else if t.starts_with('[') && t.ends_with(']') && !t.contains('=') {
            t.clone_into(&mut r.label);
        } else if let Some((k, v)) = t.split_once(" = ").filter(|_| !t.starts_with(['{', '['])) {
            k.clone_into(&mut r.op);
            v.clone_into(&mut r.args);
        } else {
            t.clone_into(&mut r.args);
        }
        out.push(r);
    }
    out
}

/// 全局搜索用的文字：脚本、数据表、存档、设置文件、文本的预览文字；图、声音、影片、认不出的二进制（预览是十六进制）没有。
/// 直接走只读快速路径：先看 64 字节头跳过二进制/媒体，不构建 `Table` / `tree` / `kv_rows` / `update_diff`，不解码存档缩略图。
pub fn searchable(g: &Game, loc: &Loc, o: Options, task: &Task) -> Result<Option<Vec<String>>> {
    task.check()?;
    let (src, name) = Source::open(loc)?;
    let len = src.len();
    if len > PREVIEW_MAX {
        return Ok(None);
    }
    if let Source::File(p) = &src
        && crate::config::is_config(p)
    {
        let bytes = src.read_raw()?;
        let text = crate::config::to_text(&crate::game::file_name(p), &bytes)?;
        return Ok(Some(lines(&text)));
    }
    let head = src.head(64)?;
    let kind = ops::detect(&head);
    match kind {
        Kind::Image(_) | Kind::Ogg | Kind::Wav | Kind::Video | Kind::Ymv => Ok(None),
        Kind::Script | Kind::Table => {
            let bytes = src.read_raw()?;
            task.check()?;
            let (arc, path) = match &src {
                Source::Entry { arc, name, .. } => (g.index_of(&arc.path), (*name).to_owned()),
                Source::File(p) => (None, format!("ysbin\\{}", crate::game::file_name(p))),
                Source::Other(_) => (None, String::new()),
            };
            let scripts = match arc {
                Some(a) => g.scripts_of_with_task(a, o.read, &crate::game::KeyOverride::Default, task)?,
                None => g.scripts_with_task(o.read, &crate::game::KeyOverride::Default, task)?,
            };
            let text = ops::to_text_preview(&path, &bytes, &scripts, &g.assets, true)?;
            Ok(Some(lines(&text)))
        }
        Kind::Save => {
            let bytes = src.read_raw()?;
            task.check()?;
            let s = crate::save::Save::parse(&bytes)?;
            let cp = g.encoding_with_task(o.read, &crate::game::KeyOverride::Default, task)?;
            let text = s.to_text(cp)?;
            Ok(Some(lines(&text)))
        }
        Kind::Other => {
            let has_bom = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]) || head.starts_with(&[0xEF, 0xBB, 0xBF]);
            if !has_bom && (!super::tree::is_text_ext(&name) || head.contains(&0)) {
                return Ok(None);
            }
            let bytes = if head.len() as u64 == len && len < 64 { head } else { src.read_raw()? };
            task.check()?;
            let found = as_text(&bytes, &name, || g.encoding_with_task(o.read, &crate::game::KeyOverride::Default, task))?;
            Ok(found.map(|(text, _)| lines(&text)))
        }
    }
}

fn decode_utf16(rest: &[u8], be: bool) -> Option<String> {
    if !rest.len().is_multiple_of(2) {
        return None;
    }
    let units = rest.as_chunks::<2>().0.iter().map(|&c| if be { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) });
    let s: String = char::decode_utf16(units).collect::<Result<_, _>>().ok()?;
    (!s.contains('\0')).then_some(s)
}

fn text_codepage(b: &[u8], explicit: Option<Codepage>, default: Codepage) -> Codepage {
    explicit.unwrap_or_else(
        || {
            if default != Codepage::Gbk && !encoding::clean(b, default) && encoding::clean(b, Codepage::Gbk) { Codepage::Gbk } else { default }
        },
    )
}

/// 预览仅识别 BOM 或已知文本扩展名；优先合法 UTF-8，再用指定或回退编码。
fn as_text(b: &[u8], name: &str, cp: impl FnOnce() -> Result<Codepage>) -> Result<Option<(String, &'static str)>> {
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        return Ok(decode_utf16(rest, false).map(|s| (s, "UTF-16LE")));
    }
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        return Ok(decode_utf16(rest, true).map(|s| (s, "UTF-16BE")));
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Ok(std::str::from_utf8(rest).ok().filter(|s| !s.contains('\0')).map(|s| (s.to_owned(), "UTF-8")));
    }
    if !super::tree::is_text_ext(name) || b.contains(&0) {
        return Ok(None);
    }
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(Some((s.to_owned(), "UTF-8")));
    }
    let cp = cp()?;
    Ok(Some((encoding::decode(b, cp), cp.name())))
}
