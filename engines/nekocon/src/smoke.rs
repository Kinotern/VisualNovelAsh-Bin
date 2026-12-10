use super::*;
use std::path::PathBuf;

#[test]
fn hashing_matches_installed_catalog_paths() {
    assert_eq!(nekocore::hash_dir("Files"), "kfOi");
    assert_eq!(nekocore::hash_dir("AssetBundles"), "YU-L");
    assert_eq!(nekocore::hash_name("file_catalog.json", "daee"), "28YjPqJGMh_8hRM42ELzOw");
    assert_eq!(nekocore::hash_name("assetbundle_catalog.json", "daee"), "E69yZWch_9xdcdvshi3Gdw");
}

#[test]
fn installed_game_samples() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let root = PathBuf::from(dir);
    let game = NekoConneGame::open(&root).unwrap();
    assert_eq!(game.files.len(), 32_598);
    assert_eq!(game.bundles.len(), 1_191);
    let dds_index = game.files.iter().enumerate().position(|(i, s)| s.ends_with(".dds") && game.path(Source::Catalog(i)).unwrap().is_file()).unwrap();
    let dds_bytes = game.raw(Source::Catalog(dds_index)).unwrap();
    assert!(dds_bytes.starts_with(b"DDS "));
    let frame = dds::decode(&dds_bytes).unwrap();
    frame.check().unwrap();
    let ab_i = game.bundles.iter().position(|s| s.ends_with("character_list_bg.ab")).unwrap() + game.files.len();
    let parsed = game.parsed(Source::Catalog(ab_i)).unwrap();
    assert_eq!(parsed.bundle.version, 8);
    assert!(!parsed.bundle.nodes.is_empty());
    let node = parsed.data_nodes()[0];
    let ser = parsed.serial(node).unwrap();
    assert!(!ser.objects.is_empty());
    let textures: Vec<_> = ser.objects.iter().filter(|o| ser.type_of(o).is_some_and(|t| t.class_id == unity::class_id::TEXTURE2D)).collect();
    assert!(!textures.is_empty());
    let obj = textures[0];
    let tree = ser.type_of(obj).unwrap().node.as_ref().unwrap();
    let val = unity::read_object(tree, ser.object_bytes(parsed.node_bytes(node).unwrap(), obj).unwrap()).unwrap();
    let tex = unity::texture(&val, parsed.stream(node)).unwrap();
    assert!(tex.width > 0 && tex.height > 0);
    let pixels = unity::decode_rgba(&tex).unwrap();
    assert_eq!(pixels.len(), (tex.width * tex.height * 4) as usize);
    let sprites: Vec<_> = ser.objects.iter().filter(|o| ser.type_of(o).is_some_and(|t| t.class_id == unity::class_id::SPRITE)).collect();
    assert!(sprites.len() > 300);
    if let Some(sprite) = sprites.first() {
        let tree = ser.type_of(sprite).unwrap().node.as_ref().unwrap();
        let val = unity::read_object(tree, ser.object_bytes(parsed.node_bytes(node).unwrap(), sprite).unwrap()).unwrap();
        if let unity::Value::Obj(fields) = val {
            assert!(fields.iter().any(|(k, _)| k == "m_SpriteAtlas"));
        }
        let value = unity::read_object(tree, ser.object_bytes(parsed.node_bytes(node).unwrap(), sprite).unwrap()).unwrap();
        let frame = sprite_frame(&parsed, node, &ser, &value).unwrap();
        frame.check().unwrap();
    }
}

