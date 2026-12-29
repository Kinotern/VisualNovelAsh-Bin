//! 可选实盘烟测：设置 VNAB_GX4_SMOKE 指向游戏目录。

use std::path::PathBuf;

use vnab_core::Task;

fn root() -> Option<PathBuf> {
    std::env::var_os("VNAB_GX4_SMOKE").map(PathBuf::from)
}

#[test]
fn smoke_thumbnail_bc1_pixels() {
    let Some(dir) = root() else { return };
    let frame = crate::game::render_member_frame(&dir, "Thumbnail.pac", "T_EV_KOTONE_03D").expect("decode thumbnail");
    assert_eq!((frame.width, frame.height), (192, 108));
    let opaque = frame.pixels.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 255).count();
    println!("BC1 thumbnail: {opaque}/{} opaque pixels", frame.width * frame.height);
    assert_eq!(opaque, (frame.width * frame.height) as usize);
    let game = crate::game::Gx4Game::open(&dir).expect("open game");
    let loc = vnab_core::browse::Loc::Engine(std::sync::Arc::new(crate::game::Gx4Loc::member(
        dir.join("Thumbnail.pac"),
        dir.clone(),
        "Thumbnail.pac".into(),
        "T_EV_KOTONE_03D".into(),
    )));
    let preview = vnab_core::engine::Game::load(&game, &loc, &Default::default(), &Task::silent()).expect("load thumbnail preview");
    assert!(preview.notes.iter().any(|note| note.contains("EV_KOTONE_03D") && note.contains("ZEV_KOTONE_03D")));
    if let Some(path) = std::env::var_os("VNAB_GX4_THUMB_OUTPUT") {
        crate::cmd::write_png(&PathBuf::from(path), frame.width, frame.height, &frame.pixels).expect("write thumbnail PNG");
    }
}

#[test]
fn smoke_visual_bc7_pixels() {
    let Some(dir) = root() else { return };
    let frame = crate::game::render_member_frame(&dir, "Visual.pac", "EV_KOTONE_03D").expect("decode full-resolution CG");
    assert_eq!((frame.width, frame.height), (1920, 1080));
    let opaque = frame.pixels.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 255).count();
    println!("BC7 CG: {opaque}/{} opaque pixels", frame.width * frame.height);
    assert!(opaque > (frame.width * frame.height * 9 / 10) as usize);
    let large = crate::game::render_member_frame(&dir, "Visual.pac", "ZEV_KOTONE_03D").expect("decode 4K CG");
    assert_eq!((large.width, large.height), (3840, 2160));
    assert!(large.pixels.as_chunks::<4>().0.iter().filter(|pixel| pixel[3] == 255).count() > (large.width * large.height * 9 / 10) as usize);
    if let Some(path) = std::env::var_os("VNAB_GX4_VISUAL_OUTPUT") {
        crate::cmd::write_png(&PathBuf::from(path), frame.width, frame.height, &frame.pixels).expect("write CG PNG");
    }
}

