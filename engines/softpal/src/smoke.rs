//! Optional real-game checks: VNAB_SOFTPAL_SMOKE points to koikake.

use std::path::PathBuf;

use vnab_core::Task;
use vnab_core::browse::{Body, Loc};
use vnab_core::engine::{Engine, Gallery, Game};

fn root() -> Option<PathBuf> {
    std::env::var_os("VNAB_SOFTPAL_SMOKE").map(PathBuf::from)
}

#[test]
fn indexes_every_koikake_archive_and_gallery_image() {
    let Some(root) = root() else { return };
    assert!(crate::engine::SoftpalEngine.layout_evidence(&root).expect("layout evidence").is_some());
    let identified = vnab_core::engine::identify(&root, &Task::silent()).expect("identify game").expect("recognized game");
    assert_eq!(identified.engine.id(), "softpal");
    let game = crate::game::SoftpalGame::open(&root).expect("open koikake");
    assert_eq!(game.archive_count(), 26);
    assert_eq!(game.member_count(), 20_505);
    for pack in &game.packs {
        let items = game.children(&Loc::Path(pack.path.clone()), &Default::default()).expect("list PAC");
        assert_eq!(items.len(), pack.data.entries().len(), "{}", pack.label);
    }
    let gallery = crate::gallery::SoftpalGallery::build(&game);
    let images: usize = gallery.index().into_iter().flat_map(|g| g.items).map(|item| gallery.variants(&item.key).len()).sum();
    assert_eq!(images, 4_083);
    let mut deltas = 0;
    for pack in &game.packs {
        for (i, entry) in pack.data.entries().iter().enumerate() {
            if !entry.name.to_ascii_lowercase().ends_with(".pgd") {
                continue;
            }
            if let Some(base) = crate::pgd::base_name(pack.data.payload(i).expect("PGD payload")).expect("PGD header") {
                deltas += 1;
                let key = base.to_ascii_lowercase();
                assert!(
                    pack.names.contains_key(&key) || game.packs.iter().any(|p| p.names.contains_key(&key)),
                    "{}/{} references missing {base}",
                    pack.label,
                    entry.name
                );
            }
        }
    }
    assert_eq!(deltas, 326);
}

#[test]
fn previews_ge_pgd_and_pgd3_from_real_pacs() {
    let Some(root) = root() else { return };
    let game = crate::game::SoftpalGame::open(&root).expect("open koikake");
    for (pack, name, size) in [
        ("bk.pac", "BK000D.PGD", (1920, 1080)),
        ("face.pac", "FA01A_A010.PGD", (458, 384)),
        ("st.pac", "ST01A_A010.PGD", (1660, 3072)),
        ("etc.pac", "BACK_AYANE01.PGD", (1920, 3072)),
        ("ev.pac", "EV001A01.PGD", (1920, 1080)),
        ("mask.pac", "MASK00.BMP", (1920, 1080)),
        ("etc.pac", "ETC_MASK00.TGA", (1280, 720)),
    ] {
        let frame = game.render(pack, name).unwrap_or_else(|e| panic!("{pack}/{name}: {e:#}"));
        assert_eq!((frame.width, frame.height), size, "{pack}/{name}");
        assert!(frame.pixels.as_chunks::<4>().0.iter().any(|p| p[3] > 0 && (p[0] | p[1] | p[2]) > 0));
    }
    let pack = game.packs.iter().find(|p| p.label == "ev.pac").expect("ev PAC");
    let index = pack.names["ev001a01.pgd"];
    let item =
        game.children(&Loc::Path(pack.path.clone()), &Default::default()).expect("list ev").into_iter().find(|i| i.name == "EV001A01.PGD").expect("delta item");
    let content = game.load(&item.loc, &Default::default(), &Task::silent()).expect("preview PGD3");
    assert!(matches!(content.body, Body::Image(_)));
    assert_eq!(content.bytes.as_slice(), pack.data.payload(index).expect("raw PGD3"));
    let base = game.render("ev.pac", "EV001A03.PGD").expect("baseline");
    let composed = game.render("ev.pac", "EV001A01.PGD").expect("difference image");
    let raw = pack.data.payload(index).expect("PGD3 bytes");
    let x = u16::from_le_bytes([raw[4], raw[5]]) as u32;
    let y = u16::from_le_bytes([raw[6], raw[7]]) as u32;
    let w = u16::from_le_bytes([raw[8], raw[9]]) as u32;
    let h = u16::from_le_bytes([raw[10], raw[11]]) as u32;
    let mut changed = 0;
    for (i, (a, b)) in composed.pixels.as_chunks::<4>().0.iter().zip(base.pixels.as_chunks::<4>().0).enumerate() {
        if a == b {
            continue;
        }
        let (px, py) = (i as u32 % base.width, i as u32 / base.width);
        assert!((x..x + w).contains(&px) && (y..y + h).contains(&py), "PGD3 changed pixels outside its rectangle");
        changed += 1;
    }
    assert!(changed > 100);
    if let Some(path) = std::env::var_os("VNAB_SOFTPAL_PNG_OUTPUT") {
        let frame = game.render("ev.pac", "EV001A01.PGD").expect("render preview output");
        let file = std::fs::File::create(path).expect("create preview PNG");
        let mut png = png::Encoder::new(file, frame.width, frame.height);
        png.set_color(png::ColorType::Rgba);
        png.set_depth(png::BitDepth::Eight);
        png.write_header().expect("PNG header").write_image_data(&frame.pixels).expect("PNG pixels");
    }
}

