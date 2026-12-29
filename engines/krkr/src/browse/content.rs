//! 预览内容：读出文件、按内容认出种类、解码成 [`vnab_core::browse::Content`]。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, Frame, Loc, MovieSource, Table, info_line};
use vnab_core::encoding::Codepage;
use vnab_core::workplace::{self, Text};
use vnab_kit::cli::size;
use vnab_kit::preview::{clock, video_body_inspect};
use vnab_model::live2d::moc3;

use super::tree::KrkrLoc;
use crate::compose::{self, Cache};
use crate::game::{Game, ext_of};
use crate::ops::{self, Kind};
use crate::psb::{Psb, Shell};
use crate::{amv, emote, images, layered, live2d, msg, pimg, save, scn, sheet, sinfo, sli, text, tft, tlg};

/// 修改记录的种类：游戏封包里的脚本 / 文本（编回并回封）、工作目录里的文本（原地保存）、exe/dll 内嵌文件（写回到 archive\out）。
const EDIT_SCRIPT: &str = "script";
const EDIT_FILE: &str = "file";
const EDIT_SAVE: &str = "save";
const EDIT_EMBEDDED: &str = "embedded";

/// 超过这么大的文件不整份读进内存，只显示开头的十六进制（影片除外：边读边解）。
const PREVIEW_MAX: u64 = 1 << 30;
/// 这么长的文本不再列表格。
const TABLE_MAX: usize = 200_000;

/// `Edit::kind` 里记的封包。
pub fn edit_archive(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_SCRIPT)?.strip_prefix(':').map(PathBuf::from)
}

/// 是不是工作目录里的文本（原地保存）。
pub fn is_edit_file(kind: &str) -> bool {
    kind == EDIT_FILE
}

/// `Edit::kind` 里记的存档。
pub fn edit_save(kind: &str) -> Option<PathBuf> {
    kind.strip_prefix(EDIT_SAVE)?.strip_prefix(':').map(PathBuf::from)
}

/// `Edit::kind` 里记的 exe / dll 内嵌文件：`(exe_rel_name, embedded_file_name)`。
pub fn edit_embedded(kind: &str) -> Option<(&str, &str)> {
    kind.strip_prefix(EDIT_EMBEDDED)?.strip_prefix(':')?.split_once('|')
}

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

use vnab_kit::preview::hex_dump;

/// 一个位置：磁盘文件，或封包成员。
enum Source<'a> {
    File(&'a Path),
    Entry(&'a KrkrLoc),
    /// 包里的文件（已经读出来）。
    Memory(Vec<u8>),
}

impl Source<'_> {
    fn len(&self) -> u64 {
        match self {
            Source::File(p) => std::fs::metadata(p).map_or(0, |m| m.len()),
            Source::Entry(KrkrLoc::Entry { arc, index, .. }) => arc.open().ok().and_then(|a| a.entries.get(*index).map(|e| e.size)).unwrap_or(0),
            Source::Entry(_) => 0,
            Source::Memory(b) => b.len() as u64,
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
            Source::Entry(KrkrLoc::Entry { arc, index, .. }) => arc.open()?.head(*index, n),
            Source::Entry(_) => Ok(Vec::new()),
            Source::Memory(b) => Ok(b.get(..b.len().min(n)).unwrap_or_default().to_vec()),
        }
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            Source::File(p) => crate::fsx::read(p),
            Source::Entry(l) => vnab_core::browse::EngineLoc::read(*l),
            Source::Memory(b) => Ok(b.clone()),
        }
    }

    /// 影片：没压缩、没过滤的成员直接读封包里的那一段。
    fn movie(&self) -> Result<MovieSource> {
        Ok(match self {
            Source::File(p) => MovieSource::File(p.to_path_buf()),
            Source::Entry(KrkrLoc::Entry { arc, index, .. }) => {
                let a = arc.open()?;
                match a.plain_range(*index) {
                    Some((offset, len)) => MovieSource::Range { path: arc.path.clone(), offset, len },
                    None => MovieSource::Bytes(Arc::new(a.read(*index)?)),
                }
            }
            Source::Entry(_) => MovieSource::Bytes(Arc::new(Vec::new())),
            Source::Memory(b) => MovieSource::Bytes(Arc::new(b.clone())),
        })
    }
}

fn attach_inspect(mut c: Content, rep: Option<vnab_core::inspect::InspectReport>) -> Content {
    if let Some(r) = rep {
        c.merge_inspect(r);
    }
    c
}