#[test]
fn smoke_stand_expression_composites_from_spm() {
    use vnab_core::engine::{Gallery, GalleryMedia};
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("open game");
    let gallery = crate::gallery::Gx4Gallery::build(&dir, &game.archives(), &Task::silent()).expect("build gallery");
    let sprite_variants: usize = gallery
        .index()
        .into_iter()
        .filter(|group| group.shelf == vnab_core::engine::Shelf::Sprite)
        .flat_map(|group| group.items)
        .map(|item| gallery.variants(&item.key).len())
        .sum();
    assert_eq!(sprite_variants, 2378, "the sprite viewer should contain complete SPM expressions only");
    let item = "sprite::MIKI";
    let variants = gallery.variants(item);
    assert!(!variants.iter().any(|(key, _)| key == "MIKI_0101IK"), "partial face must not be a standalone expression");
    let (key, _label) = variants.iter().find(|(_, label)| label.contains("0101BS") && label.contains("怒りA")).expect("named expression");
    let info = gallery.info(item, key).expect("expression metadata");
    assert_eq!(info.layers.iter().map(|layer| layer.name.as_str()).collect::<Vec<_>>(), ["MIKI_0101BS", "MIKI_0101IK"]);
    let Some(GalleryMedia::Layered(layered)) = gallery.media(item, key, &Task::silent()).expect("load expression") else { panic!("expression is not layered") };
    assert_eq!((layered.width, layered.height), (545, 1583));
    assert_eq!(layered.layers.len(), 2);
    assert_eq!((layered.layers[0].left, layered.layers[0].top, layered.layers[0].width, layered.layers[0].height), (278, 143, 143, 108));
    let base = layered.source.layer(1).expect("base layer");
    let mut changed = 0usize;
    for (i, (a, b)) in layered.composite.pixels.as_chunks::<4>().0.iter().zip(base.pixels.as_chunks::<4>().0).enumerate() {
        if a == b || (a[3] == 0 && b[3] == 0) {
            continue;
        }
        let (x, y) = (i as u32 % layered.width, i as u32 / layered.width);
        assert!((278..421).contains(&x) && (143..251).contains(&y), "expression changed pixel outside its SPM rectangle");
        changed += 1;
    }
    assert!(changed > 100);
    assert_eq!(gallery.render(item, key, &Task::silent()).expect("render expression")[0].pixels, layered.composite.pixels);
    let kotone = gallery.variants("sprite::KOTONE");
    assert!(!kotone.iter().any(|(key, _)| key.contains(":KOTONE_U101DY:")), "nested overlay SPM must not appear as a full stand");
    let (key, _) = kotone.iter().find(|(key, _)| key.contains(":KOTONE_U101BS:001")).expect("Kotone parent expression");
    let Some(GalleryMedia::Layered(parent)) = gallery.media("sprite::KOTONE", key, &Task::silent()).expect("load Kotone expression") else {
        panic!("Kotone expression is not layered")
    };
    assert_eq!(parent.layers.len(), 2);
    assert_eq!((parent.width, parent.height), (1123, 2791));
    if let Some(path) = std::env::var_os("VNAB_GX4_STAND_OUTPUT") {
        crate::cmd::write_png(&PathBuf::from(path), layered.width, layered.height, &layered.composite.pixels).expect("write composed stand");
    }
}

#[test]
fn audit_every_stand_expression_page() {
    use vnab_core::engine::Gallery;
    let (Some(dir), Some(_)) = (root(), std::env::var_os("VNAB_GX4_FULL_AUDIT")) else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("open game");
    let gallery = crate::gallery::Gx4Gallery::build(&dir, &game.archives(), &Task::silent()).expect("build gallery");
    let started = std::time::Instant::now();
    let mut checked = 0usize;
    let mut failures = Vec::new();
    for group in gallery.index().into_iter().filter(|group| group.shelf == vnab_core::engine::Shelf::Sprite) {
        for item in group.items {
            for (variant, _) in gallery.variants(&item.key) {
                match gallery.render(&item.key, &variant, &Task::silent()) {
                    Ok(frames) if frames.first().is_some_and(|f| f.width > 0 && f.height > 0) => checked += 1,
                    other => failures.push(format!("{variant}: {other:?}")),
                }
            }
        }
    }
    println!("audited {checked} SPM stand pages in {:.1}s; failures: {}", started.elapsed().as_secs_f64(), failures.len());
    assert!(failures.is_empty(), "{}", failures.into_iter().take(20).collect::<Vec<_>>().join("\n"));
    assert_eq!(checked, 2378);
}