#[test]
fn cri_resources_show_real_content() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let settings = EngineSettings::new();
    let task = Task::silent();
    let locate = |name: &str| {
        let i = game.files.iter().position(|n| n == name).unwrap();
        game.loc(Place::Resource(Source::Catalog(i)), name)
    };

    let awb = locate("Sound/Bgm/bgm_advTop.awb");
    let awb_content = game.load(&awb, &settings, &task).unwrap();
    assert!(awb_content.info.contains("HCA tracks"));
    let tracks = game.children(&awb, &settings).unwrap();
    assert_eq!(tracks.len(), 1);
    assert!(matches!(game.load(&tracks[0].loc, &settings, &task).unwrap().body, Body::Audio(_)));
    let hca = tracks[0].loc.read().unwrap();
    vnab_media::link();
    let awb_bytes = game.raw(Source::Catalog(game.files.iter().position(|n| n == "Sound/Bgm/bgm_advTop.awb").unwrap())).unwrap();
    let audio = cri::decode_hca(&hca, cri::awb_subkey(&awb_bytes).unwrap()).unwrap();
    assert!(audio.seconds() > 50.0);
    let samples = &audio.channels[0];
    let rms = (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt();
    let peak = samples.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
    assert!(rms < 0.3 && peak < 1.0, "HCA still sounds encrypted: rms={rms}, peak={peak}");
    for name in ["Sound/Voice/voice_adv_10101_achievement.awb", "Sound/Se/me_battle.awb"] {
        let parent = locate(name);
        let source = Source::Catalog(game.files.iter().position(|n| n == name).unwrap());
        let subkey = cri::awb_subkey(&game.raw(source).unwrap()).unwrap();
        let track = game.children(&parent, &settings).unwrap().remove(0);
        let bytes = track.loc.read().unwrap();
        let audio = cri::decode_hca(&bytes, subkey).unwrap();
        let samples = &audio.channels[0];
        let rms = (samples.iter().map(|v| v * v).sum::<f32>() / samples.len() as f32).sqrt();
        let peak = samples.iter().map(|v| v.abs()).fold(0.0f32, f32::max);
        assert!(rms < 0.3 && peak < 1.0, "{name} still sounds encrypted: rms={rms}, peak={peak}");
    }

    let acb = locate("Sound/Bgm/bgm_advTop.acb");
    assert!(matches!(game.load(&acb, &settings, &task).unwrap().body, Body::Text { .. }));

    let usm = locate("Movie/110101.usm");
    let content = game.load(&usm, &settings, &task).unwrap();
    assert!(matches!(content.body, Body::Image(_)), "{:?}", content.body);
    assert!(content.info.contains("1920×1080"));
    let children = game.children(&usm, &settings).unwrap();
    assert_eq!(children.len(), 1);
    let fragment = game.load(&children[0].loc, &settings, &task).unwrap();
    assert!(matches!(fragment.body, Body::Video(_)));
    assert!(fragment.info.contains("not the full movie") || fragment.info.contains("非完整影片"));

    for name in [
        "Sound/Voice/voice_adv_10107_garden_thankYou.awb",
        "Sound/Voice/voice_adv_10201_catLanguage_surprise.acb",
        "Sound/Voice/voice_adv_19905_catLanguage_sadness.awb",
        "Sound/Voice/voice_adv_25002_catLanguage_surprise.awb",
    ] {
        let pointer = locate(name);
        let content = game.load(&pointer, &settings, &task).unwrap();
        assert!(content.info.contains("Git LFS"), "{name}");
        assert!(game.children(&pointer, &settings).unwrap().is_empty());
    }
}

#[test]
fn slow_tempo_hca_matches_independent_pcm() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let name = "Sound/Bgm/bgm_adv_academy002_slowTempo.awb";
    let index = game.files.iter().position(|n| n == name).unwrap();
    let awb = game.raw(Source::Catalog(index)).unwrap();
    let entries = cri::awb_entries(&awb).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(cri::awb_subkey(&awb).unwrap(), 14_306);
    vnab_media::link();
    let audio = cri::decode_hca(entries[0].bytes(&awb).unwrap(), 14_306).unwrap();
    assert_eq!(audio.rate, 48_000);
    assert_eq!(audio.channels.len(), 2);
    assert_eq!(audio.frames(), 6_912_003);
    // First six stereo frames from vgmstream r2168, decoded with the game's key.
    // FFmpeg's output differs here despite using the same key and subkey.
    let reference = [
        [0.012778924_f32, 0.009743949],
        [0.010594595, 0.006976377],
        [0.007417968, 0.002879937],
        [0.003633260, -0.000401030],
        [-0.000266370, -0.002981555],
        [-0.003943720, -0.005667284],
    ];
    for (i, expected) in reference.into_iter().enumerate() {
        for (ch, value) in expected.into_iter().enumerate() {
            let actual = audio.channels[ch][i];
            assert!((actual - value).abs() < 0.00001, "frame {i}, channel {ch}: {actual} != {value}");
        }
    }
    // Independent vgmstream r2168 float PCM across the stream, including the last frame.
    let later = [
        (48_000, [0.321790993_f32, 0.083714187]),
        (480_000, [0.077157125, 0.054494813]),
        (2_400_000, [0.199284151, -0.212824240]),
        (4_800_000, [0.047316555, 0.679946661]),
        (6_850_000, [-0.012627205, -0.115542337]),
        (6_912_002, [-0.023946125, 0.024689367]),
    ];
    for (frame, expected) in later {
        for (ch, value) in expected.into_iter().enumerate() {
            let actual = audio.channels[ch][frame];
            assert!((actual - value).abs() < 0.00001,
                "frame {frame}, channel {ch}: {actual} != {value}");
        }
    }

    let hca = entries[0].bytes(&awb).unwrap();
    assert!(vnab_core::media::decode_hca(hca, 1, 14_306).is_err(),
        "wrong HCA key must fail before playback");
    assert!(vnab_core::media::decode_hca(&hca[..hca.len() - 1], cri::HCA_KEY, 14_306).is_err(),
        "truncated HCA block must fail");
}