/// 读出并识别。
pub fn load(g: &Arc<Game>, cache: &Cache, loc: &Loc, read: Option<Codepage>, task: &Task) -> Result<Content> {
    task.check()?;
    let mut extra_notes: Vec<String> = Vec::new();
    let mut forced_read = read;
    let mut embedded_file: Option<Arc<crate::embedded::EmbeddedFile>> = None;
    let (src, name) = match loc {
        Loc::Path(p) => (Source::File(p), loc.file_name()),
        Loc::Engine(_) => match loc.engine::<KrkrLoc>() {
            Some(KrkrLoc::EmbeddedDir { exe, storage, .. }) => {
                return load_embedded_dir(g, exe, storage, loc);
            }
            Some(KrkrLoc::EmbeddedFile { file, .. }) => {
                if let Some(enc) = file.read_encoding {
                    forced_read = Some(enc);
                }
                extra_notes.push(vnab_core::browse::prop(tr!("来源", "Source"), &file.exe_name));
                extra_notes.push(vnab_core::browse::prop(tr!("内嵌位置", "Embedded in"), &file.source));
                if !file.detail.is_empty() && file.detail != file.source {
                    extra_notes.push(vnab_core::browse::prop(tr!("说明", "Detail"), &file.detail));
                }
                if file.is_editable() {
                    let target = match &file.patch_note {
                        Some(note) => format!("→ {}（{note}）", vnab_core::workplace::ARCHIVE_OUT.note()),
                        None => format!("→ {}", vnab_core::workplace::ARCHIVE_OUT.note()),
                    };
                    extra_notes.push(vnab_core::browse::prop(tr!("修改写回", "Write-back"), target));
                } else {
                    let reason = file
                        .patch_note
                        .as_deref()
                        .unwrap_or_else(|| tr!("只读（二进制模块或非可回写载荷）", "Read-only (binary module or non-patchable payload)"));
                    extra_notes.push(vnab_core::browse::prop(tr!("修改写回", "Write-back"), reason));
                }
                let mem = if file.is_editable()
                    && let Some(patched) = crate::embedded::read_patched_bytes(&g.work, &g.root, file)
                    && patched != *file.bytes
                {
                    extra_notes.push(vnab_core::browse::prop(tr!("已载入修改版", "Loaded patched"), format!("← {}", vnab_core::workplace::ARCHIVE_OUT.note())));
                    patched
                } else {
                    (*file.bytes).clone()
                };
                embedded_file = Some(file.clone());
                (Source::Memory(mem), file.name.clone())
            }
            Some(l @ KrkrLoc::Inner { .. }) => (Source::Memory(vnab_core::browse::EngineLoc::read(l)?), loc.file_name()),
            Some(l @ KrkrLoc::DpakRes { arc, index, member, key, res_index }) => {
                let bytes = match g.index_of(&arc.path) {
                    Some(a) => cache
                        .psb(g, a, *index)?
                        .resources
                        .get(*res_index)
                        .cloned()
                        .with_context(|| trf!("{member} 里没有资源 {key}（res({res_index})）", "{member} has no resource {key} (res({res_index}))"))?,
                    None => vnab_core::browse::EngineLoc::read(l)?,
                };
                let pack_leaf = crate::game::leaf_of(member);
                extra_notes.push(vnab_core::browse::prop(tr!("来源", "Source"), format!("{pack_leaf} · res({res_index})")));
                if let Some(list) = g.dpak_refs()?.get(&(crate::xp3::normal(pack_leaf), crate::xp3::normal(key))) {
                    let who: Vec<String> = list
                        .iter()
                        .map(|(d, n)| {
                            let role = if *n == 0 { tr!("底图", "base") } else { tr!("差分", "diff") };
                            trf!("{} 第 {} 行（{role}）", "{} line {} ({role})", crate::game::leaf_of(d), n + 1)
                        })
                        .collect();
                    extra_notes.push(vnab_core::browse::prop(tr!("引用", "Referenced by"), who.join(tr!("、", ", "))));
                }
                (Source::Memory(bytes), loc.file_name())
            }
            Some(l) => (Source::Entry(l), loc.file_name()),
            None => anyhow::bail!("{}", tr!("不是 KiriKiri 的位置", "not a KiriKiri location")),
        },
    };
    let head = src.head(4096)?;
    let kind = ops::detect_member(&name, &head);
    // `.l2d` 先仅凭元数据检查 `pic\new` 是否存在，避免未命中前或已命中包缓存时多读几十 MB。
    let (l2d_localized, l2d_loc_len) = match (kind, place(g, &src)) {
        (Kind::Other, Some((a, i))) if ext_of(&name) == "l2d" => match g.picture_tag(a, i) {
            (false, Some((_, loc_len))) => (true, Some(loc_len)),
            _ => (false, None),
        },
        _ => (false, None),
    };
    let is_l2d = kind == Kind::Other && (live2d::is_package(&head) || (ext_of(&name) == "l2d" && l2d_localized));
    // 游戏封包里的图：pic\new 里有汉化后的文件就显示它（查看器以 --orig 启动时不用）。
    let localized = match (kind, place(g, &src), &src) {
        (Kind::Image(_) | Kind::Psb | Kind::Amv, Some((a, _)), Source::Entry(KrkrLoc::Entry { member, .. })) => {
            workplace::localized(&g.work, &g.key(g.archive(a)?), &crate::cmd::member_rel(member)?)?
        }
        _ => None,
    };
    let len = localized.as_ref().map_or_else(|| l2d_loc_len.unwrap_or_else(|| src.len()), |b| b.len() as u64);
    let mut notes = member_notes(g, &src);
    notes.extend(extra_notes);
    // `.dpak`（装着图片资源的 PSB）：每个资源被哪个 `.dref` 引用（键是图自己的名字，常是一串十六进制，不是没恢复的哈希名）。
    if ext_of(&name) == "dpak" {
        let leaf = crate::xp3::normal(crate::game::leaf_of(&name));
        let mut refs: Vec<_> = g.dpak_refs()?.iter().filter(|((p, _), _)| *p == leaf).collect();
        refs.sort_by(|a, b| a.0.cmp(b.0));
        for ((_, key), list) in refs {
            let who: Vec<String> = list.iter().map(|(d, n)| trf!("{} 第 {} 行", "{} line {}", crate::game::leaf_of(d), n + 1)).collect();
            let hint = trf!(
                "资源 {key}：.dref 写作 psb://{leaf}/{key}，diffimage2.tjs 照写的键取图；键就是它在包里的名字",
                "resource {key}: the .dref writes psb://{leaf}/{key}, and diffimage2.tjs fetches that key; the key is its name in the pack"
            );
            notes.push(vnab_core::browse::prop_hint(&trf!("引用 {key}", "Referenced {key}"), who.join(tr!("、", ", ")), &hint));
        }
    }
    if localized.is_some() || l2d_localized {
        notes.push(workplace::localized_note());
    }
    // 封包里存放时的过滤器（加密）和 zlib（压缩）：每种内容的信息行都写上。
    let (stored_crypt, stored_zip) = storage(&src);
    let line = |format: &str, encoding: &str, crypt: &str, compress: &str, extra: &[String]| {
        info_line(format, encoding, &both(&stored_crypt, crypt), &both(stored_zip, compress), Some(len), extra)
    };
    let key = loc.cache_key();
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
    if kind == Kind::Video {
        let (info, body, inspect) = video_body_inspect(src.movie()?, len);
        return Ok(attach_inspect(mk(Vec::new(), info, body), inspect));
    }
    if len > PREVIEW_MAX {
        let head = src.head(64 << 10)?;
        let info = line(tr!("二进制", "Binary"), "", "", "", &[tr!("太大，只显示前 64 KB 的十六进制", "too large; hex of the first 64 KB only").to_owned()]);
        return Ok(mk(head.clone(), info, Body::text(hex_dump(&head), None)));
    }
    if is_l2d {
        if let Some(p) = live2d::peek_cached(&key) {
            return live2d_content(g, &src, &p, &line, task, mk);
        }
        let bytes = match place(g, &src) {
            Some((a, i)) if ext_of(&name) == "l2d" => g.picture(a, i)?,
            _ => src.read()?,
        };
        task.check()?;
        return match live2d::Package::open_shared(Arc::new(bytes)) {
            Ok(p) => {
                let p = Arc::new(p);
                live2d::put_cached(&key, p.clone());
                live2d_content(g, &src, &p, &line, task, mk)
            }
            Err(e) => Ok(mk(Vec::new(), line("ZIP", "", "", "", &[format!("{e:#}")]), Body::Info(Vec::new()))),
        };
    }
    let bytes = match localized {
        Some(b) => b,
        None if kind == Kind::Image(images::Format::TlgRef) => match place(g, &src) {
            Some((a, i)) => g.picture(a, i)?,
            None => src.read()?,
        },
        None => src.read()?,
    };
    task.check()?;
    let b = bytes.as_slice();
    if let Source::File(p) = &src
        && let Some(s) = save_file(g, p, b)
    {
        return save_content(g, p, &s, bytes, &line, mk);
    }
    let picture = |i: images::Image| Body::Image(vec![Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 }]);
    // 封包里的图层表（已读字节直接解码判断，避免重复读盘和重复解码）。
    enum TableSource {
        DataPack,
        Text(text::Text),
    }
    let table = match (kind, place(g, &src)) {
        (Kind::DataPack, Some(_)) if ext_of(&name) == "pbd" => Some(TableSource::DataPack),
        (Kind::Text, Some(_)) if ext_of(&name) == "txt" => {
            let decoded = text::decode(b, forced_read.or(g.encoding))?;
            sheet::is_text_table(&decoded.text).then_some(TableSource::Text(decoded))
        }
        _ => None,
    };
    match kind {
        Kind::Image(f @ (images::Format::Ico | images::Format::Cur)) => {
            let icon_frames = images::decode_icon(b)?;
            let mut extra: Vec<String> = icon_frames.iter().map(|fr| format!("{}×{}", fr.image.width, fr.image.height)).collect();
            if icon_frames.len() > 1 {
                extra = vec![extra.join(tr!("、", ", ")), vnab_core::log::items(icon_frames.len(), "张", "images")];
            } else if let Some((hx, hy)) = icon_frames.first().and_then(|fr| fr.hotspot) {
                extra.push(trf!("热点 ({hx}, {hy})", "hotspot ({hx}, {hy})"));
            }
            let frames: Vec<Frame> = icon_frames
                .iter()
                .map(|fr| Frame { width: fr.image.width, height: fr.image.height, channels: 4, pixels: fr.image.rgba.clone(), delay_ms: 0 })
                .collect();
            let info = line(f.name(), "", "", "", &extra);
            let inspect = vnab_core::media::inspect_media(&name, b);
            let mut c = attach_inspect(mk(bytes, info, Body::Image(frames)), inspect);
            for (idx, fr) in icon_frames.iter().enumerate() {
                let kind_tag = if fr.png { "PNG".to_owned() } else { trf!("{} 位 DIB", "{}-bit DIB", fr.bpp) };
                let detail = match fr.hotspot {
                    Some((hx, hy)) => {
                        trf!("{}×{} · {kind_tag} · 热点 ({hx}, {hy})", "{}×{} · {kind_tag} · hotspot ({hx}, {hy})", fr.image.width, fr.image.height)
                    }
                    None => format!("{}×{} · {kind_tag}", fr.image.width, fr.image.height),
                };
                c.notes.push(trf!("第 {} 帧：{detail}", "Frame {}: {detail}", idx + 1));
            }
            Ok(c)
        }
        Kind::Image(f) => {
            let frames = images::decode_frames(b)?;
            let (w, h) = frames.first().map_or((0, 0), |fr| (fr.width, fr.height));
            let (format, crypt) = image_format(f, b);
            let dim = format!("{w}×{h}");
            let mut extra_info = vec![dim.clone()];
            if frames.len() > 1 {
                extra_info.push(vnab_core::log::items(frames.len(), "帧", "frames"));
            }
            if f == images::Format::Ktx
                && let Some(kh) = vnab_model::texture::ktx_header(b)
                && kh.mipmaps > 1
            {
                extra_info.push(trf!("{} 级 Mipmap", "{} mipmaps", kh.mipmaps));
            }
            let info = line(&format, "", crypt, "", &extra_info);
            let (mut merged, merge_err) = build_merged_diff(g, cache, loc, &src, (&format, crypt, &dim), &line, &notes);
            // 若该精灵图集存在同名 `.asd` 动画定义，在 `merged` 附带可播放的序列帧动画预览。
            if merged.is_none()
                && let Some((aa, ai)) = crate::asd::find_companion_asd(g, &name)
                && let Ok(raw_asd) = g.archive(aa).and_then(|arc| arc.read(ai))
                && let Ok(dec_asd) = text::decode(&raw_asd, forced_read.or(g.encoding))
                && let Ok((asd_frames, asd_anim, _)) = crate::asd::load_in_game(g, &dec_asd.text, &name)
            {
                let (aw, ah) = asd_frames.first().map_or((w, h), |fr| (fr.width, fr.height));
                merged = Some(Box::new(vnab_core::browse::Merged {
                    info: format!("ASD · {aw}×{ah} · {}", vnab_core::log::items(asd_frames.len(), "帧", "frames")),
                    notes: Vec::new(),
                    body: Body::Animation { frames: asd_frames, anim: asd_anim },
                }));
            }
            let inspect = match f {
                images::Format::Tlg => tlg::inspect(b),
                images::Format::TlgMux | images::Format::TlgQoi => crate::tlgqoi::inspect(b),
                images::Format::TlgRef => src.head(4096).ok().and_then(|head| crate::tlgqoi::inspect(&head)),
                images::Format::Ktx => vnab_model::texture::inspect_ktx(b),
                _ => vnab_core::media::inspect_media(&name, b),
            };
            let mut c = attach_inspect(Content { merged, ..mk(bytes, info, Body::Image(frames)) }, inspect);
            if let Some(err) = merge_err {
                c.notes.push(err);
            }
            Ok(c)
        }
        Kind::Ogg | Kind::Opus | Kind::Wav | Kind::Audio => {
            let (mut a, dec_format, mut inspect) = vnab_core::media::decode_audio_inspect(b)?;
            let mut sli_note = None;
            if let Some((sli_name, parsed_sli)) = find_sibling_sli(g, &src, &name) {
                if a.loop_range.is_none()
                    && let Some(range) = parsed_sli.first_loop(Some(a.frames() as u64))
                {
                    a.loop_range = Some(range);
                }
                let sli_rep = parsed_sli.to_inspect(Some(a.rate), Some(&sli_name));
                match &mut inspect {
                    Some(existing) => existing.merge(sli_rep),
                    None => inspect = Some(sli_rep),
                }
                sli_note = Some(vnab_core::browse::prop(
                    "SLI",
                    trf!("{sli_name}（{} 循环，{} 标签）", "{sli_name} ({} loop, {} label)", parsed_sli.loops.len(), parsed_sli.labels.len()),
                ));
            }
            let what = match kind {
                Kind::Wav => {
                    if dec_format.is_empty() {
                        "WAV".to_owned()
                    } else {
                        format!("WAV（{dec_format}）")
                    }
                }
                Kind::Ogg => {
                    if dec_format.is_empty() {
                        "OGG Vorbis".to_owned()
                    } else {
                        dec_format
                    }
                }
                Kind::Opus => {
                    if dec_format.is_empty() {
                        "OGG Opus".to_owned()
                    } else {
                        dec_format
                    }
                }
                _ => dec_format,
            };
            let info = line(&what, "", "", "", &audio_facts(&a));
            let mut c = attach_inspect(mk(bytes, info, Body::Audio(Arc::new(a))), inspect);
            if let Some(note) = sli_note {
                c.notes.push(note);
            }
            Ok(c)
        }
        Kind::Amv => {
            let m = amv::Amv::parse(b)?;
            let (frames, anim) = m.preview(b, task)?;
            let inspect = m.inspect(b, frames.len());
            let mut extra = vec![
                format!("{}×{}", m.width, m.height),
                vnab_core::log::items(m.len(), "帧", "frames"),
                format!("{:.2} fps", m.fps()),
                m.alpha_mode.label().to_owned(),
            ];
            if frames.len() < m.len() {
                extra.push(if vnab_core::i18n::zh() {
                    format!("预览前 {} 帧", vnab_core::log::count(frames.len()))
                } else {
                    format!("first {} shown", vnab_core::log::items(frames.len(), "", "frames"))
                });
            }
            let info = line(tr!("AlphaMovie（AMV）", "AlphaMovie (AMV)"), "", "", "", &extra);
            Ok(attach_inspect(mk(bytes, info, Body::Animation { frames, anim }), Some(inspect)))
        }
        Kind::Font => match tft::Font::parse(b) {
            Ok(font) => {
                let rep = font.inspect_report();
                let mut facts = Vec::new();
                if !font.name.is_empty() {
                    facts.push(font.name.clone());
                }
                facts.push(format!("{} px", font.size));
                facts.push(vnab_core::log::items(font.glyphs.len(), "字形", "glyphs"));
                let info = line(tr!("预渲染字体（TFT）", "Pre-rendered font (TFT)"), "", "", &font.compression, &facts);
                let body = match font.render_sample_sheet() {
                    Ok(img) => picture(img),
                    Err(e) => Body::text(vec![trf!("无法生成字形样本图：{e:#}", "cannot render glyph sample sheet: {e:#}")], None),
                };
                Ok(mk(bytes, info, body).with_inspect(rep))
            }
            Err(e) => {
                let info = line(tr!("预渲染字体（TFT）", "Pre-rendered font (TFT)"), "", "", "", &[format!("{e:#}")]);
                let hex = hex_dump(b.get(..b.len().min(64 << 10)).unwrap_or_default());
                Ok(mk(bytes, info, Body::text(hex, None)))
            }
        },
        // PSB 只解析一次：PIMG 走分层图（并附带完整 PSB 结构/文本供核查），E-mote 走动画/静帧，其余走脚本/数据文本。
        Kind::Psb => {
            let psb = g.parse_psb(b)?;
            if pimg::is_pimg(&psb) {
                let (format, crypt, zip) = psb_format("PIMG", &psb);
                let (psb_text, psb_tree, _) = psb.to_text_tree_and_lines(TABLE_MAX, &[]);
                let layers = match place(g, &src) {
                    Some(_) => layered::Layers::of_psb_in_game(g, psb, &name)?,
                    None => layered::Layers::of_psb(psb)?,
                };
                let l = layers.context(tr!("不是 PIMG", "not a PIMG"))?;
                let info = line(&format, "", &crypt, zip, &[format!("{}×{}", l.width, l.height), vnab_core::log::items(l.layers.len(), "图层", "layers")]);
                let root = layered::root_notes(&l.pimg);
                let pimg_inspect = layered::inspect_pimg(&l.pimg);
                let mut c = mk(bytes, info, Body::Layered(l.body(export_dir(g, &src)?)?)).with_inspect(pimg_inspect);
                c.notes.extend(root);
                c.merged = Some(Box::new(vnab_core::browse::Merged {
                    info: c.info.clone(),
                    notes: Vec::new(),
                    body: Body::text_with_tree(lines(&psb_text), None, (!psb_tree.nodes.is_empty()).then_some(psb_tree))
                        .with_syntax(vnab_core::browse::TextSyntax::ValueTree),
                }));
                Ok(c)
            } else if emote::is_motion(&psb) {
                let psb = Arc::new(psb);
                match emote::Model::open(&psb) {
                    Ok(model) => emote_content(&emote::Package { model, psb }, &line, task, mk),
                    Err(error) => {
                        if let Some(member) = place(g, &src)
                            && let Some((title, state)) = crate::motion_preview::state_for_member(g, member, task)?
                        {
                            let cache = Cache::default();
                            let package = state.package(g, &cache, task)?;
                            let play = state.play(&package)?;
                            let image = package.still_with_values(&play, &state.values, 2048, task)?;
                            let info = line("E-mote", "", "", "", &[title.clone(), format!("{}×{}", image.width, image.height)]);
                            let mut content = mk(
                                bytes,
                                info,
                                Body::Image(vec![Frame { width: image.width, height: image.height, channels: 4, pixels: image.rgba, delay_ms: 0 }]),
                            );
                            let (text, tree, _) = psb.to_text_tree_and_lines(TABLE_MAX, &[]);
                            content.merged = Some(Box::new(vnab_core::browse::Merged {
                                info: tr!("原始 PSB 结构", "Original PSB structure").into(),
                                notes: Vec::new(),
                                body: Body::text_with_tree(lines(&text), None, Some(tree)).with_syntax(vnab_core::browse::TextSyntax::ValueTree),
                            }));
                            content.notes.push(trf!(
                                "默认组合：{title}；其他服装与表情可在立绘查看器选择",
                                "Default combination: {title}; choose other outfits and expressions in the sprite viewer"
                            ));
                            content.merge_inspect(emote::inspect(&package.model));
                            return Ok(content);
                        }
                        if let Ok(Some(part)) = emote::part::preview(psb.clone())
                            && let Ok(model) = emote::Model::open(&part)
                        {
                            let package = emote::Package { model, psb: Arc::new(part) };
                            let play = crate::motion_preview::play(&package, None)?;
                            if let Ok(image) = package.still(&play, 2048, task) {
                                let info = line(tr!("E-mote 部件预览", "E-mote part preview"), "", "", "", &[format!("{}×{}", image.width, image.height)]);
                                let mut content = mk(
                                    bytes,
                                    info,
                                    Body::Image(vec![Frame { width: image.width, height: image.height, channels: 4, pixels: image.rgba, delay_ms: 0 }]),
                                );
                                let (text, tree, _) = psb.to_text_tree_and_lines(TABLE_MAX, &[]);
                                content.merged = Some(Box::new(vnab_core::browse::Merged {
                                    info: tr!("原始 PSB 结构", "Original PSB structure").into(),
                                    notes: Vec::new(),
                                    body: Body::text_with_tree(lines(&text), None, Some(tree)).with_syntax(vnab_core::browse::TextSyntax::ValueTree),
                                }));
                                content.notes.push(
                                    tr!("仅显示当前文件的部件，尚未合成为完整人物。", "Only this file's parts are shown; this is not a complete character.")
                                        .into(),
                                );
                                content.merge_inspect(emote::inspect(&package.model));
                                return Ok(content);
                            }
                            task.check()?;
                        }
                        // 无绘图入口的控制数据仍可检查原结构。
                        let (text, tree, _) = psb.to_text_tree_and_lines(TABLE_MAX, &[]);
                        let mut content = mk(
                            bytes,
                            line("E-mote", "", "", "", &[]),
                            Body::text_with_tree(lines(&text), None, Some(tree)).with_syntax(vnab_core::browse::TextSyntax::ValueTree),
                        );
                        content.notes.push(trf!("无法单独显示此模型：{error:#}", "This model cannot be displayed independently: {error:#}"));
                        content.notes.push(
                            tr!(
                                "没有找到可验证的完整组合定义；这里显示原始结构。",
                                "No verified complete model definition was found; the original structure is shown here."
                            )
                            .into(),
                        );
                        Ok(content)
                    }
                }
            } else {
                script_content(g, &src, embedded_file.as_deref(), &name, bytes, kind, Some(psb), forced_read, task, (&line, mk))
            }
        }
        Kind::Text if ext_of(&name) == "mstand" => {
            let mut content = script_content(g, &src, embedded_file.as_deref(), &name, bytes.clone(), kind, None, forced_read, task, (&line, &mk))?;
            let decoded = text::decode(b, forced_read.or(g.encoding))?;
            match crate::mstand::parse(&decoded.text) {
                Ok(definition) => content.merge_inspect(definition.inspect()),
                Err(error) => content.notes.push(trf!("人物定义无法解析：{error:#}", "cannot parse character definition: {error:#}")),
            }
            Ok(content)
        }
        // `.dref` 本身是纯文本叠图定义文件（非独立图片）：默认以文本阅读/修改打开，可合成时在 `Content::merged` 附带合成预览图供切换查看。
        // `.asd`（KAG 动画定义脚本）：若能找到伴生底图，直接按序列帧动画与原生循环指令播放，原始脚本文本挂在 `merged` 中随时切换查看。
        Kind::Text if ext_of(&name) == "asd" => {
            let mut text_c = script_content(g, &src, embedded_file.as_deref(), &name, bytes.clone(), kind, None, forced_read, task, (&line, &mk))?;
            if let Ok(dec) = text::decode(b, forced_read.or(g.encoding))
                && let Ok((frames, anim, rep)) = crate::asd::load_in_game(g, &dec.text, &name)
            {
                let (w, h) = frames.first().map_or((0, 0), |fr| (fr.width, fr.height));
                let loop_tag = if anim.looping { tr!("循环", "loop") } else { tr!("单次", "once") };
                let info = line("KAG ASD", "", "", "", &[format!("{w}×{h}"), vnab_core::log::items(frames.len(), "帧", "frames"), loop_tag.to_owned()]);
                let mut anim_c = mk(bytes, info, Body::Animation { frames, anim }).with_inspect(rep);
                anim_c.edit = text_c.edit.take();
                anim_c.merged = Some(Box::new(vnab_core::browse::Merged { info: text_c.info, notes: text_c.notes, body: text_c.body }));
                return Ok(anim_c);
            }
            Ok(text_c)
        }
        Kind::Text if ext_of(&name) == "dref" => {
            let plan_res = place(g, &src).map(|(a, i)| compose::plan(g, cache, a, i));
            let mut c = script_content(g, &src, embedded_file.as_deref(), &name, bytes, kind, None, forced_read, task, (&line, mk))?;
            c.notes.insert(
                0,
                vnab_core::browse::prop_hint(
                    tr!("类型", "Kind"),
                    tr!("叠图定义文本（非独立图片文件）", "Stacked picture definition text (not an image file)"),
                    tr!(
                        "此文件本身是文本定义（diffimage2.tjs 读取），记录底图与差分图的引用路径；可切至「合成预览」查看叠合效果",
                        "This file is a plain text definition read by diffimage2.tjs listing base and diff image references; switch to 'Composed' to view the stacked image"
                    ),
                ),
            );
            match plan_res {
                Some(Ok(Some(plan))) => {
                    c.info = format!(
                        "{} · {}",
                        c.info,
                        trf!("合成 {}×{}（{}）", "composes {}×{} ({})", plan.width, plan.height, vnab_core::log::items(plan.parts.len(), "张图", "images"))
                    );
                    append_plan_part_notes(&mut c.notes, g, &plan);
                    match compose::render(g, cache, &plan) {
                        Ok(i) => {
                            c.merged = Some(Box::new(vnab_core::browse::Merged { info: c.info.clone(), notes: c.notes.clone(), body: picture(i) }));
                        }
                        Err(e) => {
                            c.notes.push(trf!("无法渲染叠图预览（dref）：{e:#}", "cannot render the stacked picture preview (dref): {e:#}"));
                        }
                    }
                }
                Some(Err(e)) => {
                    c.notes.push(trf!("无法合成叠图定义（dref）：{e:#}", "cannot compose the stacked picture (dref): {e:#}"));
                }
                _ => {}
            }
            Ok(c)
        }
        // 图层表：图都在就显示拼好的，否则显示文本。
        Kind::DataPack | Kind::Text if table.is_some() => {
            // 图都在就显示拼好的；无法合成的显示文本，并把原因写进说明（不当成“不是图”）。
            // 和 PIMG 一样分层显示（各层的图是单独的成员），全程仅解析一次图层表。
            struct DrawnSheet {
                layered: vnab_core::browse::Layered,
                plan: compose::Plan,
                root_notes: Vec<String>,
                inspect: vnab_core::inspect::InspectReport,
            }
            let drawn = (|| -> Result<Option<DrawnSheet>> {
                let parsed = match &table {
                    Some(TableSource::DataPack) => sheet::open_from_datapack(&name, b)?,
                    Some(TableSource::Text(t)) => sheet::open_from_text(&name, &t.text)?,
                    None => None,
                };
                let Some(s) = parsed else { return Ok(None) };
                let root_notes = layered::root_notes(&s.pimg);
                let inspect = layered::inspect_pimg(&s.pimg);
                let own = layered::default_own(g, &s.pimg)?;
                let plan = s.plan(g, &s.pimg.shown_with(&own))?;
                let layers = layered::Layers::of_sheet(g, s, Cache::default())?;
                Ok(Some(DrawnSheet { layered: layers.body(export_dir(g, &src)?)?, plan, root_notes, inspect }))
            })();
            match drawn {
                Ok(Some(DrawnSheet { layered: l, plan, root_notes, inspect })) => {
                    let facts = [
                        format!("{}×{}", l.width, l.height),
                        vnab_core::log::items(l.layers.len(), "图层", "layers"),
                        trf!("显示 {}", "{} shown", vnab_core::log::count(plan.parts.len())),
                    ];
                    let (format, enc, crypt, zip) = match &table {
                        Some(TableSource::DataPack) => {
                            let (_, crypt, zip) = pack_format(b);
                            (trf!("{}（数据包）", "{} (data pack)", tr!("图层表", "Layer table")), String::new(), crypt, zip)
                        }
                        Some(TableSource::Text(t)) => {
                            (tr!("图层表", "Layer table").to_owned(), t.kind.encoding(), t.kind.scramble().to_owned(), t.kind.compression())
                        }
                        None => (tr!("图层表", "Layer table").to_owned(), String::new(), String::new(), ""),
                    };
                    let info = line(&format, &enc, &crypt, zip, &facts);
                    let mut c = mk(bytes, info, Body::Layered(l)).with_inspect(inspect);
                    c.notes.extend(root_notes);
                    c.notes.extend(plan.parts.iter().map(|p| compose::source(g, p)));
                    Ok(c)
                }
                Err(e) => {
                    let mut c = script_content(g, &src, embedded_file.as_deref(), &name, bytes, kind, None, forced_read, task, (&line, mk))?;
                    c.notes.push(trf!("无法合成图层表：{e:#}", "cannot compose the layer table: {e:#}"));
                    Ok(c)
                }
                Ok(None) => script_content(g, &src, embedded_file.as_deref(), &name, bytes, kind, None, forced_read, task, (&line, mk)),
            }
        }
        Kind::Tjs2 | Kind::DataPack | Kind::Text => script_content(g, &src, embedded_file.as_deref(), &name, bytes, kind, None, forced_read, task, (&line, mk)),
        Kind::Other if live2d::is_package(b) => match live2d::Package::open_shared(Arc::new(bytes)) {
            Ok(p) => live2d_content(g, &src, &p, &line, task, mk),
            Err(e) => Ok(mk(Vec::new(), line("ZIP", "", "", "", &[format!("{e:#}")]), Body::Info(Vec::new()))),
        },
        Kind::Other if moc3::is_moc3(b) => {
            let m = moc3::Moc3::parse(b)?;
            let info = line(&trf!("Live2D 模型（moc3 第 {} 版）", "Live2D model (moc3 version {})", m.version), "", "", "", &[]);
            let rep = m.inspect_report();
            Ok(mk(bytes, info, Body::text(live2d::describe(&m), None)).with_inspect(rep))
        }
        Kind::Video | Kind::Other => {
            let info = line(tr!("二进制", "Binary"), "", "", "", &[tr!("显示前 64 KB 的十六进制", "hex of the first 64 KB").to_owned()]);
            let hex = hex_dump(b.get(..b.len().min(64 << 10)).unwrap_or_default());
            Ok(mk(bytes, info, Body::text(hex, None)))
        }
    }
}

