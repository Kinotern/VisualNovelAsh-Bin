//! `vnab-port` v2 移植数据包导出（BGI / Ethornell）。

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Result, bail, ensure};
use rayon::prelude::*;
use serde::Serialize;
use vnab_core::Task;
use vnab_core::browse::Media;
use vnab_core::encoding::Codepage;
use vnab_core::port::{AnimFrame, Character, Line, PortOptions, PortWriter, Resource, Scene, Unresolved};

use crate::audio;
use crate::bm;
use crate::codec;
use crate::game::{BgiData, quick_media_unwrapped};
use crate::images;
use crate::ir;
use crate::script::{self, ScriptKind, bp, v1};

#[derive(Serialize)]
struct ExtMeta {
    exe_name: String,
    exe_arch: String,
    archives: Vec<ExtArchive>,
}

#[derive(Serialize)]
struct ExtArchive {
    key: String,
    version: String,
    members: usize,
}

/// 导出完整 `vnab-port` v2 移植数据包。
pub fn export(data: &BgiData, out: &Path, options: &PortOptions, cp: Codepage, task: &Task) -> Result<String> {
    let game_name = data.root.file_name().map_or_else(|| "bgi_game".to_owned(), |n| n.to_string_lossy().into_owned());
    let mut writer = PortWriter::new(out, "bgi", &game_name, options.clone());

    let lang = options.language.clone().filter(|s| !s.trim().is_empty()).or_else(|| codepage_lang(cp).map(str::to_owned)).ok_or_else(|| {
        anyhow::anyhow!(
            "{}",
            tr!(
                "当前脚本编码无法唯一确定语言，导出 BGI 移植包请通过 --lang 显式指定语言",
                "Cannot infer language from script encoding; pass --lang when exporting a BGI port package"
            )
        )
    })?;
    let (sw, sh) = data.meta.screen.ok_or_else(|| {
        anyhow::anyhow!("{}", tr!("缺少 ipl._bp 窗口分辨率，无法导出移植包", "Missing ipl._bp screen resolution; cannot export port package"))
    })?;
    ensure!(sw > 0 && sh > 0, "{}", tr!("ipl._bp 窗口分辨率无效", "Invalid ipl._bp screen resolution"));
    writer.manifest.source.engine_version = if data.meta.exe_arch.is_empty() { "Ethornell".to_owned() } else { format!("Ethornell ({})", data.meta.exe_arch) };
    writer.manifest.source.title = data.meta.title.clone();
    writer.manifest.screen.width = sw;
    writer.manifest.screen.height = sh;
    writer.manifest.text.source_lang = lang.clone();
    writer.manifest.text.languages = vec![lang.clone()];
    writer.manifest.text.player_names = data.meta.player_names.clone();

    // 确保语言文本槽存在
    writer.strings(&lang);

    // 收集官方 CG 鉴赏表登记的成员名（小写），作为移植包 image/cg 分类的唯一引擎数据依据。
    let cg_members: std::collections::HashSet<String> = data
        .meta
        .cg_groups
        .iter()
        .flat_map(|g| std::iter::once(g.thumbnail.as_str()).chain(g.members.iter().map(String::as_str)))
        .map(str::to_ascii_lowercase)
        .collect();

    // 1. 收集资源（按成员名去重，后挂载封包覆盖先挂载封包）
    let mut res_by_lower: HashMap<String, String> = HashMap::new();
    let mut script_members: Vec<(usize, usize, ScriptKind)> = Vec::new();

    // 仅处理每个成员名最终生效的那一份
    let mut final_list: Vec<(usize, usize)> = data.by_member.values().copied().collect();
    final_list.sort_unstable();
    task.stage(tr!("导出移植数据包", "Exporting port package"), final_list.len() as u64);

    enum PreparedMember {
        Skip,
        Script { ai: usize, mi: usize, kind: ScriptKind },
        Resource { lower_name: String, res: Box<Resource>, payload: Vec<u8>, extra_files: Vec<(String, Vec<u8>)> },
    }

    for chunk in final_list.chunks(128) {
        task.check()?;
        let prepared: Vec<Result<Option<PreparedMember>>> = chunk
            .par_iter()
            .map(|&(ai, mi)| {
                task.check()?;
                let (arc_key, arc) = &data.archives[ai];
                let member_name = &arc.entries[mi].name;
                let source = format!("{arc_key}/{member_name}");
                let res = task.each(source.clone(), || -> Result<PreparedMember> {
                    let raw_slice = arc.raw_slice(mi)?;
                    let (head_buf, head_len, full_size) = if codec::is_wrapped_head(raw_slice) {
                        codec::peek_unwrapped_head_64(raw_slice)
                    } else {
                        let n = raw_slice.len().min(64);
                        let mut buf = [0u8; 64];
                        buf[..n].copy_from_slice(&raw_slice[..n]);
                        (buf, n, raw_slice.len())
                    };
                    let head = &head_buf[..head_len];
                    let media = quick_media_unwrapped(member_name, head, full_size);
                    match media {
                        Media::Script => {
                            let Some(sk) = script::detect(head) else {
                                return Ok(PreparedMember::Skip);
                            };
                            Ok(PreparedMember::Script { ai, mi, kind: sk })
                        }
                        Media::Image => {
                            if head.starts_with(bm::BM_MAGIC) && full_size >= 196 {
                                let id = sanitize_id(&format!("anim/{member_name}"));
                                let placeholder_path = format!("{id}/meta.bin");
                                let mut anim_frames = Vec::new();
                                let mut extra_files = Vec::new();
                                let (width, height) = if options.resources {
                                    let (raw_unwrapped, _) = arc.read_unwrapped(mi)?;
                                    let (header, decoded) = bm::decode_frames(&raw_unwrapped, None)?;
                                    extra_files.reserve(decoded.len());
                                    anim_frames.reserve(decoded.len());
                                    for (fi, f) in decoded.iter().enumerate() {
                                        let fpath = format!("{id}/frame_{fi:03}.png");
                                        let png_bytes = images::to_png(f)?;
                                        extra_files.push((fpath.clone(), png_bytes));
                                        anim_frames.push(AnimFrame { path: fpath, delay_ms: Some(f.delay_ms), offset: None });
                                    }
                                    (header.width, header.height)
                                } else if head.len() >= 32 {
                                    let w = u32::from_le_bytes([head[20], head[21], head[22], head[23]]);
                                    let h = u32::from_le_bytes([head[24], head[25], head[26], head[27]]);
                                    let bpp = u32::from_le_bytes([head[28], head[29], head[30], head[31]]);
                                    if w > 0 && h > 0 && matches!(bpp, 24 | 32) {
                                        (w, h)
                                    } else {
                                        let (raw_unwrapped, _) = arc.read_unwrapped(mi)?;
                                        let header = bm::parse_info(&raw_unwrapped)?;
                                        (header.width, header.height)
                                    }
                                } else {
                                    let (raw_unwrapped, _) = arc.read_unwrapped(mi)?;
                                    let header = bm::parse_info(&raw_unwrapped)?;
                                    (header.width, header.height)
                                };
                                let res = Resource {
                                    id,
                                    path: placeholder_path,
                                    kind: "anim".to_owned(),
                                    format: "bm".to_owned(),
                                    width: Some(width),
                                    height: Some(height),
                                    frames: anim_frames,
                                    source,
                                    ..Resource::default()
                                };
                                Ok(PreparedMember::Resource {
                                    lower_name: member_name.to_ascii_lowercase(),
                                    res: Box::new(res),
                                    payload: Vec::new(),
                                    extra_files,
                                })
                            } else {
                                let Some(meta) = images::probe_unwrapped_head(head, full_size) else {
                                    return Ok(PreparedMember::Skip);
                                };
                                let res_kind = image_kind_for(&cg_members, member_name);
                                let id = sanitize_id(&format!("{res_kind}/{member_name}"));
                                let path = format!("{id}.png");
                                let (w, h, offset, png_data) = if options.resources {
                                    let unwrapped: Cow<'_, [u8]> =
                                        if codec::is_wrapped_head(raw_slice) { Cow::Owned(arc.read_unwrapped(mi)?.0) } else { Cow::Borrowed(raw_slice) };
                                    let (frame, m) = images::decode_unwrapped(&unwrapped)?;
                                    let png_bytes = images::to_png(&frame)?;
                                    (Some(frame.width), Some(frame.height), m.origin.map(|(x, y)| [i32::from(x), i32::from(y)]), png_bytes)
                                } else {
                                    (Some(meta.width), Some(meta.height), meta.origin.map(|(x, y)| [i32::from(x), i32::from(y)]), Vec::new())
                                };
                                let res = Resource {
                                    id,
                                    path,
                                    kind: res_kind.to_owned(),
                                    format: "png".to_owned(),
                                    width: w,
                                    height: h,
                                    offset,
                                    source,
                                    ..Resource::default()
                                };
                                Ok(PreparedMember::Resource {
                                    lower_name: member_name.to_ascii_lowercase(),
                                    res: Box::new(res),
                                    payload: png_data,
                                    extra_files: Vec::new(),
                                })
                            }
                        }
                        Media::Audio => {
                            let res_kind = audio_kind_for(arc_key);
                            let id = sanitize_id(&format!("{res_kind}/{member_name}"));
                            let (ext, payload) = if options.resources {
                                let unwrapped: Cow<'_, [u8]> =
                                    if codec::is_wrapped_head(raw_slice) { Cow::Owned(arc.read_unwrapped(mi)?.0) } else { Cow::Borrowed(raw_slice) };
                                if audio::is_bw(&unwrapped) {
                                    let (bytes, ext, _) = audio::unwrap_to_standard(&unwrapped)?;
                                    (ext, bytes)
                                } else if unwrapped.starts_with(b"OggS") {
                                    ("ogg", unwrapped.into_owned())
                                } else {
                                    ("wav", unwrapped.into_owned())
                                }
                            } else if head.starts_with(b"OggS") || (full_size >= 64 && matches!(head.get(4..8), Some(b"bw  " | b"hw  "))) {
                                ("ogg", Vec::new())
                            } else {
                                ("wav", Vec::new())
                            };
                            let path = format!("{id}.{ext}");
                            let res = Resource { id, path, kind: res_kind.to_owned(), format: ext.to_owned(), source, ..Resource::default() };
                            Ok(PreparedMember::Resource { lower_name: member_name.to_ascii_lowercase(), res: Box::new(res), payload, extra_files: Vec::new() })
                        }
                        Media::Video => {
                            let id = sanitize_id(&format!("video/{member_name}"));
                            let ext = member_name.rsplit_once('.').map_or("mp4", |(_, e)| e);
                            let payload = if options.resources {
                                if codec::is_wrapped_head(raw_slice) { arc.read_unwrapped(mi)?.0 } else { raw_slice.to_vec() }
                            } else {
                                Vec::new()
                            };
                            let path = format!("{id}.{ext}");
                            let res = Resource { id, path, kind: "video".to_owned(), format: ext.to_owned(), source, ..Resource::default() };
                            Ok(PreparedMember::Resource { lower_name: member_name.to_ascii_lowercase(), res: Box::new(res), payload, extra_files: Vec::new() })
                        }
                        Media::Data | Media::Binary | Media::Text | Media::Unknown => Ok(PreparedMember::Skip),
                    }
                })?;
                task.advance(1);
                Ok(res)
            })
            .collect();
        for item in prepared {
            let Some(member) = item? else { continue };
            match member {
                PreparedMember::Skip => {}
                PreparedMember::Script { ai, mi, kind } => script_members.push((ai, mi, kind)),
                PreparedMember::Resource { lower_name, res, payload, extra_files } => {
                    for (fpath, bytes) in extra_files {
                        writer.resource_file(&fpath, &bytes)?;
                    }
                    let id = res.id.clone();
                    writer.resource(*res, &payload)?;
                    res_by_lower.insert(lower_name, id);
                }
            }
        }
    }

    // 2. 脚本 → IR 与场景事件、台词、选项、角色（按需读取单个脚本，不将全部脚本常驻内存）
    let mut speakers_seen: BTreeMap<String, String> = BTreeMap::new();
    let mut scene_names: Vec<String> = Vec::new();
    let mut unresolved_seen: HashSet<(String, String)> = HashSet::new();

    for &(ai, mi, sk) in &script_members {
        task.check()?;
        let (arc_key, arc) = &data.archives[ai];
        let member_name = &arc.entries[mi].name;
        let scene_id = sanitize_id(member_name);
        let source = format!("{arc_key}/{member_name}");
        let bytes = match arc.read_unwrapped(mi) {
            Ok((b, _)) => b,
            Err(e) => {
                task.item_failed(source.clone(), &e)?;
                continue;
            }
        };
        match sk {
            ScriptKind::CompiledV1 => {
                let parsed = match v1::parse(&bytes, cp) {
                    Ok(p) => p,
                    Err(e) => {
                        task.item_failed(source.clone(), &e)?;
                        continue;
                    }
                };
                if options.ir {
                    let ir_script = ir::from_v1(&bytes, &parsed);
                    writer.ir(&scene_id, &ir_script)?;
                }
                let mut scene = Scene { scene: scene_id.clone(), source: source.clone(), events: Vec::new() };
                build_v1_scene(&scene_id, &source, &parsed, &lang, &res_by_lower, &mut speakers_seen, &mut unresolved_seen, &mut writer, &mut scene);
                writer.scene(&scene)?;
                scene_names.push(scene_id);
            }
            ScriptKind::CompactBp => {
                if options.ir
                    && let Ok(parsed) = bp::parse(&bytes, cp)
                {
                    let ir_script = ir::from_bp(&bytes, &parsed);
                    writer.ir(&scene_id, &ir_script)?;
                }
            }
        }
    }

    ensure!(
        !scene_names.is_empty(),
        "{}",
        tr!("未找到任何可导出的 BGI 脚本场景，无法确定入口", "No exportable BGI script scenes found; cannot determine entry")
    );

    // 4. 起始场景选择（优先用户指定 --entry，否则取首个场景）
    let entry = if let Some(ref e) = options.entry {
        if !scene_names.iter().any(|s| s.eq_ignore_ascii_case(e)) {
            bail!("{}", trf!("指定的入口场景不存在：{e}", "Specified entry scene does not exist: {e}"));
        }
        e.clone()
    } else {
        scene_names[0].clone()
    };
    writer.manifest.source.entry = entry;

    // 5. 角色表
    for (cid, display) in speakers_seen {
        let mut names = BTreeMap::new();
        names.insert(lang.clone(), display.clone());
        writer.strings(&lang).names.insert(cid.clone(), display);
        writer.characters.push(Character { id: cid, names, ..Character::default() });
    }

    // 6. CG 鉴赏表
    for cg in &data.meta.cg_groups {
        let mut tbl = toml::Table::new();
        tbl.insert("page".into(), toml::Value::Integer(i64::from(cg.page)));
        tbl.insert("slot".into(), toml::Value::Integer(i64::from(cg.slot)));
        if !cg.thumbnail.is_empty() {
            tbl.insert("thumbnail".into(), toml::Value::String(cg.thumbnail.clone()));
        }
        let ids: Vec<toml::Value> = cg.members.iter().filter_map(|m| res_by_lower.get(&m.to_ascii_lowercase()).cloned()).map(toml::Value::String).collect();
        if !ids.is_empty() {
            tbl.insert("resources".into(), toml::Value::Array(ids));
            writer.gallery.cg_groups.push(tbl);
        }
    }

    // 7. 引擎专有元信息 ext/bgi/meta.toml
    let ext = ExtMeta {
        exe_name: data.meta.exe_name.clone(),
        exe_arch: data.meta.exe_arch.clone(),
        archives: data.archives.iter().map(|(k, a)| ExtArchive { key: k.clone(), version: a.version.label().to_owned(), members: a.entries.len() }).collect(),
    };
    writer.ext_toml("meta.toml", &ext)?;

    let summary = writer.finish(task)?;
    task.end_quiet();
    Ok(summary)
}