#[test]
fn smoke_audio_fsb_header() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("打开游戏");
    let task = Task::silent();
    let a = game.archive("Voice.pac").expect("Voice.pac");
    let arc = crate::pac::PacArchive::open(&a.path).expect("pac");
    let payload = arc.payload(0).expect("payload");
    let bundle = crate::unity::Bundle::parse(payload).expect("bundle");
    let ser_bytes = bundle.serialized().expect("ser");
    let ser = crate::unity::Serialized::parse(ser_bytes).expect("parse");
    let obj = ser.objects.iter().find(|o| ser.type_of(o).is_some_and(|t| t.class_id == crate::unity::class_id::AUDIO_CLIP)).expect("AudioClip");
    let node = ser.type_of(obj).and_then(|t| t.node.as_ref()).expect("node");
    let v = crate::unity::read_object(node, ser.object_bytes(ser_bytes, obj).unwrap()).expect("read");
    let res = v.get("m_Resource").expect("m_Resource");
    let off = res.get("m_Offset").and_then(crate::unity::Value::as_i64).unwrap_or(0) as usize;
    let size = res.get("m_Size").and_then(crate::unity::Value::as_i64).unwrap_or(0) as usize;
    let (_, stream) = bundle.stream().expect("stream");
    let fsb = &stream[off..off + size];
    let h = crate::fsb::parse(fsb).expect("FSB5 头");
    println!("{}", h.summary());
    println!("sample head: {:02X?}", &fsb[crate::fsb::HEADER_LEN..h.data_start()]);
    assert_eq!(h.num_samples, 1);
    assert!(h.data_start() < fsb.len());
    println!("data head: {:02X?}", &fsb[h.data_start()..h.data_start() + 16.min(fsb.len() - h.data_start())]);
    let sample = crate::fsb::vorbis_sample(fsb).expect("Vorbis sample");
    println!("Vorbis: {} Hz, {} ch, {} frames, setup 0x{:08X}, {} packets", sample.rate, sample.channels, sample.frames, sample.setup_id, sample.packets.len());
    let ogg = crate::fsb::to_ogg(fsb).expect("Ogg");
    let mut reader = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(&ogg)).expect("read Ogg");
    let mut decoded = 0usize;
    while let Some(samples) = reader.read_dec_packet_itl().expect("decode Vorbis") {
        decoded += samples.len();
    }
    println!("decoded PCM samples: {decoded}");
    assert!(decoded > 1000);
    if let Some(out) = std::env::var_os("VNAB_GX4_OGG_OUTPUT") {
        std::fs::write(out, ogg).expect("write Ogg");
    }
    let _ = task;
}

#[test]
fn smoke_audio_setup_ids() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("打开游戏");
    let mut ids = std::collections::BTreeMap::<u32, usize>::new();
    for a in game.archives().into_iter().filter(|a| a.stem.to_ascii_lowercase().contains("voice")) {
        let arc = crate::pac::PacArchive::open(&a.path).expect("pac");
        for i in 0..arc.len() {
            let Ok(payload) = arc.payload(i) else { continue };
            let Ok(bundle) = crate::unity::Bundle::parse(payload) else { continue };
            let Some((_, stream)) = bundle.stream() else { continue };
            let Some(pos) = stream.windows(4).position(|b| b == b"FSB5") else { continue };
            let fsb = &stream[pos..];
            if let Ok(h) = crate::fsb::parse(fsb)
                && h.mode == 15
                && fsb.get(0x48..0x4c).is_some()
            {
                let id = u32::from_le_bytes(fsb[0x48..0x4c].try_into().unwrap());
                if !ids.contains_key(&id) {
                    let ogg = crate::fsb::to_ogg(fsb).expect("remux setup ID");
                    let mut reader = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(&ogg)).expect("read Ogg setup ID");
                    assert!(reader.read_dec_packet_itl().expect("decode setup ID").is_some());
                }
                *ids.entry(id).or_default() += 1;
            }
        }
    }
    println!("setup IDs: {ids:08X?}");
    assert!(!ids.is_empty());
}