/// E-mote / 动作：默认姿势（没有总动作的是第一个动作），附带原始 PSB 文本/结构树（`merged`）与检视报告（时间线、Icon 附加键、metadata 与未知帧 mask）。
fn emote_content(p: &emote::Package, line: Info<'_>, task: &Task, mk: impl Fn(Vec<u8>, String, Body) -> Content) -> Result<Content> {
    let plays = p.model.plays();
    let notes = emote::describe(&p.model);
    let rep = emote::inspect(&p.model);
    let (psb_text, psb_tree, _) = p.psb.to_text_tree_and_lines(TABLE_MAX, &[]);
    let tree_opt = (!psb_tree.nodes.is_empty()).then_some(psb_tree);
    let what = if p.model.base.is_some() { "E-mote" } else { tr!("动作", "Motion") };
    let (format, crypt, zip) = psb_format(what, &p.psb);
    let mut c = match plays.first() {
        Some((_, play)) => match p.still(play, 2048, task) {
            Ok(i) => {
                let info = line(&format, "", &crypt, zip, &[format!("{}×{}", i.width, i.height)]);
                let mut c = mk(Vec::new(), info, Body::Image(vec![Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 }]));
                c.merged = Some(Box::new(vnab_core::browse::Merged {
                    info: c.info.clone(),
                    notes: Vec::new(),
                    body: Body::text_with_tree(lines(&psb_text), None, tree_opt).with_syntax(vnab_core::browse::TextSyntax::ValueTree),
                }));
                c
            }
            Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
            Err(e) => {
                let mut c = mk(
                    Vec::new(),
                    line(&format, "", &crypt, zip, &[]),
                    Body::text_with_tree(lines(&psb_text), None, tree_opt).with_syntax(vnab_core::browse::TextSyntax::ValueTree),
                );
                c.notes.push(trf!("画不出默认姿势：{e:#}", "cannot render the default pose: {e:#}"));
                c
            }
        },
        None => mk(
            Vec::new(),
            line(&format, "", &crypt, zip, &[]),
            Body::text_with_tree(lines(&psb_text), None, tree_opt).with_syntax(vnab_core::browse::TextSyntax::ValueTree),
        ),
    };
    c.notes.extend(notes);
    c.merge_inspect(rep);
    Ok(c)
}