#[test]
fn awb_variants_across_catalog() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let names: Vec<_> = game.files.iter().enumerate().filter(|(_, n)| n.ends_with(".awb")).collect();
    let mut checked = 0;
    for &(index, name) in names.iter().step_by(100).chain(names.iter().filter(|(_, n)| n.starts_with("Sound/Se/"))) {
        let bytes = game.raw(Source::Catalog(index)).unwrap();
        if bytes.starts_with(b"version https://git-lfs.github.com/spec/v1") {
            continue;
        }
        let tracks = cri::awb_entries(&bytes).unwrap_or_else(|e| panic!("{name}: {e:#}"));
        assert!(!tracks.is_empty(), "{name}");
        checked += 1;
    }
    assert!(checked > 100);
}

#[test]
fn main_unity_bundle_index() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let parsed = game.parsed(Source::Main).unwrap();
    assert_eq!(parsed.bundle.version, 8);
    let nodes = parsed.data_nodes();
    assert!(nodes.len() > 100);
    assert!(parsed.serial(nodes[0]).is_ok());
    let resource_node = nodes.into_iter().find(|&i| parsed.bundle.nodes[i].name == "resources.assets").unwrap();
    let ser = parsed.serial(resource_node).unwrap();
    assert!(ser.objects.len() > 1000);
    let mut found = false;
    for node in parsed.data_nodes() {
        let Ok(ser) = parsed.serial(node) else {
            continue;
        };
        if let Some((index, text)) = ser.objects.iter().enumerate().find(|(_, o)| ser.type_of(o).is_some_and(|t| t.class_id == unity::class_id::TEXT_ASSET)) {
            let data = ser.object_bytes(parsed.node_bytes(node).unwrap(), text).unwrap();
            if let Some(tree) = ser.type_of(text).unwrap().node.as_ref() {
                let value = unity::read_object(tree, data).unwrap();
                assert!(value.get("m_Script").is_some());
            } else {
                let (name, script) = parse_text_asset(data).unwrap();
                assert!(!name.is_empty() && !script.is_empty());
            }
            let loc = game.loc(Place::Object { source: Source::Main, node, index }, "main text");
            let content = game.load(&loc, &EngineSettings::new(), &Task::silent()).unwrap();
            assert!(matches!(content.body, Body::Text { .. }));
            found = true;
            break;
        }
    }
    assert!(found);
    let mut total = 0usize;
    for node in parsed.data_nodes() {
        total += parsed.serial(node).unwrap().objects.len();
    }
    assert_eq!(total, 266_035);
}

#[test]
fn dds_pixels_match_reference_png() {
    let (Ok(dir), Ok(reference)) = (std::env::var("NEKOCONNE_GAME"), std::env::var("NEKOCONNE_REFERENCE_PNG")) else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let logical = "PC/Images/AssetUI/Battle/battle_thumb_bg_01.dds";
    let i = game.files.iter().position(|n| n == logical).unwrap();
    let frame = dds::decode(&game.raw(Source::Catalog(i)).unwrap()).unwrap();
    let file = std::fs::File::open(PathBuf::from(reference).join("PC/Images/AssetUI/Battle/battle_thumb_bg_01.png")).unwrap();
    let mut reader = png::Decoder::new(std::io::BufReader::new(file)).read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    assert_eq!((frame.width, frame.height), (info.width, info.height));
    let ref_pixels: Vec<u8> = match info.color_type {
        png::ColorType::Rgba => buf[..info.buffer_size()].to_vec(),
        png::ColorType::Rgb => buf[..info.buffer_size()].as_chunks::<3>().0.iter().flat_map(|p| [p[0], p[1], p[2], 255]).collect(),
        other => panic!("reference PNG color type {other:?}"),
    };
    assert_eq!(frame.pixels, ref_pixels);
}

