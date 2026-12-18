//! 预览内容：读出来、按引擎自己的规则认出种类（[`crate::kinds::detect`]），定向解码成 [`Content`]。
//! 认定一种格式后解码失败就报错，不回退去试别的格式。

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, Frame, Loc, MovieSource, Row, Table, TableKind, info_line, prop};
use vnab_core::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker, hex_preview};

use super::vfs::{CsLoc, MemberStream};
use vnab_kit::preview::split_comment;

use crate::kinds::{self, Kind};
use crate::picture::{self, TICKS_PER_SECOND, Timeline};

/// 预览用的选项（来自设置）。
#[derive(Clone, Copy, Default)]
pub struct Encodings {
    /// 全局读取编码（None = `auto`，见 [`crate::text::Read`]；普通文本是合法的 UTF-8 就按 UTF-8）。
    pub read: Option<crate::text::Codepage>,
    /// 全局写回编码（None = 默认：按文本里写的编码，也就是读取时的编码）。
    pub write: Option<crate::text::Codepage>,
}

impl Encodings {
    pub fn read_for(&self, kind: Kind) -> Option<crate::text::Codepage> {
        self.read.filter(|_| kinds::has_strings(kind))
    }

    pub fn write_for(&self, kind: Kind) -> Option<crate::text::Codepage> {
        self.write.filter(|_| kinds::has_strings(kind))
    }
}

/// 回编配方（[`Edit::kind`]）：`resource\t<命令行输入>`（游戏里的资源，编回原格式并回封）或 `file`（普通文本，原地保存）。
pub const EDIT_RESOURCE: &str = "resource\t";
pub const EDIT_FILE: &str = "file";

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// 位置的文件名（含扩展名）。
fn file_name(loc: &Loc) -> String {
    loc.file_name()
}

/// 同一封包（或同一目录）里与 `loc` 同名、扩展名为 `ext` 的文件内容。
fn sibling(loc: &Loc, ext: &str) -> Result<Option<Vec<u8>>> {
    let name = file_name(loc);
    let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
    neighbour(loc, &format!("{stem}.{ext}"))
}

/// 在 LoopPoint.txt 里找 `name` 的循环点（起点, 终点），单位是采样。
fn loop_point(text: &str, name: &str) -> Option<(u64, u64)> {
    text.lines().find_map(|l| {
        let rest = l.trim().strip_prefix('"')?;
        let (file, nums) = rest.split_once('"')?;
        if !file.eq_ignore_ascii_case(name) {
            return None;
        }
        let mut it = nums.split_whitespace().map(str::parse::<u64>);
        Some((it.next()?.ok()?, it.next()?.ok()?))
    })
}

/// 同一封包（或同一目录）里名叫 `want` 的文件内容；没有是 None，读不了报错。
fn neighbour(loc: &Loc, want: &str) -> Result<Option<Vec<u8>>> {
    match loc {
        Loc::Engine(_) => {
            let Some(CsLoc::Entry { arc, .. }) = loc.engine::<CsLoc>() else { return Ok(None) };
            let i = arc.archive.entries.iter().position(|e| e.name.eq_ignore_ascii_case(want));
            i.map(|i| arc.read(i)).transpose()
        }
        Loc::Path(p) => crate::game::read_if_exists(&p.with_file_name(want)),
    }
}

fn to_core(f: picture::Frame, delay_ms: u32) -> Frame {
    Frame { width: f.width, height: f.height, channels: 4, pixels: f.pixels, delay_ms }
}

/// 成员的加密（信息行的“加密”一项）：加密 KIF 封包里的成员数据按 8 字节块 Blowfish 加密，密钥是封包种子经早期 MT19937
/// 的第一个输出字（[`crate::int`]）。明文封包、散文件不写。
fn crypt_of(loc: &Loc) -> String {
    match loc.engine::<CsLoc>() {
        Some(c) if c.arc().archive.seed.is_some() => {
            tr!("Blowfish（封包种子经 MT19937 得出的密钥）", "Blowfish (key from the archive seed via MT19937)").to_owned()
        }
        _ => String::new(),
    }
}

/// HG 帧的像素编码（信息行的“压缩”一项）：`img_jpg` 帧是 JPEG（alpha 平面另存为 zlib），其余是引擎的 ProcessImage 编码
/// （zlib 压缩的数据流和命令流、零行程、2 位平面拆分的 zigzag 差分，见 [`crate::hg`]）。
fn hg_compression(image: &crate::hg::Image) -> String {
    let jpeg = image.frames.iter().filter(|f| f.tag_names().contains(&"img_jpg")).count();
    let process = tr!("ProcessImage（zlib + 零行程 + 平面差分）", "ProcessImage (zlib + zero runs + planar deltas)");
    let jpg = tr!("JPEG + zlib alpha 平面", "JPEG + zlib alpha plane");
    match jpeg {
        0 => process.to_owned(),
        n if n == image.frames.len() => jpg.to_owned(),
        _ => format!("{jpg}{}{process}", tr!("，", ", ")),
    }
}

/// HG 预览：格式（HG-2 / HG-3）、像素编码、尺寸帧数、详细信息、摆好位置的各帧、单帧原图 RGBA（供拼合差分复用）、同名 .anm 的时间轴、检视报告。
struct HgPreview {
    format: &'static str,
    compress: String,
    extra: Vec<String>,
    notes: Vec<String>,
    frames: Vec<picture::Frame>,
    single_rgba: Option<Vec<u8>>,
    timeline: Option<Timeline>,
    inspect: InspectReport,
}