/// Live2D 的包：合法模型包返回交互式骨架分析页（[`Body::Live2d`]）与完整结构化检视报告；纯贴图集 / 普通 ZIP 仍列文件清单。
fn live2d_content(
    g: &Game, src: &Source<'_>, p: &live2d::Package, line: Info<'_>, task: &Task, mk: impl Fn(Vec<u8>, String, Body) -> Content,
) -> Result<Content> {
    let Some(name) = p.model3()?.map(str::to_owned) else {
        let list = p.zip.entries.iter().map(|e| format!("{} · {}", e.name, size(e.size))).collect();
        return Ok(mk(Vec::new(), line("ZIP", "", "", "", &[vnab_core::log::items(p.zip.entries.len(), "文件", "files")]), Body::Info(list)));
    };
    let mut motions: Vec<String> = Vec::new();
    let mut textures = 0usize;
    for e in &p.zip.entries {
        let low = e.name.to_lowercase();
        if low.ends_with(".motion3.json") {
            let leaf = e.name.rsplit('/').next().unwrap_or(&e.name);
            let stem = leaf.get(..leaf.len().saturating_sub(".motion3.json".len())).unwrap_or(leaf);
            motions.push(stem.to_owned());
        } else if low.ends_with(".ktx") || low.ends_with(".png") {
            textures += 1;
        }
    }
    let mut facts = vec![vnab_core::log::items(p.zip.entries.len(), "文件", "files")];
    if textures > 0 {
        facts.push(vnab_core::log::items(textures, "贴图", "textures"));
    }
    facts.push(vnab_core::log::items(motions.len(), "动作", "motions"));
    let info = line(tr!("Live2D（ZIP 包）", "Live2D (ZIP package)"), "", "", "", &facts);
    let mut notes: Vec<String> = vec![name];
    notes.extend(motions.into_iter().map(|n| trf!("动作 {n}", "motion {n}")));
    task.check()?;
    // 检视报告由前端解码 `Body::Live2d` 时在同一轮模型加载中一并构建（避免重复解压 ZIP 与二次解析 moc3/motion3）。
    let export_dir = export_dir(g, src)?;
    let bytes = p.bytes_arc();
    let body = Body::Live2d(vnab_core::browse::Live2d {
        bytes: bytes.clone(),
        mosaic_tag: Some("mosaic".into()),
        mosaic_cell: crate::live2d::MOSAIC,
        premultiplied: false,
        export_dir,
    });
    let mut c = mk(Vec::new(), info, body);
    c.bytes = bytes;
    c.notes.extend(notes);
    Ok(c)
}

/// 分层图 / Live2D 导出的默认文件夹：游戏封包里的成员是 `<工作目录>\pic\layers\<成员>\`（和命令行 `pic compose` 一样）；
/// 别处的文件不定（None，由前端定）。
fn export_dir(g: &Game, src: &Source<'_>) -> Result<Option<PathBuf>> {
    let Source::Entry(KrkrLoc::Entry { arc, member, .. }) = src else { return Ok(None) };
    if g.index_of(&arc.path).is_none() {
        return Ok(None);
    }
    Ok(Some(crate::cmd::layers_dir(g, member)?))
}

/// 游戏自己封包里的成员。
fn place(g: &Game, src: &Source<'_>) -> Option<(usize, usize)> {
    let Source::Entry(KrkrLoc::Entry { arc, index, .. }) = src else { return None };
    Some((g.index_of(&arc.path)?, *index))
}

/// 信息行：格式、编码、加密 / 混淆、压缩（封包里存放的过滤器、zlib 由它加上）、其他（尺寸、时长……）。
type Info<'a> = &'a dyn Fn(&str, &str, &str, &str, &[String]) -> String;

