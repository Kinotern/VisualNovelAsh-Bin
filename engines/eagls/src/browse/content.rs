//! 预览内容：读出文件、认出种类、解码成 [`vnab_core::browse::Content`]。
//!
//! 种类按引擎怎么用它：引擎三类封包的成员、脚本目录 / 图片目录里的散文件按类别（[`member_kind`]、[`file_kind`]，
//! 脚本和 GR 没有签名）；其余按签名（PNG、BMP、OGG、WAV、各种影片容器）；没有签名的只有 `.ini` / `.txt` / `.toml` 当文本
//! （引擎按文本读 `EAGLS.INI`，后两种是本工具写的），别的显示十六进制。认定一种就按它解，解不了报错，不换别的格式再试。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, Frame, Loc, MovieSource, Row, Table, TableKind};
use vnab_core::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker};

use super::EaglsGame as Game;
use super::archive::EaglsLoc;
use vnab_kit::preview::kv_rows;

use crate::game;
use crate::script::{self, Script};
use crate::text::{self, Codepage};
use crate::{gr, png};

/// 按内容认种类时最多整份读这么大的文件（更大的只看开头的签名）。
pub const SNIFF_MAX: u64 = 8 << 20;

/// 超过这么大的文件不整份读进内存，只显示开头的十六进制（影片除外：边读边解）。
const PREVIEW_MAX: u64 = 1 << 30;

/// 修改记录的种类：游戏封包里的脚本（编回并回封）、游戏目录里的存档（写回 state.toml 并压回 save\out）、工作目录里的文本（原地保存）。
pub const EDIT_SCRIPT: &str = "script";
pub const EDIT_SAVE: &str = "save";
pub const EDIT_FILE: &str = "file";

/// 文件的种类（按内容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// GR 图片（加密 + LZSS 的 BMP）。
    Gr,
    Bmp,
    Png,
    /// 脚本（加密的源码 + 标签表）。
    Script,
    /// 存档（加密 + LZSS 的状态块与变量）。
    Save,
    Ogg,
    Wav,
    /// 影片（MPEG、ASF / WMV、AVI、MP4、Matroska、FLV）。
    Video,
    /// 其他：文本或二进制，读出来才知道。
    Other,
}

fn le32(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}

/// 只看开头的签名（几十个字节就够）。脚本和 GR 没有签名，这里认不出，见 [`detect`]。
pub fn detect_head(h: &[u8]) -> Kind {
    const ASF: [u8; 16] = [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C];
    if h.starts_with(b"\x89PNG\r\n\x1a\n") {
        Kind::Png
    } else if h.starts_with(b"OggS") && vnab_core::media::is_ogg_video(h) {
        Kind::Video
    } else if h.starts_with(b"OggS") {
        Kind::Ogg
    } else if h.starts_with(b"RIFF") && h.get(8..12) == Some(b"WAVE") {
        Kind::Wav
    } else if (h.starts_with(b"RIFF") && h.get(8..12) == Some(b"AVI "))
        // MPEG 节目流（pack 头）、MPEG 视频基本流（序列头）。
        || h.starts_with(&[0, 0, 1, 0xBA])
        || h.starts_with(&[0, 0, 1, 0xB3])
        || h.starts_with(&ASF)
        || h.get(4..8) == Some(b"ftyp")
        || h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
        || h.starts_with(b"FLV\x01")
    {
        Kind::Video
    } else if h.starts_with(crate::save::TEXT) {
        Kind::Save
    } else if h.starts_with(b"BM")
        && h.len() >= 26
        && h.get(6..10) == Some(&[0; 4])
        && matches!(le32(h, 14), 12 | 40 | 52 | 56 | 108 | 124)
        && le32(h, 10) >= 14 + le32(h, 14)
    {
        // BMP：保留字段是 0，信息头长度是规定的几种之一，像素区在两个头之后。
        Kind::Bmp
    } else {
        Kind::Other
    }
}

/// 封包成员的种类（直接接收已缓存的封包类别，避免逐成员归一化封包路径）。
pub fn member_kind_in(category: Option<crate::ini::Category>, name: &str, head: &[u8]) -> Kind {
    match crate::classes::Class::of(category, name) {
        crate::classes::Class::Script => Kind::Script,
        crate::classes::Class::Gr => Kind::Gr,
        crate::classes::Class::RawBmp => Kind::Bmp,
        crate::classes::Class::Png => Kind::Png,
        crate::classes::Class::Wav => Kind::Wav,
        crate::classes::Class::Ogg => Kind::Ogg,
        crate::classes::Class::Other => detect_head(head),
    }
}

/// 封包成员的种类：引擎的三类封包按引擎怎么用它（[`crate::classes::Class`]），别的按签名。
pub fn member_kind(game: &crate::game::Game, arc: &Path, name: &str, head: &[u8]) -> Kind {
    member_kind_in(game.category_of(arc), name, head)
}

/// 散文件的种类：引擎的脚本目录里的是脚本、图片目录里的 `.gr` 是 GR（引擎按这两个目录找，逆向笔记 A8），别的按签名。
pub fn file_kind(game: &crate::game::Game, path: &Path, head: &[u8]) -> Kind {
    let parent = path.parent().map(|p| p.to_string_lossy().to_lowercase());
    let is_dir = |c: crate::ini::Category| game.loose_dir(c).is_some_and(|d| Some(d.to_string_lossy().to_lowercase()) == parent);
    if is_dir(crate::ini::Category::Script) && !path.starts_with(&game.work) {
        Kind::Script
    } else if is_dir(crate::ini::Category::Cg) && game::ext_of(&game::file_name(path)) == "gr" {
        Kind::Gr
    } else {
        detect_head(head)
    }
}