/// HG：每帧解码后摆到自己的画布上（各帧画布不同时取最大的，保证动画不跳）。
fn hg_content(loc: &Loc, image: &crate::hg::Image, task: &Task) -> Result<HgPreview> {
    // 摆到画布上的各帧最多占这么多内存；超过（帧很多、画布很大，或坏文件里画布大得离谱）就按各帧原尺寸显示。
    const PLACED_BUDGET: u64 = 192 << 20;
    let n = image.frames.len();
    anyhow::ensure!(n > 0, "{}", tr!("这张图没有帧", "This image has no frames"));
    let (cw, ch) = image.frames.iter().fold((0u32, 0u32), |(w, h), f| {
        (w.max(f.canvas_width.max(f.offset_x.saturating_add(f.width))), h.max(f.canvas_height.max(f.offset_y.saturating_add(f.height))))
    });
    let placed = u64::from(cw) * u64::from(ch) * 4 * n as u64 <= PLACED_BUDGET;
    let mut single_rgba: Option<Vec<u8>> = None;
    let frames: Vec<picture::Frame> = if n == 1 {
        task.check()?;
        let f = &image.frames[0];
        let rgba = image.decode(0)?;
        let frame = if !placed {
            single_rgba = Some(rgba.clone());
            picture::Frame { width: f.width, height: f.height, pixels: rgba }
        } else {
            let mut out = picture::Frame::new(cw.max(1), ch.max(1));
            out.blend(&rgba, f.width, f.height, i64::from(f.offset_x), i64::from(f.offset_y));
            single_rgba = Some(rgba);
            out
        };
        vec![frame]
    } else {
        image
            .frames
            .par_iter()
            .enumerate()
            .map(|(i, f)| {
                task.check()?;
                let rgba = image.decode(i)?;
                if !placed {
                    return Ok(picture::Frame { width: f.width, height: f.height, pixels: rgba });
                }
                let mut out = picture::Frame::new(cw.max(1), ch.max(1));
                out.blend(&rgba, f.width, f.height, i64::from(f.offset_x), i64::from(f.offset_y));
                Ok(out)
            })
            .collect::<Result<_>>()?
    };
    let mut extra = vec![format!("{cw}×{ch}")];
    let mut notes = Vec::new();
    if !placed {
        notes.push(tr!(
            format!("{n} 帧 × 画布 {cw}×{ch} 太占内存，各帧按自己的尺寸显示，不按画布摆放"),
            format!(
                "{n} {} × a {cw}×{ch} canvas would use too much memory; each frame is shown at its own size, not placed on the canvas",
                vnab_core::log::noun(n, "frames")
            )
        ));
    }
    if n > 1 {
        extra.push(crate::many(n, "帧", "frames"));
        let ids: Vec<String> = image.frames.iter().map(|f| f.id.to_string()).collect();
        notes.push(trf!("帧 ID 按文件顺序：{}", "Frame IDs in file order: {}", ids.join(tr!("，", ", "))));
    }
    if let Some(f0) = image.frames.first()
        && ((f0.width, f0.height) != (cw, ch) || f0.offset_x != 0 || f0.offset_y != 0 || f0.origin_x != 0 || f0.origin_y != 0)
    {
        notes.push(trf!(
            "第一帧 {}×{}，在画布中的位置 ({}, {})，原点 ({}, {})",
            "First frame {}×{} at ({}, {}) on the canvas, origin ({}, {})",
            f0.width,
            f0.height,
            f0.offset_x,
            f0.offset_y,
            f0.origin_x,
            f0.origin_y
        ));
    }
    let mut inspect = image.inspect();
    // 同名 .anm 是这张图的播放程序：按帧 ID 找到帧下标（解析与展开时间轴各只做一次，预览和检视共用）。
    let ids: Vec<u32> = image.frames.iter().map(|f| f.id).collect();
    let anm_raw = sibling(loc, "anm");
    let mut parsed_anm: Option<(crate::anm::Anm, Option<crate::anm::Timeline>)> = None;
    let timeline = match &anm_raw {
        Ok(Some(a)) => match crate::anm::Anm::parse(a) {
            Ok(anm) => match anm.timeline() {
                Ok(anm_tl) => {
                    let tl = match kinds::anm_timeline_from(&anm_tl, &ids) {
                        Ok(t) => t,
                        Err(e) => {
                            notes.push(trf!("同名 .anm 无法播放：{e:#}", "The matching .anm cannot be played: {e:#}"));
                            None
                        }
                    };
                    parsed_anm = Some((anm, Some(anm_tl)));
                    tl
                }
                Err(e) => {
                    notes.push(trf!("同名 .anm 无法播放：{e:#}", "The matching .anm cannot be played: {e:#}"));
                    parsed_anm = Some((anm, None));
                    None
                }
            },
            Err(e) => {
                notes.push(trf!("同名 .anm 无法播放：{e:#}", "The matching .anm cannot be played: {e:#}"));
                None
            }
        },
        Ok(None) => None,
        Err(e) => {
            notes.push(trf!("同名 .anm 无法播放：{e:#}", "The matching .anm cannot be played: {e:#}"));
            None
        }
    };
    if let Some((anm, anm_tl)) = parsed_anm {
        let mut asec = MetaSection::new("animation", tr!("同名动画脚本 (.anm)", "Matching Animation Script (.anm)"));
        asec.push(tr!("指令数", "Commands"), anm.commands.len().to_string());
        if let Some(t) = &timeline {
            let secs = t.total_ticks() as f32 / TICKS_PER_SECOND;
            let mode = if t.loop_from < t.steps.len() { tr!("循环", "loops") } else { tr!("播完停住", "plays once") };
            asec.push(tr!("展开步数", "Expanded steps"), format!("{} ({secs:.2} s, {mode})", t.steps.len()));
        }
        let has_alpha = anm.commands.iter().any(|c| c.op == 12) || anm_tl.as_ref().is_some_and(|tl| tl.steps.iter().any(|s| s.alpha != 255));
        let has_pos = anm.commands.iter().any(|c| c.op == 14) || anm_tl.as_ref().is_some_and(|tl| tl.steps.iter().any(|s| s.pos != [0, 0]));
        let has_random = anm.commands.iter().any(|c| match c.op {
            0 => c.params[1] != c.params[2] || c.params[1].kind == 1 || c.params[2].kind == 1,
            1 => c.params[1] != c.params[2],
            15 => c.params[0] != c.params[1] || c.params[0].kind == 1 || c.params[1].kind == 1,
            _ => false,
        });
        if has_alpha {
            let alphas: Vec<u8> = anm_tl
                .as_ref()
                .map(|tl| {
                    let mut v: Vec<u8> = tl.steps.iter().map(|s| s.alpha).collect();
                    v.sort_unstable();
                    v.dedup();
                    v
                })
                .unwrap_or_default();
            let detail = if alphas.is_empty() {
                tr!("预览不应用逐帧不透明度动画", "Preview does not apply per-step alpha blending").to_owned()
            } else {
                let s = alphas.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
                trf!("不透明度取值：[{s}]（预览不应用逐帧不透明度动画）", "Alpha values: [{s}] (preview does not apply per-step alpha)")
            };
            asec.push_detail(tr!("不透明度动画 (blend)", "Alpha animation (blend)"), tr!("包含", "Present"), detail);
        }
        if has_pos {
            asec.push_detail(
                tr!("位移偏移 (pos)", "Position offset (pos)"),
                tr!("包含", "Present"),
                tr!("预览不应用逐帧位置偏移", "Preview does not apply per-step position offsets"),
            );
        }
        if has_random {
            asec.push_detail(
                tr!("随机时长 / 分支", "Random durations / ranges"),
                tr!("包含", "Present"),
                tr!("预览按随机区间下限展开单条路径", "Preview expands using lower bounds of random ranges"),
            );
        }
        if anm.unknown_04 != 0 {
            asec.push_warn("unknown_04", format!("0x{:08X} ({})", anm.unknown_04, anm.unknown_04), None);
        }
        if anm.unknown_0c.iter().any(|&b| b != 0) {
            asec.push_warn("unknown_0c", hex_preview(&anm.unknown_0c, 20), None);
        }
        inspect.push_section(asec);
    }
    if let Some(t) = &timeline {
        let secs = t.total_ticks() as f32 / TICKS_PER_SECOND;
        let mode = if t.loop_from < t.steps.len() { tr!("循环", "loops") } else { tr!("播完停住", "plays once") };
        notes.push(trf!("同名 .anm：{}，{secs:.2} 秒，{mode}", "Matching .anm: {}, {secs:.2} s, {mode}", crate::many(t.steps.len(), "步", "steps")));
    }
    Ok(HgPreview { format: image.version.magic(), compress: hg_compression(image), extra, notes, frames, single_rgba, timeline, inspect })
}

/// 按扩展名认出的影片（不读内容）。
fn is_video_name(name: &str) -> bool {
    matches!(crate::game::ext_of(name).as_str(), "mpg" | "mpeg" | "m1v" | "wmv" | "avi" | "mp4" | "m4v" | "mkv" | "webm" | "ogv" | "mov" | "flv")
}

/// 影片的来源：散文件直接读；明文封包里的成员是文件里的一段；加密封包里的边读边解密。
fn movie_source(loc: &Loc) -> Result<(MovieSource, u64)> {
    match loc {
        Loc::Path(p) => Ok((MovieSource::File(p.clone()), std::fs::metadata(p).map_or(0, |m| m.len()))),
        Loc::Engine(_) => {
            let Some(CsLoc::Entry { arc, index }) = loc.engine::<CsLoc>() else { anyhow::bail!("{}", tr!("这是目录", "This is a folder")) };
            let e = arc.archive.entries.get(*index).ok_or_else(|| anyhow::anyhow!("member {index}"))?;
            let len = u64::from(e.size);
            if arc.archive.seed.is_none() {
                return Ok((MovieSource::Range { path: arc.path.clone(), offset: e.offset, len }, len));
            }
            let (arc, index) = (arc.clone(), *index);
            let open: vnab_core::browse::MovieOpener =
                Arc::new(move || -> Result<Box<dyn vnab_core::browse::MovieStream>> { Ok(Box::new(MemberStream { arc: arc.clone(), index, pos: 0 })) });
            Ok((MovieSource::Open(open), len))
        }
    }
}

/// 影片：探出尺寸、帧率、时长、有没有声音与完整流元数据；探不出时只显示说明和原因。
fn video_content(loc: &Loc, name: String, mut notes: Vec<String>) -> Result<Content> {
    let (src, len) = movie_source(loc)?;
    if let Some(CsLoc::Entry { arc, index }) = loc.engine::<CsLoc>()
        && let Some(e) = arc.archive.entries.get(*index)
    {
        notes.push(prop(tr!("封包", "Archive"), arc.name()));
        notes.push(prop(tr!("偏移", "Offset"), format!("0x{:X}", e.offset)));
    }
    let probe = vnab_core::media::probe_video(&src);
    let format = video_format(&name);
    let crypt = crypt_of(loc);
    match probe {
        Ok(i) => {
            let secs = i.seconds;
            let audio = if i.has_audio { tr!("有声音", "with audio") } else { tr!("无声音", "no audio") };
            let extra =
                [format!("{}×{}", i.width, i.height), format!("{:.2} fps", i.fps), format!("{}:{:04.1}", (secs / 60.0) as u32, secs % 60.0), audio.to_owned()];
            let inspect = i.detail.as_ref().map(|d| d.to_inspect(i.width, i.height, i.fps, i.seconds)).filter(|r| !r.is_empty()).map(Box::new);
            Ok(Content {
                key: loc.cache_key(),
                name,
                bytes: Arc::new(Vec::new()),
                info: info_line(format, "", &crypt, "", Some(len), &extra),
                notes,
                body: Body::Video(src),
                edit: None,
                merged: None,
                diff: None,
                inspect,
            })
        }
        Err(e) => {
            let why = trf!("无法解码：{e:#}", "cannot decode: {e:#}");
            Ok(Content {
                key: loc.cache_key(),
                name,
                bytes: Arc::new(Vec::new()),
                info: info_line(format, "", &crypt, "", Some(len), &[why]),
                notes,
                body: Body::Info(Vec::new()),
                edit: None,
                merged: None,
                diff: None,
                inspect: None,
            })
        }
    }
}

/// 影片的容器（按扩展名，引擎也是按扩展名交给播放器的）。
fn video_format(name: &str) -> &'static str {
    match crate::game::ext_of(name).as_str() {
        "mpg" | "mpeg" => "MPEG-PS",
        "m1v" => tr!("MPEG-1 视频流", "MPEG-1 video stream"),
        "wmv" => "WMV (ASF)",
        "avi" => "AVI",
        "mp4" | "m4v" => "MP4",
        "mkv" => "Matroska",
        "webm" => "WebM",
        "ogv" => "Ogg",
        "mov" => "QuickTime",
        "flv" => "FLV",
        _ => tr!("影片", "Video"),
    }
}