#[test]
fn smoke_resources_assets() {
    let Some(dir) = root() else { return };
    let path = dir.join("Aonatsu_Line_Data/resources.assets");
    let file = std::fs::File::open(&path).expect("resources.assets");
    let data = unsafe { memmap2::Mmap::map(&file) }.expect("mmap");
    let ser = crate::unity::Serialized::parse(&data).expect("serialized");
    println!("resources.assets: v{}, {} types, {} objects", ser.version, ser.types.len(), ser.objects.len());
    let tex = ser.objects.iter().find(|o| ser.type_of(o).is_some_and(|t| t.class_id == 28)).expect("Texture2D");
    let bytes = ser.object_bytes(&data, tex).expect("object bytes");
    println!("first Texture2D: {} bytes, head: {:02X?}", bytes.len(), &bytes[..bytes.len().min(112)]);
    let mut textures = 0;
    for o in ser.objects.iter().filter(|o| ser.type_of(o).is_some_and(|t| t.class_id == 28)) {
        textures += 1;
        if textures <= 10 {
            let b = ser.object_bytes(&data, o).unwrap();
            let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
            let name = String::from_utf8_lossy(&b[4..4 + n]);
            let at = (4 + n + 3) & !3;
            let fields = (at..(at + 112).min(b.len()))
                .step_by(4)
                .map(|i| format!("+{}={:08X}", i - at, u32::from_le_bytes(b[i..i + 4].try_into().unwrap())))
                .collect::<Vec<_>>();
            println!("texture {name:?} {}/{} bytes: {}", textures, b.len(), fields.join(" "));
        }
    }
    println!("textures: {textures}");
    let assets = crate::assets::Assets::open(&dir).expect("assets index");
    println!("indexed textures: {}", assets.len());
    for name in ["Backlog.png", "ChatFrame1"] {
        let f = assets.frame(name).expect("decode assets texture");
        println!("{name}: {}x{}", f.width, f.height);
        assert_eq!(f.pixels.len(), f.width as usize * f.height as usize * 4);
    }
    for o in ser.objects.iter().filter(|o| ser.type_of(o).is_some_and(|t| t.class_id == 28)) {
        let b = ser.object_bytes(&data, o).unwrap();
        let n = u32::from_le_bytes(b[..4].try_into().unwrap()) as usize;
        let at = (4 + n + 3) & !3;
        let off = u64::from_le_bytes(b[at + 88..at + 96].try_into().unwrap());
        let size = u32::from_le_bytes(b[at + 96..at + 100].try_into().unwrap());
        if off == 0 && size == 0 && b.len() > at + 120 {
            println!("inline texture {:?}: {} bytes, tail {:?}", String::from_utf8_lossy(&b[4..4 + n]), b.len(), &b[(at + 96)..(at + 136).min(b.len())]);
            break;
        }
    }
    let spm_arc = crate::pac::PacArchive::open(&dir.join("SPM.pac")).unwrap();
    let mut found = 0usize;
    let mut missing = std::collections::BTreeSet::new();
    for i in 0..spm_arc.len() {
        let s = crate::spm::parse(spm_arc.payload(i).unwrap()).unwrap();
        for name in &s.images {
            if assets.has(name) {
                found += 1;
            } else {
                missing.insert(name.clone());
            }
        }
    }
    println!("SPM atlas references found {found}, missing {}: {:?}", missing.len(), missing.iter().take(20).collect::<Vec<_>>());
    for i in 0..5.min(spm_arc.len()) {
        let s = crate::spm::parse(spm_arc.payload(i).unwrap()).unwrap();
        println!(
            "SPM {} images {:?}, first page {:?}",
            spm_arc.entries()[i].name,
            s.images,
            s.pages.first().map(|p| (p.width, p.height, p.chip_rows.iter().take(3).map(|c| (c.image_no, c.src, c.dst, c.width, c.height)).collect::<Vec<_>>()))
        );
    }
}