#[test]
fn previews_pac_audio_video_and_csv() {
    let Some(root) = root() else { return };
    let game = crate::game::SoftpalGame::open(&root).expect("open koikake");
    for (archive, member, kind) in
        [("se.pac", "SE01_A001A.OGG", "audio"), ("em.pac", "EMLA013.MPG", "video"), ("update.pac", "CGBASE.CSV", "text"), ("data.pac", "SCRIPT.SRC", "info")]
    {
        let pack = game.packs.iter().find(|p| p.label == archive).expect("PAC");
        let item = game.children(&Loc::Path(pack.path.clone()), &Default::default()).expect("list").into_iter().find(|i| i.name == member).expect("member");
        let content = game.load(&item.loc, &Default::default(), &Task::silent()).expect("preview member");
        assert!(
            matches!((kind, content.body), ("audio", Body::Audio(_)) | ("video", Body::Video(_)) | ("text", Body::Text { .. }) | ("info", Body::Info(_))),
            "{archive}/{member}"
        );
    }
}

#[test]
fn audit_every_pgd_when_requested() {
    let (Some(root), Some(_)) = (root(), std::env::var_os("VNAB_SOFTPAL_FULL_AUDIT")) else { return };
    let game = crate::game::SoftpalGame::open(&root).expect("open koikake");
    let started = std::time::Instant::now();
    let mut checked = 0;
    let mut failed = Vec::new();
    for pack in &game.packs {
        for (i, entry) in pack.data.entries().iter().enumerate() {
            if !entry.name.to_ascii_lowercase().ends_with(".pgd") {
                continue;
            }
            match game.render_member(pack, i) {
                Ok(frame) if frame.width > 0 && frame.height > 0 => checked += 1,
                other => failed.push(format!("{}/{}: {other:?}", pack.label, entry.name)),
            }
        }
    }
    println!("decoded {checked} PGD in {:.1}s; failures={}", started.elapsed().as_secs_f64(), failed.len());
    assert!(failed.is_empty(), "{}", failed.into_iter().take(20).collect::<Vec<_>>().join("\n"));
    assert_eq!(checked, 4_083);
}

#[test]
fn mix_and_ani_round_trip_real_corpus() {
    let Some(root) = root() else { return };
    let game = crate::game::SoftpalGame::open(&root).expect("open koikake");
    let mut mix = 0;
    let mut ani = 0;
    for pack in &game.packs {
        for (i, entry) in pack.data.entries().iter().enumerate() {
            let original = pack.data.payload(i).expect("payload");
            if entry.name.to_ascii_lowercase().ends_with(".mix") {
                let text = crate::script::mix_text(original).unwrap_or_else(|e| panic!("{}/{}: {e:#}", pack.label, entry.name));
                assert_eq!(crate::script::mix_bytes(&text, original.len() / 64).unwrap(), original, "{}/{}", pack.label, entry.name);
                mix += 1;
            } else if entry.name.to_ascii_lowercase().ends_with(".ani") {
                let text = crate::script::ani_text(original).unwrap_or_else(|e| panic!("{}/{}: {e:#}", pack.label, entry.name));
                assert_eq!(crate::script::ani_bytes(&text, original.len()).unwrap(), original, "{}/{}", pack.label, entry.name);
                ani += 1;
            }
        }
    }
    assert_eq!((mix, ani), (86, 258));
    let data = game.packs.iter().find(|p| p.label == "data.pac").unwrap();
    let scroll = data.data.payload(data.data.index_of("ANI_BK_SCROLL003U.ANI").unwrap()).unwrap();
    let readable = crate::script::ani_text(scroll).unwrap();
    assert!(readable.contains("MOVE_3D x=0 y=-600 z=0 duration_ms=30000"));
    assert!(readable.contains("WAIT duration_ms=30000"));
    for archive in ["data.pac", "update.pac"] {
        let pack = game.packs.iter().find(|p| p.label == archive).unwrap();
        let index = pack.data.entries().iter().position(|e| e.name.to_ascii_lowercase().ends_with(".mix")).unwrap();
        let same = pack.data.replace_member(index, pack.data.payload(index).unwrap()).unwrap();
        assert!(same == std::fs::read(&pack.path).unwrap(), "{archive} changed during a no-op repack");
        let mut altered = pack.data.payload(index).unwrap().to_vec();
        altered[0] = b'X';
        let modified = pack.data.replace_member(index, &altered).unwrap();
        assert_eq!(modified.len(), same.len());
        assert_eq!(modified[pack.data.entries()[index].offset as usize], b'X');
    }
}