/// 没有签名的文件当文本显示的：引擎按文本读的 `.ini`（`EAGLS.INI`），和本工具写的 `.txt` / `.toml`。
pub(crate) fn text_ext(name: &str) -> bool {
    matches!(game::ext_of(name).as_str(), "ini" | "txt" | "toml")
}

/// 预览用的选项（来自设置）。
#[derive(Clone, Copy, Default)]
pub struct Encodings {
    /// 读取编码（脚本、普通文本 ini / txt、存档变量都用它）；None = 自动，每种文件按自己的规则判断。
    pub read: Option<Codepage>,
    /// 存档槽缩略图位置与尺寸（None = 按核实过的状态块大小查）。
    pub thumb: Option<crate::save::Thumb>,
}

use vnab_core::browse::info_line;
use vnab_core::log::size;

/// 信息行里加密、压缩的名字（算法见 `crate::crypt`、`crate::gr`、`crate::script`）。
fn gr_crypt() -> &'static str {
    tr!("Lehmer 48271 异或（数据密钥，前 0x174B 字节）", "Lehmer 48271 XOR (data key, first 0x174B bytes)")
}

fn gr_compress() -> &'static str {
    tr!("LZSS（4 KB 窗口）", "LZSS (4 KB window)")
}

fn script_crypt() -> &'static str {
    tr!("MSVC rand() 异或（数据密钥，隔一个字节）", "MSVC rand() XOR (data key, every other byte)")
}

/// 按 `\n` 切成行（行尾的 `\r` 去掉）。文本以换行结尾时最后多一个空行：这样各行再用换行连起来就是原文，
/// 最后一行有没有换行不会丢（脚本文本里这是有区别的）。
pub fn lines(text: &str) -> Vec<String> {
    text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).to_owned()).collect()
}

fn clock(secs: f64) -> String {
    format!("{}:{:04.1}", (secs / 60.0) as u32, secs % 60.0)
}

fn frame(px: gr::Pixels) -> Frame {
    Frame { width: px.width, height: px.height, channels: 4, pixels: px.rgba, delay_ms: 0 }
}

/// BMP → 预览用的图和位深说明（“24 位”“8 位调色板”“16 位（8 位索引 + 8 位 Alpha）”）。
fn bmp_frame(bmp: &[u8]) -> Result<(Frame, String)> {
    let px = gr::bmp_pixels(bmp)?;
    let bits = match px.bits {
        8 => tr!("8 位调色板", "8-bit palette").to_owned(),
        16 => tr!("16 位（8 位索引 + 8 位 Alpha）", "16-bit (8-bit indexed + 8-bit alpha)").to_owned(),
        n => trf!("{n} 位", "{n}-bit"),
    };
    Ok((frame(px), bits))
}

/// 一个位置：磁盘文件，或封包成员。
pub enum Source<'a> {
    File(&'a Path),
    Entry(&'a EaglsLoc),
}

impl Source<'_> {
    fn len(&self) -> u64 {
        match self {
            Source::File(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
            Source::Entry(EaglsLoc::Entry { arc, index }) => arc.index.entries.get(*index).map_or(0, |e| e.size),
            Source::Entry(EaglsLoc::Group { .. }) => 0,
        }
    }

    fn head(&self, n: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0; usize::try_from(self.len()).unwrap_or(usize::MAX).min(n)];
        let got = match self {
            Source::File(p) => {
                use std::io::Read;
                let mut f = std::fs::File::open(p).map_err(|e| anyhow::anyhow!("{}: {e}", p.display()))?;
                let mut got = 0;
                while let Some(rest) = buf.get_mut(got..).filter(|r| !r.is_empty()) {
                    match f.read(rest)? {
                        0 => break,
                        k => got += k,
                    }
                }
                got
            }
            Source::Entry(EaglsLoc::Entry { arc, index }) => arc.read_at(*index, 0, &mut buf)?,
            Source::Entry(EaglsLoc::Group { .. }) => 0,
        };
        buf.truncate(got);
        Ok(buf)
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            Source::File(p) => crate::fsx::read(p),
            Source::Entry(l) => vnab_core::browse::EngineLoc::read(*l),
        }
    }

    fn movie(&self) -> MovieSource {
        match self {
            Source::File(p) => MovieSource::File(p.to_path_buf()),
            Source::Entry(EaglsLoc::Entry { arc, index }) => {
                let (offset, len) = arc.index.entries.get(*index).map_or((0, 0), |e| (e.offset, e.size));
                MovieSource::Range { path: arc.pak.clone(), offset, len }
            }
            Source::Entry(EaglsLoc::Group { .. }) => MovieSource::Bytes(Arc::new(Vec::new())),
        }
    }
}

/// 影片的容器（按 [`detect_head`] 认它时看的签名）。
fn container(h: &[u8]) -> &'static str {
    if h.starts_with(b"RIFF") {
        "AVI"
    } else if h.starts_with(&[0, 0, 1, 0xBA]) {
        tr!("MPEG 节目流", "MPEG program stream")
    } else if h.starts_with(&[0, 0, 1, 0xB3]) {
        tr!("MPEG 视频基本流", "MPEG video elementary stream")
    } else if h.get(4..8) == Some(b"ftyp") {
        "MP4"
    } else if h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3]) {
        "Matroska"
    } else if h.starts_with(b"OggS") {
        "Ogg"
    } else if h.starts_with(b"FLV") {
        "FLV"
    } else {
        "ASF"
    }
}