#[test]
fn smoke_spm_layered() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("open game");
    let path = dir.join("SPM.pac");
    for name in ["BackLog", "BGMName", "CHIHIRO_0101BS"] {
        let loc = vnab_core::browse::Loc::Engine(std::sync::Arc::new(crate::game::Gx4Loc::member(path.clone(), dir.clone(), "SPM.pac".into(), name.into())));
        let c = vnab_core::engine::Game::load(&game, &loc, &Default::default(), &Task::silent()).expect("load SPM");
        let vnab_core::browse::Body::Layered(l) = c.body else { panic!("{name} was not layered: {:?}", c.notes) };
        println!("{name}: {}x{}, {} chips", l.width, l.height, l.layers.len());
        assert!(!l.layers.is_empty());
    }
}

#[test]
fn smoke_spm_pages_are_browsable() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).unwrap();
    let path = dir.join("SPM.pac");
    let loc = vnab_core::browse::Loc::Engine(std::sync::Arc::new(crate::game::Gx4Loc::member(path, dir.clone(), "SPM.pac".into(), "BGMTitle".into())));
    assert!(loc.engine_is_container());
    let pages = vnab_core::engine::Game::children(&game, &loc, &Default::default()).unwrap();
    assert_eq!(pages.len(), 34);
    assert!(pages[0].loc.key() != pages[1].loc.key());
    let back =
        vnab_core::browse::Loc::Engine(std::sync::Arc::new(crate::game::Gx4Loc::member(dir.join("SPM.pac"), dir.clone(), "SPM.pac".into(), "BackLog".into())));
    let back_pages = vnab_core::engine::Game::children(&game, &back, &Default::default()).unwrap();
    let content = vnab_core::engine::Game::load(&game, &back_pages[0].loc, &Default::default(), &Task::silent()).unwrap();
    assert!(matches!(content.body, vnab_core::browse::Body::Layered(_)));
}

#[test]
fn smoke_pac_double_click_lists_members() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).unwrap();
    let root_items = vnab_core::engine::Game::children(&game, &vnab_core::browse::Loc::Path(dir.clone()), &Default::default()).unwrap();
    for (name, expected) in [("SPM.pac", 869), ("Visual.pac", 839), ("Voice.pac", 6925)] {
        let item = root_items.iter().find(|item| item.name == name).unwrap();
        assert_eq!(item.kind, vnab_core::browse::ItemKind::Archive);
        let members = vnab_core::engine::Game::children(&game, &item.loc, &Default::default()).unwrap();
        assert_eq!(members.len(), expected, "{name}");
        assert!(members.iter().all(|member| member.loc.engine::<crate::game::Gx4Loc>().is_some()));
        let preview = vnab_core::engine::Game::load(&game, &item.loc, &Default::default(), &Task::silent()).unwrap();
        assert!(preview.info.contains(&expected.to_string()));
        assert!(preview.bytes.is_empty(), "PAC preview must not load the full archive");
    }
}

#[test]
fn smoke_gallery_4k_merge() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("打开游戏");
    let task = Task::silent();
    let gal = crate::gallery::create(&dir, &game.archives(), &task).expect("图库");
    let idx = gal.index();
    let cg = idx.iter().find(|g| g.shelf == vnab_core::engine::Shelf::Cg).expect("CG");
    println!("CG 组数 {}", cg.items.len());
    // 找一组同时含 1080p 与 4K 的
    for it in &cg.items {
        let v = gal.variants(&it.key);
        let has4k = v.iter().any(|(n, _)| n.starts_with('Z'));
        let has_std = v.iter().any(|(n, _)| !n.starts_with('Z'));
        if has4k && has_std {
            println!("混合组 {} 差分 {}: {:?}", it.key, v.len(), v.iter().take(4).collect::<Vec<_>>());
            let f = gal.render(&it.key, &v[0].0, &task).expect("渲染");
            println!("  渲染 {} → {}×{}", v[0].0, f[0].width, f[0].height);
            return;
        }
    }
    println!("（没有混合组，跳过）");
}

