//! 真实 BISHOP 游戏样本（严格只读）全栈集成测试。
//! 运行：`$env:VNAB_SKIP_PLUGINS="1"; $env:VNAB_BISHOP_SAMPLES="D:\Samples\BISHOP"; cargo test -p vnab-bishop -- --ignored --nocapture`

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use vnab_core::Task;
use vnab_core::browse::{Body, EngineSettings, Loc};
use vnab_core::engine::{Engine as _, Gallery as _, Game as _};
use vnab_core::pe::PeImage;
use vnab_core::port::PortOptions;

use crate::browse::BishopGame;
use crate::bsa::{self, Archive};
use crate::bsg;
use crate::bsx::BsxScript;
use crate::data::{self, BsxxCfg, BsxxIni, CgDat, CommonSave, SaveSlot};
use crate::engine::BishopEngine;
use crate::game::{BishopData, VfsSlot};
use crate::msg;
use crate::port;
use crate::viewer::BishopGallery;

fn sample_root() -> PathBuf {
    let raw = std::env::var("VNAB_BISHOP_SAMPLES").expect("样本测试需要环境变量 VNAB_BISHOP_SAMPLES 指向只读 BISHOP 样本目录");
    assert!(!raw.trim().is_empty(), "VNAB_BISHOP_SAMPLES 不能为空");
    PathBuf::from(raw)
}

struct TmpDir(PathBuf);