/// 影片：探出尺寸、帧率、时长、有没有声音与完整容器/流元数据；自带的解码器无法打开时显示说明和原因。
/// 没有声音的影片按脚本配上它在游戏里放时循环着的声音（[`crate::movies`]），返回的说明行写在第三项，检视报告在第四项。
fn video_body(
    game: &Game, src: &Source, name: &str, head: &[u8], len: u64, read: Option<Codepage>, task: &Task,
) -> (String, Body, Vec<String>, Option<InspectReport>) {
    let movie = src.movie();
    let format = container(head);
    match vnab_core::media::probe_video(&movie) {
        Ok(i) => {
            let audio = if i.has_audio { tr!("有声音", "with audio") } else { tr!("无声音", "no audio") };
            let length = if i.seconds > 0.0 { clock(i.seconds) } else { tr!("时长未知", "length unknown").to_owned() };
            let mut extra = vec![format!("{}×{}", i.width, i.height), format!("{:.2} fps", i.fps), length, audio.to_owned()];
            let mut inspect = i.detail.as_ref().map(|d| d.to_inspect(i.width, i.height, i.fps, i.seconds)).filter(|r| !r.is_empty());
            if i.has_audio {
                return (info_line(format, "", "", "", Some(len), &extra), Body::Video(movie), Vec::new(), inspect);
            }
            match game.movie_scores(name, read, task) {
                Ok((scores, notes)) if !scores.is_empty() => {
                    let n = scores.len();
                    extra.push(if vnab_core::i18n::zh() {
                        format!("脚本配乐 {n} 种")
                    } else {
                        format!("{n} script {}", vnab_core::log::noun(n, "scores"))
                    });
                    let mut ssec = MetaSection::new("scores", tr!("脚本候选配乐", "Script Candidate Scores"));
                    for (idx, sc) in scores.iter().enumerate() {
                        let detail = if sc.places.is_empty() { String::new() } else { sc.places.join(", ") };
                        let val = if sc.looping { format!("{} ({})", sc.label, tr!("循环", "loop")) } else { sc.label.clone() };
                        if detail.is_empty() {
                            ssec.push(format!("#{}", idx + 1), val);
                        } else {
                            ssec.push_detail(format!("#{}", idx + 1), val, detail);
                        }
                    }
                    inspect.get_or_insert_with(InspectReport::default).push_section(ssec);
                    (info_line(format, "", "", "", Some(len), &extra), Body::Video(MovieSource::Scored { video: Box::new(movie), scores }), notes, inspect)
                }
                Ok((_, notes)) => (info_line(format, "", "", "", Some(len), &extra), Body::Video(movie), notes, inspect),
                Err(e) => {
                    (info_line(format, "", "", "", Some(len), &extra), Body::Video(movie), vec![trf!("配乐没找到：{e:#}", "no music found: {e:#}")], inspect)
                }
            }
        }
        Err(e) => (
            info_line(format, "", "", "", Some(len), &[]),
            Body::Info(vec![
                tr!(
                    "无法播放该视频：内置解码器（FFmpeg，仅编译常见容器与编码）无法打开它。",
                    "This video cannot be played: the bundled decoder (FFmpeg, built with the common containers and codecs only) cannot open it."
                )
                .to_owned(),
                format!("{e:#}"),
                tr!("可以导出原文件后用别的播放器看。", "Export the original file and open it in another player.").to_owned(),
            ]),
            Vec::new(),
            None,
        ),
    }
}