#[allow(clippy::too_many_arguments)]
fn build_v1_scene(
    scene_id: &str, source: &str, script: &v1::V1Script, lang: &str, res_by_lower: &HashMap<String, String>, speakers_seen: &mut BTreeMap<String, String>,
    unresolved_seen: &mut HashSet<(String, String)>, writer: &mut PortWriter, scene: &mut Scene,
) {
    let mut export_by_off: HashMap<u32, String> = HashMap::new();
    for (name, off) in &script.header.exports {
        export_by_off.insert(*off, name.clone());
    }

    let mut str_stack: Vec<String> = Vec::new();
    let mut int_stack: Vec<i32> = Vec::new();
    let mut line_seq = 0usize;
    let mut choice_seq = 0usize;
    let mut title_seq = 0usize;

    for inst in &script.insts {
        if let Some(lbl) = export_by_off.get(&(inst.offset as u32))
            && !lbl.is_empty()
        {
            scene.push("label", [("name", lbl.clone().into())]);
        }
        match inst.op {
            0x000 => {
                if let Some(v1::V1Val::I32(v)) = inst.args.first() {
                    int_stack.push(*v);
                }
            }
            0x003 => {
                if let Some(v1::V1Val::String { text, .. }) = inst.args.first() {
                    str_stack.push(text.clone());
                }
            }
            0x018 => {
                scene.push("label", [("name", format!("L_{:06X}", inst.offset).into())]);
                str_stack.clear();
                int_stack.clear();
            }
            0x019 => {
                scene.push("return", []);
                str_stack.clear();
                int_stack.clear();
            }
            0x01B => {
                scene.push("end", []);
                str_stack.clear();
                int_stack.clear();
            }
            0x03F | 0x07F => {}
            0x140 => {
                // 文本显示：栈顶依次可能是文本 / 说话人
                if let Some(raw_text) = str_stack.pop() {
                    let speaker_raw = str_stack.pop().unwrap_or_default();
                    let text = convert_bgi_markup(&raw_text);
                    if !text.is_empty() {
                        line_seq += 1;
                        let id = format!("{scene_id}:m{line_seq}");
                        let speaker_id = if !speaker_raw.is_empty() {
                            let cid = speaker_id_for(&speaker_raw);
                            speakers_seen.entry(cid.clone()).or_insert_with(|| convert_bgi_markup(&speaker_raw));
                            cid
                        } else {
                            String::new()
                        };
                        writer.lines.push(Line { id: id.clone(), speaker: speaker_id, voices: Vec::new(), source: format!("{source}:0x{:X}", inst.offset) });
                        writer.strings(lang).lines.insert(id.clone(), text);
                        scene.push("line", [("id", id.into())]);
                    }
                }
                str_stack.clear();
                int_stack.clear();
            }
            0x143 | 0x160 => {
                if let Some(raw_title) = str_stack.pop() {
                    let title = convert_bgi_markup(&raw_title);
                    if !title.is_empty() {
                        title_seq += 1;
                        let id = format!("{scene_id}:t{title_seq}");
                        writer.strings(lang).titles.insert(id.clone(), title);
                        scene.push("title", [("id", id.into())]);
                    }
                }
                str_stack.clear();
                int_stack.clear();
            }
            op if crate::script::opcodes::is_v1_select(op) => {
                let mut opts = Vec::new();
                for s in str_stack.drain(..) {
                    let clean = convert_bgi_markup(&s);
                    if clean.is_empty() {
                        continue;
                    }
                    choice_seq += 1;
                    let oid = format!("{scene_id}:c{choice_seq}");
                    writer.strings(lang).choices.insert(oid.clone(), clean);
                    let mut ot = toml::Table::new();
                    ot.insert("id".into(), oid.into());
                    opts.push(toml::Value::Table(ot));
                }
                if !opts.is_empty() {
                    let cid = format!("{scene_id}:choice{choice_seq}");
                    scene.push("choice", [("id", cid.into()), ("options", toml::Value::Array(opts))]);
                }
                int_stack.clear();
            }
            0x180 => {
                // 播放 BGM（PlayBGM）
                if let Some(name) = str_stack.pop()
                    && !name.is_empty()
                {
                    let res = resolve_or_record(&name, scene_id, res_by_lower, unresolved_seen, writer);
                    scene.push("music", [("resource", res.into()), ("loop", true.into())]);
                }
                str_stack.clear();
                int_stack.clear();
            }
            0x181 => {
                // 停止 BGM（StopBGM）
                scene.push("music", []);
                str_stack.clear();
                int_stack.clear();
            }
            0x190 => {
                // 播放音效（PlaySE）
                if let Some(name) = str_stack.pop()
                    && !name.is_empty()
                {
                    let res = resolve_or_record(&name, scene_id, res_by_lower, unresolved_seen, writer);
                    scene.push("sound", [("channel", 0i64.into()), ("resource", res.into()), ("loop", false.into())]);
                }
                str_stack.clear();
                int_stack.clear();
            }
            0x1A0 => {
                // 播放影片（PlayMovie）
                if let Some(name) = str_stack.pop()
                    && !name.is_empty()
                {
                    let res = resolve_or_record(&name, scene_id, res_by_lower, unresolved_seen, writer);
                    scene.push("movie", [("resource", res.into())]);
                }
                str_stack.clear();
                int_stack.clear();
            }
            0x120 | 0x121 => {
                // 等待（Wait）
                let ms = int_stack.pop().unwrap_or(0).max(0);
                if ms > 0 {
                    scene.push("wait", [("ms", i64::from(ms).into())]);
                } else {
                    scene.push("wait", [("until", "click".into())]);
                }
                str_stack.clear();
                int_stack.clear();
            }
            0x100 => {
                if let Some(target) = str_stack.pop()
                    && !target.is_empty()
                {
                    scene.push("call", [("target", sanitize_id(&target).into())]);
                }
                str_stack.clear();
                int_stack.clear();
            }
            _ => {
                if inst.op >= 0x100 {
                    let name = crate::script::opcodes::format_v1_name(inst.op);
                    scene.push("native", [("name", name.into())]);
                    str_stack.clear();
                    int_stack.clear();
                }
            }
        }
    }
}