/// 补齐差分：`name` 是分槽命名的单帧图层（`ci02_0000000002.hg3`）时，按同组的槽位取默认选法（每槽第一个），
/// 把这一槽换成它，从底到顶叠成完整的图。复用已解析的 `image` 与第 0 帧 RGBA，不重复解析解码。
fn complete_diff(loc: &Loc, name: &str, image: &crate::hg::Image, own_rgba: &[u8]) -> Option<(picture::Frame, Vec<String>)> {
    let (prefix, slot, choice) = crate::stand::layer_name(name)?;
    if image.frames.len() != 1 {
        return None;
    }
    let head = format!("{prefix}_").to_ascii_lowercase();
    let prefix_matches = |s: &str| s.len() >= head.len() && s.is_char_boundary(head.len()) && s[..head.len()].eq_ignore_ascii_case(&head);
    let names: Vec<String> = match loc {
        Loc::Engine(_) => match loc.engine::<CsLoc>()? {
            CsLoc::Entry { arc, .. } => arc.archive.entries.iter().filter(|e| prefix_matches(&e.name)).map(|e| e.name.clone()).collect(),
            _ => return None,
        },
        Loc::Path(p) => std::fs::read_dir(p.parent()?)
            .ok()?
            .flatten()
            .filter_map(|e| {
                let s = e.file_name().to_string_lossy().into_owned();
                prefix_matches(&s).then_some(s)
            })
            .collect(),
    };
    let group = crate::stand::groups(names.iter().map(String::as_str)).into_iter().find(|g| g.name.eq_ignore_ascii_case(prefix))?;
    if group.slots.len() < 2 {
        return None;
    }
    let mut picks = group.defaults();
    let k = group.slots.iter().position(|s| s.index == slot)?;
    *picks.get_mut(k)? = Some(choice);
    let layers: Vec<String> = group.members(&picks).ok()?.into_iter().map(str::to_owned).collect();
    // 每层第一帧按自己的偏移摆到画布上，画布取最大的。
    let mut decoded: Vec<(std::borrow::Cow<'_, [u8]>, crate::hg::Frame)> = Vec::new();
    for l in &layers {
        if l.eq_ignore_ascii_case(name) {
            decoded.push((std::borrow::Cow::Borrowed(own_rgba), image.frames.first()?.clone()));
        } else {
            let bytes = neighbour(loc, l).ok()??;
            let img = crate::hg::Image::parse(&bytes).ok()?;
            let f = img.frames.first()?.clone();
            decoded.push((std::borrow::Cow::Owned(img.decode(0).ok()?), f));
        }
    }
    let (w, h) = decoded.iter().fold((1u32, 1u32), |(w, h), (_, f)| {
        (w.max(f.canvas_width.max(f.offset_x.saturating_add(f.width))), h.max(f.canvas_height.max(f.offset_y.saturating_add(f.height))))
    });
    if u64::from(w) * u64::from(h) > 64 << 20 {
        return None;
    }
    let mut out = picture::Frame::new(w, h);
    for (rgba, f) in &decoded {
        out.blend(rgba, f.width, f.height, i64::from(f.offset_x), i64::from(f.offset_y));
    }
    Some((out, layers))
}

/// 这一项写成命令行的输入：游戏目录里的封包成员是 `封包/成员`，游戏目录内非工作目录的散文件是完整路径。
pub fn cli_input(loc: &Loc, game: &Path, work: &Path) -> Option<String> {
    match loc {
        Loc::Path(p) if p.is_file() && p.starts_with(game) && !p.starts_with(work) => Some(p.display().to_string()),
        Loc::Path(_) => None,
        Loc::Engine(_) => {
            let c = loc.engine::<CsLoc>()?;
            let arc = c.arc();
            // 游戏目录以外的封包（如 archive\out 里的）写完整路径。
            let int = if arc.path.parent() == Some(game) { arc.name() } else { arc.path.display().to_string() };
            Some(format!("{int}/{}", c.member()?))
        }
    }
}

/// 可编辑资源的命令行输入：除游戏目录内资源外，也允许外部存档（如 `%APPDATA%` / `%ProgramData%` 下的 `.dat`，不在工作目录内）。
fn cli_input_for(loc: &Loc, kind: Kind, game: &Path, work: &Path) -> Option<String> {
    if kind == Kind::Save
        && let Loc::Path(p) = loc
        && p.is_file()
        && !p.starts_with(work)
    {
        return Some(p.display().to_string());
    }
    cli_input(loc, game, work)
}

/// 渲染存档 TOML（默认不猜测未声明的记录形态；如需按作品结构拆解，用命令行 `save export --text/--vars/--nested`）。
pub(super) fn render_save_toml(
    save: &crate::save::Save, name: &str, read: crate::text::Read, flags: &[crate::vpath::Flags], _settings: &vnab_core::browse::EngineSettings,
) -> Result<(String, crate::text::Codepage)> {
    let shapes = crate::save::Shapes::default();
    let cp = match read {
        crate::text::Read::Given(cp) => cp,
        crate::text::Read::Auto(_) => crate::text::ENGINE,
    };
    Ok((save.to_toml(name, cp, flags, &shapes)?, cp))
}

/// 读出并识别。`root` 是所属游戏目录，`work` 是它的工作目录；`merged` 为 `Some` 时复用已建好的合并视图。
pub fn load(
    loc: &Loc, root: &Path, work: &Path, enc: Encodings, settings: &vnab_core::browse::EngineSettings, merged: Option<&Arc<crate::merged::Merged>>, task: &Task,
) -> Result<Content> {
    let name = file_name(loc);
    // 影片：不整份读进来，FFmpeg 边读边解（这里只探出尺寸、时长，播放时再打开）。
    if is_video_name(&name) {
        return video_content(loc, name, Vec::new());
    }
    task.check()?;
    // Content::bytes 始终保持原成员字节；HG 预览时如 pic\new 有汉化图则解码展示汉化图（属性里注明）。
    let localized = if crate::cmd::PIC_EXTS.contains(&crate::game::ext_of(&name).as_str()) {
        crate::picwork::localized(work, pic_key(loc, root, work).as_ref())?
    } else {
        None
    };
    let shown_new = localized.is_some();
    let bytes = Arc::new(loc.read()?);
    let b = bytes.as_slice();
    let shown = localized.as_deref().unwrap_or(b);
    let mk = |info: String, body: Body| Content {
        key: loc.cache_key(),
        name: name.clone(),
        bytes: bytes.clone(),
        info,
        notes: Vec::new(),
        body,
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    };

    // 没有签名的 SET、CG 鉴赏表看脚本里写的位置；算不出来时只看签名，把原因写在说明里。
    if name.to_ascii_lowercase().ends_with("charlist.cl") && b.starts_with(b"#_TOP_") {
        let cp = enc.read.unwrap_or(crate::text::ENGINE);
        let list = crate::charlist3::CharList::parse(b, cp)?;
        let source = crate::text::decode(b, cp);
        let mut rows = Vec::new();
        for section in &list.sections {
            for (n, row) in section.rows.iter().enumerate() {
                rows.push((0, vec![section.resource.clone(), (n + 1).to_string(), row.picks.join(","), row.next.clone().unwrap_or_default()]));
            }
        }
        let table = vnab_core::browse::Table::grid(
            vec![tr!("资源", "Resource").into(), tr!("序号", "Index").into(), tr!("状态", "State").into(), tr!("后续资源", "Next resource").into()],
            rows,
        );
        let roots = list.roots.iter().filter(|r| list.section(r).is_some()).count();
        return Ok(mk(format!("CHTABLE3 · {roots} / {}", list.sections.len()), Body::text(source.lines().map(str::to_owned).collect(), Some(table))));
    }
    let mut notes: Vec<String> = Vec::new();
    let kind = match kinds::detect(&name, shown) {
        Kind::Other => {
            let det = match merged {
                Some(m) => crate::tables::Detector::of_game_with_merged(root, m),
                None => crate::tables::Detector::of_game(root),
            };
            match (det, super::vfs::vpath_table(root)) {
                (Ok(d), Ok(table)) => {
                    let int = match loc {
                        Loc::Engine(_) => loc.engine::<CsLoc>().map(|c| c.arc().name()),
                        Loc::Path(_) => super::vfs::vpath_of(loc, root, &table).and_then(|v| table.find(v.split(':').next()?).map(|c| c.int.clone())),
                    };
                    let member = loc.engine::<CsLoc>().and_then(|c| c.member().map(str::to_owned)).unwrap_or_else(|| name.clone());
                    d.kind(int.as_deref(), &member, b)
                }
                (Err(e), _) | (_, Err(e)) => {
                    notes.push(trf!(
                        "脚本里写的表格位置无法读取，没有签名的表无法识别：{e:#}",
                        "The table locations in the scripts cannot be read, so tables without a signature are not recognized: {e:#}"
                    ));
                    Kind::Other
                }
            }
        }
        k => k,
    };
    let crypt = crypt_of(loc);
    let sound = |a: &vnab_core::browse::Audio| {
        let secs = a.seconds();
        vec![format!("{} Hz", a.rate), trf!("{} 声道", "{} ch", a.channels.len()), format!("{}:{:04.1}", (secs / 60.0) as u32, secs % 60.0)]
    };
    match kind {
        Kind::Psz => {
            use vnab_psb::emote;

            let psb = crate::psb::parse(b)?;
            if let Some(secret) = psb.crypt {
                notes.push(trf!(
                    "PSB xorshift128：密钥 0x{:08X}，文件头={}，正文={}",
                    "PSB xorshift128: key 0x{:08X}, header={}, body={}",
                    secret.key,
                    secret.header,
                    secret.body
                ));
            }
            let (source, tree, _) = psb.to_text_tree_and_lines(20_000, &[]);
            let structure =
                Body::text_with_tree(lines(&source), None, (!tree.nodes.is_empty()).then_some(tree)).with_syntax(vnab_core::browse::TextSyntax::ValueTree);
            let info = info_line(
                kinds::describe(kind, b),
                &format!("PSB v{}", psb.version),
                &crypt,
                "zlib（PSZ）",
                Some(b.len() as u64),
                &[crate::many(psb.resources.len() + psb.extras.len(), "个资源", "resources")],
            );
            if emote::is_motion(&psb) {
                let psb = Arc::new(psb);
                match emote::Model::open(&psb) {
                    Ok(model) => {
                        let package = emote::Package { psb, model };
                        notes.extend(emote::describe(&package.model));
                        let mut result = match package.model.plays().first() {
                            Some((_, play)) => match package.still(play, 1024, task) {
                                Ok(image) => {
                                    let mut content = mk(
                                        info.clone(),
                                        Body::Image(vec![Frame { width: image.width, height: image.height, channels: 4, pixels: image.rgba, delay_ms: 0 }]),
                                    );
                                    content.merged = Some(Box::new(vnab_core::browse::Merged { info: info.clone(), notes: Vec::new(), body: structure }));
                                    content
                                }
                                Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
                                Err(e) => {
                                    notes.push(trf!("默认姿势暂时画不出：{e:#}", "Cannot render the default pose: {e:#}"));
                                    mk(info, structure)
                                }
                            },
                            None => mk(info, structure),
                        };
                        result.notes = notes;
                        result.merge_inspect(emote::inspect(&package.model));
                        return Ok(result);
                    }
                    Err(e) => notes
                        .push(trf!("动作模型未能解析，仍可查看 PSB 结构：{e:#}", "Motion model could not be parsed; the PSB structure is available: {e:#}")),
                }
            }
            return Ok(Content { notes, ..mk(info, structure) });
        }
        Kind::Tag => {
            let markers = crate::tag::parse(b)?;
            let lines: Vec<String> = markers
                .iter()
                .enumerate()
                .map(|(i, m)| format!("{i:03}  {:<12}  {}  ({:.3} s)", m.label, m.position, f64::from(m.position) / 1000.0))
                .collect();
            let rows: Vec<Row> = markers
                .iter()
                .enumerate()
                .map(|(i, m)| Row {
                    pos: i.to_string(),
                    label: m.label.clone(),
                    op: m.position.to_string(),
                    args: format!("{:.3} s", f64::from(m.position) / 1000.0),
                    comment: String::new(),
                    line: i,
                    cells: Vec::new(),
                })
                .collect();
            notes.push(
                tr!(
                    "每条记录含 20 字节标签与 32 位位置值；秒数按毫秒推算，原始数值同时保留",
                    "Each record has a 20-byte label and a 32-bit position; seconds are inferred as milliseconds, and the raw value is retained"
                )
                .to_owned(),
            );
            let info = info_line(kinds::describe(kind, b), "", &crypt, "", Some(b.len() as u64), &[crate::many(markers.len(), "个标记", "markers")]);
            return Ok(Content { notes, ..mk(info, Body::text(lines, Some(Table::new(TableKind::Script, rows)))) });
        }
        Kind::Lpb => {
            let lip = crate::lip::Lip::parse(b)?;
            let (lines, table) = lip.table();
            let stem = name.rsplit_once('.').map_or(name.as_str(), |(stem, _)| stem);
            notes.push(trf!("配对语音：{stem}.ogg", "Matching voice: {stem}.ogg"));
            notes.push(trf!("时间基准字段 {}；参考值 {}", "Time-base field {}; reference value {}", lip.time_base, lip.reference));
            notes.push(tr!("P0–P5 为文件中的六个浮点参数，保留原编号", "P0–P5 are the six floating-point parameters, in file order").into());
            let info = info_line(
                kinds::describe(kind, b),
                "u32 + u32 + 6×f32 LE",
                &crypt,
                "",
                Some(b.len() as u64),
                &[crate::many(lip.records.len(), "条记录", "records")],
            );
            return Ok(Content { notes, ..mk(info, Body::text(lines, Some(table))) });
        }
        Kind::Lv => {
            anyhow::ensure!(b.len().is_multiple_of(4), "{}", tr!("LV 浮点序列长度不是 4 的倍数", "LV float sequence length is not a multiple of four"));
            let values: Vec<f32> = b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().expect("four bytes"))).collect();
            anyhow::ensure!(values.iter().all(|v| v.is_finite()), "{}", tr!("LV 曲线含无效浮点值", "LV curve contains an invalid float"));
            let mut lines = Vec::with_capacity(values.len());
            let mut rows = Vec::with_capacity(values.len());
            for (i, value) in values.iter().enumerate() {
                let seconds = i as f64 / 60.0;
                lines.push(format!("{i:04}  {seconds:7.3} s  {value:.5}"));
                rows.push(Row {
                    pos: i.to_string(),
                    label: format!("{seconds:.3} s"),
                    op: format!("{value:.5}"),
                    args: String::new(),
                    comment: String::new(),
                    line: i,
                    cells: Vec::new(),
                });
            }
            notes.push(
                tr!(
                    "与同名 OGG 配对的语音口型/强度采样；样本约每秒 60 个，不是音频流",
                    "Voice lip-sync/intensity samples paired with the matching OGG, about 60 per second; not audio"
                )
                .to_owned(),
            );
            let info = info_line(kinds::describe(kind, b), "f32 LE", &crypt, "", Some(b.len() as u64), &[crate::many(values.len(), "个采样", "samples")]);
            return Ok(Content { notes, ..mk(info, Body::text(lines, Some(Table::new(TableKind::Script, rows)))) });
        }
        Kind::Ogg | Kind::Wav => {
            let (mut a, format, mut inspect) = vnab_core::media::decode_audio_inspect(b)?;
            let info = if kind == Kind::Wav {
                // 解码器给的格式说明（`PCM 16 位` 之类）是编码，容器是 RIFF WAVE。
                info_line("RIFF WAVE", &format, &crypt, "", Some(b.len() as u64), &sound(&a))
            } else {
                // 保留真实解码格式（如 OGG Vorbis / OGG Opus），不硬编码 Vorbis。
                info_line(&format, "", &crypt, "", Some(b.len() as u64), &sound(&a))
            };
            // bgm 的 LoopPoint.txt：`"BGM01.ogg"<空白>起点 终点`（采样数，OGG 与 WAV 均可关联），播到终点跳回起点。
            let points = neighbour(loc, "LoopPoint.txt")?.and_then(|t| loop_point(&crate::text::decode(&t, crate::text::ENGINE), &name));
            let at = |s: u64| s as f64 / f64::from(a.rate.max(1));
            if let Some((from, to)) = points {
                notes.push(trf!(
                    "循环点 {:.2} 秒 → {:.2} 秒，采样 {from} → {to}，播到后者跳回前者 — 依据：LoopPoint.txt",
                    "Loop points {:.2} s → {:.2} s, samples {from} → {to}; playback jumps back from the second to the first — based on: LoopPoint.txt",
                    at(from),
                    at(to)
                ));
                a.loop_range = Some((from, to));
                let rep = inspect.get_or_insert_with(InspectReport::default);
                let mut lsec = MetaSection::new("loops", tr!("循环与 Cue 标记", "Loops & Cue Markers"));
                lsec.push("LoopPoint.txt", format!("{from}..{to} ({:.3} s – {:.3} s)", at(from), at(to)));
                rep.push_section(lsec);
                rep.markers.push(TimelineMarker {
                    label: tr!("LoopPoint.txt 循环", "LoopPoint.txt Loop").to_owned(),
                    start_sec: at(from),
                    end_sec: Some(at(to)),
                    start_sample: Some(from),
                    end_sample: Some(to),
                    kind: MarkerKind::Loop,
                });
            } else if let Some((from, to)) = a.loop_range {
                let rep = inspect.get_or_insert_with(InspectReport::default);
                if !rep.markers.iter().any(|m| m.kind == MarkerKind::Loop) {
                    rep.markers.push(TimelineMarker {
                        label: tr!("循环区间", "Loop Range").to_owned(),
                        start_sec: at(from),
                        end_sec: Some(at(to)),
                        start_sample: Some(from),
                        end_sample: Some(to),
                        kind: MarkerKind::Loop,
                    });
                }
            }
            return Ok(Content { notes, inspect: inspect.filter(|r| !r.is_empty()).map(Box::new), ..mk(info, Body::Audio(Arc::new(a))) });
        }
        Kind::Png => {
            let (pixels, width, height) = crate::hg::png_decode(shown)?;
            let info = info_line("PNG", "", &crypt, "", Some(shown.len() as u64), &[format!("{width}×{height}")]);
            let mut c = mk(info, Body::Image(vec![Frame { width, height, channels: 4, pixels, delay_ms: 0 }]));
            c.inspect = vnab_core::media::inspect_media(&name, shown).map(Box::new);
            if shown_new {
                c.notes.insert(0, vnab_core::workplace::localized_note());
            }
            return Ok(c);
        }
        Kind::Hg => {
            // 单次解析并解码 HG，再复用到拼合差分，不重复解码第 0 帧。
            let image = crate::hg::Image::parse(shown)?;
            let hg = hg_content(loc, &image, task)?;
            let merged = hg.single_rgba.as_deref().and_then(|own| complete_diff(loc, &name, &image, own)).map(|(frame, layers)| {
                let extra = [
                    format!("{}×{}", frame.width, frame.height),
                    tr!(format!("拼合差分 {} 层", layers.len()), format!("diff merged from {} {}", layers.len(), vnab_core::log::noun(layers.len(), "layers"))),
                ];
                let info = info_line(hg.format, "", &crypt, &hg.compress, Some(shown.len() as u64), &extra);
                let notes = vec![trf!("拼合差分（自下而上）\t{}", "Merged diff (bottom to top)\t{}", layers.join(" + "))];
                Box::new(vnab_core::browse::Merged { info, notes, body: Body::Image(vec![to_core(frame, 0)]) })
            });
            let info = info_line(hg.format, "", &crypt, &hg.compress, Some(shown.len() as u64), &hg.extra);
            let mut notes = hg.notes;
            if shown_new {
                notes.insert(0, vnab_core::workplace::localized_note());
            }
            let frames: Vec<Frame> = hg.frames.into_iter().map(|f| to_core(f, 0)).collect();
            // 同名 .anm 是这张图的播放程序：按步显示哪一帧（或什么都不显示）、停多少拍，循环与否照程序。
            let body = match &hg.timeline {
                Some(t) => {
                    if t.loop_from > 0 && t.loops() {
                        notes.push(tr!(
                            format!("程序从第 {} 步起循环 — 前 {} 步是只放一次的引子，预览里整段循环", t.loop_from + 1, t.loop_from),
                            format!(
                                "The program loops from step {} — the first {} {} {} an intro played once; the preview loops the whole sequence",
                                t.loop_from + 1,
                                t.loop_from,
                                vnab_core::log::noun(t.loop_from, "steps"),
                                vnab_core::log::verb(t.loop_from, "is", "are")
                            )
                        ));
                    }
                    Body::Animation { anim: t.to_animation(frames.len()), frames }
                }
                None => Body::Image(frames),
            };
            return Ok(Content { notes, merged, inspect: Some(Box::new(hg.inspect)), ..mk(info, body) });
        }
        Kind::Mpeg => return video_content(loc, name, notes),
        _ => {}
    }
    if kinds::has_text(kind) {
        // 修改后的文本存进工作稿，和命令行回读的位置相同（`<类>\wk\<封包>\<成员>.<txt|toml>`），回编结果回封到 archive\out（存档写 save\out）。
        let edit = cli_input_for(loc, kind, root, work).map(|input| Edit {
            saved: kinds::text_dir(kind).wk().under(work).join(group_dir(loc, root)).join(format!("{name}.{}", kinds::text_ext(kind))),
            kind: format!("{EDIT_RESOURCE}{input}"),
            game: Some(root.to_path_buf()),
        });
        let parsed_save = (kind == Kind::Save).then(|| crate::save::Save::parse(b));
        let add_save_notes = |notes: &mut Vec<String>, save: Option<&crate::save::Save>| {
            if let Some(s) = save {
                if let Loc::Path(p) = loc
                    && let Ok(t) = std::fs::metadata(p).and_then(|m| m.modified())
                {
                    let secs = t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    notes.push(trf!("存档时间 {} UTC — 文件修改时间", "Saved at {} UTC — file modification time", utc(secs)));
                }
                notes.push(trf!("标签 0x{:X}，{}", "tag 0x{:X}, {}", s.tag, crate::many(s.records.len(), "条记录", "records")));
            }
        };
        // 工作稿已存在时直接读取并展示工作稿，绝不用原二进制重生成覆盖已有 wk。
        if let Some(e) = &edit
            && e.saved.is_file()
        {
            let raw_wk = crate::fsx::read_text(&e.saved)?;
            let wk = raw_wk.strip_prefix('\u{FEFF}').unwrap_or(&raw_wk);
            let encoding = if kind == Kind::Cstl {
                "UTF-8"
            } else if kinds::has_strings(kind) {
                kinds::declared(kind, wk).ok().map(crate::text::Codepage::name).unwrap_or("")
            } else {
                ""
            };
            let info = info_line(kinds::describe(kind, b), encoding, &crypt, kinds::compression(kind, b), Some(b.len() as u64), &[]);
            notes.insert(
                0,
                vnab_core::browse::prop(tr!("显示", "Shown"), trf!("工作稿（{}）", "working copy ({})", vnab_core::log::path(&e.saved, &[work, root]))),
            );
            add_save_notes(&mut notes, parsed_save.as_ref().and_then(|r| r.as_ref().ok()));
            let body = text_body(kind, wk);
            return Ok(Content { edit, notes, ..mk(info, body) });
        }
        // 名字用引擎的虚拟路径（`kcs:main`）；不在游戏类别里的成员带上封包名（`kcs.int/main.kcs`）。
        // KCS 按它认宿主函数表；存档按游戏 startup.xml 的 <flag> 认变量区。
        let table = super::vfs::vpath_table(root)?;
        let vpath = super::vfs::vpath_of(loc, root, &table);
        let arc_name = loc.engine::<CsLoc>().map(|c| c.arc().name());
        let qualified = match (&vpath, &arc_name) {
            (Some(v), _) => v.clone(),
            (None, Some(a)) => format!("{a}/{name}"),
            _ => name.clone(),
        };
        let save_ok = match parsed_save {
            Some(r) => Some(r?),
            None => None,
        };
        let rendered = if let Some(save) = save_ok.as_ref() {
            Some(render_save_toml(save, &qualified, crate::text::Read::of(enc.read_for(kind), Some(root)), &table.flags, settings)?)
        } else {
            kinds::to_text_with(kind, &qualified, b, crate::text::Read::of(enc.read_for(kind), Some(root)), &table)?
        };
        if let Some((text, cp)) = rendered {
            // 剧本：命令写到的资源在这个游戏里是哪个，另起一行 `; @resource` 注释（回编时跳过）。
            let text = if kind == Kind::Cst {
                let catalog_res = match merged {
                    Some(m) => Ok(crate::game::resource_catalog_with_merged(root, m)),
                    None => crate::game::resource_catalog(root),
                };
                match catalog_res {
                    Ok(catalog) if !catalog.is_empty() => crate::resnotes::annotate_cst(&text, &catalog),
                    Ok(_) => text,
                    Err(e) => {
                        notes.push(trf!("资源出处注不了：{e:#}", "Resource notes are unavailable: {e:#}"));
                        text
                    }
                }
            } else {
                text
            };
            if let Some(t) = crate::text::undecodable_export(&text, cp) {
                notes.push(trf!(
                    "有不是 {} 的字节 {t} — 写回时会报错，在设置里指定读取编码重新打开",
                    "Bytes {t} are not {} — writing back refuses them; set the read encoding and open it again",
                    cp.name()
                ));
            }
            // 有字符串的写出用的编码；压缩照格式（CST 的压缩长度为 0 时是不压缩的）。
            let encoding = if kind == Kind::Cstl || kinds::has_strings(kind) { cp.name() } else { "" };
            let info = info_line(kinds::describe(kind, b), encoding, &crypt, kinds::compression(kind, b), Some(b.len() as u64), &[]);
            let body = text_body(kind, &text);
            add_save_notes(&mut notes, save_ok.as_ref());
            return Ok(Content { edit, notes, ..mk(info, body) });
        }
    }
    if let Some((text, e)) = as_text(b, enc.read)? {
        // 游戏目录（及封包）里的文件只读；工作目录里的 UTF-8 文本可以原地保存。
        let edit = match loc {
            Loc::Path(p) if p.starts_with(work) && e == "UTF-8" => Some(Edit { saved: p.clone(), kind: EDIT_FILE.to_owned(), game: Some(root.to_path_buf()) }),
            _ => None,
        };
        let lower = name.to_lowercase();
        let body = if lower.ends_with(".toml") {
            let (body, err) = kv_body(&text, '#');
            if let Some(e) = err {
                notes.push(e);
            }
            body
        } else if lower.ends_with(".ini") || lower.ends_with(".cfg") {
            kv_body(&text, ';').0
        } else if text.lines().any(|l| l.starts_with('◇')) {
            let lines = lines(&text);
            let table = Table::new(TableKind::Message, message_rows(&lines));
            Body::text(lines, Some(table))
        } else {
            Body::text(lines(&text), None)
        };
        return Ok(Content { edit, notes, ..mk(info_line(tr!("文本", "Text"), e, &crypt, "", Some(b.len() as u64), &[]), body) });
    }
    let info = info_line(tr!("二进制", "Binary"), "", &crypt, "", Some(b.len() as u64), &[tr!("显示前 64 KB 的十六进制", "hex of the first 64 KB").to_owned()]);
    Ok(Content { notes, ..mk(info, Body::text(hex_dump(&b[..b.len().min(64 << 10)]), None)) })
}