/// 读出并识别。`game` 是这个位置所属的游戏。
pub fn load(game: &Game, loc: &Loc, enc: Encodings, task: &Task) -> Result<Content> {
    task.check()?;
    let (src, name) = match loc {
        Loc::Path(p) => (Source::File(p), loc.file_name()),
        Loc::Engine(_) => match loc.engine::<EaglsLoc>() {
            Some(l) => (Source::Entry(l), loc.file_name()),
            None => anyhow::bail!("{}", tr!("不是 EAGLS 的位置", "not an EAGLS location")),
        },
    };
    let len = src.len();
    let key = loc.cache_key();
    let mk = |bytes: Vec<u8>, info: String, body: Body| Content {
        key: key.clone(),
        name: name.clone(),
        bytes: Arc::new(bytes),
        info,
        notes: Vec::new(),
        body,
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    };
    // 影片：不整份读进来，FFmpeg 边读边解（这里只探出尺寸、时长）。
    // 小于等于 64 KB 的常规文件直接复用本次读到的缓冲，避免磁盘/封包读两遍。
    let head_cap = 64 << 10;
    let head = src.head(head_cap)?;
    if detect_head(&head) == Kind::Video {
        let (info, body, notes, inspect) = video_body(game, &src, &name, &head, len, enc.read, task);
        return Ok(Content { notes, inspect: inspect.map(Box::new), ..mk(Vec::new(), info, body) });
    }
    if len > PREVIEW_MAX {
        let info = info_line(
            tr!("二进制", "Binary"),
            "",
            "",
            "",
            Some(len),
            &[tr!("太大，只显示前 64 KB 的十六进制", "too large; hex of the first 64 KB only").to_owned()],
        );
        return Ok(mk(head.clone(), info, Body::text(hex_dump(&head), None)));
    }
    let bytes = if u64::try_from(head.len()).unwrap_or(u64::MAX) == len && len <= head_cap as u64 { head } else { src.read()? };
    task.check()?;
    let keys = &game.game.keys;
    let head_slice = &bytes[..bytes.len().min(512)];
    let kind = match &src {
        Source::File(p) => file_kind(&game.game, p, head_slice),
        Source::Entry(EaglsLoc::Entry { arc, .. }) => member_kind_in(arc.category, &name, head_slice),
        Source::Entry(EaglsLoc::Group { .. }) => Kind::Other,
    };
    let b = bytes.as_slice();
    // 图片封包里的图：pic\new 里有汉化后的就显示它（字节、导出原文件仍是原成员）。
    let localized = match (&src, kind) {
        (Source::Entry(EaglsLoc::Entry { arc, .. }), Kind::Gr | Kind::Bmp | Kind::Png) => {
            vnab_core::workplace::localized(&game.game.work, &game::stem(&arc.path), &name)?
        }
        _ => None,
    };
    let shown = localized.as_deref().unwrap_or(b);
    let mark = |mut c: Content| {
        if localized.is_some() {
            c.notes.push(vnab_core::workplace::localized_note());
        }
        c
    };
    // 声音：格式（OGG Vorbis / Opus、WAV）、样本编码（PCM 16 位……）、大小、采样率、声道、时长。
    let sound = |a: &vnab_core::browse::Audio, format: &str, encoding: &str| {
        let extra = [format!("{} Hz", a.rate), trf!("{} 声道", "{} ch", a.channels.len()), clock(a.seconds())];
        info_line(format, encoding, "", "", Some(len), &extra)
    };
    match kind {
        Kind::Ogg | Kind::Wav => {
            let (a, format, mut inspect) = vnab_core::media::decode_audio_inspect(b)?;
            // 宿主给的说明：OGG 是“OGG Vorbis”/“OGG Opus”（格式本身），WAV 是“PCM 16 位”（样本的编码）。
            let info = if kind == Kind::Wav { sound(&a, "WAV", &format) } else { sound(&a, &format, "") };
            let mut notes = Vec::new();
            if let Some((start, end)) = a.loop_range {
                let rate = f64::from(a.rate.max(1));
                let t0 = start as f64 / rate;
                let t1 = end as f64 / rate;
                notes.push(vnab_core::browse::prop(tr!("循环", "Loop"), format!("{start}..{end} ({t0:.2} s – {t1:.2} s)")));
                let rep = inspect.get_or_insert_with(InspectReport::default);
                if !rep.markers.iter().any(|m| m.kind == MarkerKind::Loop) {
                    rep.markers.push(TimelineMarker {
                        label: tr!("循环区间", "Loop Range").to_owned(),
                        start_sec: t0,
                        end_sec: Some(t1),
                        start_sample: Some(start),
                        end_sample: Some(end),
                        kind: MarkerKind::Loop,
                    });
                }
            }
            Ok(Content { notes, inspect: inspect.filter(|r| !r.is_empty()).map(Box::new), ..mk(bytes, info, Body::Audio(Arc::new(a))) })
        }
        Kind::Png => {
            let (pixels, width, height) = png::decode(shown)?;
            let shown_len = shown.len() as u64;
            let f = Frame { width, height, channels: 4, pixels, delay_ms: 0 };
            let inspect = vnab_core::media::inspect_media(&name, shown).map(Box::new);
            Ok(mark(Content { inspect, ..mk(bytes, info_line("PNG", "", "", "", Some(shown_len), &[format!("{width}×{height}")]), Body::Image(vec![f])) }))
        }
        Kind::Bmp => {
            let (f, bits) = bmp_frame(shown)?;
            let inspect = gr::inspect_bmp(shown, None).ok().map(Box::new);
            let info = info_line("BMP", &bits, "", "", Some(shown.len() as u64), &[format!("{}×{}", f.width, f.height)]);
            Ok(mark(Content { inspect, ..mk(bytes, info, Body::Image(vec![f])) }))
        }
        Kind::Gr => {
            let bmp = gr::decode(shown, &keys.data)?;
            let (f, bits) = bmp_frame(&bmp)?;
            let shown_len = shown.len() as u64;
            let seed = gr::seed_of(shown).unwrap_or(0);
            let inspect = gr::inspect_bmp(&bmp, Some((seed, shown.len()))).ok().map(Box::new);
            let info = info_line(tr!("GR（BMP）", "GR (BMP)"), &bits, gr_crypt(), gr_compress(), Some(shown_len), &[format!("{}×{}", f.width, f.height)]);
            let notes = vec![trf!(
                "种子 0x{:02X}（文件最后一个字节）；解密、解压后是 {} 的 BMP（压缩到 {:.0}%）",
                "seed 0x{:02X} (last byte of the file); decrypts and unpacks to a {} BMP (compressed to {:.0}%)",
                seed,
                size(bmp.len() as u64),
                shown_len as f64 * 100.0 / bmp.len().max(1) as f64
            )];
            Ok(mark(Content { notes, inspect, ..mk(bytes, info, Body::Image(vec![f])) }))
        }
        Kind::Script => script_content(game, &src, &name, bytes, enc, mk),
        Kind::Save => save_content(game, &src, &name, bytes, enc, mk),
        Kind::Video => {
            let (info, body, notes, inspect) = video_body(game, &src, &name, head_slice, len, enc.read, task);
            Ok(Content { notes, inspect: inspect.map(Box::new), ..mk(bytes, info, body) })
        }
        Kind::Other => match as_text(b, &name, enc.read, || game.game.read_codepage(None))? {
            Some((text, e)) => {
                // 游戏目录（及封包）里的文件只读；工作目录里的 UTF-8 文本可以原地保存。
                let edit = match &src {
                    Source::File(p) if p.starts_with(&game.game.work) && e == "UTF-8" => {
                        Some(Edit { saved: p.to_path_buf(), kind: EDIT_FILE.to_owned(), game: Some(game.game.root.clone()) })
                    }
                    _ => None,
                };
                let mut notes = Vec::new();
                // 按内容看是不是“节 + 键 = 值”：.toml 严格按 TOML 折成树，其余像 ini 的按节分组，否则按行。
                let body = if name.to_ascii_lowercase().ends_with(".toml") {
                    let (body, err) = kv_body(&text, '#');
                    if let Some(e) = err {
                        notes.push(e);
                    }
                    body
                } else if !text.contains('=') {
                    Body::text(lines(&text), None)
                } else if toml::from_str::<toml::Table>(&text).is_ok_and(|t| !t.is_empty()) {
                    kv_body(&text, '#').0
                } else if ini_like(&text) {
                    kv_body(&text, ';').0
                } else {
                    Body::text(lines(&text), None)
                };
                Ok(Content { edit, notes, ..mk(bytes, info_line(&game::ext_of(&name).to_uppercase(), e, "", "", Some(len), &[]), body) })
            }
            None => {
                let info = info_line(tr!("二进制", "Binary"), "", "", "", Some(len), &[tr!("显示前 64 KB 的十六进制", "hex of the first 64 KB").to_owned()]);
                let hex = hex_dump(&b[..b.len().min(64 << 10)]);
                Ok(mk(bytes, info, Body::text(hex, None)))
            }
        },
    }
}