/// 两样都有时用 ` + ` 连起来（封包的过滤器 + 文件自己的加密）。
fn both(a: &str, b: &str) -> String {
    match (a.is_empty(), b.is_empty()) {
        (true, _) => b.to_owned(),
        (_, true) => a.to_owned(),
        _ => format!("{a} + {b}"),
    }
}

/// 封包成员存放时的（过滤器的名字，压缩）：过滤器是 XP3 的全局过滤器（[`crate::keys::Scheme::name`] 是算法名），
/// 压缩是 XP3 的 zlib 段。磁盘上的文件、包里的文件都是空的。
fn storage(src: &Source<'_>) -> (String, &'static str) {
    let Source::Entry(KrkrLoc::Entry { arc, index, .. }) = src else { return (String::new(), "") };
    let Ok(a) = arc.open() else { return (String::new(), "") };
    let crypt = match &a.scheme {
        Some(crate::keys::Scheme::Plain) => String::new(),
        Some(s) => s.name().to_owned(),
        None => tr!("过滤器不明", "unknown filter").to_owned(),
    };
    let zip = if a.entry(*index).is_ok_and(|e| e.packed()) { "zlib" } else { "" };
    (crypt, zip)
}

/// 查找音频同级 `.sli`（Sound Loop Information）：
/// 优先匹配 `<原名>.sli`（如 `bgm01.ogg.sli`），其次 `<stem>.ogg.sli` / `<stem>.opus.sli` / `<stem>.wav.sli` / `<stem>.sli`。
fn find_sibling_sli(g: &Game, src: &Source<'_>, name: &str) -> Option<(String, sli::Sli)> {
    let build_candidates = |full: &str| -> Vec<String> {
        let mut cands = Vec::new();
        let mut push = |s: String| {
            if !cands.iter().any(|x: &String| x.eq_ignore_ascii_case(&s)) {
                cands.push(s);
            }
        };
        let leaf = crate::game::leaf_of(full);
        push(format!("{full}.sli"));
        push(format!("{leaf}.sli"));
        for base in [full, leaf] {
            let stem = base.rsplit_once('.').map_or(base, |x| x.0);
            for suf in [".ogg.sli", ".opus.sli", ".wav.sli", ".sli"] {
                push(format!("{stem}{suf}"));
            }
        }
        cands
    };

    match src {
        Source::File(p) => {
            let parent = p.parent()?;
            let file_name = p.file_name()?.to_string_lossy();
            for cand in build_candidates(&file_name) {
                let path = parent.join(&cand);
                if path.is_file()
                    && let Ok(raw) = crate::fsx::read(&path)
                    && let Ok(decoded) = text::decode(&raw, g.encoding)
                {
                    let parsed = sli::Sli::parse(&decoded.text);
                    if !parsed.is_empty() {
                        return Some((cand, parsed));
                    }
                }
            }
            None
        }
        Source::Entry(KrkrLoc::Entry { member, .. }) => {
            for cand in build_candidates(member) {
                if let Some((sa, si)) = g.find(&cand)
                    && let Ok(arc) = g.archive(sa)
                    && let Ok(raw) = arc.read(si)
                    && let Ok(decoded) = text::decode(&raw, g.encoding)
                {
                    let parsed = sli::Sli::parse(&decoded.text);
                    if !parsed.is_empty() {
                        let shown = arc.entry(si).map_or_else(|_| cand.clone(), |e| crate::game::leaf_of(&e.name).to_owned());
                        return Some((shown, parsed));
                    }
                }
            }
            None
        }
        _ => {
            for cand in build_candidates(name) {
                if let Some((sa, si)) = g.find(&cand)
                    && let Ok(arc) = g.archive(sa)
                    && let Ok(raw) = arc.read(si)
                    && let Ok(decoded) = text::decode(&raw, g.encoding)
                {
                    let parsed = sli::Sli::parse(&decoded.text);
                    if !parsed.is_empty() {
                        let shown = arc.entry(si).map_or_else(|_| cand.clone(), |e| crate::game::leaf_of(&e.name).to_owned());
                        return Some((shown, parsed));
                    }
                }
            }
            None
        }
    }
}

/// 图片的格式名：TLG 写出版本和它自己的压缩（TLG5 是 LZSS 滑动窗口，TLG6 是 Golomb 码 + 色彩滤波，照 LoadTLG.cpp），
/// 套着 TLG0 的写出来；改了记号的（XXXYYY、XXXZZZ，宽高另异或 0xAB、0xAC）写在混淆里；KTX 写出纹理内部格式。
fn image_format(f: crate::images::Format, b: &[u8]) -> (String, &'static str) {
    if f == crate::images::Format::Ktx {
        if let Some((fmt, _, _)) = vnab_model::texture::ktx_info(b) {
            return (format!("KTX（{}）", vnab_model::texture::format_name(fmt)), "");
        }
        return (f.name().to_owned(), "");
    }
    if f != crate::images::Format::Tlg {
        if matches!(f, crate::images::Format::TlgMux | crate::images::Format::TlgQoi) {
            return (format!("{}（QOI）", f.name()), "");
        }
        return (f.name().to_owned(), "");
    }
    let Ok(h) = crate::tlg::header(b) else { return ("TLG".to_owned(), "") };
    let algo = if h.version == 5 { "LZSS" } else { tr!("Golomb 码 + 色彩滤波", "Golomb codes + colour filters") };
    let box_ = if h.container { tr!("，套着 TLG0", ", in TLG0") } else { "" };
    let masked = if h.masked { tr!("改过的记号，宽高异或 0xAB / 0xAC", "changed signature, size XORed with 0xAB / 0xAC") } else { "" };
    (format!("TLG{}（{algo}{box_}）", h.version), masked)
}

/// 声音的采样率、声道、时长。
fn audio_facts(a: &vnab_core::browse::Audio) -> Vec<String> {
    vec![format!("{} Hz", a.rate), trf!("{} 声道", "{} ch", a.channels.len()), clock(a.seconds())]
}

/// PSB 的（格式，加密，压缩）：版本；加密是 xorshift128 密钥流（psb.rs 的 `Stream`）；外壳 mdf / PSZ 是 zlib。
fn psb_format(what: &str, p: &Psb) -> (String, String, &'static str) {
    let format = trf!("{what}（PSB 第 {} 版）", "{what} (PSB version {})", p.version);
    let crypt = p.crypt.map_or_else(String::new, |c| trf!("xorshift128 异或，密钥 0x{:08X}", "xorshift128 XOR, key 0x{:08X}", c.key));
    let zip = match p.shell {
        Shell::None => "",
        Shell::Mdf => "zlib（mdf）",
        Shell::Psz(_) => "zlib（PSZ）",
        Shell::Lz4 => "LZ4",
    };
    (format, crypt, zip)
}

/// 数据包（PackinOne）的（格式，加密，压缩）：加密 1–3 是 ChaCha8 / 12 / 20 后接 xorshift32 扩展的块，4–6 不扩展；压缩是 LZ4。
fn pack_format(b: &[u8]) -> (String, String, &'static str) {
    let format = tr!("数据包（PackinOne）", "Data pack (PackinOne)").to_owned();
    let Ok(p) = crate::datapack::Pack::parse(b, b"") else { return (format, String::new(), "") };
    let h = &p.header;
    let crypt = match h.crypt {
        0 => String::new(),
        m @ 1..=3 => trf!("ChaCha{} + xorshift32 扩展", "ChaCha{} + xorshift32 extension", [8, 12, 20][usize::from(m - 1)]),
        m => format!("ChaCha{}", [8, 12, 20][usize::from((m - 4).min(2))]),
    };
    (format, crypt, if h.lz4 { "LZ4" } else { "" })
}

/// 文本按扩展名的叫法（引擎按扩展名决定怎么读：`.ks` 是 KAG、`.tjs` 是 TJS 源码）。
fn text_format(name: &str) -> &'static str {
    match ext_of(name).as_str() {
        "ks" => tr!("KAG 剧本", "KAG scenario"),
        "tjs" => tr!("TJS 源码", "TJS source"),
        "dref" => tr!("叠图定义文本（dref）", "Stacked picture definition (dref)"),
        "sli" => tr!("音频循环信息（sli）", "Sound loop info (sli)"),
        "sinfo" => tr!("立绘定义（sinfo）", "Stand definition (sinfo)"),
        "stand" => tr!("立绘清单（stand）", "Stand list (stand)"),
        "cf" => tr!("引擎配置（cf）", "Engine config (cf)"),
        "sig" => tr!("数字签名（sig）", "Signature (sig)"),
        "log" => tr!("日志（log）", "Log (log)"),
        "json" => "JSON",
        "csv" => "CSV",
        "ini" => "INI",
        _ => tr!("文本", "Text"),
    }
}

/// 将叠图计划中的各张参与图按角色（底图 / 差分）写入属性区，避免只显示无标签的裸路径。
fn append_plan_part_notes(notes: &mut Vec<String>, g: &Game, plan: &compose::Plan) {
    let total = plan.parts.len();
    for (idx, p) in plan.parts.iter().enumerate() {
        let label = if idx == 0 {
            tr!("底图", "Base image").to_owned()
        } else if total == 2 {
            tr!("差分", "Diff layer").to_owned()
        } else {
            trf!("差分 #{idx}", "Diff #{idx}")
        };
        let src = compose::source(g, p);
        let value = if (p.left, p.top) != (0, 0) { trf!("{src}（位移 {}, {}）", "{src} (offset {}, {})", p.left, p.top) } else { src };
        notes.push(vnab_core::browse::prop(&label, value));
    }
}