fn resolve_or_record(
    raw_name: &str, scene_id: &str, res_by_lower: &HashMap<String, String>, unresolved_seen: &mut HashSet<(String, String)>, writer: &mut PortWriter,
) -> String {
    let low = raw_name.to_ascii_lowercase();
    if let Some(id) = res_by_lower.get(&low) {
        return id.clone();
    }
    let clean = sanitize_id(raw_name);
    if unresolved_seen.insert((clean.clone(), scene_id.to_owned())) {
        writer.unresolved.push(Unresolved { reference: clean.clone(), location: format!("scene {scene_id}") });
    }
    clean
}

/// 将 BGI 内联注音 `<R读音>原文</R>` 转为 `vnab-port` 标准的 `{r:原文|读音}`，并转义字面 `{`/`}`。
fn convert_bgi_markup(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while !rest.is_empty() {
        if let Some(after_r) = rest.strip_prefix("<R")
            && let Some(gt) = after_r.find('>')
            && let Some(close) = after_r[gt + 1..].find("</R>")
        {
            let ruby = &after_r[..gt];
            let base = &after_r[gt + 1..gt + 1 + close];
            if !ruby.is_empty() && !base.is_empty() && !ruby.contains(['{', '}', '|']) && !base.contains(['{', '}', '|']) {
                out.push_str("{r:");
                out.push_str(base);
                out.push('|');
                out.push_str(ruby);
                out.push('}');
                rest = &after_r[gt + 1 + close + 4..];
                continue;
            }
        }
        if let Some(ch) = rest.chars().next() {
            match ch {
                '{' => out.push_str("{{"),
                '}' => out.push_str("}}"),
                _ => out.push(ch),
            }
            rest = &rest[ch.len_utf8()..];
        } else {
            break;
        }
    }
    out
}