/// 可编辑文本（原二进制导出或已有工作稿）的展示体（表格 / 树 / 键值）。
fn text_body(kind: Kind, text: &str) -> Body {
    if kinds::text_ext(kind) == "toml" {
        return kv_body(text, '#').0;
    }
    let lines = lines(text);
    // 剧本按“谁说了什么”看；FES 按 #块 和 if 嵌套看；KCS 的反汇编本身就是可读的表达式写法。
    match kind {
        Kind::Cst => {
            let table = Table::new(TableKind::Script, scene_rows(&lines));
            Body::text_with_tree(lines, Some(table), None).with_syntax(vnab_core::browse::TextSyntax::LineCmd)
        }
        Kind::Fes => {
            let tree = super::tree::from_fes(&lines);
            Body::text_with_tree(lines, None, Some(tree)).with_syntax(vnab_core::browse::TextSyntax::LineCmd)
        }
        // 数据表（QDB、CSV）：列来自数据本身。
        Kind::Qdb => {
            let table = qdb_table(&lines);
            Body::text_with_tree(lines, table, None)
        }
        Kind::Csv => {
            let table = csv_table(&lines);
            Body::text_with_tree(lines, table, None)
        }
        Kind::Kcs => Body::text_with_tree(lines, None, None).with_syntax(vnab_core::browse::TextSyntax::Disasm),
        _ => {
            let table = Table::new(TableKind::Script, script_rows(&lines));
            Body::text(lines, Some(table))
        }
    }
}