#[test]
fn gui_edits_repack_to_workplace_without_changing_source() {
    let Some(root) = root() else { return };
    let temp = std::env::temp_dir().join(format!("vnab-softpal-edit-{}", std::process::id()));
    std::fs::create_dir_all(&temp).unwrap();
    let source = temp.join("data.pac");
    std::fs::copy(root.join("data.pac"), &source).unwrap();
    let original = std::fs::read(&source).unwrap();
    let game = crate::game::SoftpalGame::open(&temp).unwrap();
    let pack = &game.packs[0];
    for (name, from, to) in [
        ("VOMIX_A_01A.MIX", "vo98_005", "vo98_007"),
        ("ANI_BK_SCALE_DOWN.ANI", "duration_ms=20000", "duration_ms=20001"),
        ("FILE.DAT", "ADVERTISEMENT", "ADVERTISEMENT2"),
        ("TEXT.DAT", "disable key 0x%X", "disable key 0x%X [test]"),
    ] {
        let index = pack.data.index_of(name).unwrap();
        let item = game.children(&Loc::Path(pack.path.clone()), &Default::default()).unwrap().into_iter().find(|item| item.name == name).unwrap();
        let content = game.load(&item.loc, &Default::default(), &Task::silent()).unwrap();
        assert!(matches!(content.body, Body::Text { .. }));
        let edit = content.edit.expect("editable preview");
        let shown = if name.ends_with(".MIX") {
            crate::script::mix_text(pack.data.payload(index).unwrap()).unwrap()
        } else if name.ends_with(".ANI") {
            crate::script::ani_text(pack.data.payload(index).unwrap()).unwrap()
        } else {
            crate::dat::preview(name, pack.data.payload(index).unwrap()).unwrap().0
        };
        let changed = shown.replacen(from, to, 1);
        assert_ne!(shown, changed);
        game.rebuild(&edit, &changed, &Default::default(), &Task::silent()).unwrap();
        assert_eq!(std::fs::read_to_string(edit.saved).unwrap(), changed);
    }
    let result = crate::pac::Archive::open(&temp.join("workplace/archive/out/data.pac")).unwrap();
    assert_eq!(crate::script::mix_text(result.payload(result.index_of("VOMIX_A_01A.MIX").unwrap()).unwrap()).unwrap().lines().next(), Some("vo98_007"));
    assert!(crate::script::ani_text(result.payload(result.index_of("ANI_BK_SCALE_DOWN.ANI").unwrap()).unwrap()).unwrap().contains("duration_ms=20001"));
    for (name, expected) in [("FILE.DAT", "ADVERTISEMENT2"), ("TEXT.DAT", "disable key 0x%X [test]")] {
        assert!(crate::dat::preview(name, result.payload(result.index_of(name).unwrap()).unwrap()).unwrap().0.contains(expected));
    }
    assert_eq!(std::fs::read(&source).unwrap(), original);
    drop(result);
    drop(game);
    std::fs::remove_dir_all(temp).unwrap();
}

#[test]
fn every_dat_has_a_typed_preview_and_editable_tables_round_trip() {
    let Some(root) = root() else { return };
    let game = crate::game::SoftpalGame::open(&root).expect("open koikake");
    let mut total = 0;
    let mut editable = 0;
    for pack in &game.packs {
        for (i, entry) in pack.data.entries().iter().enumerate() {
            if !entry.name.to_ascii_lowercase().ends_with(".dat") {
                continue;
            }
            let raw = pack.data.payload(i).expect("DAT payload");
            let (text, can_edit) = crate::dat::preview(&entry.name, raw).unwrap_or_else(|e| panic!("{}/{}: {e:#}", pack.label, entry.name));
            assert!(!text.is_empty());
            let item = game.children(&Loc::Path(pack.path.clone()), &Default::default()).unwrap().into_iter().find(|item| item.name == entry.name).unwrap();
            let content = game.load(&item.loc, &Default::default(), &Task::silent()).unwrap();
            assert!(matches!(content.body, Body::Text { .. }), "{}/{} DAT preview is not text", pack.label, entry.name);
            assert_eq!(content.edit.is_some(), can_edit, "{}/{} DAT edit status differs", pack.label, entry.name);
            if can_edit {
                let rebuilt = crate::dat::rebuild(&entry.name, &text, raw).unwrap_or_else(|e| panic!("{}/{}: {e:#}", pack.label, entry.name));
                assert!(rebuilt == raw, "{}/{} DAT round trip differs", pack.label, entry.name);
                editable += 1;
            }
            total += 1;
        }
    }
    assert_eq!((total, editable), (15, 14));
}