/// 脚本：排过版的文本（与 `scr export` 相同），旁边注上资源出处；表格、按标签折叠的树；游戏封包里的可以改了回封。
/// 若对应的工作稿（`scr\wk`）已存在，直接读取并展示工作稿，绝不用原二进制重生成覆盖已有 wk。
fn script_content(game: &Game, src: &Source, name: &str, bytes: Vec<u8>, enc: Encodings, mk: impl Fn(Vec<u8>, String, Body) -> Content) -> Result<Content> {
    let g = &game.game;
    let s = Script::parse(&bytes, &g.keys.data)?;
    // 文本第一行的说明写“封包/成员”，和 `scr export` 导出的一样。
    let (qualified, resource_qualified, arc_path) = match src {
        Source::Entry(EaglsLoc::Entry { arc, .. }) => {
            let rel = arc.path.strip_prefix(&g.root).unwrap_or(&arc.path).display().to_string().replace('\\', "/");
            (format!("{}/{name}", arc.name()), format!("{rel}/{name}"), Some(arc.path.clone()))
        }
        _ => (name.to_owned(), name.to_owned(), None),
    };
    // 游戏自己封包里的脚本可以改了回封（存进工作稿 scr\wk）；工作目录里的、散文件只读。
    let edit = arc_path.filter(|p| !p.starts_with(&g.work)).map(|idx| Edit {
        saved: g.at(vnab_core::workplace::Text::Scr.wk()).join(game::stem(&idx)).join(format!("{name}.txt")),
        kind: format!("{EDIT_SCRIPT}:{}", idx.display()),
        game: Some(g.root.clone()),
    });
    let labels = script::labels_in(&s.body).len();
    let mut notes = vec![trf!(
        "标签表 {} 字节 + 正文 {} 字节 + 结束符 {:02X} + 加密种子 {:02X}",
        "{}-byte label table + {}-byte body + terminator {:02X} + cipher seed {:02X}",
        script::HEADER,
        s.body.len(),
        s.tail[0],
        s.tail[1]
    )];
    notes.push(
        tr!(
            "name(...) 设置后续对白的名字信息；plate 是名字图条索引，voice 是语音。数值参数按原脚本保留，只有后续对白指令才触发显示。",
            "name(...) sets the name context for subsequent dialogue; plate selects the name strip and voice names its audio. Values retain the original script, and display occurs with the following dialogue."
        )
        .to_owned(),
    );
    if s.labels.is_some() {
        notes.push(
            tr!(
                "标签表与正文里的 $标签 不匹配：原表保留在文本的 .labels 行里",
                "the label table does not match the $labels in the body: the original table is kept in the .labels line"
            )
            .to_owned(),
        );
    }
    if let Some(e) = &edit
        && e.saved.is_file()
    {
        let raw_wk = crate::fsx::read_text(&e.saved)?;
        let wk = raw_wk.strip_prefix('\u{FEFF}').unwrap_or(&raw_wk);
        let declared = wk.lines().take(16).find_map(|l| l.trim().strip_prefix(".encoding ").and_then(|v| Codepage::parse(v.trim()).ok()));
        let encoding = declared.or(enc.read).map(Codepage::name).unwrap_or("");
        let info = info_line(
            tr!("EAGLS 脚本（源码）", "EAGLS script (source)"),
            encoding,
            script_crypt(),
            "",
            Some(bytes.len() as u64),
            &[vnab_core::log::items(labels, "个标签", "labels")],
        );
        notes.insert(
            0,
            vnab_core::browse::prop(tr!("显示", "Shown"), trf!("工作稿（{}）", "working copy ({})", vnab_core::log::path(&e.saved, &[&g.work, &g.root]))),
        );
        let lines = lines(wk);
        let table = Table::new(TableKind::Script, source_rows(&lines));
        return Ok(Content { notes, edit, ..mk(bytes, info, Body::text(lines, Some(table))) });
    }
    let cp = g.read_codepage(enc.read)?;
    let source = s.to_text(&qualified, cp);
    let (source, resources_note) = match game.script_catalog() {
        Ok(catalog) => {
            let mut note = tr!(
                "资源注释按当前游戏的实际文件与封包索引解析。修改资源引用时编辑指令参数，重新载入后会更新注释。",
                "Resource annotations use this game's actual files and archive indexes. Edit instruction arguments to change references; reloading refreshes the annotations."
            )
            .to_owned();
            for (archive, error) in catalog.unavailable() {
                note.push('\n');
                note.push_str(&trf!("资源目录未完成：{archive} · {error}", "Resource catalog incomplete: {archive} · {error}"));
            }
            (crate::resource_notes::annotate(&source, &catalog, &resource_qualified), note)
        }
        Err(error) => (source, trf!("资源路径解析失败：{error:#}", "Resource path resolution failed: {error:#}")),
    };
    let lines = lines(&source);
    let info = info_line(
        tr!("EAGLS 脚本（源码）", "EAGLS script (source)"),
        cp.name(),
        script_crypt(),
        "",
        Some(bytes.len() as u64),
        &[vnab_core::log::items(labels, "个标签", "labels")],
    );
    notes.insert(2, resources_note);
    let table = Table::new(TableKind::Script, source_rows(&lines));
    Ok(Content { notes, edit, ..mk(bytes, info, Body::text(lines, Some(table))) })
}

