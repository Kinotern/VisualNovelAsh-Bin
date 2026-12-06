//! 真实 BGI / Ethornell 游戏样本（严格只读）全栈集成测试。
//! 运行：`$env:VNAB_BGI_SAMPLES="D:\Samples\BGI"; cargo test -p vnab-bgi --lib -- --ignored --nocapture`

use std::collections::HashMap;
use std::path::PathBuf;

use vnab_core::Task;
use vnab_core::browse::EngineSettings;
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Engine as _, Game as _};
use vnab_core::pe::PeImage;
use vnab_core::plugin::verify::{Limits, verify};
use vnab_core::port::PortOptions;

use crate::arc::Archive;
use crate::audio;
use crate::browse::BgiGame;
use crate::codec::{Wrapper, unwrap_layer, wrap_layer};
use crate::data::{self, DataKind};
use crate::engine::{BgiEngine, PLUGIN};
use crate::game::BgiData;
use crate::images::{self, ImageKind};
use crate::msg;
use crate::script::{ScriptKind, bp, v1};

fn existing_samples() -> Vec<PathBuf> {
    let raw = std::env::var_os("VNAB_BGI_SAMPLES").expect("样本测试需要环境变量 VNAB_BGI_SAMPLES 指向只读 BGI 样本目录（可用分号分隔多个）");
    let mut out = Vec::new();
    for root in std::env::split_paths(&raw).filter(|p| !p.as_os_str().is_empty()) {
        assert!(root.is_dir(), "样本目录不存在：{}", root.display());
        if BgiEngine.layout_evidence(&root).unwrap().is_some() {
            out.push(root);
            continue;
        }
        for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() && BgiEngine.layout_evidence(&p).unwrap().is_some() {
                out.push(p);
            }
        }
    }
    out.sort();
    assert!(!out.is_empty(), "VNAB_BGI_SAMPLES 中未找到有效 BGI 样本目录");
    out
}

struct TmpDir(PathBuf);