/// 游戏自己的图在 pic 目录里的 (封包, 成员)（[`crate::picwork`]）：游戏目录里的封包成员、游戏目录内非工作目录的散文件。
fn pic_key(loc: &Loc, root: &Path, work: &Path) -> Option<(String, String)> {
    match loc {
        Loc::Engine(_) => {
            let c = loc.engine::<CsLoc>()?;
            (c.arc().path.parent() == Some(root)).then(|| Some((c.arc().name(), c.member()?.to_owned())))?
        }
        Loc::Path(p) if p.starts_with(root) && !p.starts_with(work) => {
            Some((crate::picwork::LOOSE.to_owned(), p.strip_prefix(root).ok()?.to_string_lossy().replace('/', "\\")))
        }
        Loc::Path(_) => None,
    }
}

/// 这一项的文本在工作目录里的分组目录（和命令行的输出相同）：封包名、成员名里的子目录，散文件是 `loose` 加相对目录。
fn group_dir(loc: &Loc, root: &Path) -> String {
    match loc {
        Loc::Engine(_) => {
            let Some(c) = loc.engine::<CsLoc>() else { return String::new() };
            let dir = c.member().and_then(|m| m.rsplit_once(['\\', '/'])).map(|(d, _)| format!("\\{d}")).unwrap_or_default();
            format!("{}{dir}", c.arc().name())
        }
        Loc::Path(p) => crate::game::loose_group(&p.strip_prefix(root).map(|r| r.to_string_lossy().replace('/', "\\")).unwrap_or_default()),
    }
}