/// 存档预览：解密解压状态块，显示可编辑的 `state.toml`（优先读 `save\wk\<存档>\state.toml`），并标注缩略图信息。
/// 状态块结构未核实但已知缩略图位置时，直接预览缩略图；否则显示结构概览。
fn save_content(game: &Game, src: &Source, name: &str, bytes: Vec<u8>, enc: Encodings, mk: impl Fn(Vec<u8>, String, Body) -> Content) -> Result<Content> {
    let g = &game.game;
    let sav_kind = crate::save::kind_of(name);
    let s = crate::save::Save::parse(&bytes, &g.keys.index, sav_kind)?;
    let kind_label = match s.kind() {
        crate::save::Kind::Global => tr!("全局存档", "global save"),
        crate::save::Kind::Slot => tr!("存档槽", "save slot"),
    };
    let sizes = s.blocks.iter().map(|b| format!("0x{:X} ({})", b.data.len(), size(b.data.len() as u64))).collect::<Vec<_>>().join(" + ");
    let mut notes = vec![
        vnab_core::browse::prop(tr!("存档种类", "Save kind"), kind_label),
        vnab_core::browse::prop(tr!("状态块", "State blocks"), &sizes),
        vnab_core::browse::prop(tr!("加密种子", "Cipher seed"), format!("0x{:02X}", s.seed)),
    ];
    if !s.tail.is_empty() {
        notes.push(vnab_core::browse::prop(
            tr!("末尾残留", "Trailing bytes"),
            tr!(format!("{} 字节（原样保留）", s.tail.len()), format!("{} {} (kept as is)", s.tail.len(), vnab_core::log::noun(s.tail.len(), "bytes"))),
        ));
    }
    let thumb_found = match crate::cmd::sav::locate(&s, enc.thumb) {
        Ok(Some(t)) => {
            notes.push(vnab_core::browse::prop(
                tr!("缩略图", "Thumbnail"),
                trf!("{}×{}，在 0x{:X}（可通过右键动作导出或替换）", "{}×{} at 0x{:X} (export or replace via actions)", t.width, t.height, t.offset),
            ));
            Some(t)
        }
        Ok(None) => None,
        Err(e) => {
            notes.push(vnab_core::browse::prop(tr!("缩略图", "Thumbnail"), format!("{e:#}")));
            None
        }
    };
    let own_sav = match src {
        Source::File(p) if p.starts_with(&g.root) && !p.starts_with(&g.work) => Some(p.to_path_buf()),
        _ => None,
    };
    let save_crypt = tr!("MSVC rand() 异或（索引密钥）", "MSVC rand() XOR (index key)");
    let block0 = crate::cmd::sav::first(&s)?;
    if let Some(layout) = crate::savevars::Layout::find(block0, crate::cmd::sav::area(&s)) {
        let edit = own_sav.map(|p| Edit {
            saved: g.at(vnab_core::workplace::Text::Save.wk()).join(name).join("state.toml"),
            kind: format!("{EDIT_SAVE}:{}", p.display()),
            game: Some(g.root.clone()),
        });
        if let Some(e) = &edit
            && e.saved.is_file()
        {
            let raw_wk = crate::fsx::read_text(&e.saved)?;
            let wk = raw_wk.strip_prefix('\u{FEFF}').unwrap_or(&raw_wk);
            let declared = wk.parse::<toml::Table>().ok().and_then(|doc| crate::savevars::encoding_of(&doc).ok().and_then(|s| Codepage::parse(s).ok()));
            let encoding = declared.or(enc.read).map(Codepage::name).unwrap_or("");
            let info = info_line(tr!("EAGLS 存档", "EAGLS save"), encoding, save_crypt, gr_compress(), Some(bytes.len() as u64), &[kind_label.to_owned()]);
            notes.insert(
                0,
                vnab_core::browse::prop(tr!("显示", "Shown"), trf!("工作稿（{}）", "working copy ({})", vnab_core::log::path(&e.saved, &[&g.work, &g.root]))),
            );
            let (body, err) = kv_body(wk, '#');
            if let Some(err) = err {
                notes.push(err);
            }
            return Ok(Content { notes, edit, ..mk(bytes, info, body) });
        }
        let cp = match enc.read {
            Some(cp) => cp,
            None => g.auto_codepage().unwrap_or(crate::game::ENGINE_CODEPAGE),
        };
        let toml_text = crate::savevars::export(block0, &layout, "state.bin", cp);
        let info = info_line(tr!("EAGLS 存档", "EAGLS save"), cp.name(), save_crypt, gr_compress(), Some(bytes.len() as u64), &[kind_label.to_owned()]);
        let (body, err) = kv_body(&toml_text, '#');
        if let Some(err) = err {
            notes.push(err);
        }
        return Ok(Content { notes, edit, ..mk(bytes, info, body) });
    }
    let info = info_line(tr!("EAGLS 存档", "EAGLS save"), "", save_crypt, gr_compress(), Some(bytes.len() as u64), &[kind_label.to_owned()]);
    if let Some(t) = thumb_found
        && let Ok(rgba) = t.rgba(block0)
    {
        let frame = Frame { width: t.width, height: t.height, channels: 4, pixels: rgba, delay_ms: 0 };
        return Ok(Content { notes, ..mk(bytes, info, Body::Image(vec![frame])) });
    }
    let summary = vec![
        trf!("存档种类：{kind_label}", "Save kind: {kind_label}"),
        trf!("状态块大小：{sizes}", "State block sizes: {sizes}"),
        tr!(
            "当前版本状态块的变量表结构尚未核实，无法导出 state.toml；可在设置中指定 --thumb 后导出或替换缩略图，或使用 save export 导出原始 state.bin。",
            "The variable table layout for this state block size is not verified yet; set --thumb in settings to export or replace the thumbnail, or use save export for raw state.bin."
        )
        .to_owned(),
    ];
    Ok(Content { notes, ..mk(bytes, info, Body::Info(summary)) })
}