impl TmpDir {
    fn new(tag: &str) -> Self {
        let p = std::env::temp_dir().join(format!("vnab_bishop_sample_{tag}_{}", std::process::id()));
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
#[ignore = "需要真实只读 BISHOP 样本目录（VNAB_BISHOP_SAMPLES）"]
fn samples_identify_open_and_vfs() {
    let root = sample_root();
    assert!(root.is_dir(), "样本目录不存在：{}", root.display());

    // 引擎识别（PE + 目录布局）
    let id = vnab_core::engine::identify(&root, &Task::silent()).unwrap().unwrap();
    assert_eq!(id.engine.id(), "bishop");
    assert!(BishopEngine.layout_evidence(&root).unwrap().is_some());

    let mut pe_hits = 0usize;
    for e in std::fs::read_dir(&root).unwrap().flatten() {
        let p = e.path();
        if p.is_file()
            && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe"))
            && let Ok(Some(pe)) = PeImage::open(&p)
            && BishopEngine.pe_evidence(&pe)
        {
            pe_hits += 1;
        }
    }
    assert!(pe_hits >= 1, "未在样本目录命中 BISHOP PE 证据");

    let data = BishopData::open(root.clone(), None).unwrap();
    assert_eq!(data.archives.len(), 17, "样本应包含 17 个 .bsa 封包");
    let total_files: usize = data.archives.iter().map(|(_, a)| a.entries.len()).sum();
    assert_eq!(total_files, 20_968, "17 个 .bsa 封包总文件数应为 20,968");
    assert_eq!(data.meta.link_count, 1_399, "样本 .link 别名总数应为 1,399");

    // 校验散目录 bgm/ 覆盖 bgm.bsa
    let bgm01 = data.lookup(VfsSlot::Bgm, "bgm01").expect("bgm01 in VFS");
    assert!(bgm01.is_overridden(), "bgm01 应由散目录 bgm/bgm01.ogg 覆盖 bgm.bsa");

    // 校验虚拟路径与原始路径浏览
    let game = BishopGame::open(&root).unwrap();
    let mut vp = EngineSettings::default();
    vp.insert(vnab_core::browse::VIRTUAL_PATHS.to_owned(), toml::Value::Boolean(true));
    let vroot = game.children(&Loc::Path(root.clone()), &vp).unwrap();
    let names: Vec<&str> = vroot.iter().map(|i| i.name.as_str()).collect();
    for slot in ["graphics", "movie", "bgm", "voice", "se", "define"] {
        assert!(names.contains(&slot), "虚拟根目录缺少槽位 {slot}：{names:?}");
    }
    assert!(!names.contains(&"Graphics.bsa"), "虚拟根目录下已合并的 .bsa 封包应隐藏");
    assert!(names.contains(&"bsxx.dat"), "虚拟根目录下应保留 bsxx.dat");
}

#[test]
#[ignore = "需要真实只读 BISHOP 样本目录（VNAB_BISHOP_SAMPLES）"]
fn samples_bsa_byte_exact_repack() {
    let root = sample_root();
    let tmp = TmpDir::new("bsa_repack");
    for name in ["define.bsa", "sesys.bsa", "se.bsa"] {
        let src = root.join(name);
        let orig = std::fs::read(&src).unwrap();
        let arc = Archive::open(&src).unwrap();
        let out = tmp.0.join(name);
        bsa::repack(&arc, &HashMap::new(), &[], &HashSet::new(), &out).unwrap();
        let repacked = std::fs::read(&out).unwrap();
        assert_eq!(repacked, orig, "{name} 无改动回封必须逐字节一致");
    }
}

#[test]
#[ignore = "需要真实只读 BISHOP 样本目录（VNAB_BISHOP_SAMPLES）"]
fn samples_bsg_probe_decode_and_mode1_roundtrip() {
    let root = sample_root();
    let data = BishopData::open(root.clone(), None).unwrap();

    let mut total_bsg = 0usize;
    let mut single_cnt = 0usize;
    let mut comp_cnt = 0usize;
    let mut full_decoded = 0usize;

    for (akey, arc) in &data.archives {
        if !akey.to_ascii_lowercase().starts_with("graphics") {
            continue;
        }
        for (mi, e) in arc.entries.iter().enumerate() {
            if !e.file_name.to_ascii_lowercase().ends_with(".bsg") {
                continue;
            }
            let slice = arc.raw_slice(mi).unwrap();
            let p = bsg::probe(slice).unwrap_or_else(|err| panic!("{akey}/{}: {err}", e.path));
            total_bsg += 1;
            let should_full = match &p {
                bsg::BsgProbe::Single(h) => {
                    single_cnt += 1;
                    // 全量抽样覆盖所有色彩/压缩组合及前 30 张
                    single_cnt <= 30 || h.color_mode != 0 || h.comp_mode == 0
                }
                bsg::BsgProbe::Composition { layers, .. } => {
                    comp_cnt += 1;
                    comp_cnt <= 20 || layers.len() >= 2
                }
            };
            if should_full && full_decoded < 180 {
                let dec = bsg::decode(slice).unwrap_or_else(|err| panic!("decode {akey}/{}: {err}", e.path));
                let frame = dec.to_frame().unwrap();
                frame.check().unwrap();
                if let bsg::DecodedImage::Single(s) = &dec
                    && full_decoded < 5
                {
                    let re = bsg::encode_bsg_mode1(&s.frame, Some(&s.header)).unwrap();
                    let dec2 = bsg::decode_bsg(&re).unwrap();
                    assert_eq!(dec2.frame.pixels, s.frame.pixels, "Mode 1 往返像素不一致：{akey}/{}", e.path);
                }
                if let bsg::DecodedImage::Composition(c) = dec
                    && c.layers.len() > 1
                {
                    let layered = c.into_layered(None).unwrap();
                    assert!(layered.layers.len() > 1);
                }
                full_decoded += 1;
            }
        }
    }
    assert_eq!(total_bsg, 6_871, "Graphics*.bsa 全部 .bsg 总数应为 6,871");
    assert_eq!(single_cnt, 2_751);
    assert_eq!(comp_cnt, 4_120);

    // cache/bg_thumb* 全量探测 + 抽样解码
    let cache_dir = root.join("cache");
    if cache_dir.is_dir() {
        let mut cache_cnt = 0usize;
        for e in std::fs::read_dir(&cache_dir).unwrap().flatten() {
            let p = e.path();
            if p.is_file() {
                let bytes = std::fs::read(&p).unwrap();
                let dec = bsg::decode_bsg(&bytes).unwrap();
                dec.frame.check().unwrap();
                cache_cnt += 1;
            }
        }
        assert_eq!(cache_cnt, 367);
    }
}

#[test]
#[ignore = "需要真实只读 BISHOP 样本目录（VNAB_BISHOP_SAMPLES）"]
fn samples_bsxx_disasm_and_md5_preserving_msg_roundtrip() {
    let root = sample_root();
    let expected_md5 = "2bda1fdf1f3e45c7881ce12c6040957f";

    // 检查原版（生肉\bsxx.dat 与 bsxx.dat.bak）和汉化版（根目录 bsxx.dat）
    let mut checked = 0usize;
    for rel in [r"生肉\bsxx.dat", "bsxx.dat.bak", "bsxx.dat"] {
        let p = root.join(rel);
        if !p.is_file() {
            continue;
        }
        let raw = std::fs::read(&p).unwrap();
        let script = BsxScript::parse(&raw).unwrap_or_else(|e| panic!("{rel}: {e}"));
        assert_eq!(script.code_md5(), expected_md5, "{rel} 字节码 MD5 不匹配");
        assert_eq!(script.labels.len(), 2_691);
        assert_eq!(script.speakers.len(), 36);
        assert_eq!(script.messages.len(), 32_267);

        let insts = script.disassemble().unwrap();
        assert_eq!(insts.len(), 159_137, "{rel} 全量反汇编指令数应为 159,137（0 未知指令）");
        assert_eq!(script.label_alignment_stats().unwrap(), (2_691, 2_691));

        // 仅在首份原版上跑完整 msg export -> edit -> msg import 往返校验
        if checked == 0 {
            let exported = msg::export_bsxx(&script).unwrap();
            let target_line = format!("◆{:06}◆spk◆{}", 1, script.speakers[0]);
            let replaced = exported.replacen(&target_line, &format!("◆{:06}◆spk◆测试说话人", 1), 1);
            let (rebuilt, _review, changed) = msg::import_bsxx(&script, &replaced, rel).unwrap();
            assert_eq!(changed, 1);
            let script2 = BsxScript::parse(&rebuilt).unwrap();
            assert_eq!(script2.code_md5(), expected_md5, "回注后字节码 MD5 必须严格保持不变");
            assert_eq!(script2.speakers[0], "测试说话人");
            assert_eq!(script2.messages, script.messages);
        }
        checked += 1;
    }
    assert!(checked >= 2, "样本中至少应存在原版与根目录 bsxx.dat");
}

#[test]
#[ignore = "需要真实只读 BISHOP 样本目录（VNAB_BISHOP_SAMPLES）"]
fn samples_data_save_gallery_and_port() {
    let root = sample_root();

    // bsxx.ini
    let ini = BsxxIni::parse(&std::fs::read(root.join("bsxx.ini")).unwrap()).unwrap();
    assert!(!ini.mutex_name.is_empty());

    // bsxx.cfg
    let cfg = BsxxCfg::parse(&std::fs::read(root.join("bsxx.cfg")).unwrap()).unwrap();
    assert!(cfg.screen_width.unwrap_or(0) > 0 && cfg.screen_height.unwrap_or(0) > 0);

    // cg.dat
    let cg = CgDat::parse(&std::fs::read(root.join("cg.dat")).unwrap()).unwrap();
    assert!(!cg.pages.is_empty() && cg.total_groups() > 0 && cg.total_variations() > 0);

    // scene.dat
    let scenes = data::parse_scene_dat(&std::fs::read(root.join("scene.dat")).unwrap()).unwrap();
    assert!(!scenes.is_empty());

    // save/no001 & save/common.dat（若样本目录含存档则校验 MD5 一致性）
    let save_dir = root.join("save");
    let save_no1 = save_dir.join("no001");
    let save_common = save_dir.join("common.dat");
    if save_no1.is_file() && save_common.is_file() {
        let slot = SaveSlot::parse(&std::fs::read(&save_no1).unwrap(), cfg.save_thumb_dims()).unwrap();
        let common = CommonSave::parse(&std::fs::read(&save_common).unwrap()).unwrap();
        assert_eq!(slot.code_md5, common.code_md5);
        assert!(slot.thumbnail.is_some());

        let game = BishopGame::open(&root).unwrap();
        let save_content = game.load(&Loc::Path(save_no1), &EngineSettings::default(), &Task::silent()).unwrap();
        assert!(matches!(save_content.body, Body::Image(_)));
    }

    // Gallery 渲染 + 分层预览
    let data = Arc::new(BishopData::open(root.clone(), None).unwrap());
    let gal = BishopGallery::build(data.clone()).unwrap().unwrap();
    let idx = gal.index();
    assert!(idx.iter().any(|g| g.shelf == vnab_core::engine::Shelf::Cg));
    let first_cg = &idx[0].items[0].key;
    let vars = gal.variants(first_cg);
    assert!(!vars.is_empty());
    let frames = gal.render(first_cg, &vars[0].0, &Task::silent()).unwrap();
    assert_eq!(frames.len(), 1);
    frames[0].check().unwrap();

    // export_port (resources = false 保持毫秒级快速全量结构校验)
    let tmp = TmpDir::new("port");
    let opts = PortOptions { resources: false, ir: false, entry: None, language: Some("ja".into()) };
    let summary = port::export_port(&data, &tmp.0, &opts, &Task::silent()).unwrap();
    assert!(!summary.is_empty());
    assert!(tmp.0.join("manifest.toml").is_file());
    assert!(tmp.0.join("ext").join("bishop").join("meta.toml").is_file());
}