/// 像文本就解出来：显式指定的读取编码优先；带 UTF-8 / UTF-16 BOM 时严格校验（UTF-8 BOM 非法字节不回退、UTF-16LE 奇字节报错）。
fn as_text(b: &[u8], cp: Option<crate::text::Codepage>) -> Result<Option<(String, &'static str)>> {
    use crate::text::Codepage;
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE])
        && (cp.is_none() || cp == Some(Codepage::Utf16Le))
    {
        anyhow::ensure!(
            rest.len().is_multiple_of(2),
            "{}",
            tr!("UTF-16LE 文本字节数为奇数，文件可能被截断", "UTF-16LE text has an odd byte length; the file may be truncated")
        );
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        return Ok(Some((String::from_utf16(&units).context(tr!("UTF-16LE 文本含无效代理对", "UTF-16LE text contains an invalid surrogate"))?, "UTF-16LE")));
    }
    if let Some(rest) = b.strip_prefix(&[0xFE, 0xFF])
        && (cp.is_none() || cp == Some(Codepage::Utf16Be))
    {
        anyhow::ensure!(
            rest.len().is_multiple_of(2),
            "{}",
            tr!("UTF-16BE 文本字节数为奇数，文件可能被截断", "UTF-16BE text has an odd byte length; the file may be truncated")
        );
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
        return Ok(Some((String::from_utf16(&units).context(tr!("UTF-16BE 文本含无效代理对", "UTF-16BE text contains an invalid surrogate"))?, "UTF-16BE")));
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF])
        && (cp.is_none() || cp == Some(Codepage::Utf8))
    {
        let s = std::str::from_utf8(rest).context(tr!("带 UTF-8 BOM 的文件含无效 UTF-8 字节", "file with UTF-8 BOM contains invalid UTF-8 bytes"))?;
        return Ok(Some((s.to_owned(), "UTF-8")));
    }
    if let Some(cp) = cp {
        if matches!(cp, Codepage::Utf16Le | Codepage::Utf16Be) {
            anyhow::ensure!(
                b.len().is_multiple_of(2),
                "{}",
                trf!("{} 文本字节数为奇数，文件可能被截断", "{} text has an odd byte length; the file may be truncated", cp.name())
            );
            return Ok(Some((crate::text::decode(b, cp), cp.name())));
        }
        let head = &b[..b.len().min(8192)];
        let control = head.iter().filter(|&&c| c < 0x09 || (0x0E..0x20).contains(&c)).count();
        if control * 50 > head.len().max(1) {
            return Ok(None);
        }
        return Ok(Some((crate::text::decode(b, cp), cp.name())));
    }
    let head = &b[..b.len().min(8192)];
    let control = head.iter().filter(|&&c| c < 0x09 || (0x0E..0x20).contains(&c)).count();
    if control * 50 > head.len().max(1) {
        return Ok(None);
    }
    if let Ok(s) = std::str::from_utf8(b) {
        return Ok(Some((s.to_owned(), "UTF-8")));
    }
    Ok(Some((crate::text::decode(b, crate::text::ENGINE), crate::text::ENGINE.name())))
}

use vnab_kit::preview::hex_dump;

/// TOML / ini：按行拆成 节、键、值、注释；TOML 再解析成可折叠的树（解析失败时附带错误说明），ini 按节分组。
fn kv_body(t: &str, comment: char) -> (Body, Option<String>) {
    let lines = lines(t);
    let rows = kv_rows(&lines, comment);
    let table = Table::new(TableKind::Kv, rows);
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

fn row(pos: String, label: String, op: String, args: String, comment: String, line: usize) -> Row {
    Row { pos, label, op, args, comment, line, cells: Vec::new() }
}

fn kv_rows(lines: &[String], mark: char) -> Vec<Row> {
    let mut rows = Vec::new();
    let one = [mark];
    let marks: &[char] = if mark == ';' { &[';', '#'] } else { &one };
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        let (body, comment) = split_comment(t, marks);
        let pos = (i + 1).to_string();
        if body.starts_with('[') && body.ends_with(']') {
            rows.push(row(pos, body.to_owned(), String::new(), String::new(), comment.to_owned(), i));
            continue;
        }
        let (op, args) = match body.split_once('=') {
            // 键不含空白以外的特殊字符时才当作“键 = 值”；数组 / 表的续行原样放在值里。
            Some((k, v)) if !k.trim().is_empty() && !k.contains('{') && !k.contains('[') => (k.trim().to_owned(), v.trim().to_owned()),
            _ => (String::new(), body.to_owned()),
        };
        rows.push(row(pos, String::new(), op, args, comment.to_owned(), i));
    }
    rows
}

/// ◇◆ 文本：一对 ◇ / ◆ 行合成一行（双击跳到 ◆ 译文行）。列：编号、种类、-、原文、译文。
fn message_rows(lines: &[String]) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let (mark, rest) = match l.chars().next() {
            Some(c @ ('◇' | '◆')) => (c, &l[c.len_utf8()..]),
            _ => continue,
        };
        // ◇编号◇[种类◇[分支◇]]文本
        let mut parts: Vec<&str> = rest.splitn(4, mark).collect();
        let id = parts.first().copied().unwrap_or_default().to_owned();
        let text = parts.pop().unwrap_or_default().to_owned();
        let kind = parts.get(1..).map(|p| p.join(" ")).unwrap_or_default();
        if mark == '◇' {
            rows.push(row(id, kind, String::new(), text, String::new(), i));
        } else if let Some(r) = rows.last_mut().filter(|r| r.pos == id) {
            r.comment = text;
            r.line = i;
        } else {
            rows.push(row(id, kind, String::new(), String::new(), text, i));
        }
    }
    rows
}