#[test]
fn smoke_item_tools_args() {
    let Some(dir) = root() else { return };
    let game = crate::game::Gx4Game::open(&dir).expect("打开游戏");
    let a = game.archive("Visual.pac").expect("Visual.pac");
    let loc = vnab_core::browse::Loc::Engine(std::sync::Arc::new(crate::game::Gx4Loc::member(
        a.path.clone(),
        dir.clone(),
        a.label.clone(),
        "EV_MIKI_01A".to_owned(),
    )));
    let item = vnab_core::browse::Item {
        name: "EV_MIKI_01A".into(),
        kind: vnab_core::browse::ItemKind::File,
        size: 0,
        count: None,
        time: 0,
        loc,
        tag: vnab_core::browse::Tag::media(vnab_core::browse::Media::Image),
    };
    let tools = vnab_core::engine::Game::item_tools(&game, &item, &Default::default());
    for t in &tools {
        println!("{} → vnab gx4 {}", t.title, t.args.join(" "));
    }
    assert_eq!(tools.len(), 2);
    assert!(tools.iter().all(|t| t.args.iter().any(|a| a == "--name")));
}

#[test]
fn smoke_movie_gallery_thumb() {
    let Some(dir) = root() else { return };
    vnab_media::link();
    let game = crate::game::Gx4Game::open(&dir).expect("打开游戏");
    let gal = crate::gallery::create(&dir, &game.archives(), &Task::silent()).expect("图库");
    let group = gal.index().into_iter().find(|g| g.shelf == vnab_core::engine::Shelf::Other).expect("其他页");
    let item = group.items.into_iter().find(|i| i.label == "Movie · op_s_eg").expect("影片条目");
    let variant = gal.variants(&item.key).into_iter().next().expect("影片差分").0;
    let frame = gal.thumb(&item.key, &variant, 320).expect("首帧解码").expect("影片缩略图");
    assert!(frame.width > 0 && frame.height > 0 && frame.width.max(frame.height) <= 320);
    let out = std::env::temp_dir().join(format!("vnab_gx4_movie_export_{}", std::process::id()));
    assert_eq!(gal.export(&[(item.key, variant.clone())], &out, &Task::silent()).expect("导出影片"), 1);
    let file = out.join("other").join(format!("{variant}.mp4"));
    let mut head = [0u8; 8];
    use std::io::Read as _;
    std::fs::File::open(&file).unwrap().read_exact(&mut head).unwrap();
    assert_eq!(&head[4..], b"ftyp");
    std::fs::remove_file(file).unwrap();
    std::fs::remove_dir(out.join("other")).unwrap();
    std::fs::remove_dir(out).unwrap();
}

#[test]
fn smoke_english_viewer_text() {
    let Some(dir) = root() else { return };
    vnab_core::i18n::with_zh(false, || {
        let game = crate::game::Gx4Game::open(&dir).unwrap();
        let info = game.describe().join("\n");
        let loc = vnab_core::browse::Loc::Engine(std::sync::Arc::new(crate::game::Gx4Loc::member(
            dir.join("SPM.pac"),
            dir.clone(),
            "SPM.pac".into(),
            "BackLog".into(),
        )));
        let pages = vnab_core::engine::Game::children(&game, &loc, &Default::default()).unwrap();
        let content = vnab_core::engine::Game::load(&game, &loc, &Default::default(), &Task::silent()).unwrap();
        let gallery = crate::gallery::create(&dir, &game.archives(), &Task::silent()).unwrap();
        let other = gallery.index().into_iter().find(|g| g.shelf == vnab_core::engine::Shelf::Other).unwrap();
        assert!(other.items.iter().any(|i| i.label.starts_with("Movie · ")));
        let all = format!("{info}\n{}\n{}\n{}", pages[0].name, content.info, content.notes.join("\n"));
        assert!(!all.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "English viewer text leaked Chinese: {all}");
    });
}
