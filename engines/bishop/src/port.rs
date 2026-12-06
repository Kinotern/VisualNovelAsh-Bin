//! BISHOP `vnab-port` v2 移植数据包导出（`manifest.toml`、资源清单、场景、台词/选项/角色、鉴赏表与 `ext/bishop/meta.toml`）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context as _, Result, bail, ensure};
use rayon::prelude::*;
use serde::Serialize;
use vnab_core::Task;
use vnab_core::browse::Media;
use vnab_core::port::{Character, Line, PortOptions, PortWriter, Resource, Scene, Variable};

use crate::bsg;
use crate::bsx::{BsxScript, MessageKind};
use crate::data::CgDat;
use crate::game::{BishopData, VfsSlot};

#[derive(Serialize)]
struct ExtMeta {
    exe_name: String,
    exe_arch: String,
    mutex_name: String,
    hero_surname: String,
    hero_given_name: String,
    bsxx_obfuscated: bool,
    bsxx_code_md5: String,
    fontface: String,
    eudc_fontface: String,
    archives: Vec<ExtArchive>,
    vfs_slots: BTreeMap<String, usize>,
}

#[derive(Serialize)]
struct ExtArchive {
    key: String,
    version: String,
    members: usize,
    updated: usize,
}

/// 导出 BISHOP `vnab-port` v2 移植数据包，返回单行汇总。
pub fn export_port(data: &BishopData, out: &Path, options: &PortOptions, task: &Task) -> Result<String> {
    let game_name = data.root.file_name().map_or_else(|| "bishop_game".to_owned(), |n| n.to_string_lossy().into_owned());
    let mut writer = PortWriter::new(out, "bishop", &game_name, options.clone());

    let lang = options.language.clone().filter(|s| !s.trim().is_empty()).ok_or_else(|| {
        anyhow::anyhow!("{}", tr!("导出 BISHOP 移植包必须指定语言（--lang）", "Language (--lang) is required when exporting a BISHOP port package"))
    })?;
    let (sw, sh) = data.meta.screen.ok_or_else(|| {
        anyhow::anyhow!("{}", tr!("缺少 bsxx.cfg 窗口分辨率，无法导出移植包", "Missing bsxx.cfg screen resolution; cannot export port package"))
    })?;
    ensure!(sw > 0 && sh > 0, "{}", tr!("bsxx.cfg 窗口分辨率无效", "Invalid bsxx.cfg screen resolution"));
    writer.manifest.source.engine_version.clone_from(&data.meta.bsxx_version);
    writer.manifest.source.title = if data.meta.title.is_empty() { game_name.clone() } else { data.meta.title.clone() };
    writer.manifest.screen.width = sw;
    writer.manifest.screen.height = sh;
    writer.manifest.text.source_lang = lang.clone();
    writer.manifest.text.languages = vec![lang.clone()];
    if !data.meta.hero_surname.is_empty() {
        writer.manifest.text.player_names.push(data.meta.hero_surname.clone());
    }
    if !data.meta.hero_given_name.is_empty() {
        writer.manifest.text.player_names.push(data.meta.hero_given_name.clone());
    }
    let _ = writer.strings(&lang);

    let mut cg_keys: HashSet<String> = HashSet::new();
    if let Some(ref cg) = data.cg {
        for page in &cg.pages {
            for grp in page {
                if let Some(id) = grp.thumb_id
                    && let Some(raw) = cg.string(id)
                {
                    cg_keys.insert(crate::data::CgDat::split_key(raw).0.to_ascii_lowercase());
                }
                for var in &grp.variations {
                    for &id in var.base_layers.iter().chain(var.opt_groups.iter().flat_map(|g| g.iter())) {
                        if let Some(raw) = cg.string(id) {
                            cg_keys.insert(crate::data::CgDat::split_key(raw).0.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
    }
    let bg_sig = data.meta.bg_signature.as_deref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());

    // 1. 收集并导出各 VFS 槽最终生效的非别名资源
    let mut work_items: Vec<(VfsSlot, String)> = Vec::new();
    for slot in VfsSlot::ALL {
        for (key, entry) in &data.slots[slot as usize] {
            if entry.link_target.is_none() {
                work_items.push((slot, key.clone()));
            }
        }
    }
    task.stage(tr!("导出移植资源", "Exporting port resources"), work_items.len() as u64);

    struct PreparedRes {
        slot: VfsSlot,
        key: String,
        res: Resource,
        payload: Vec<u8>,
    }

    let mut res_id_by_slot_key: HashMap<(VfsSlot, String), String> = HashMap::new();
    let mut used_ids: HashSet<String> = HashSet::new();
    let mut used_paths: HashSet<String> = HashSet::new();

    for chunk in work_items.chunks(128) {
        task.check()?;
        let prepared: Vec<Option<PreparedRes>> = chunk
            .par_iter()
            .map(|(slot, key)| {
                if task.check().is_err() {
                    return None;
                }
                let entry = data.lookup(*slot, key)?;
                let source = entry.active.display_source();
                let res = task.each(source.clone(), || -> Result<Option<PreparedRes>> {
                    let clean_key = sanitize_id_part(key);
                    if clean_key.is_empty() {
                        return Ok(None);
                    }
                    let (kind, ext, payload, width, height, offset, canvas) = match (*slot, entry.media) {
                        (VfsSlot::Graphics, Media::Image) => {
                            let raw = data.read_origin(&entry.active)?;
                            let k = classify_graphics_kind(key, &cg_keys, bg_sig.as_deref(), &raw);
                            if options.resources {
                                if bsg::is_bsg_magic(&raw) {
                                    let dec = bsg::decode(&raw)?;
                                    let (off, cv) = match &dec {
                                        bsg::DecodedImage::Single(s) => (Some([i32::from(s.header.pos_x), i32::from(s.header.pos_y)]), None),
                                        bsg::DecodedImage::Composition(c) => (None, Some([c.canvas_width, c.canvas_height])),
                                    };
                                    let frame = dec.to_frame()?;
                                    let png = bsg::encode_png(&frame)?;
                                    (k, "png", png, Some(frame.width), Some(frame.height), off, cv)
                                } else {
                                    let frame = bsg::decode_standard_image(&raw)?;
                                    let png = bsg::encode_png(&frame)?;
                                    (k, "png", png, Some(frame.width), Some(frame.height), None, None)
                                }
                            } else if bsg::is_bsg_magic(&raw) {
                                let p = bsg::probe(&raw)?;
                                let (w, h) = p.dimensions();
                                (k, "png", Vec::new(), Some(w), Some(h), None, None)
                            } else {
                                (k, "png", Vec::new(), None, None, None, None)
                            }
                        }
                        (VfsSlot::Bgm, _) => {
                            let bytes = if options.resources { data.read_origin(&entry.active)? } else { Vec::new() };
                            ("bgm", "ogg", bytes, None, None, None, None)
                        }
                        (VfsSlot::Bgs | VfsSlot::Se, _) => {
                            let bytes = if options.resources { data.read_origin(&entry.active)? } else { Vec::new() };
                            ("se", "ogg", bytes, None, None, None, None)
                        }
                        (VfsSlot::Voice, _) => {
                            let bytes = if options.resources { data.read_origin(&entry.active)? } else { Vec::new() };
                            ("voice", "ogg", bytes, None, None, None, None)
                        }
                        (VfsSlot::Movie, _) => {
                            let bytes = if options.resources { data.read_origin(&entry.active)? } else { Vec::new() };
                            ("video", "mpg", bytes, None, None, None, None)
                        }
                        (VfsSlot::Define | VfsSlot::Embed, _) => {
                            let bytes = if options.resources { data.read_origin(&entry.active)? } else { Vec::new() };
                            ("other", "bin", bytes, None, None, None, None)
                        }
                        _ => return Ok(None),
                    };

                    let id = format!("{}/{clean_key}", slot.name());
                    let rel_path = format!("{}/{clean_key}.{ext}", slot.name());
                    Ok(Some(PreparedRes {
                        slot: *slot,
                        key: key.clone(),
                        res: Resource {
                            id,
                            path: rel_path,
                            kind: kind.to_owned(),
                            format: ext.to_owned(),
                            width,
                            height,
                            offset,
                            canvas,
                            scale: None,
                            frames: Vec::new(),
                            blake3: String::new(),
                            source,
                        },
                        payload,
                    }))
                });
                res.ok().flatten().flatten()
            })
            .collect();

        for mut item in prepared.into_iter().flatten() {
            // 处理大小写折叠后的潜在重名（Windows 路径大小写不敏感）
            let mut id = item.res.id.clone();
            let mut path = item.res.path.clone();
            let mut suffix = 1usize;
            while used_ids.contains(&id.to_ascii_lowercase()) || used_paths.contains(&path.to_ascii_lowercase()) {
                id = format!("{}_{suffix}", item.res.id);
                path = match item.res.path.rsplit_once('.') {
                    Some((stem, ext)) => format!("{stem}_{suffix}.{ext}"),
                    None => format!("{}_{suffix}", item.res.path),
                };
                suffix += 1;
            }
            item.res.id = id.clone();
            item.res.path = path.clone();
            used_ids.insert(id.to_ascii_lowercase());
            used_paths.insert(path.to_ascii_lowercase());
            if writer.resource(item.res, &item.payload).is_ok() {
                res_id_by_slot_key.insert((item.slot, item.key), id);
            }
        }
    }

    // 2. 解析 bsxx.dat：角色、变量、台词、选项与场景事件
    let mut scene_order: Vec<String> = Vec::new();
    let mut scene_map: HashMap<String, Scene> = HashMap::new();

    if let Some(ref bp) = data.bsxx_path {
        let bytes = vnab_core::fsx::read(bp)?;
        let script = BsxScript::parse(&bytes).with_context(|| bp.display().to_string())?;
        // 角色表（Table 5）
        for (i, spk) in script.speakers.iter().enumerate() {
            let cid = format!("spk_{i:03}");
            let mut names = BTreeMap::new();
            names.insert(lang.clone(), spk.clone());
            writer.characters.push(Character { id: cid.clone(), names, prefix: String::new(), layouts: Vec::new() });
            writer.strings(&lang).names.insert(cid, spk.clone());
        }

        // 变量表（Table 2/3/4）
        for (i, name) in script.pub_vars.iter().enumerate() {
            writer.variables.push(Variable { id: format!("pub_{i}"), name: name.clone(), scope: "system".into(), values: BTreeMap::new() });
        }
        for (i, name) in script.priv_vars.iter().enumerate() {
            writer.variables.push(Variable { id: format!("priv_{i}"), name: name.clone(), scope: "game".into(), values: BTreeMap::new() });
        }
        for (i, name) in script.ext_vars.iter().enumerate() {
            writer.variables.push(Variable { id: format!("ext_{i}"), name: name.clone(), scope: "system".into(), values: BTreeMap::new() });
        }

        // 按字节码顺序构造场景、台词与选项
        let refs = script.extract_message_refs()?;
        let mut seen_line_ids: HashSet<String> = HashSet::new();
        for (seq, r) in refs.iter().enumerate() {
            let raw_scene = if r.scene_label.is_empty() { "main" } else { r.scene_label.as_str() };
            let scene_id = sanitize_id_part(raw_scene);
            let scene_id = if scene_id.is_empty() { "main".to_owned() } else { scene_id };
            if !scene_map.contains_key(&scene_id) {
                scene_order.push(scene_id.clone());
                let mut sc = Scene { scene: scene_id.clone(), source: format!("bsxx.dat#{raw_scene}"), events: Vec::new() };
                if let Some(title) = data.meta.scene_names.get(raw_scene) {
                    let tid = format!("scene:{scene_id}");
                    writer.strings(&lang).titles.insert(tid.clone(), title.clone());
                    sc.push("scene_name", [("id", tid.into())]);
                }
                scene_map.insert(scene_id.clone(), sc);
            }

            let text = script.messages.get(r.msg_id).cloned().unwrap_or_default();
            match r.kind {
                MessageKind::Narration | MessageKind::Dialogue => {
                    let mut lid = format!("m:{}", r.msg_id);
                    if !seen_line_ids.insert(lid.clone()) {
                        lid = format!("m:{}_{seq}", r.msg_id);
                        seen_line_ids.insert(lid.clone());
                    }
                    let speaker = r.speaker_id.map_or_else(String::new, |si| format!("spk_{si:03}"));
                    // 仅绑定已注册到数据包中的语音资源，避免悬空引用
                    let voices: Vec<String> = r.voices.iter().filter_map(|v| res_id_by_slot_key.get(&(VfsSlot::Voice, v.clone())).cloned()).collect();
                    writer.lines.push(Line { id: lid.clone(), speaker, voices, source: format!("bsxx.dat@0x{:X}", r.pc) });
                    writer.strings(&lang).lines.insert(lid.clone(), text);
                    if let Some(sc) = scene_map.get_mut(&scene_id) {
                        sc.push("line", [("id", lid.into())]);
                    }
                }
                MessageKind::Choice => {
                    let cid = format!("c:{}_{seq}", r.msg_id);
                    let oid = format!("o:{}_{seq}", r.msg_id);
                    writer.strings(&lang).choices.insert(oid.clone(), text);
                    let mut opt = toml::Table::new();
                    opt.insert("id".into(), oid.into());
                    if let Some(ref tgt) = r.target_label {
                        let clean_tgt = sanitize_id_part(tgt);
                        if !clean_tgt.is_empty() {
                            opt.insert("goto".into(), clean_tgt.into());
                        }
                    }
                    if let Some(sc) = scene_map.get_mut(&scene_id) {
                        sc.push("choice", [("id", cid.into()), ("options", toml::Value::Array(vec![toml::Value::Table(opt)]))]);
                    }
                }
            }
        }
    }

    ensure!(
        !scene_order.is_empty(),
        "{}",
        tr!("bsxx.dat 未包含任何可导出场景标签，无法确定入口场景", "bsxx.dat contains no exportable scene labels; cannot determine entry scene")
    );

    let mut written_scenes: HashSet<String> = HashSet::new();
    for sid in &scene_order {
        if written_scenes.insert(sid.to_ascii_lowercase())
            && let Some(sc) = scene_map.remove(sid)
        {
            writer.scene(&sc)?;
        }
    }

    writer.manifest.source.entry = if let Some(ref entry) = options.entry {
        if !written_scenes.contains(&entry.to_ascii_lowercase()) {
            bail!("{}", trf!("指定的入口场景不存在：{entry}", "Specified entry scene does not exist: {entry}"));
        }
        entry.clone()
    } else {
        scene_order[0].clone()
    };

    // 3. 写入鉴赏表（cg.dat & scene.dat）
    if let Some(ref cg) = data.cg {
        for (pi, page) in cg.pages.iter().enumerate() {
            for (gi, grp) in page.iter().enumerate() {
                let mut t = toml::Table::new();
                t.insert("id".into(), format!("cg_p{pi:02}_g{gi:03}").into());
                t.insert("page".into(), (pi as i64).into());
                t.insert("variations".into(), (grp.variations.len() as i64).into());
                if let Some(first_key) = grp.variations.first().and_then(|v| v.base_layers.first()).and_then(|&id| cg.string(id)).map(|s| CgDat::split_key(s).0)
                {
                    t.insert("base".into(), first_key.into());
                }
                writer.gallery.cg_groups.push(t);
            }
        }
    }
    for s in &data.scenes {
        let mut t = toml::Table::new();
        t.insert("page".into(), i64::from(s.page_id).into());
        t.insert("slot".into(), i64::from(s.slot_id).into());
        t.insert("replay_label".into(), s.replay_label.clone().into());
        t.insert("unlock_flag".into(), s.unlock_flag_label.clone().into());
        writer.gallery.replays.push(t);
    }

    // 4. 写出引擎扩展元数据 ext/bishop/meta.toml
    let vfs_slots: BTreeMap<String, usize> = VfsSlot::ALL.into_iter().map(|s| (s.name().to_owned(), data.slots[s as usize].len())).collect();
    let ext = ExtMeta {
        exe_name: data.meta.exe_name.clone(),
        exe_arch: data.meta.exe_arch.clone(),
        mutex_name: data.meta.mutex_name.clone(),
        hero_surname: data.meta.hero_surname.clone(),
        hero_given_name: data.meta.hero_given_name.clone(),
        bsxx_obfuscated: data.meta.bsxx_obfuscated,
        bsxx_code_md5: data.meta.bsxx_code_md5.clone(),
        fontface: data.meta.fontface.clone().unwrap_or_default(),
        eudc_fontface: data.meta.eudc_fontface.clone().unwrap_or_default(),
        archives: data
            .archives
            .iter()
            .enumerate()
            .map(|(i, (k, a))| ExtArchive {
                key: k.clone(),
                version: a.version.label().to_owned(),
                members: a.entries.len(),
                updated: data.updated_count_for_archive(i),
            })
            .collect(),
        vfs_slots,
    };
    writer.ext_toml("meta.toml", &ext)?;

    writer.finish(task)
}

/// 图像类别：仅依据引擎数据（`cg.dat`、`bsxx.cfg [main window] bg signature`、`BSS-Composition` 魔数），不按文件名/目录前缀猜测。
fn classify_graphics_kind(key: &str, cg_keys: &HashSet<String>, bg_sig: Option<&str>, raw: &[u8]) -> &'static str {
    let low_k = key.to_ascii_lowercase();
    if cg_keys.contains(&low_k) {
        "cg"
    } else if bg_sig.is_some_and(|sig| low_k.starts_with(sig)) {
        "bg"
    } else if raw.starts_with(bsg::COMP_MAGIC) {
        "sprite"
    } else {
        "image"
    }
}

fn sanitize_id_part(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-') {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim_matches('_').to_owned();
    // 规避 Windows 保留设备名
    let upper = trimmed.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "COM1" | "COM2" | "COM3" | "COM4" | "LPT1" | "LPT2" | "LPT3") {
        format!("_{trimmed}")
    } else {
        trimmed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa;
    use crate::bsx::build_synthetic_script;

    #[test]
    fn export_port_produces_valid_v2_package() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_port_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let game_dir = tmp.join("game");
        let out_dir = tmp.join("out");
        std::fs::create_dir_all(&game_dir).unwrap();

        let frame = vnab_core::browse::Frame { width: 4, height: 4, channels: 4, pixels: vec![120; 64], delay_ms: 0 };
        let bsg_bytes = bsg::encode_bsg_mode1(&frame, None).unwrap();
        bsa::pack(&game_dir.join("Graphics.bsa"), bsa::Version::V3, &[("bg/bg01.bsg", bsg_bytes.as_slice())]).unwrap();
        bsa::pack(&game_dir.join("define.bsa"), bsa::Version::V3, &[("scene_name.db", b"{\"L00_001\": \"Prologue\"}")]).unwrap();
        std::fs::write(game_dir.join("bsxx.dat"), build_synthetic_script(&["L00_001"], &["芳乃"], &["「こんにちは」"])).unwrap();
        std::fs::write(game_dir.join("bsxx.cfg"), b"[main window]\nwidth = 1024\nheight = 768\n").unwrap();
        std::fs::write(game_dir.join("cg.dat"), CgDat::synthetic_v2(&["bg01"])).unwrap();

        let data = BishopData::open(game_dir, None).unwrap();
        let opts = PortOptions { language: Some("ja".into()), ..PortOptions::default() };
        let summary = export_port(&data, &out_dir, &opts, &Task::silent()).unwrap();
        assert!(!summary.is_empty());
        assert!(out_dir.join("manifest.toml").is_file());
        assert!(out_dir.join("resources").join("index.toml").is_file());
        assert!(out_dir.join("scenes").join("L00_001.toml").is_file());
        assert!(out_dir.join("ext").join("bishop").join("meta.toml").is_file());

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