/// 反汇编文本 → 表格：标签并进下一条指令那一行，指令上方的注释并进它的注释列。
fn script_rows(lines: &[String]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut label = String::new();
    let mut comments: Vec<String> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(c) = t.strip_prefix(';').or_else(|| t.strip_prefix("//")) {
            let c = c.strip_prefix('!').unwrap_or(c);
            if !rows.is_empty() || line.starts_with("    ") {
                comments.push(c.trim().to_owned());
            }
            continue;
        }
        if !line.starts_with(' ') && t.ends_with(':') {
            label = t.trim_end_matches(':').to_owned();
            continue;
        }
        // KCS 的表达式语句：指令列写语句种类，参数列是整句。
        if let Some(kind) = statement_kind(t) {
            let (body, inline) = t.split_once("  // ").unwrap_or((t, ""));
            rows.push(row((i + 1).to_string(), std::mem::take(&mut label), kind.to_owned(), body.to_owned(), take_comment(&mut comments, inline.trim()), i));
            continue;
        }
        let (op, args) = t.split_once(' ').unwrap_or((t, ""));
        let (args, inline) = match args.split_once("  // ") {
            Some((a, c)) => (a, c.trim()),
            None => split_comment(args, &[';']),
        };
        rows.push(row((i + 1).to_string(), std::mem::take(&mut label), op.to_owned(), args.to_owned(), take_comment(&mut comments, inline), i));
    }
    rows
}

/// KCS 表达式写法的语句种类（`if`、`goto`、赋值、调用……）；一行一条的原写法返回 None。
fn statement_kind(t: &str) -> Option<&'static str> {
    let first = t.split_whitespace().next().unwrap_or_default();
    match first {
        "if" => return Some("if"),
        "goto" => return Some("goto"),
        "switch" => return Some("switch"),
        _ => {}
    }
    // 第一个词里没有括号、花括号、@，也不以 ++ / -- 开头：原写法（助记符 + 操作数）。
    if !first.contains(['[', '(', '{', '@']) && !first.starts_with("++") && !first.starts_with("--") {
        return None;
    }
    if first.starts_with('@') || first.starts_with("native") {
        return Some("call");
    }
    let assign = t.split_whitespace().nth(1).is_some_and(|op| op.ends_with('=') && !matches!(op, "==" | "!=" | "<=" | ">="));
    Some(if assign || t.starts_with("++") || t.starts_with("--") { "set" } else { "expr" })
}

/// 指令上方的原文注释行 + 行尾 `;` 注释，合成注释列（取走上方的）。
fn take_comment(above: &mut Vec<String>, inline: &str) -> String {
    let mut parts = std::mem::take(above);
    if !inline.is_empty() {
        parts.push(inline.to_owned());
    }
    parts.join("　")
}

/// CST 反汇编的一行 → (助记符, 文本)；文本去掉 `"…"` 引号（`""` 还原成 `"`）。
fn scene_line(line: &str) -> Option<(&str, String)> {
    let t = line.trim_start();
    if t.is_empty() || t.starts_with(';') || t.starts_with('.') {
        return None;
    }
    let (op, rest) = t.split_once(' ').unwrap_or((t, ""));
    let text = match rest.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        Some(q) => q.replace("\"\"", "\""),
        None => rest.to_owned(),
    };
    Some((op, text))
}

/// 剧本正文给人看：`\n` 换行，`\@`（接续标记）不显示。只用于显示，修改还是改反汇编原文。
fn readable_message(t: &str) -> String {
    t.replace("\\n", "\n").replace("\\@", "")
}

/// CST 反汇编 → 剧本表：说话人 + 一个输入组里连续的正文合成一行（就是游戏里的一个对话框），命令各占一行；
/// 输入等待不单列。双击跳到这一组的第一条正文。列：行、说话人（标签列）、种类（指令列）、内容。
fn scene_rows(lines: &[String]) -> Vec<Row> {
    let (msg, cmd) = ("dialogue", "command");
    let mut rows = Vec::new();
    let mut speaker = String::new();
    // 正在拼的对话框：(正文, 第一行)
    let mut body: Option<(String, usize)> = None;
    let flush = |rows: &mut Vec<Row>, speaker: &mut String, body: &mut Option<(String, usize)>| {
        if let Some((text, at)) = body.take() {
            rows.push(row((at + 1).to_string(), std::mem::take(speaker), msg.to_owned(), readable_message(&text), String::new(), at));
        }
    };
    for (i, l) in lines.iter().enumerate() {
        let Some((op, text)) = scene_line(l) else { continue };
        match op {
            "msg" => match &mut body {
                Some((t, _)) => t.push_str(&text),
                None => body = Some((text, i)),
            },
            "name" => {
                flush(&mut rows, &mut speaker, &mut body);
                speaker = text;
            }
            "input" | "page" => flush(&mut rows, &mut speaker, &mut body),
            "cmd" => {
                flush(&mut rows, &mut speaker, &mut body);
                rows.push(row((i + 1).to_string(), String::new(), cmd.to_owned(), text, String::new(), i));
            }
            o => {
                flush(&mut rows, &mut speaker, &mut body);
                rows.push(row((i + 1).to_string(), String::new(), o.to_owned(), text, String::new(), i));
            }
        }
    }
    flush(&mut rows, &mut speaker, &mut body);
    rows
}

/// QDB 的表格文本（制表符分隔，第一行是 `名字:类型:宽度` 列定义）→ 数据表；单元格里的转义还原后显示。
fn qdb_table(lines: &[String]) -> Option<Table> {
    // `;` 注释、`.encoding` 这类说明行不是数据。
    let mut it = lines.iter().enumerate().filter(|(_, l)| !l.starts_with(';') && !l.starts_with('.') && !l.trim().is_empty());
    let (_, head) = it.next()?;
    let columns = head
        .split('\t')
        .map(|d| {
            let mut p = d.split(':');
            let name = p.next().unwrap_or_default();
            match p.next() {
                Some(ty) => format!("{name} ({ty})"),
                None => name.to_owned(),
            }
        })
        .collect();
    let rows = it.map(|(i, l)| (i, l.split('\t').map(|c| readable_message(&unescape_tsv(c))).collect())).collect();
    Some(Table::grid(columns, rows))
}

/// QDB 表格文本里的 `\t` `\n` `\\` `\0` 转义还原。
fn unescape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('0') => out.push('\0'),
            Some(o) => out.push(o),
            None => out.push('\\'),
        }
    }
    out
}

/// CSV（CatSystem2 的 `.csv` 有逗号分隔的，也有制表符分隔的）→ 数据表。没有表头行，列名写 A、B、C……；
/// `//` 开头的行是注释，不列出；第一行 `.csv encoding=…` 是导出时加的说明。
fn csv_table(lines: &[String]) -> Option<Table> {
    let data: Vec<(usize, &String)> =
        lines.iter().enumerate().filter(|(i, l)| !l.trim().is_empty() && !l.trim_start().starts_with("//") && !(*i == 0 && l.starts_with(".csv"))).collect();
    let sep = crate::csv::separator(data.iter().map(|(_, l)| l.as_str()));
    let rows: Vec<(usize, Vec<String>)> = data.iter().map(|&(i, l)| (i, crate::csv::split(l, sep))).collect();
    let n = rows.iter().map(|r| r.1.len()).max()?;
    Some(Table::grid((0..n).map(column_name).collect(), rows))
}

/// 0 → A，25 → Z，26 → AA ……
fn column_name(mut i: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (i % 26) as u8);
        if i < 26 {
            break;
        }
        i = i / 26 - 1;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// Unix 秒数 → `YYYY-MM-DD hh:mm:ss`（UTC）。
fn utc(secs: u64) -> String {
    vnab_kit::preview::utc_datetime(secs as i64)
}

#[cfg(test)]
mod tests {
    use super::{loop_point, script_rows};