#[test]
fn main_texture_uses_embedded_fallback_tree() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let tree = unity::fallback_tree("6000.2.15f1", unity::class_id::TEXTURE2D).unwrap();
    let main = game.parsed(Source::Main).unwrap();
    let mut found = false;
    for node in main.data_nodes() {
        let Ok(ser) = main.serial(node) else {
            continue;
        };
        let Some(obj) = ser.objects.iter().find(|o| ser.type_of(o).is_some_and(|t| t.class_id == unity::class_id::TEXTURE2D)) else {
            continue;
        };
        if ser.type_of(obj).unwrap().node.is_some() {
            continue;
        }
        let bytes = ser.object_bytes(main.node_bytes(node).unwrap(), obj).unwrap();
        match unity::read_object(tree, bytes).and_then(|v| unity::texture(&v, main.stream(node))) {
            Ok(t) => {
                let px = unity::decode_rgba(&t).unwrap();
                assert_eq!(px.len(), (t.width * t.height * 4) as usize);
                found = true;
                break;
            }
            Err(e) => eprintln!("main texture {}: {e:#}", main.bundle.nodes[node].name),
        }
    }
    assert!(found);
}

#[test]
fn write_embedded_unity_6000_schemas() {
    let (Ok(dir), Ok(dest)) = (std::env::var("NEKOCONNE_GAME"), std::env::var("NEKOCONNE_WRITE_SCHEMAS")) else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let i = game.bundles.iter().position(|s| s.ends_with("character_list_bg.ab")).unwrap() + game.files.len();
    let reference = game.parsed(Source::Catalog(i)).unwrap();
    let ser = reference.serial(reference.data_nodes()[0]).unwrap();
    assert_eq!(ser.unity_version, "6000.2.15f1");
    let types: Vec<&unity::SerType> =
        ser.types.iter().filter(|t| [unity::class_id::TEXTURE2D, unity::class_id::SPRITE, unity::class_id::SPRITE_ATLAS].contains(&t.class_id)).collect();
    assert_eq!(types.len(), 3);
    std::fs::write(dest, serde_json::to_string_pretty(&types).unwrap()).unwrap();
}

#[test]
fn main_sprite_preview() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let game = NekoConneGame::open(&PathBuf::from(dir)).unwrap();
    let parsed = game.parsed(Source::Main).unwrap();
    let sprite_tree = unity::fallback_tree("6000.2.15f1", unity::class_id::SPRITE).unwrap();
    let mut found = false;
    for node in parsed.data_nodes() {
        let Ok(ser) = parsed.serial(node) else {
            continue;
        };
        let Some((index, obj)) = ser.objects.iter().enumerate().find(|(_, o)| ser.type_of(o).is_some_and(|t| t.class_id == unity::class_id::SPRITE)) else {
            continue;
        };
        let bytes = ser.object_bytes(parsed.node_bytes(node).unwrap(), obj).unwrap();
        let Ok(val) = unity::read_object(sprite_tree, bytes) else {
            continue;
        };
        match sprite_frame(&parsed, node, &ser, &val) {
            Ok(frame) => {
                frame.check().unwrap();
                let loc = game.loc(Place::Object { source: Source::Main, node, index }, "main sprite");
                let content = game.load(&loc, &EngineSettings::new(), &Task::silent()).unwrap();
                assert!(matches!(content.body, Body::Image(_)));
                found = true;
                break;
            }
            Err(e) => eprintln!("sprite {}: {e:#}", parsed.bundle.nodes[node].name),
        }
    }
    assert!(found);
}

#[test]
fn browse_bundle_sprite_through_game_api() {
    let Ok(dir) = std::env::var("NEKOCONNE_GAME") else {
        return;
    };
    let root = PathBuf::from(dir);
    let game = NekoConneGame::open(&root).unwrap();
    assert!(crate::engine::NekoConneEngine.layout_evidence(&root).unwrap().is_some());
    let settings = EngineSettings::new();
    let roots = game.children(&Loc::Path(root), &settings).unwrap();
    assert_eq!(roots.len(), 3);
    let i = game.bundles.iter().position(|s| s.ends_with("character_list_bg.ab")).unwrap() + game.files.len();
    let bundle = game.loc(Place::Resource(Source::Catalog(i)), "character_list_bg.ab");
    let classes = game.children(&bundle, &settings).unwrap();
    let sprites = classes.iter().find(|c| c.name.starts_with("Sprite (213)")).unwrap();
    let objects = game.children(&sprites.loc, &settings).unwrap();
    assert!(objects.len() > 300);
    let content = game.load(&objects[0].loc, &settings, &Task::silent()).unwrap();
    assert!(matches!(content.body, Body::Image(_)), "{}", content.info);
    assert!(!content.bytes.is_empty());
}