/// 封包成员的说明：偏移、压缩、加密、校验、来源封包或 update 覆盖链。
fn member_notes(g: &Game, src: &Source<'_>) -> Vec<String> {
    use vnab_core::browse::prop;
    let Source::Entry(KrkrLoc::Entry { arc, index, .. }) = src else { return Vec::new() };
    let Ok(a) = arc.open() else { return Vec::new() };
    let Ok(e) = a.entry(*index) else { return Vec::new() };
    let at = e.segments.first().map_or(0, |s| s.offset);
    let storage = if e.packed() { trf!("zlib，{} → {}", "zlib, {} → {}", size(e.size), size(e.stored)) } else { tr!("未压缩", "None").to_owned() };
    let scheme = match &a.scheme {
        Some(s) => s.name(),
        None => tr!("未识别", "unidentified"),
    };
    let mut out = vec![
        prop(tr!("偏移", "Offset"), format!("0x{at:X}")),
        prop(tr!("压缩", "Compression"), storage),
        prop(tr!("加密", "Encryption"), scheme),
        prop(tr!("校验", "Checksum"), format!("Adler-32 = {:08X}", e.adler)),
    ];
    let update_chain = place(g, src).and_then(|(k, i)| {
        let base = if let Some((chain, cur)) = g.override_chain(k, i) {
            let last = chain.len().saturating_sub(1);
            let parts: Vec<String> = chain
                .into_iter()
                .enumerate()
                .map(|(idx, name)| if cur != last && idx == cur { trf!("{name}（当前）", "{name} (viewing)") } else { name })
                .collect();
            Some(parts.join(" → "))
        } else if let Some(update) = g.update(k, i) {
            let cur_arc = g.shown(&arc.path);
            let target = g.replaced_by(k, i).unwrap_or(update);
            Some(format!("{cur_arc} → {target}"))
        } else {
            g.overridden_base(k, i).map(|(_, _, base_name)| format!("{base_name} → {}", g.shown(&arc.path)))
        };
        let note = g.override_reason(k, i).and_then(crate::override_rules::OverrideReason::short_note);
        match (base, note) {
            (Some(chain), Some(n)) => Some(format!("{chain}（{n}）")),
            (Some(chain), None) => Some(chain),
            (None, Some(n)) => Some(n),
            (None, None) => None,
        }
    });
    match update_chain {
        Some(chain) => out.push(prop("update", chain)),
        None => out.push(prop(tr!("所在封包", "Archive"), g.shown(&arc.path))),
    }
    out
}

/// 游戏目录里的存档：存档目录里的，别处只认藏在图里的。
pub fn save_file(g: &Game, p: &Path, b: &[u8]) -> Option<save::Save> {
    if p.starts_with(&g.work) {
        return None;
    }
    let here = p.parent().is_some_and(|d| save::dirs(g).iter().any(|x| x == d));
    save::Save::parse(b).filter(|s| here || s.shell != save::Shell::Plain)
}

/// 存档：与 `save export` 相同的文本，改了存进工作稿 `save\wk`，压回到 `save\out`。
fn save_content(g: &Game, p: &Path, s: &save::Save, bytes: Vec<u8>, line: Info<'_>, mk: impl Fn(Vec<u8>, String, Body) -> Content) -> Result<Content> {
    let shell = match s.shell {
        save::Shell::Plain => "",
        save::Shell::Bmp => "BMP",
        save::Shell::Png => "PNG",
        save::Shell::Jpeg => "JPEG",
    };
    let format = if shell.is_empty() { tr!("存档", "Save").to_owned() } else { trf!("存档（藏在 {shell} 里）", "Save (hidden in a {shell})") };
    // 内容是数据包（PackinOne）或 `FE FE` 文本：照它们的写法写出加密、压缩。
    let info = if crate::datapack::is_datapack(&s.body) {
        let (_, crypt, zip) = pack_format(&s.body);
        line(&format, "", &crypt, zip, &[])
    } else {
        let t = text::decode(&s.body, None).ok();
        let (enc, scr, zip) = t.as_ref().map_or((String::new(), "", ""), |t| (t.kind.encoding(), t.kind.scramble(), t.kind.compression()));
        line(&format, &enc, scr, zip, &[])
    };
    let edit = Edit { saved: save::work_of(g, p)?, kind: format!("{EDIT_SAVE}:{}", p.display()), game: Some(g.root.clone()) };
    Ok(Content { edit: Some(edit), ..mk(bytes, info, Body::text(lines(&s.to_text()?), None)) })
}

/// 构造剧本台词提取表（`编号 / 种类 / 文本 / 备注`，`TableKind::Grid` 避免误触发平铺伪结构树）。
fn dialogue_table(rows: Vec<(usize, Vec<String>)>) -> Option<Table> {
    (!rows.is_empty()).then(|| {
        Table::grid(vec![tr!("编号", "Id").to_owned(), tr!("种类", "Kind").to_owned(), tr!("文本", "Text").to_owned(), tr!("备注", "Note").to_owned()], rows)
    })
}

/// 预计算所有 `\n` 的字节位置，使字节偏移到 0-based 行号的批量换算为 O(N log N)。
fn newline_positions(text: &str) -> Vec<usize> {
    text.as_bytes().iter().enumerate().filter_map(|(i, &b)| (b == b'\n').then_some(i)).collect()
}

fn line_of_offset(newlines: &[usize], offset: usize) -> usize {
    newlines.partition_point(|&pos| pos < offset)
}

/// 单击带内嵌文件的 `.exe` / `.dll` / `.tpm` 时的预览：PE 概要 + 内嵌文件清单（提示双击打开）+ 开头十六进制。
fn load_embedded_dir(g: &Game, exe: &Path, storage: &str, loc: &Loc) -> Result<Content> {
    use std::io::Read as _;
    let len = std::fs::metadata(exe).map_or(0, |m| m.len());
    let mut head = Vec::new();
    let mut notes = Vec::new();
    if let Err(e) = std::fs::File::open(exe).and_then(|f| f.take(64 << 10).read_to_end(&mut head)) {
        notes.push(vnab_core::browse::prop(tr!("读取警告", "Read warning"), format!("{e}")));
    }
    let mut extra = Vec::new();
    notes.push(vnab_core::browse::prop(
        tr!("操作提示", "Hint"),
        tr!("双击此文件（或按回车 / →）打开查看并编辑内嵌文件", "Double-click (or Enter / →) to open and edit embedded files"),
    ));
    let mut lines_out = Vec::new();
    if let Ok(Some(crate::pe::PeWithOverlay { pe: pe_bytes, overlay, origin })) = crate::pe::read_pe_with_overlay_wrapped(exe, 64 << 10) {
        if let Some(img) = crate::pe::Image::parse(&pe_bytes) {
            let arch = match img.machine {
                0x14C => "PE32 (x86)",
                0x8664 => "PE32+ (x64)",
                _ => "PE",
            };
            extra.push(arch.to_owned());
            extra.push(vnab_core::log::items(img.sections.len(), "个节", "sections"));
            notes.push(vnab_core::browse::prop(tr!("体系结构", "Architecture"), arch));
            let sec_names: Vec<&str> = img.sections.iter().map(|s| s.name.as_str()).collect();
            notes.push(vnab_core::browse::prop(tr!("PE 节表", "Sections"), sec_names.join(", ")));
            if let Some(wrapper) = origin.wrapper_note() {
                notes.push(vnab_core::browse::prop(tr!("外层封装", "Outer wrapper"), wrapper));
            }
        }
        let files = crate::embedded::try_read_cached(&g.root)
            .and_then(|groups| groups.into_iter().find(|gr| gr.exe == exe).map(|gr| gr.files))
            .unwrap_or_else(|| crate::embedded::extract_from_pe_opts(exe, &pe_bytes, &overlay, &origin));
        notes.push(vnab_core::browse::prop(tr!("内嵌文件", "Embedded files"), vnab_core::log::items(files.len(), "个", "files")));
        lines_out.push(trf!(
            "{storage} 内嵌文件（{}，双击该项打开；修改将安全输出到 {}）：",
            "Embedded files in {storage} ({}; double-click to open; edits write safely to {}):",
            vnab_core::log::items(files.len(), "个", "files"),
            vnab_core::workplace::ARCHIVE_OUT.note()
        ));
        lines_out.push(String::new());
        for f in &files {
            let mode = if f.is_editable() { tr!("可修改", "editable") } else { tr!("只读", "read-only") };
            lines_out.push(format!("  {:<24} {:>10}   [{}]   {}", f.name, size(f.bytes.len() as u64), mode, f.source));
        }
    } else {
        lines_out.push(trf!("无法解析 {storage} 的 PE 结构", "Cannot parse PE structure of {storage}"));
    }
    let info = info_line(tr!("可执行 / 模块（PE）", "Executable / Module (PE)"), "", "", "", Some(len), &extra);
    Ok(Content {
        key: loc.cache_key(),
        name: storage.to_owned(),
        bytes: Arc::new(head),
        info,
        notes,
        body: Body::Info(lines_out),
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    })
}

