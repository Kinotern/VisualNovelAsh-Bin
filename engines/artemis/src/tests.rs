use crate::archive::{Archive, sha1};
use std::{
    io::{Read, Seek, SeekFrom},
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use vnab_core::Task;
static NEXT: AtomicU64 = AtomicU64::new(0);
#[test]
#[ignore = "requires VNAB_ARTEMIS_GAME; read-only composition audit"]
fn local_compositions() -> anyhow::Result<()> {
    use vnab_core::engine::Gallery;
    let root = PathBuf::from(std::env::var_os("VNAB_ARTEMIS_GAME").ok_or_else(|| anyhow::anyhow!("set VNAB_ARTEMIS_GAME"))?);
    let task = Task::silent();
    let lib = crate::gallery::Library::open(&root, &task)?;
    let names: Vec<_> = lib.catalog.names().filter(|n| n.ends_with(".ipt")).map(str::to_owned).collect();
    let mut passed = 0;
    let mut failed = Vec::new();
    for name in names {
        let bytes = lib.catalog.read(&name, &task)?;
        if !crate::ipt::is_image(&bytes) {
            continue;
        }
        match lib.catalog.render(&name, &task).and_then(|fs| {
            for f in fs {
                f.check()?;
            }
            Ok(())
        }) {
            Ok(()) => passed += 1,
            Err(e) => {
                println!("FAIL {name}: {e:#}");
                failed.push(name);
            }
        }
    }
    println!("IPT passed={passed} failed={}", failed.len());
    for group in lib.index() {
        println!("GROUP {:?} {} {}", group.shelf, group.name, group.items.len());
    }
    assert!(failed.is_empty());
    Ok(())
}
#[test]
#[ignore = "requires VNAB_ARTEMIS_GAME; read-only model audit"]
fn local_models() -> anyhow::Result<()> {
    use vnab_core::engine::Gallery;
    let root = PathBuf::from(std::env::var_os("VNAB_ARTEMIS_GAME").ok_or_else(|| anyhow::anyhow!("set VNAB_ARTEMIS_GAME"))?);
    let task = Task::silent();
    let lib = crate::gallery::Library::open(&root, &task)?;
    let mut models: Vec<_> = lib.catalog.names().filter(|n| n.ends_with(".psb")).map(str::to_owned).collect();
    models.sort();
    let mut model_count = 0;
    let mut failed = Vec::new();
    let mut thumbs_passed = 0;
    fn blend_modes(v: &vnab_psb::psb::Value, out: &mut std::collections::BTreeSet<i64>) {
        use vnab_psb::psb::Value;
        match v {
            Value::Dict(entries) => {
                if let Some(Value::Int(bm, _)) = v.get("bm") {
                    out.insert(*bm);
                }
                for (_, child) in entries {
                    blend_modes(child, out);
                }
            }
            Value::List(entries) => {
                for child in entries {
                    blend_modes(child, out);
                }
            }
            _ => {}
        }
    }
    let mut all_modes = std::collections::BTreeSet::new();
    let thumb_limit = std::env::var("VNAB_ARTEMIS_THUMB_LIMIT").ok().and_then(|s| s.parse::<usize>().ok()).unwrap_or(3).min(models.len());
    for name in models {
        let p = lib.package(&name, &task)?;
        blend_modes(&p.psb.root, &mut all_modes);
        assert!(!p.model.plays().is_empty(), "{name}");
        model_count += 1;
        println!("MODEL {model_count} {name} plays={}", p.model.plays().len());
        if model_count <= thumb_limit {
            let thumb = match lib.thumb(&name, "0", 256).and_then(|f| f.ok_or_else(|| anyhow::anyhow!("empty thumb"))) {
                Ok(thumb) => thumb,
                Err(e) => {
                    println!("THUMB FAIL {name}: {e:#}");
                    failed.push(name.clone());
                    continue;
                }
            };
            thumb.check()?;
            thumbs_passed += 1;
            if let Some(dir) = std::env::var_os("VNAB_ARTEMIS_AUDIT_OUT") {
                let rgba = image::RgbaImage::from_raw(thumb.width, thumb.height, thumb.pixels).ok_or_else(|| anyhow::anyhow!("bad image"))?;
                vnab_core::fsx::write_atomic_with(&PathBuf::from(dir).join(format!("model-{model_count}.png")), |f| {
                    image::DynamicImage::ImageRgba8(rgba).write_to(f, image::ImageFormat::Png)?;
                    Ok(())
                })?;
            }
        }
    }
    for group in lib.index() {
        println!("GROUP {:?} {} {}", group.shelf, group.name, group.items.len());
    }
    println!("BLEND MODES {all_modes:x?}");
    println!(
        "models={model_count} backgrounds={} thumbs_requested={thumb_limit} thumbs_passed={thumbs_passed} thumb_failures={}",
        lib.backgrounds().len(),
        failed.len()
    );
    assert!(failed.is_empty(), "failed thumbnails: {failed:?}");
    Ok(())
}
struct Fixture(PathBuf);
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}
fn pack(encrypted: bool, name: &str, data: &[u8]) -> anyhow::Result<Fixture> {
    let mut index = Vec::new();
    index.extend(1u32.to_le_bytes());
    index.extend((name.len() as u32).to_le_bytes());
    index.extend(name.as_bytes());
    index.extend(0u32.to_le_bytes());
    let index_size = 4 + 16 + name.len() + 16;
    index.extend(((index_size + 7) as u32).to_le_bytes());
    index.extend((data.len() as u32).to_le_bytes());
    index.extend([0x42; 16]);
    let mut bytes = Vec::new();
    bytes.extend(if encrypted { b"pf8" } else { b"pf6" });
    bytes.extend((index_size as u32).to_le_bytes());
    bytes.extend(&index);
    let key = if encrypted { sha1(&index) } else { [0; 20] };
    bytes.extend(data.iter().enumerate().map(|(i, b)| b ^ key[i % 20]));
    let path = std::env::temp_dir().join(format!("vnab-artemis-{}-{}.pfs", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, bytes)?;
    Ok(Fixture(path))
}
#[test]
fn sha1_standard_vectors() {
    let hex = |b: &[u8]| sha1(b).iter().map(|v| format!("{v:02x}")).collect::<String>();
    assert_eq!(hex(b""), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
    assert_eq!(hex(b"abc"), "a9993e364706816aba3e25717850c26c9cd0d89d");
    assert_eq!(hex(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq"), "84983e441c3bd26ebaae4aa1f95129e5e54670f1");
}
#[test]
fn streaming_and_seek_reset_xor_phase() -> anyhow::Result<()> {
    let data: Vec<_> = (0..255u8).collect();
    for encrypted in [false, true] {
        let f = pack(encrypted, "image\\表情.png", &data)?;
        let p = Archive::open(&f.0, &Task::silent())?;
        assert_eq!(p.entries[0].name, "image/表情.png");
        assert_eq!(p.read(0, &Task::silent())?, data);
        let mut stream = p.stream(0)?;
        for pos in [0, 1, 19, 20, 21, 111, 230] {
            stream.seek(SeekFrom::Start(pos))?;
            let mut part = [0; 23];
            stream.read_exact(&mut part)?;
            assert_eq!(part.as_slice(), &data[pos as usize..pos as usize + 23]);
        }
        assert!(stream.seek(SeekFrom::Start(256)).is_err());
        stream.seek(SeekFrom::End(-1))?;
        let mut last = [0; 2];
        assert_eq!(stream.read(&mut last)?, 1);
        assert_eq!(stream.read(&mut last)?, 0);
    }
    Ok(())
}
#[test]
fn malformed_and_unsafe_names_fail() -> anyhow::Result<()> {
    for name in ["../escape", "C:/escape", "/root", "a//b", "a\0b"] {
        let f = pack(true, name, b"hi")?;
        assert!(Archive::open(&f.0, &Task::silent()).is_err());
    }
    let f = pack(false, "a", b"abc")?;
    let mut bytes = std::fs::read(&f.0)?;
    bytes[11..15].copy_from_slice(&u32::MAX.to_le_bytes());
    std::fs::write(&f.0, &bytes)?;
    assert!(Archive::open(&f.0, &Task::silent()).is_err());
    Ok(())
}
#[test]
#[ignore = "local read-only compatibility check; set VNAB_ARTEMIS_GAME"]
fn local_archives() -> anyhow::Result<()> {
    vnab_media::link();
    let root = PathBuf::from(std::env::var_os("VNAB_ARTEMIS_GAME").ok_or_else(|| anyhow::anyhow!("set VNAB_ARTEMIS_GAME"))?);
    let task = Task::silent();
    let mut packs = 0;
    let mut total = 0;
    let mut signatures = 0;
    for file in std::fs::read_dir(root)? {
        let path = file?.path();
        if !crate::archive::probe(&path) {
            continue;
        }
        let p = Archive::open(&path, &task)?;
        packs += 1;
        total += p.entries.len();
        let mut samples = std::collections::HashSet::new();
        for (i, e) in p.entries.iter().enumerate() {
            let ext = crate::game::extension(&e.name);
            if ext == "asb" {
                let lines = crate::asb::lines(&p.read(i, &task)?)?;
                println!("ASB {} records={}", e.name, lines.len());
            }
            let b = p.prefix(i, 64)?;
            match ext.as_str() {
                "png" => {
                    assert!(b.starts_with(b"\x89PNG\r\n\x1a\n"), "{}", e.name);
                    signatures += 1;
                }
                "jpg" => {
                    assert!(b.starts_with(b"\xff\xd8"), "{}", e.name);
                    signatures += 1;
                }
                "ogg" | "ogv" => {
                    assert!(b.starts_with(b"OggS"), "{}", e.name);
                    signatures += 1;
                }
                "psb" => {
                    assert!(b.starts_with(b"PSB\0") || b.starts_with(b"mdf\0"), "{}", e.name);
                    signatures += 1;
                }
                _ => {}
            }
            if samples.insert(ext.clone()) {
                if matches!(ext.as_str(), "png" | "jpg") {
                    crate::game::frame(&p.read(i, &task)?)?;
                }
                if ext == "ogg" {
                    vnab_core::media::decode_audio(&p.read(i, &task)?)?;
                }
                if matches!(ext.as_str(), "ast" | "lua" | "tbl" | "ipt") {
                    std::str::from_utf8(&p.read(i, &task)?)?;
                }
                if ext == "psb" {
                    let bytes = p.read(i, &task)?;
                    println!("PSB {}: {:?}", e.name, vnab_psb::psb::Psb::parse(&bytes).map(|_| ()));
                }
            }
        }
        println!("{}: {} members", path.display(), p.entries.len());
    }
    println!("packs={packs} members={total} verified_signatures={signatures}");
    assert!(packs > 0);
    Ok(())
}

#[test]
fn browser_opens_nested_text_and_exports_plaintext() -> anyhow::Result<()> {
    use vnab_core::{
        browse::{Body, EngineSettings, Loc},
        engine::Game,
    };
    let text = b"astver=2.0\nast={}\n";
    let fixture = pack(true, "script/main.ast", text)?;
    let browser = crate::game::Browser::new(&fixture.0);
    let settings = EngineSettings::default();
    let task = Task::silent();
    let dirs = browser.children(&Loc::Path(fixture.0.clone()), &settings)?;
    assert_eq!(dirs.len(), 1);
    assert_eq!(dirs[0].name, "script");
    let files = browser.children(&dirs[0].loc, &settings)?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].name, "main.ast");
    let content = browser.load(&files[0].loc, &settings, &task)?;
    assert_eq!(content.bytes.as_slice(), text);
    assert!(matches!(content.body, Body::Text { .. }));
    let output = Fixture(fixture.0.with_extension("export.ast"));
    browser.export_item(&files[0].loc, vnab_core::browse::action_id::EXPORT_RAW, &output.0, &settings, &task)?;
    assert_eq!(std::fs::read(&output.0)?, text);
    Ok(())
}

#[test]
#[ignore = "requires VNAB_ARTEMIS_GAME and workspace media DLL; no device playback"]
fn local_streaming_movies() -> anyhow::Result<()> {
    use vnab_media::video::{Decoder, Item};
    let root = PathBuf::from(std::env::var_os("VNAB_ARTEMIS_GAME").ok_or_else(|| anyhow::anyhow!("set VNAB_ARTEMIS_GAME"))?);
    let task = Task::silent();
    let catalog = crate::catalog::Catalog::open(&root, &task)?;
    let mut names: Vec<_> = catalog.names().filter(|n| n.ends_with(".ogv")).map(str::to_owned).collect();
    names.sort();
    assert!(!names.is_empty(), "no movie samples");
    let mut failures = Vec::new();
    for name in names {
        println!("MOVIE BEGIN {name}");
        let result = (|| -> anyhow::Result<()> {
            let member = catalog.resolve(&name)?;
            let mut decoder = Decoder::open(Box::new(member.stream()?), 48000, 2)?;
            let start = std::time::Instant::now();
            let mut frames = 0;
            let mut samples = 0;
            let mut last_video = -f64::INFINITY;
            for _ in 0..600 {
                let Some(item) = decoder.next_item().map_err(|e| anyhow::anyhow!("{name}: sequential decode: {e:#}"))? else { break };
                match item {
                    Item::Video { pts, width, height, rgba } => {
                        assert!(pts.is_finite() && pts >= last_video - 0.001, "nonmonotonic video: {name}");
                        assert!(width > 0 && height > 0);
                        assert_eq!(rgba.len(), width as usize * height as usize * 4);
                        last_video = pts;
                        frames += 1;
                    }
                    Item::Audio { pts, samples: pcm } => {
                        assert!(pts.is_finite() && pcm.iter().all(|s| s.is_finite()));
                        samples += pcm.len();
                    }
                }
                if frames >= 30 && (!decoder.info.has_audio || samples > 0) {
                    break;
                }
            }
            assert!(frames > 0 && (!decoder.info.has_audio || samples > 0), "empty video/audio: {name}");
            let target = if decoder.info.seconds > 0.0 { (decoder.info.seconds * 0.5).min(5.0) } else { 1.0 };
            println!("MOVIE SEEK {name} to {target:.2}");
            decoder.seek(target).map_err(|e| anyhow::anyhow!("{name}: seek: {e:#}"))?;
            let mut after_seek = false;
            for _ in 0..600 {
                match decoder.next_item().map_err(|e| anyhow::anyhow!("{name}: after-seek decode: {e:#}"))? {
                    Some(Item::Video { pts, .. }) => {
                        assert!(pts.is_finite());
                        after_seek = true;
                        break;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            assert!(after_seek, "seek produced no frame: {name}");
            println!(
                "MOVIE {name} {}x{} fps={} frames={frames} audio_samples={samples} seek={target:.2} elapsed={:?}",
                decoder.info.width,
                decoder.info.height,
                decoder.info.fps,
                start.elapsed()
            );
            Ok(())
        })();
        if let Err(e) = result {
            println!("MOVIE FAIL {name}: {e:#}");
            failures.push(name);
        }
    }
    anyhow::ensure!(failures.is_empty(), "movie failures: {failures:?}");
    Ok(())
}

#[path = "audit.rs"]
mod audit;