    #[test]
    fn utc_dates() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00");
        assert_eq!(super::utc(1_762_000_000), "2025-11-01 12:26:40");
    }

    #[test]
    fn loop_points() {
        let t = "\"BGM01.ogg\"	2544112 5084271
\"BGM10.ogg\" 18226 3410552
";
        assert_eq!(loop_point(t, "bgm10.ogg"), Some((18226, 3410552)));
        assert_eq!(loop_point(t, "BGM02.ogg"), None);
    }

    #[test]
    fn scene_rows_merge_name_and_lines() {
        let text: Vec<String> = r"    name 久司朗
    msg 「やはり
    msg \nそうか」\@
    input
    cmd bg 0 bg01
"
        .lines()
        .map(str::to_owned)
        .collect();
        let rows = super::scene_rows(&text);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].op, "dialogue");
        assert_eq!(rows[0].label, "久司朗");
        assert_eq!(
            rows[0].args,
            "「やはり
そうか」"
        );
        assert_eq!(rows[0].line, 1);
        assert_eq!(rows[1].op, "command");
        assert_eq!(rows[1].args, "bg 0 bg01");
        let rows = super::scene_rows(&["    raw 0x41 x".to_owned()]);
        assert_eq!(rows[0].op, "raw");
    }

    #[test]
    fn inline_comment_goes_to_comment_column() {
        let text: Vec<String> =
            ".layers\nG2:\n    set=395 layer=0 x=0 y=0 flags=0  ; bgd:\\BG\n    ; 原文\n    music 'a;b' #3 ; 注\n".lines().map(str::to_owned).collect();
        let rows = script_rows(&text);
        assert_eq!(rows[1].args, "layer=0 x=0 y=0 flags=0");
        assert_eq!(rows[1].comment, "bgd:\\BG");
        assert_eq!(rows[1].label, "G2");
        assert_eq!(rows[2].args, "'a;b' #3");
        assert_eq!(rows[2].comment, "原文　注");
    }

    /// 样本游戏的影片（封包里加密的边读边解密）：开头 60 帧、跳到中间、解到结尾。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_movie_streams_and_seeks() {
        use vnab_media::video::{Decoder, Item};
        let mut n = 0;
        for root in crate::samples::games() {
            let key = crate::int::game_key(&root).unwrap();
            for p in crate::game::archives(&root).unwrap() {
                let arc = std::sync::Arc::new(crate::game::OpenInt::open(&p, key).unwrap());
                let Some(index) = arc.archive.entries.iter().position(|e| super::is_video_name(&e.name)) else { continue };
                let name = format!("{}/{}", arc.name(), arc.archive.entries[index].name);
                let loc = super::CsLoc::Entry { arc: arc.clone(), index }.loc();
                let (src, _) = super::movie_source(&loc).unwrap();
                let mut d = Decoder::open(vnab_media::video::open_source(&src).unwrap(), 48_000, 2).unwrap();
                let info = d.info.clone();
                assert!(info.width > 0 && info.height > 0 && info.seconds > 1.0, "{name}: {info:?}");
                let t = std::time::Instant::now();
                let (mut pics, mut audio) = (0, 0usize);
                while pics < 60 {
                    match d.next_item().unwrap().unwrap() {
                        Item::Video { width, height, rgba, .. } => {
                            assert_eq!(rgba.len(), width as usize * height as usize * 4);
                            pics += 1;
                        }
                        Item::Audio { samples, .. } => audio += samples.len(),
                    }
                }
                eprintln!("{name}: {info:?}; 60 帧 + {audio} 个样本：{:?}", t.elapsed());
                assert!(!info.has_audio || audio > 0);
                let mid = info.seconds / 2.0;
                d.seek(mid).unwrap();
                let pts = loop {
                    if let Item::Video { pts, .. } = d.next_item().unwrap().unwrap() {
                        break pts;
                    }
                };
                assert!((mid - 5.0..=mid + 0.5).contains(&pts), "{name}: 跳到 {mid} 秒后第一帧在 {pts}");
                let mut last = pts;
                while let Some(it) = d.next_item().unwrap() {
                    if let Item::Video { pts, .. } = it {
                        last = pts;
                    }
                }
                assert!(last > info.seconds - 2.0, "{name}: 最后一帧 {last}");
                n += 1;
            }
        }
        assert!(n > 0, "样本里没有影片");
    }

    /// 样本游戏：带同名 .anm 的 HG 预览成 Body::Animation——步数、拍数、循环与 .anm 的时间轴一致，
    /// 帧下标都在范围内（隐藏步是 None）；没有 .anm 的多帧图仍是 Body::Image。每个游戏最多看几个。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_anm_animation() {
        use vnab_core::browse::Body;
        let (mut anims, mut hidden, mut intro) = (0, 0, 0);
        for root in crate::samples::games() {
            let tmp = crate::samples::temp_dir("anm");
            let key = crate::int::game_key(&root).unwrap();
            let mut per_game = 0;
            for p in crate::game::archives(&root).unwrap() {
                let arc = std::sync::Arc::new(crate::game::OpenInt::open(&p, key).unwrap());
                let names: Vec<String> = arc.archive.entries.iter().map(|e| e.name.to_ascii_lowercase()).collect();
                for (index, e) in arc.archive.entries.iter().enumerate() {
                    let lower = e.name.to_ascii_lowercase();
                    let Some(stem) = lower.strip_suffix(".hg3").or_else(|| lower.strip_suffix(".hg2")) else { continue };
                    let anm_name = format!("{stem}.anm");
                    let Some(ai) = names.iter().position(|n| *n == anm_name) else { continue };
                    if per_game >= 8 {
                        break;
                    }
                    let Ok(anm) = arc.read(ai) else { continue };
                    let image = crate::hg::Image::parse(&arc.read(index).unwrap()).unwrap();
                    let ids: Vec<u32> = image.frames.iter().map(|f| f.id).collect();
                    let Ok(Some(t)) = crate::kinds::anm_timeline(&anm, &ids) else { continue };
                    let loc = super::CsLoc::Entry { arc: arc.clone(), index }.loc();
                    let c = super::load(
                        &loc,
                        &root,
                        &tmp.0,
                        super::Encodings::default(),
                        &vnab_core::browse::EngineSettings::new(),
                        None,
                        &vnab_core::Task::silent(),
                    )
                    .unwrap();
                    let Body::Animation { frames, anim } = &c.body else { panic!("{}: 不是 Animation", e.name) };
                    assert_eq!(frames.len(), image.frames.len(), "{}", e.name);
                    assert_eq!(anim.steps.len(), t.steps.len(), "{}", e.name);
                    assert_eq!(anim.looping, t.loops(), "{}", e.name);
                    assert!((anim.ticks_per_second - 60.0).abs() < f64::EPSILON);
                    for (s, ts) in anim.steps.iter().zip(&t.steps) {
                        assert_eq!(s.ticks, ts.ticks);
                        assert!(s.frame.is_none_or(|f| f < frames.len()));
                        assert_eq!(s.frame.is_none(), ts.image < 0, "{}", e.name);
                    }
                    hidden += usize::from(anim.steps.iter().any(|s| s.frame.is_none()));
                    intro += usize::from(t.loop_from > 0 && t.loops());
                    eprintln!(
                        "{}/{}: {} 帧，{} 步，循环 {}（从第 {} 步），隐藏步 {}",
                        arc.name(),
                        e.name,
                        frames.len(),
                        anim.steps.len(),
                        anim.looping,
                        t.loop_from,
                        anim.steps.iter().filter(|s| s.frame.is_none()).count()
                    );
                    per_game += 1;
                    anims += 1;
                }
            }
        }
        eprintln!("共 {anims} 个动画，{hidden} 个有隐藏步，{intro} 个有引子");
        assert!(anims > 0, "样本里没有带 .anm 的 HG");
    }

    #[test]
    fn message_rows_pair_up() {
        let lines: Vec<String> = ["◇12◇name◇原文", "◆12◆name◆译文"].iter().map(|s| (*s).to_owned()).collect();
        let rows = super::message_rows(&lines);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].pos.as_str(), rows[0].label.as_str(), rows[0].args.as_str(), rows[0].comment.as_str(), rows[0].line),
            ("12", "name", "原文", "译文", 1)
        );
    }

    #[test]
    fn grid_tables_from_data() {
        let lines: Vec<String> = ["; 注释", "id:int:4\tname:str:16", "1\ta\\tb", "2\tc"].iter().map(|s| (*s).to_owned()).collect();
        let t = super::qdb_table(&lines).unwrap();
        assert_eq!(t.columns, ["id (int)", "name (str)"]);
        assert_eq!(t.rows.len(), 2);
        assert_eq!((t.rows[0].line, t.cells(&t.rows[0])), (2, vec!["1", "a\tb"]));
        let lines: Vec<String> = [".csv encoding=cp932", "// c", "1,x,y", "2,z"].iter().map(|s| (*s).to_owned()).collect();
        let t = super::csv_table(&lines).unwrap();
        assert_eq!(t.columns, ["A", "B", "C"]);
        assert_eq!((t.rows[1].line, t.cells(&t.rows[1])), (3, vec!["2", "z"]));
        assert_eq!(super::column_name(27), "AB");
    }

    #[test]
    fn as_text_strict_bom_and_read_encoding() {
        assert!(super::as_text(&[0xEF, 0xBB, 0xBF, 0xFF], None).is_err(), "UTF-8 BOM 后非法字节报错");
        assert!(super::as_text(&[0xFF, 0xFE, 0x41], None).is_err(), "UTF-16LE 奇数字节报错");
        // 指定 read 编码时优先使用，而非先落入 UTF-8 误判。
        let (_, name) = super::as_text(b"hello", Some(crate::text::Codepage::Gbk)).unwrap().unwrap();
        assert_eq!(name, "gbk");
    }
}