/// 脚本、PSB、文本：与 `scr export` 相同的文本；游戏封包里与 exe/dll 内嵌的文本都可以改了写回工作目录。
#[allow(clippy::too_many_arguments)]
fn script_content(
    g: &Game, src: &Source<'_>, embedded: Option<&crate::embedded::EmbeddedFile>, name: &str, bytes: Vec<u8>, kind: Kind, parsed_psb: Option<Psb>,
    read: Option<Codepage>, task: &Task, (line, mk): (Info<'_>, impl Fn(Vec<u8>, String, Body) -> Content),
) -> Result<Content> {
    let mut psb_holder = match kind {
        Kind::Psb => Some(match parsed_psb {
            Some(p) => p,
            None => g.parse_psb(&bytes)?,
        }),
        _ => None,
    };
    let mut scn_entries = psb_holder.as_ref().filter(|p| scn::is_scn(p)).and_then(|p| scn::entries(p).ok());
    let (full, lossy, mut tree, scn_lines) = if let Some(p) = &psb_holder {
        let target_paths: Vec<&[crate::psb::Step]> =
            scn_entries.as_deref().map_or_else(Vec::new, |entries| entries.iter().take(TABLE_MAX).map(|e| e.path.as_slice()).collect());
        let (txt, tree, line_hits) = p.to_text_tree_and_lines(TABLE_MAX, &target_paths);
        (txt, None, (!tree.nodes.is_empty()).then_some(tree), line_hits)
    } else {
        let (txt, l) = g.script_text(name, &bytes, read)?;
        (txt, l, None, Vec::new())
    };
    let list = lines(&full);
    let mut inspect_opt: Option<vnab_core::inspect::InspectReport> = None;
    let mut extra_notes: Vec<String> = Vec::new();
    let (info, table) = match kind {
        Kind::Tjs2 => {
            let info = line(tr!("TJS2 字节码", "TJS2 bytecode"), "", "", "", &[]);
            // 主文本默认是反编译源码；反编译成功时在次级表格标签里附带反汇编，供高级用户查指令。
            let is_disasm = full.trim_start_matches('\u{FEFF}').trim_start().starts_with(".tjs2 ");
            let table = if !is_disasm {
                crate::tjs2::disassemble(&bytes).ok().map(|disasm| {
                    let rows = disasm.lines().take(TABLE_MAX).enumerate().map(|(n, l)| (n, vec![l.replace('\t', "    ")])).collect();
                    Table::grid(vec![tr!("TJS2 反汇编", "TJS2 disassembly").to_owned()], rows)
                })
            } else {
                None
            };
            (info, table)
        }
        Kind::Psb => {
            let p = psb_holder.take().ok_or_else(|| anyhow::anyhow!("{}", tr!("缺少已解析的 PSB 数据", "missing parsed PSB")))?;
            let is_scn = scn::is_scn(&p);
            let what = if is_scn { tr!("SCN 剧本", "SCN scenario") } else { "PSB" };
            let (format, crypt, zip) = psb_format(what, &p);
            let info = line(&format, "", &crypt, zip, &[vnab_core::log::items(p.resources.len() + p.extras.len(), "资源", "resources")]);
            // SCN 剧本复用已解析的 Psb 与单次遍历收集的精确行号（不受结构树 TABLE_MAX 节点截断影响）。
            let table = scn_entries.take().and_then(|entries| {
                let src_msg = msg::Source::Scn { psb: Box::new(p), entries };
                let msg_lines = src_msg.lines();
                let rows: Vec<(usize, Vec<String>)> = msg_lines
                    .into_iter()
                    .enumerate()
                    .take(TABLE_MAX)
                    .map(|(n, l)| {
                        let ln = scn_lines.get(n).copied().flatten().unwrap_or(0);
                        (ln, vec![format!("{n:08}"), l.kind.to_owned(), l.text, l.note])
                    })
                    .collect();
                dialogue_table(rows)
            });
            (info, table)
        }
        Kind::DataPack => {
            let (format, crypt, zip) = pack_format(&bytes);
            (line(&format, "", &crypt, zip, &[]), None)
        }
        _ => {
            let t = text::decode(&bytes, read)?;
            let ext = ext_of(name);
            let info = line(text_format(name), &t.kind.encoding(), t.kind.scramble(), t.kind.compression(), &[]);
            let table = match ext.as_str() {
                "ks" => match g.world_task(task) {
                    Ok(world) => {
                        task.check()?;
                        crate::ks::entries(&t.text, &world).ok().and_then(|entries| {
                            let src_msg = msg::Source::Ks { text: t, entries };
                            let msg_lines = src_msg.lines();
                            let msg::Source::Ks { text: ks_text, entries } = src_msg else { return None };
                            let newlines = newline_positions(&ks_text.text);
                            let rows: Vec<(usize, Vec<String>)> = msg_lines
                                .into_iter()
                                .zip(entries.iter())
                                .enumerate()
                                .take(TABLE_MAX)
                                .map(|(n, (l, e))| {
                                    let ln = e.span.as_ref().map_or(0, |sp| line_of_offset(&newlines, sp.start));
                                    (ln, vec![format!("{n:08}"), l.kind.to_owned(), l.text, l.note])
                                })
                                .collect();
                            dialogue_table(rows)
                        })
                    }
                    Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
                    Err(e) => {
                        extra_notes.push(vnab_core::browse::prop(tr!("台词提取警告", "Dialogue parse warning"), format!("{e:#}")));
                        None
                    }
                },
                "sli" => {
                    let parsed = sli::Sli::parse(&t.text);
                    if !parsed.is_empty() {
                        if tree.is_none() {
                            tree = parsed.to_tree();
                        }
                        inspect_opt = Some(parsed.to_inspect(None, None));
                        parsed.to_table()
                    } else {
                        None
                    }
                }
                "" if t.text.trim_start_matches('\u{FEFF}').starts_with("#2.00") => {
                    let parsed = sli::Sli::parse(&t.text);
                    if !parsed.is_empty() {
                        if tree.is_none() {
                            tree = parsed.to_tree();
                        }
                        inspect_opt = Some(parsed.to_inspect(None, None));
                        parsed.to_table()
                    } else {
                        None
                    }
                }
                "sinfo" => {
                    if let Ok(parsed) = sinfo::Sinfo::parse(&t.text) {
                        for (d, p, f) in parsed.diff_faces() {
                            extra_notes.push(vnab_core::browse::prop("diffface", format!("{d}/{p} → {f}")));
                        }
                        for (grp, items) in parsed.add_groups() {
                            extra_notes.push(vnab_core::browse::prop(&format!("addgroup:{grp}"), items.join(", ")));
                        }
                        inspect_opt = Some(parsed.inspect_report());
                    }
                    None
                }
                "stand" => {
                    if let Ok(entries) = sinfo::stand_entries(&t.text) {
                        for e in &entries {
                            if !e.extra.is_empty() {
                                let kv = e.extra.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
                                extra_notes.push(vnab_core::browse::prop(&format!("stand:{}", e.name), format!("{} ({kv})", e.filename)));
                            }
                        }
                        inspect_opt = Some(sinfo::inspect_stand(&entries));
                    }
                    None
                }
                _ => None,
            };
            (info, table)
        }
    };
    let edit = if let Some(emb) = embedded.filter(|f| f.is_editable()) {
        let saved = crate::embedded::out_exe_path(&g.work, &g.root, emb)?;
        Some(Edit { saved, kind: format!("{EDIT_EMBEDDED}:{}|{}", emb.exe_name, emb.name), game: Some(g.root.clone()) })
    } else {
        match src {
            Source::Entry(KrkrLoc::Entry { arc, member, .. }) if g.index_of(&arc.path).is_some() => {
                let a = arc.open()?;
                let saved = crate::cmd::text_path(&crate::cmd::out_dir(g, Text::Scr.wk(), &a), member)?;
                Some(Edit { saved, kind: format!("{EDIT_SCRIPT}:{}", arc.path.display()), game: Some(g.root.clone()) })
            }
            Source::File(p) if p.starts_with(&g.work) && kind == Kind::Text && std::str::from_utf8(&bytes).is_ok() => {
                Some(Edit { saved: p.to_path_buf(), kind: EDIT_FILE.to_owned(), game: Some(g.root.clone()) })
            }
            _ => None,
        }
    };
    let (diff, diff_note) = update_diff(g, src, &list, read);
    if let Some(note) = diff_note {
        extra_notes.push(vnab_core::browse::prop(tr!("差异对比失败", "Diff failed"), note));
    }
    let syntax = match kind {
        Kind::Tjs2 => Some(if full.trim_start_matches('\u{FEFF}').trim_start().starts_with(".tjs2 ") {
            vnab_core::browse::TextSyntax::Disasm
        } else {
            vnab_core::browse::TextSyntax::CStyle
        }),
        Kind::Psb | Kind::DataPack => Some(vnab_core::browse::TextSyntax::ValueTree),
        _ => {
            let low = name.to_ascii_lowercase();
            match ext_of(name).as_str() {
                "tjs" | "tjs2" => Some(vnab_core::browse::TextSyntax::CStyle),
                "asd" => Some(vnab_core::browse::TextSyntax::TagScript),
                "ks" => Some(vnab_core::browse::TextSyntax::Plain),
                "txt" if low.ends_with(".tjs.txt") || low.ends_with(".tjs2.txt") => Some(vnab_core::browse::TextSyntax::CStyle),
                _ => None,
            }
        }
    };
    let mut body = Body::text_with_tree(list, table, tree);
    if let Some(hint) = syntax {
        body = body.with_syntax(hint);
    }
    let mut c = attach_inspect(Content { edit, diff, ..mk(bytes, info, body) }, inspect_opt);
    // 按读取编码有解不出的字节：显示出来（换个读取编码再看）。
    c.notes.extend(lossy);
    c.notes.extend(extra_notes);
    Ok(c)
}

/// 文本 / 脚本 update 相对被替换原版的行级差异；原版读取或解码失败时附带错误说明。
fn update_diff(g: &Game, src: &Source<'_>, new_lines: &[String], read: Option<Codepage>) -> (Option<Box<vnab_core::diff::TextDiff>>, Option<String>) {
    let Some((a, idx)) = place(g, src) else { return (None, None) };
    let Some((oa, oi, base_name)) = g.overridden_base(a, idx) else { return (None, None) };
    let res = (|| -> Result<vnab_core::diff::TextDiff> {
        let old_arc = g.archive(oa)?;
        let old_name = old_arc.entry(oi)?.name.clone();
        let old_bytes = old_arc.read(oi)?;
        let (old_text, _) = g.script_text(&old_name, &old_bytes, read)?;
        Ok(vnab_core::diff::diff_lines(&lines(&old_text), new_lines, base_name))
    })();
    match res {
        Ok(d) => (Some(Box::new(d)), None),
        Err(e) => (None, Some(format!("{e:#}"))),
    }
}

/// 差分图（`.dpak` 里被 `.dref` 作为差分引用的资源、普通图片被 `.dref` 作为差分引用、或带 `.pos` 的差分）拼合到整图，
/// 填入 [`Content::merged`]，受全局设置“预览时拼合差分”控制。
fn build_merged_diff(
    g: &Game, cache: &Cache, loc: &Loc, src: &Source<'_>, (format, crypt, dim): (&str, &str, &str), line: Info<'_>, base_notes: &[String],
) -> (Option<Box<vnab_core::browse::Merged>>, Option<String>) {
    // 1. `.dpak` 资源：若被 `.dref` 作为第 2 行（差分）引用，则按 `.dref` 拼到底图上。
    if let Some(KrkrLoc::DpakRes { member, key, .. }) = loc.engine::<KrkrLoc>() {
        let refs = match g.dref_for_dpak_diff(member, key) {
            Ok(v) if !v.is_empty() => v,
            Ok(_) => return (None, None),
            Err(e) => return (None, Some(trf!("拼合差分失败 — {e:#}", "Diff merge failed — {e:#}"))),
        };
        return render_dref_merged(g, cache, &refs, (format, crypt, dim), line, base_notes);
    }
    // 2. 普通封包成员：优先检查 `.pos` 叠图（无 `.pos` 时零磁盘读取），其次检查是否被 `.dref` 作为第 2 行（差分）引用。
    let Some((a, idx)) = place(g, src) else { return (None, None) };
    if let Ok(Some(plan)) = compose::pos_plan(g, a, idx)
        && plan.parts.len() > 1
    {
        return match compose::render(g, cache, &plan) {
            Ok(img) => {
                let extra = [dim.to_owned(), trf!("拼合后 {}×{}", "merged {}×{}", img.width, img.height)];
                let info = line(format, "", crypt, "", &extra);
                let mut notes = base_notes.to_vec();
                let diff_part = plan.parts.last();
                let base_part = plan.parts.first();
                let summary = match (base_part, diff_part) {
                    (Some(bp), Some(dp)) => {
                        trf!("底图 {} + 差分，位移 ({}, {})", "base {} + diff, offset ({}, {})", crate::game::leaf_of(&bp.name), dp.left, dp.top)
                    }
                    _ => tr!("已按 .pos 拼合", "merged by .pos").to_owned(),
                };
                notes.push(vnab_core::browse::prop_hint(
                    tr!("拼合差分", "Merged diff"),
                    summary,
                    tr!(
                        "受设置“预览时拼合差分”控制，关闭后只显示这一张差分原图；列表和导出始终用这一张自己",
                        "Controlled by 'Merge diffs in the preview'; disable it to inspect the standalone diff image; lists and exports always use this image itself"
                    ),
                ));
                append_plan_part_notes(&mut notes, g, &plan);
                let body = Body::Image(vec![Frame { width: img.width, height: img.height, channels: 4, pixels: img.rgba, delay_ms: 0 }]);
                (Some(Box::new(vnab_core::browse::Merged { info, notes, body })), None)
            }
            Err(e) => (None, Some(trf!("拼合差分失败 — {e:#}", "Diff merge failed — {e:#}"))),
        };
    }
    if let Source::Entry(KrkrLoc::Entry { member, .. }) = src {
        let refs = match g.dref_for_member_diff(member) {
            Ok(v) if !v.is_empty() => v,
            Ok(_) => return (None, None),
            Err(e) => return (None, Some(trf!("拼合差分失败 — {e:#}", "Diff merge failed — {e:#}"))),
        };
        return render_dref_merged(g, cache, &refs, (format, crypt, dim), line, base_notes);
    }
    (None, None)
}

fn render_dref_merged(
    g: &Game, cache: &Cache, refs: &[(usize, usize, String)], (format, crypt, dim): (&str, &str, &str), line: Info<'_>, base_notes: &[String],
) -> (Option<Box<vnab_core::browse::Merged>>, Option<String>) {
    let mut last_err: Option<anyhow::Error> = None;
    for &(da, di, ref dref_member) in refs {
        match compose::plan(g, cache, da, di) {
            Ok(Some(plan)) if plan.parts.len() > 1 => match compose::render(g, cache, &plan) {
                Ok(img) => {
                    let extra = [dim.to_owned(), trf!("拼合后 {}×{}", "merged {}×{}", img.width, img.height)];
                    let info = line(format, "", crypt, "", &extra);
                    let mut notes = base_notes.to_vec();
                    let dref_leaf = crate::game::leaf_of(dref_member);
                    let more = if refs.len() > 1 { trf!(" 等 {} 个 .dref", " and {} more .dref", refs.len()) } else { String::new() };
                    let detail = match (plan.parts.first(), plan.parts.last()) {
                        (Some(bp), Some(dp)) => trf!(
                            "{dref_leaf}{more}（底图 {}，位移 ({}, {})）",
                            "{dref_leaf}{more} (base {}, offset ({}, {}))",
                            crate::game::leaf_of(&bp.name),
                            dp.left,
                            dp.top
                        ),
                        _ => format!("{dref_leaf}{more}"),
                    };
                    notes.push(vnab_core::browse::prop_hint(
                        tr!("拼合差分", "Merged diff"),
                        detail,
                        tr!(
                            "受设置“预览时拼合差分”控制，关闭后只显示这一张差分原图；列表和导出始终用这一张自己",
                            "Controlled by 'Merge diffs in the preview'; disable it to inspect the standalone diff image; lists and exports always use this image itself"
                        ),
                    ));
                    append_plan_part_notes(&mut notes, g, &plan);
                    let body = Body::Image(vec![Frame { width: img.width, height: img.height, channels: 4, pixels: img.rgba, delay_ms: 0 }]);
                    return (Some(Box::new(vnab_core::browse::Merged { info, notes, body })), None);
                }
                Err(e) => last_err = Some(e),
            },
            Ok(_) => {}
            Err(e) => last_err = Some(e),
        }
    }
    let err = last_err.map(|e| trf!("拼合差分失败 — {e:#}", "Diff merge failed — {e:#}"));
    (None, err)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::browse::tree::ArcRef;
    use crate::samples::TempDir;

    #[test]
    fn preview_sli_linking_tft_ktx_sinfo_stand_and_emote_inspect() {
        let t = TempDir::new("content_inspect");
        // 1) WAV（8000 采样 @ 8000 Hz）+ 同级 bgm01.wav.sli
        let wav = vnab_core::media::encode_wav_pcm16(&vnab_core::browse::Audio { rate: 8000, channels: vec![vec![0.0; 8000]], loop_range: None }).unwrap();
        let sli_txt = b"#2.00\r\nLink { From=6000; To=1000; Smooth=True; }\r\nLabel { Position=1000; Name='loop_in'; }\r\n";

        // 2) 合成测试用 .tft
        let mut cross = vec![0u8; 64];
        for i in 1..7 {
            cross[i * 8 + 3] = 64;
        }
        let tft_bytes = crate::tft::tests::build_sample_tft("DemoFont", 1, crate::tft::FLAG_BOLD, &[('A', 8, 8, cross)]);

        // 3) 合成测试用 KTX1（RGBA8 4×4，2 级 mipmap + 自定义 KV）
        let mut ktx = b"\xABKTX 11\xBB\r\n\x1A\n".to_vec();
        let kv_entry = b"KTXwriter\0krkr-test\0";
        let mut kv = Vec::new();
        kv.extend((kv_entry.len() as u32).to_le_bytes());
        kv.extend(kv_entry);
        kv.resize(kv.len().next_multiple_of(4), 0);
        for v in [0x0403_0201u32, 0x1401, 1, 0x1908, 0x8058, 0x1908, 4, 4, 0, 0, 1, 2, kv.len() as u32] {
            ktx.extend(v.to_le_bytes());
        }
        ktx.extend(&kv);
        ktx.extend((64u32).to_le_bytes());
        ktx.extend(vec![200u8; 64]);
        ktx.extend((16u32).to_le_bytes());
        ktx.extend(vec![100u8; 16]);

        // 4) .sinfo + .stand
        let sinfo_bytes = "\u{FEFF}dress\t制服\tdiff\t基本\t体\n\
            dress\t制服\tdiffface\t基本\t笑\n\
            face\t笑\t顔/笑\n\
            addgroup\t頬\n\
            add\t頬赤\t頬/赤\n"
            .as_bytes();
        let stand_bytes = b"[%[\"name\"=>\"a\",\"filename\"=>\"ch_a\",\"xoffset\"=>-10,\"yoffset\"=>5]]";

        // 5) E-mote .mtn
        let emote_bytes = crate::emote::tests::sample().build().unwrap();

        crate::xp3::tests::create(
            &[
                ("bgm/bgm01.wav", &wav, false),
                ("bgm/bgm01.wav.sli", sli_txt, false),
                ("font/ui.tft", &tft_bytes, false),
                ("tex/icon.ktx", &ktx, false),
                ("stand/ch.sinfo", sinfo_bytes, false),
                ("stand/ch.stand", stand_bytes, false),
                ("emote/hero.mtn", &emote_bytes, false),
            ],
            &crate::keys::Scheme::Plain,
            &t.0.join("data.xp3"),
        );

        let g = Arc::new(Game::open(Some(t.0.clone()), None).unwrap());
        let cache = Cache::default();
        let load_member = |member: &str| {
            let (a, index) = g.find(member).unwrap();
            let arc = ArcRef::new(&g, &g.archives[a].path);
            let loc = Loc::Engine(Arc::new(KrkrLoc::Entry { arc, index, member: member.to_owned(), shown: member.to_owned() }));
            load(&g, &cache, &loc, None, &Task::silent()).unwrap()
        };

        // WAV + 同级 SLI
        let c_wav = load_member("bgm/bgm01.wav");
        let Body::Audio(aud) = &c_wav.body else { panic!("expected Audio") };
        assert_eq!(aud.loop_range, Some((1000, 6000)));
        let wav_rep = c_wav.inspect.as_ref().expect("wav inspect");
        assert!(wav_rep.sections.iter().any(|s| s.id == "sli"));
        assert!(wav_rep.markers.iter().any(|m| m.kind == vnab_core::inspect::MarkerKind::Cue && m.label == "loop_in"));

        // 直接预览 .sli
        let c_sli = load_member("bgm/bgm01.wav.sli");
        let Body::Text { table, tree, .. } = &c_sli.body else { panic!("expected Text for .sli") };
        assert!(table.is_some() && tree.is_some());
        assert!(c_sli.inspect.as_ref().is_some_and(|r| r.sections.iter().any(|s| s.id == "sli")));

        // 预览 .tft
        let c_tft = load_member("font/ui.tft");
        assert!(matches!(c_tft.body, Body::Image(_)));
        assert!(c_tft.inspect.as_ref().is_some_and(|r| r.sections.iter().any(|s| s.id == "font_header")));

        // 独立预览 .ktx
        let c_ktx = load_member("tex/icon.ktx");
        assert!(matches!(c_ktx.body, Body::Image(_)));
        assert!(c_ktx.info.contains("RGBA8") && c_ktx.info.contains("2"));
        let ktx_rep = c_ktx.inspect.as_ref().expect("ktx inspect");
        assert!(ktx_rep.sections.iter().any(|s| s.id == "tags" && s.rows.iter().any(|r| r.key == "KTXwriter" && r.value == "krkr-test")));

        // 预览 .sinfo 与 .stand
        let c_sinfo = load_member("stand/ch.sinfo");
        assert!(c_sinfo.notes.iter().any(|n| n.contains("diffface")));
        assert!(c_sinfo.inspect.as_ref().is_some_and(|r| r.sections.iter().any(|s| s.id == "sinfo_diffface")));
        let c_stand = load_member("stand/ch.stand");
        assert!(c_stand.notes.iter().any(|n| n.contains("xoffset=-10")));
        assert!(c_stand.inspect.as_ref().is_some_and(|r| r.sections.iter().any(|s| s.id == "stand")));

        // E-mote .mtn 预览：合并结果包含原始 PSB 行与树，并附带 InspectReport
        let c_em = load_member("emote/hero.mtn");
        assert!(matches!(c_em.body, Body::Image(_)));
        let merged = c_em.merged.as_ref().expect("emote merged raw PSB");
        assert!(matches!(&merged.body, Body::Text { lines, tree: Some(_), .. } if !lines.is_empty()));
        assert!(c_em.inspect.as_ref().is_some_and(|r| r.sections.iter().any(|s| s.id == "emote_header")));
    }
}