fn speaker_id_for(name: &str) -> String {
    let mut out = String::from("chr_");
    let mut h: u32 = 2166136261;
    for b in name.as_bytes() {
        h ^= u32::from(*b);
        h = h.wrapping_mul(16777619);
    }
    out.push_str(&format!("{h:08x}"));
    out
}

/// 图片资源类别：仅按 `setupforgallery` 官方 CG 表区分 `"cg"` 与 `"image"`，不按封包或成员名前缀猜测。
fn image_kind_for(cg_members: &std::collections::HashSet<String>, member: &str) -> &'static str {
    if cg_members.contains(&member.to_ascii_lowercase()) { "cg" } else { "image" }
}

/// 音频资源类别：仅按 `ipl._bp` 定义的原生命名空间（`data04` 语音、`data05` 流式背景音乐）分类，不按成员名前缀猜测。
fn audio_kind_for(arc_key: &str) -> &'static str {
    use crate::browse::vfs::{ArchiveSlot, NativeNamespace, classify_archive_stem};
    match classify_archive_stem(arc_key) {
        ArchiveSlot::Native { ns: NativeNamespace::Voice, .. } => "voice",
        ArchiveSlot::Native { ns: NativeNamespace::Stream, .. } => "bgm",
        _ => "se",
    }
}

fn sanitize_id(s: &str) -> String {
    let mut segs = Vec::new();
    for seg in s.split(['/', '\\']) {
        let mut clean = String::new();
        for c in seg.chars() {
            if matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*') || c.is_control() {
                clean.push('_');
            } else {
                clean.push(c);
            }
        }
        let clean = clean.trim_end_matches(['.', ' ']).to_owned();
        if !clean.is_empty() && clean != "." && clean != ".." {
            segs.push(clean);
        }
    }
    if segs.is_empty() { "item".to_owned() } else { segs.join("/") }
}

fn codepage_lang(cp: Codepage) -> Option<&'static str> {
    match cp {
        Codepage::Cp932 => Some("ja"),
        Codepage::Gbk | Codepage::Gb18030 => Some("zh-Hans"),
        Codepage::Big5 => Some("zh-Hant"),
        _ => None,
    }
}