/// 文本（[`text_ext`] 的扩展名）就解出来：带 BOM 的按 BOM 严格解（坏 UTF-8 / 奇数 UTF-16 报错不回退）；
/// 指定了 `read` 编码时优先按 `read` 解；否则合法 UTF-8 按 UTF-8，其余按游戏默认编码。别的扩展名是 None（显示十六进制）。
fn as_text(b: &[u8], name: &str, read: Option<Codepage>, fallback: impl FnOnce() -> Result<Codepage>) -> Result<Option<(String, &'static str)>> {
    if !text_ext(name) {
        return Ok(None);
    }
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        anyhow::ensure!(rest.len() % 2 == 0, "{}", tr!("UTF-16LE 文本字节数为奇数", "UTF-16LE text has an odd byte length"));
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let s = String::from_utf16(&units).context(tr!("UTF-16LE 文本含无效代理对", "UTF-16LE text contains an invalid surrogate"))?;
        return Ok(Some((s, "UTF-16LE")));
    }
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF]) {
        anyhow::ensure!(rest.len() % 2 == 0, "{}", tr!("UTF-16BE 文本字节数为奇数", "UTF-16BE text has an odd byte length"));
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        let s = String::from_utf16(&units).context(tr!("UTF-16BE 文本含无效代理对", "UTF-16BE text contains an invalid surrogate"))?;
        return Ok(Some((s, "UTF-16BE")));
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        let s = std::str::from_utf8(rest).context(tr!("带 UTF-8 BOM 的文件含无效 UTF-8 字节", "file with UTF-8 BOM contains invalid UTF-8 bytes"))?;
        return Ok(Some((s.to_owned(), "UTF-8")));
    }
    if let Some(cp) = read {
        return Ok(Some((text::decode(b, cp), cp.name())));
    }
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(Some((s.to_owned(), "UTF-8")));
    }
    let cp = fallback()?;
    Ok(Some((text::decode(b, cp), cp.name())))
}

pub use vnab_kit::preview::hex_dump;

/// 像不像 ini：有 `[节]` 行，而且大部分行是节或“键 = 值”。
fn ini_like(text: &str) -> bool {
    let (mut sections, mut pairs, mut other) = (0usize, 0usize, 0usize);
    for l in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with([';', '#'])) {
        if l.starts_with('[') && l.ends_with(']') && l.len() > 2 {
            sections += 1;
        } else if l.split_once('=').is_some_and(|(k, _)| !k.trim().is_empty()) {
            pairs += 1;
        } else {
            other += 1;
        }
    }
    sections > 0 && pairs > 0 && other * 4 <= sections + pairs
}

/// TOML / ini：按行拆成 节、键、值、注释；TOML 再解析成可折叠的树（解析失败附带说明），ini 按节分组。
fn kv_body(t: &str, comment: char) -> (Body, Option<String>) {
    let lines = lines(t);
    let table = Table::new(TableKind::Kv, kv_rows(&lines, comment));
    let (tree, err) = if comment == '#' {
        match vnab_core::tree::from_toml(t) {
            Ok(tr) => (Some(tr), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        }
    } else {
        (vnab_core::tree::from_table(&table), None)
    };
    (Body::text_with_tree(lines, Some(table), tree), err)
}

/// 一行脚本文本拆成 (指令, 参数, 注释)：`名字(参数)` 拆开，`.指示 值` 拆开，其余整行放在参数里；
/// 行尾自动加的 `// @resource …` 资源出处放进注释列。
fn split_statement(line: &str) -> (String, String, String) {
    let t = line.trim();
    let (t, comment) = match t.find(" // @resource") {
        Some(at) => (t[..at].trim_end(), t[at + 4..].trim().to_owned()),
        None => (t, String::new()),
    };
    if let Some(rest) = t.strip_prefix('.') {
        let (op, args) = rest.split_once(' ').unwrap_or((rest, ""));
        return (format!(".{op}"), args.to_owned(), comment);
    }
    let ident = t.bytes().take_while(|c| c.is_ascii_alphanumeric() || *c == b'_').count();
    if ident > 0
        && t.as_bytes().get(ident) == Some(&b'(')
        && let Some(inner) = t[ident + 1..].strip_suffix(')')
    {
        return (t[..ident].to_owned(), inner.to_owned(), comment);
    }
    (String::new(), t.to_owned(), comment)
}

/// 导出的脚本文本 → 表格：`$标签` 行并进它下面第一行的“标签”列（下面没有内容的标签自己占一行），
/// 其余每行拆成指令、参数；开头的 `;` 说明行不列，`.encoding` / `.seed` 这些指示照列。偏移列写文本的行号。
pub fn source_rows(lines: &[String]) -> Vec<Row> {
    let mut rows = Vec::new();
    let row = |at: usize, label: String, line: &str| {
        let (op, args, comment) = split_statement(line);
        Row { pos: (at + 1).to_string(), label, op, args, comment, line: at, cells: Vec::new() }
    };
    // 还没挂到内容行上的标签：(名字, 行号)。
    let mut label: Option<(String, usize)> = None;
    let mut body = false;
    for (i, line) in lines.iter().enumerate() {
        if !body {
            // `.seed` 之前是文件头：说明行跳过。
            body = line.starts_with(".seed ");
            if line.starts_with(';') || line.trim().is_empty() {
                continue;
            }
            rows.push(row(i, String::new(), line));
            continue;
        }
        if let Some(name) = line.strip_prefix('$') {
            if let Some((l, at)) = label.take() {
                rows.push(row(at, l, ""));
            }
            label = Some((name.to_owned(), i));
            continue;
        }
        if line.is_empty() {
            continue;
        }
        rows.push(row(i, label.take().map(|(l, _)| l).unwrap_or_default(), line));
    }
    if let Some((l, at)) = label {
        rows.push(row(at, l, ""));
    }
    rows
}

/// 修改记录里的封包路径（`script:<idx>`）。
pub fn edit_archive(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_SCRIPT)?.strip_prefix(':').map(PathBuf::from)
}