impl TmpDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("bgi_test_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
#[ignore = "需要真实只读 BGI 样本游戏"]
fn samples_identify_and_meta() {
    let games = existing_samples();
    assert!(!games.is_empty(), "未找到真实 BGI 样本目录");
    for root in &games {
        let id = vnab_core::engine::identify(root, &Task::silent()).unwrap().unwrap();
        assert_eq!(id.engine.id(), "bgi", "{}", root.display());
        assert!(BgiEngine.layout_evidence(root).unwrap().is_some(), "{}", root.display());

        let mut pe_hits = 0usize;
        for e in std::fs::read_dir(root).unwrap().flatten() {
            let p = e.path();
            if p.is_file()
                && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"))
                && let Ok(Some(pe)) = PeImage::open(&p)
                && BgiEngine.pe_evidence(&pe)
            {
                pe_hits += 1;
            }
        }
        assert!(pe_hits >= 1, "未命中 PE 证据: {}", root.display());

        let data = BgiData::open(root.clone(), None).unwrap();
        assert!(!data.archives.is_empty(), "{}", root.display());
        let members: usize = data.archives.iter().map(|(_, a)| a.entries.len()).sum();
        println!(
            "[meta] {} | exe={} ({}) | title={} | screen={:?} | arcs={} | members={} | cg_groups={}",
            root.display(),
            data.meta.exe_name,
            data.meta.exe_arch,
            data.meta.title,
            data.meta.screen,
            data.archives.len(),
            members,
            data.meta.cg_groups.len()
        );
        assert!(data.meta.screen.is_some(), "未从 ipl._bp 解析出分辨率: {}", root.display());
    }
}

#[test]
#[ignore = "需要真实只读 BGI 样本游戏（VNAB_BGI_SAMPLES）"]
fn samples_cbg_mt_matches_cbg_v1_bit_for_bit() {
    let games = existing_samples();
    let mut mt_checked = 0usize;
    for root in &games {
        let d = BgiData::open(root.clone(), None).unwrap();
        for (_, arc) in &d.archives {
            for e in &arc.entries {
                if mt_checked >= 8 {
                    break;
                }
                let Some((raw, _, _, _)) = d.read_member_unwrapped(&e.name).unwrap() else { continue };
                let Some(meta) = images::probe_unwrapped(&raw) else { continue };
                if meta.kind != ImageKind::CbgMt {
                    continue;
                }
                let (dec, _) = images::decode_unwrapped(&raw).unwrap();
                assert_eq!((dec.width, dec.height), (meta.width, meta.height));
                let reencoded = images::encode_cbg_mt(&dec, meta.bpp, Some(&raw)).unwrap();
                let (dec_rt, _) = images::decode_unwrapped(&reencoded).unwrap();
                assert_eq!(dec.pixels, dec_rt.pixels, "{} CompressedBG_MT 重编后必须逐像素一致", e.name);
                let png = images::to_png(&dec).unwrap();
                let rt = images::encode_matching_original(&png, &raw).unwrap();
                let (dec2, _) = images::decode_any(&rt).unwrap();
                assert_eq!(dec.pixels, dec2.pixels, "{} 编码回写不一致", e.name);
                mt_checked += 1;
            }
        }
    }
    println!("[cbg_mt] checked {mt_checked} CompressedBG_MT members");
}

#[test]
#[ignore = "需要真实只读 BGI 样本游戏"]
fn samples_scripts_msg_audio_gdb_arc_roundtrip() {
    let tmp = TmpDir::new("roundtrip");
    for root in existing_samples() {
        let data = BgiData::open(root.clone(), Some(tmp.0.clone())).unwrap();
        let mut tested_v1 = 0usize;
        let mut tested_bp = 0usize;
        let mut tested_img = 0usize;
        let mut tested_bw = 0usize;
        let mut tested_msg = 0usize;

        let mut tested_repack = false;
        for (key, arc) in &data.archives {
            // 测试一个小封包原样回封
            if !tested_repack && arc.entries.len() <= 64 {
                let out = tmp.0.join(format!("repack_{key}.arc"));
                arc.repack(&out, &HashMap::new(), &[]).unwrap();
                let reopened = Archive::open(&out).unwrap();
                assert_eq!(reopened.entries.len(), arc.entries.len());
                assert_eq!(reopened.version, arc.version);
                let _ = std::fs::remove_file(&out);
                tested_repack = true;
            }
            if tested_v1 >= 8 && tested_bp >= 4 && tested_img >= 12 && tested_bw >= 4 {
                break;
            }
            for (mi, e) in arc.entries.iter().enumerate() {
                if tested_v1 >= 8 && tested_bp >= 4 && tested_img >= 12 && tested_bw >= 4 {
                    break;
                }
                let raw = arc.raw_slice(mi).unwrap_or_default();
                let qm = crate::game::quick_media(key, &e.name, raw, e.size as usize);
                let need = match qm {
                    vnab_core::browse::Media::Script => tested_v1 < 8 || tested_bp < 4 || tested_msg < 4,
                    vnab_core::browse::Media::Image => tested_img < 12,
                    vnab_core::browse::Media::Audio => tested_bw < 4,
                    _ => false,
                };
                if !need {
                    continue;
                }
                let Ok((unwrapped, wrap)) = arc.read_unwrapped(mi) else { continue };
                if tested_v1 < 8 && crate::script::detect(&unwrapped) == Some(ScriptKind::CompiledV1) {
                    let parsed = v1::parse(&unwrapped, Codepage::Cp932).unwrap();
                    let dis = v1::disassemble(&parsed, Codepage::Cp932);
                    let asm = v1::assemble(&dis, None).unwrap();
                    let reparsed = v1::parse(&asm, Codepage::Cp932).unwrap();
                    assert_eq!(parsed.insts.len(), reparsed.insts.len(), "{}/{}", key, e.name);
                    let pairs = msg::extract(&parsed);
                    if !pairs.is_empty() && tested_msg < 4 {
                        let txt = msg::export_text(&e.name, &pairs);
                        let prefix = format!("◆00001◆{}◆", pairs[0].kind);
                        let mod_txt = txt.replacen(&prefix, &format!("{prefix}测试译文_"), 1);
                        let (patched, _review, changed) = msg::inject(&unwrapped, &pairs, &mod_txt, Codepage::Gbk, &e.name).unwrap();
                        assert_eq!(changed, 1);
                        let parsed_after = v1::parse(&patched, Codepage::Gbk).unwrap();
                        assert_eq!(parsed.insts.len(), parsed_after.insts.len());
                        let pairs_after = msg::extract(&parsed_after);
                        assert!(pairs_after[0].text.starts_with("测试译文_"), "{}/{}", key, e.name);
                        tested_msg += 1;
                    }
                    if matches!(wrap, Wrapper::Dsc(_)) {
                        let rewrapped = wrap_layer(&unwrapped, &wrap).unwrap();
                        let (rt, _) = unwrap_layer(&rewrapped).unwrap();
                        assert_eq!(rt, unwrapped);
                    }
                    tested_v1 += 1;
                } else if tested_bp < 4 && crate::script::detect(&unwrapped) == Some(ScriptKind::CompactBp) {
                    let parsed = bp::parse(&unwrapped, Codepage::Cp932).unwrap();
                    assert!(!parsed.insts.is_empty());
                    tested_bp += 1;
                } else if tested_img < 12 && images::probe_unwrapped(&unwrapped).is_some() {
                    let (img, _) = images::decode_unwrapped(&unwrapped).unwrap();
                    assert!(img.width > 0 && img.height > 0);
                    tested_img += 1;
                } else if tested_bw < 4 && audio::is_bw(&unwrapped) {
                    let (std_bytes, ext, _) = audio::unwrap_to_standard(&unwrapped).unwrap();
                    let (dec, _) = vnab_core::media::decode_audio(&std_bytes).unwrap();
                    assert!(dec.rate > 0 && !dec.channels.is_empty(), "{}/{}.{}", key, e.name, ext);
                    tested_bw += 1;
                }
            }
        }

        // BGI.gdb SDC + TOML 无损回环
        for gdb in &data.saves {
            let raw = std::fs::read(gdb).unwrap();
            if data::detect("BGI.gdb", &raw) == Some(DataKind::Gdb) {
                let toml_text = data::export_to_toml(DataKind::Gdb, &raw).unwrap();
                let rebuilt = data::import_from_toml(DataKind::Gdb, &toml_text).unwrap();
                let toml_text2 = data::export_to_toml(DataKind::Gdb, &rebuilt).unwrap();
                assert_eq!(toml_text, toml_text2, "BGI.gdb SDC+TOML 回环语义必须完全一致: {}", gdb.display());
            }
        }

        println!(
            "[roundtrip] {} | v1={} msg={} bp={} img={} bw={} saves={}",
            root.display(),
            tested_v1,
            tested_msg,
            tested_bp,
            tested_img,
            tested_bw,
            data.saves.len()
        );
        assert!(tested_v1 > 0 && tested_msg > 0 && tested_bp > 0 && tested_img > 0 && tested_bw > 0);
    }
}

#[test]
#[ignore = "需要真实只读 BGI 样本游戏"]
fn samples_plugin_verify_and_port() {
    let tmp = TmpDir::new("verify_port");
    for (idx, root) in existing_samples().iter().enumerate() {
        let r = verify(&BgiEngine, PLUGIN, root, Limits::default());
        println!("[plugin::verify] {} => {:?}", root.display(), r);
        r.unwrap();

        let game = BgiGame::open(root).unwrap();
        let gallery = game.gallery(&EngineSettings::default(), &Task::silent()).unwrap().unwrap();
        let g_idx = gallery.index();
        assert!(!g_idx.is_empty(), "图库不应为空: {}", root.display());

        // 对第一个样本执行完整无资源导出（--no-resources），校验全部场景/台词/IR/manifest
        if idx == 0 {
            let port_dir = tmp.0.join("port_fd1");
            let opts = PortOptions { resources: false, ir: true, entry: None, language: None };
            let summary = game.export_port(&port_dir, &opts, &EngineSettings::default(), &Task::silent()).unwrap();
            println!("[port] FD1 (--no-resources): {summary}");
            assert!(port_dir.join("manifest.toml").is_file());
            assert!(port_dir.join("dialogue.toml").is_file());
            assert!(port_dir.join("ext").join("bgi").join("meta.toml").is_file());
        }
    }
}