/// 修改记录里的存档路径（`save:<sav>`）。
pub fn edit_save(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_SAVE)?.strip_prefix(':').map(PathBuf::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypt::Keys;

    #[test]
    fn detects_by_use_and_signature() {
        let key = Keys::default().data;
        for (b, k) in [
            (&b"\x89PNG\r\n\x1a\n...."[..], Kind::Png),
            (b"OggS\0\x02", Kind::Ogg),
            (b"RIFF\x24\0\0\0WAVEfmt ", Kind::Wav),
            (b"RIFF\x24\0\0\0AVI LIST", Kind::Video),
            (&[0, 0, 1, 0xBA, 0x21, 0, 1, 0, 1], Kind::Video),
            (b"BM plain text that merely starts with BM", Kind::Other),
        ] {
            assert_eq!(detect_head(b), k);
        }
        // Ogg Theora (.ogv) 必须判为 Video 而非 Ogg 音频。
        let mut ogv = vec![0u8; 40];
        ogv[..4].copy_from_slice(b"OggS");
        ogv[26] = 1;
        ogv[27] = 7;
        ogv[28..35].copy_from_slice(b"\x80theora");
        assert_eq!(detect_head(&ogv), Kind::Video);
        assert_eq!(container(&ogv), "Ogg");

        // 16 位 EAGLS BMP 标签与 256 色调色板检视报告。
        let pal = [[10, 20, 30], [40, 50, 60]];
        let px16 = gr::Pixels { width: 2, height: 1, rgba: vec![10, 20, 30, 128, 40, 50, 60, 255], bits: 16 };
        let mut bmp16 = gr::new_bmp(&px16, &pal);
        bmp16[0x36 + 3] = 0x55; // 调色板第 4 字节非零告警
        bmp16.extend_from_slice(&[0xDE, 0xAD]); // 尾部字节告警
        let (_, bits_label) = bmp_frame(&bmp16).unwrap();
        assert!(bits_label.contains("16"), "{bits_label}");
        let rep16 = gr::inspect_bmp(&bmp16, Some((0x5A, 123))).unwrap();
        assert_eq!(rep16.palette.as_ref().map(Vec::len), Some(256));
        assert_eq!(rep16.palette.as_ref().unwrap()[0], [10, 20, 30, 255]);
        assert!(rep16.warnings.len() >= 2, "{:?}", rep16.warnings);
        let bmp = gr::decode(&super::super::tests::sample_gr(), &key).unwrap();
        assert_eq!(detect_head(&bmp), Kind::Bmp);
        // 封包成员按封包的类别和名字：脚本封包里的都是脚本，图片封包里的 .gr 是 GR，别的封包按签名。
        let t = super::super::tests::make_game("kinds");
        let g = crate::game::Game::open(Some(t.0.clone()), None, None).unwrap();
        let sc = t.0.join("Script").join("SC.idx");
        let cg = t.0.join("CG").join("PIC.idx");
        assert_eq!(member_kind(&g, &sc, "x.bin", b""), Kind::Script);
        assert_eq!(member_kind(&g, &cg, "a.gr", b""), Kind::Gr);
        assert_eq!(member_kind(&g, &cg, "a.png", b"\x89PNG\r\n\x1a\n"), Kind::Png);
        assert_eq!(member_kind(&g, &t.0.join("x.idx"), "a.gr", b""), Kind::Other);
        assert_eq!(file_kind(&g, &t.0.join("Script").join("a.dat"), b""), Kind::Script);
        assert_eq!(file_kind(&g, &t.0.join("a.dat"), b""), Kind::Other);
        assert!(text_ext("EAGLS.INI") && !text_ext("a.bin"));
    }

    #[test]
    fn source_rows_attach_labels() {
        let text: Vec<String> = "; 说明\n.encoding cp932\n.seed 00\n$a\n$b\n1()\n\n2()\n$end".lines().map(str::to_owned).collect();
        let all = source_rows(&text);
        let rows: Vec<(&str, &str, &str, usize)> = all.iter().map(|r| (r.label.as_str(), r.op.as_str(), r.args.as_str(), r.line)).collect();
        assert_eq!(rows, [("", ".encoding", "cp932", 1), ("", ".seed", "00", 2), ("a", "", "", 3), ("b", "1", "", 5), ("", "2", "", 7), ("end", "", "", 8)]);
        assert!(ini_like("[a]\nx=1\ny = 2\n") && !ini_like("x=1\n") && !ini_like("[a]\nfoo\nbar\nbaz\nx=1\n"));
        let (op, args, note) = split_statement("  name(\"a\", plate=3) // @resource voice=\"x.ogg\"");
        assert_eq!((op.as_str(), args.as_str(), note.as_str()), ("name", "\"a\", plate=3", "@resource voice=\"x.ogg\""));
        assert_eq!(edit_archive("script:D:\\g\\SC.idx"), Some(PathBuf::from("D:\\g\\SC.idx")));
        // 严格按 BOM / read 编码解码文本。
        assert!(as_text(&[0xEF, 0xBB, 0xBF, 0xFF], "a.txt", None, || Ok(Codepage::Cp932)).is_err());
        assert!(as_text(&[0xFF, 0xFE, 0x41], "a.txt", None, || Ok(Codepage::Cp932)).is_err());
        let (_, enc) = as_text(b"hello", "a.txt", Some(Codepage::Gbk), || Ok(Codepage::Cp932)).unwrap().unwrap();
        assert_eq!(enc, "gbk");
    }
}
