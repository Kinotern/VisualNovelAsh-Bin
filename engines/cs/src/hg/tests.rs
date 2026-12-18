//! HG-2 / HG-3 图片编解码、帧替换与目录导入导出单元测试。

use super::*;
use crate::fsx;

fn pattern(w: u32, h: u32, seed: u32, opaque: bool) -> Vec<u8> {
    (0..w * h * 4).map(|i| if opaque && i % 4 == 3 { 255 } else { (i.wrapping_mul(2_654_435_761).wrapping_add(seed) >> 13) as u8 }).collect()
}

pub(crate) fn synth(version: Version, sizes: &[(u32, u32)]) -> (Vec<u8>, Vec<Vec<u8>>) {
    let mut img = Image { version, frames: Vec::new() };
    let mut pixels = Vec::new();
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let px = pattern(w, h, i as u32, false);
        let mut f = img.new_frame(i as u32 * 3, &px, w, h).unwrap();
        if !matches!(version, Version::Hg2(0x10)) {
            (f.offset_x, f.offset_y, f.canvas_width, f.canvas_height) = (2, 1, w + 5, h + 4);
        }
        if matches!(version, Version::Hg3(_) | Version::Hg2(0x25)) {
            (f.origin_x, f.origin_y) = (-3, 7);
        }
        img.frames.push(f);
        pixels.push(px);
    }
    (img.build().unwrap(), pixels)
}

#[test]
fn round_trip_all_versions() {
    for (v, sizes) in [
        (Version::Hg3(0x300), &[(19u32, 11u32), (64, 40), (1, 1)][..]),
        (Version::Hg2(0x10), &[(33, 7)][..]),
        (Version::Hg2(0x20), &[(5, 9), (40, 3)][..]),
        (Version::Hg2(0x25), &[(8, 8), (13, 2)][..]),
    ] {
        let (bytes, pixels) = synth(v, sizes);
        assert!(is_hg(&bytes));
        let img = Image::parse(&bytes).unwrap();
        assert_eq!(img.frames.len(), sizes.len());
        for (i, px) in pixels.iter().enumerate() {
            assert_eq!(&img.decode(i).unwrap(), px, "{v:?} 帧 {i}");
        }
        assert_eq!(img.build().unwrap(), bytes);
        if v != Version::Hg2(0x10) {
            assert_eq!((img.frames[0].offset_x, img.frames[0].canvas_width), (2, sizes[0].0 + 5));
        }
    }
}

#[test]
fn replace_keeps_other_frames_and_tags() {
    let (bytes, pixels) = synth(Version::Hg3(0x300), &[(10, 6), (20, 12), (7, 3)]);
    let mut img = Image::parse(&bytes).unwrap();
    // 给中间帧加一个未知标签和名字 NUL 后带字节的标签，验证原样保留。
    if let Body::Hg3(tags) = &mut img.frames[1].body {
        tags.push(Tag { raw_name: *b"ats0001\0", data: vec![1; 20], extra: vec![9, 9] });
        tags.push(Tag { raw_name: *b"cpt\0abcd", data: vec![5; 4], extra: Vec::new() });
    }
    let bytes = img.build().unwrap();
    let mut img = Image::parse(&bytes).unwrap();
    assert_eq!(img.frames[1].tags()[3].raw_name, *b"ats0001\0");
    assert_eq!(img.frames[1].tags()[4].name(), "cpt");
    let new = pattern(25, 9, 77, true);
    img.replace(1, &new, 25, 9).unwrap();
    let out = img.build().unwrap();
    let back = Image::parse(&out).unwrap();
    assert_eq!(back.decode(1).unwrap(), new);
    assert_eq!(back.decode(0).unwrap(), pixels[0]);
    assert_eq!(back.decode(2).unwrap(), pixels[2]);
    assert_eq!(back.frames[1].tags()[3..], img.frames[1].tags()[3..]);
    assert_eq!((back.frames[1].width, back.frames[1].canvas_width), (25, 25 + 2));
    assert_eq!(back.frames[0], Image::parse(&bytes).unwrap().frames[0]);

    // inspect 报告应解析 ats0001 热区为 GuideKind::Hitbox、保留非零原点 GuideKind::Origin、列出 3 帧与告警。
    let rep = back.inspect();
    assert!(rep.guides.iter().any(|g| g.kind == GuideKind::Hitbox && g.left == 0x0101_0101 && g.width == 0x0101_0101));
    assert!(rep.guides.iter().any(|g| g.kind == GuideKind::Origin && g.left == -3 && g.top == 7));
    assert!(rep.sections.iter().any(|s| s.id == "frames" && s.rows.len() == 3));
    assert!(!rep.warnings.is_empty());
}

#[test]
fn small_plane_padding() {
    // 引擎给小图的平面至少 1024 字节：19×11×4 = 836 < 1024。
    let (bytes, pixels) = synth(Version::Hg3(0x300), &[(19, 11)]);
    let img = Image::parse(&bytes).unwrap();
    let Body::Hg3(tags) = &img.frames[0].body else { panic!() };
    let s = tags.iter().find_map(Tag::slice).unwrap().unwrap();
    let cmd = codec::inflate(s.streams.cmd, s.streams.cmd_size).unwrap();
    assert_eq!(codec_bits(&cmd), 1024);
    assert_eq!(img.decode(0).unwrap(), pixels[0]);
}

/// 命令流开头声明的输出长度。
fn codec_bits(cmd: &[u8]) -> usize {
    let mut pos = 1;
    let bit = |p: usize| (cmd[p / 8] >> (p % 8)) & 1;
    let mut k = 0;
    while bit(pos) == 0 {
        k += 1;
        pos += 1;
    }
    pos += 1;
    let mut v = 1;
    for _ in 0..k {
        v = v << 1 | bit(pos) as usize;
        pos += 1;
    }
    v
}

#[test]
fn export_import_dir() {
    let dir = std::env::temp_dir().join(format!("vnab_cs_hg_test_{}", std::process::id()));
    let (bytes, pixels) = synth(Version::Hg3(0x300), &[(10, 6), (20, 12), (7, 3)]);
    let img = Image::parse(&bytes).unwrap();
    export_dir(&img, "x.hg3", &dir).unwrap();
    assert_eq!(import_dir(&bytes, "x.hg3", &dir).unwrap(), bytes);

    // 改帧表：第 2 帧移到最前并改 ID，删第 1 帧，新增一帧；改第 0 帧的 PNG。
    let sub = dir.join("x.hg3");
    let edited = pattern(10, 6, 5, false);
    fsx::write(&sub.join(png_name(0, 0)), &png_encode(&edited, 10, 6).unwrap()).unwrap();
    let added = pattern(17, 19, 9, false);
    fsx::write(&sub.join("new.png"), &png_encode(&added, 17, 19).unwrap()).unwrap();
    let text = std::fs::read_to_string(sub.join("frames.toml")).unwrap();
    let blocks: Vec<&str> = text.split("\n[[frame]]\n").collect();
    let new_block = "png = \"new.png\"\nid = 42\noffset = [1, 2]\ncanvas = [30, 30]\norigin = [0, 0]\ntransparent = true\n";
    let text = format!("{}\n[[frame]]\n{}\n[[frame]]\n{new_block}\n[[frame]]\n{}", blocks[0], blocks[3].replace("id = 6", "id = 99"), blocks[1]);
    fsx::write(&sub.join("frames.toml"), text.as_bytes()).unwrap();
    let out = Image::parse(&import_dir(&bytes, "x.hg3", &dir).unwrap()).unwrap();
    assert_eq!(out.frames.iter().map(|f| f.id).collect::<Vec<_>>(), [99, 42, 0]);
    assert_eq!(out.decode(0).unwrap(), pixels[2]);
    assert_eq!(out.decode(1).unwrap(), added);
    assert_eq!(out.decode(2).unwrap(), edited);
    assert_eq!((out.frames[1].offset_x, out.frames[1].canvas_height), (1, 30));

    // 单帧：只有 PNG。
    let (one, _) = synth(Version::Hg3(0x300), &[(4, 4)]);
    export_dir(&Image::parse(&one).unwrap(), "one.hg3", &dir).unwrap();
    assert_eq!(import_dir(&one, "one.hg3", &dir).unwrap(), one);

    // 对不上的报错，不当成没改：多出来的 PNG、缺 frames.toml、多帧图旁边放了单张 PNG、单帧缺 PNG、坏 PNG。
    fsx::write(&sub.join("stray.png"), &png_encode(&added, 17, 19).unwrap()).unwrap();
    assert!(import_dir(&bytes, "x.hg3", &dir).is_err());
    std::fs::remove_file(sub.join("stray.png")).unwrap();
    assert!(import_dir(&bytes, "x.hg3", &dir).is_ok());
    fsx::write(&dir.join("x.hg3.png"), &png_encode(&added, 17, 19).unwrap()).unwrap();
    assert!(import_dir(&bytes, "x.hg3", &dir).is_err());
    std::fs::remove_file(dir.join("x.hg3.png")).unwrap();
    std::fs::remove_file(sub.join("frames.toml")).unwrap();
    assert!(import_dir(&bytes, "x.hg3", &dir).is_err());
    fsx::write(&dir.join("one.hg3.png"), b"not a png").unwrap();
    assert!(import_dir(&one, "one.hg3", &dir).is_err());
    std::fs::remove_file(dir.join("one.hg3.png")).unwrap();
    assert!(import_dir(&one, "one.hg3", &dir).is_err());
    let _ = std::fs::remove_dir_all(&dir);
}

/// 单帧 HG 的 .meta.toml 自由编辑、transparent 显式控制、canvas >= offset + size 校验，以及通过 frames.toml 目录扩成多帧。
#[test]
fn single_frame_meta_and_folder_upgrade() {
    let dir = std::env::temp_dir().join(format!("vnab_cs_hg_single_meta_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (one, _) = synth(Version::Hg3(0x300), &[(4, 4)]);
    let img = Image::parse(&one).unwrap();
    export_dir(&img, "one.hg3", &dir).unwrap();
    assert!(dir.join("one.hg3.png").is_file());
    assert!(dir.join("one.hg3.meta.toml").is_file());
    assert_eq!(import_dir(&one, "one.hg3", &dir).unwrap(), one);

    // 用全不透明像素 + 显式 transparent = false + 新坐标/画布/原点/ID。
    let opaque_px = pattern(6, 5, 11, true);
    fsx::write(&dir.join("one.hg3.png"), &png_encode(&opaque_px, 6, 5).unwrap()).unwrap();
    fsx::write(
        &dir.join("one.hg3.meta.toml"),
        b"format = \"HG-3\"\nversion = 0x300\nid = 7\noffset = [3, 4]\ncanvas = [20, 15]\norigin = [-1, 2]\ntransparent = false\n",
    )
    .unwrap();
    let edited = Image::parse(&import_dir(&one, "one.hg3", &dir).unwrap()).unwrap();
    let f = &edited.frames[0];
    assert_eq!(
        (f.id, f.width, f.height, f.offset_x, f.offset_y, f.canvas_width, f.canvas_height, f.origin_x, f.origin_y, f.transparent),
        (7, 6, 5, 3, 4, 20, 15, -1, 2, false)
    );

    // 含半透明像素时，即使 meta.toml 写了 transparent = false 也强制 transparent = true。
    let alpha_px = pattern(6, 5, 12, false);
    fsx::write(&dir.join("one.hg3.png"), &png_encode(&alpha_px, 6, 5).unwrap()).unwrap();
    let forced = Image::parse(&import_dir(&one, "one.hg3", &dir).unwrap()).unwrap();
    assert!(forced.frames[0].transparent);

    // canvas < offset + size 时报错。
    fsx::write(&dir.join("one.hg3.meta.toml"), b"offset = [10, 10]\ncanvas = [12, 12]\n").unwrap();
    assert!(import_dir(&one, "one.hg3", &dir).is_err());

    // 将单帧 HG 通过 one.hg3\frames.toml 扩成两帧。
    let sub = dir.join("one.hg3");
    export_frames(&img, "one.hg3", &sub).unwrap();
    let extra_px = pattern(5, 3, 99, true);
    fsx::write(&sub.join("extra.png"), &png_encode(&extra_px, 5, 3).unwrap()).unwrap();
    let mut toml_text = std::fs::read_to_string(sub.join("frames.toml")).unwrap();
    toml_text.push_str("\n[[frame]]\npng = \"extra.png\"\nid = 12\noffset = [1, 1]\ncanvas = [10, 10]\norigin = [0, 0]\ntransparent = false\n");
    fsx::write(&sub.join("frames.toml"), toml_text.as_bytes()).unwrap();
    let multi = Image::parse(&import_dir(&one, "one.hg3", &dir).unwrap()).unwrap();
    assert_eq!(multi.frames.len(), 2);
    assert_eq!((multi.frames[1].id, multi.frames[1].transparent), (12, false));
    assert_eq!(multi.decode(1).unwrap(), extra_px);

    let _ = std::fs::remove_dir_all(&dir);
}

/// 不认识的像素标签：解不开、也不能换（不悄悄删掉）；标签名不是 ASCII 报错。
#[test]
fn unknown_pixel_tags_are_errors() {
    let (bytes, _) = synth(Version::Hg3(0x300), &[(4, 4)]);
    let at = bytes.windows(8).position(|w| w == b"img0000\0").unwrap();
    let mut webp = bytes.clone();
    webp[at..at + 8].copy_from_slice(b"img_wbp\0");
    let mut img = Image::parse(&webp).unwrap();
    assert!(img.decode(0).is_err());
    assert!(img.replace(0, &pattern(4, 4, 1, false), 4, 4).is_err());
    let mut bad = bytes.clone();
    bad[at] = 0xFF;
    assert!(Image::parse(&bad).is_err());
}

/// 仅读前 128 字节即可解析 HG-2 / HG-3 首帧 stdinfo，与完整 Image::parse 一致；截断过短时返回 Ok(None)。
#[test]
fn read_stdinfo_prefix_matches_full_parse() {
    for (v, sizes) in [
        (Version::Hg3(0x300), &[(19u32, 11u32), (64, 40)][..]),
        (Version::Hg2(0x10), &[(33, 7)][..]),
        (Version::Hg2(0x20), &[(5, 9)][..]),
        (Version::Hg2(0x25), &[(8, 8)][..]),
    ] {
        let (bytes, _) = synth(v, sizes);
        let full = Image::parse(&bytes).unwrap();
        let f0 = &full.frames[0];
        let head = &bytes[..bytes.len().min(128)];
        let info = read_stdinfo(head).unwrap().unwrap();
        assert_eq!(
            (
                info.width,
                info.height,
                info.bpp,
                info.offset_x,
                info.offset_y,
                info.canvas_width,
                info.canvas_height,
                info.origin_x,
                info.origin_y,
                info.transparent
            ),
            (f0.width, f0.height, f0.bpp, f0.offset_x, f0.offset_y, f0.canvas_width, f0.canvas_height, f0.origin_x, f0.origin_y, f0.transparent),
            "{v:?}"
        );
        // 截断到只剩 20 字节时无法读完 stdinfo，应安全返回 Ok(None) 以触发回退。
        assert_eq!(read_stdinfo(&bytes[..20]).unwrap(), None, "{v:?}");
    }
}

/// 样本全量：游戏 image.int 的全部成员（逐个从映射里读，不一次全载入）加游戏目录的 boot.hg3，
/// 另加 `VNAB_CS_HG_EXTRA` 里分号分隔的散文件。
#[test]
#[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
fn sample_hg_bulk() {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    enum Src {
        Member(usize),
        File(std::path::PathBuf),
    }
    let (map, arc) = crate::samples::open("image.int");
    let mut files: Vec<Src> = (0..arc.entries.len()).map(Src::Member).collect();
    // 游戏目录里的散图（如 boot.hg3；样本目录里不一定存在）。
    let boot = crate::samples::dir().join("boot.hg3");
    if boot.is_file() {
        files.push(Src::File(boot));
    }
    files.extend(std::env::var("VNAB_CS_HG_EXTRA").unwrap_or_default().split(';').filter(|s| !s.is_empty()).map(|s| Src::File(s.into())));
    let reencode = std::env::var("VNAB_CS_HG_REENCODE").is_ok();
    let (n_files, n_frames, n_px, n_re, skipped) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    let t = std::time::Instant::now();
    let fails: Vec<String> = files
        .par_iter()
        .filter_map(|src| {
            let (name, bytes) = match src {
                Src::Member(i) => (format!("image.int/{}", arc.entries[*i].name), arc.read(&map, *i).unwrap()),
                Src::File(p) => (p.display().to_string(), std::fs::read(p).unwrap()),
            };
            if !is_hg(&bytes) {
                skipped.fetch_add(1, Relaxed);
                return None;
            }
            let run = || -> Result<()> {
                let img = Image::parse(&bytes)?;
                ensure!(img.build()? == bytes, "build 不相同");
                for (i, f) in img.frames.iter().enumerate() {
                    let px = img.decode(i)?;
                    ensure!(px.len() == (f.width * f.height * 4) as usize);
                    n_px.fetch_add((f.width * f.height) as usize, Relaxed);
                    if reencode {
                        let mut f2 = f.clone();
                        f2.replace(&px, f.width, f.height)?;
                        ensure!(f2.decode()? == px, "帧 {i} 重编码后像素不同");
                        n_re.fetch_add(1, Relaxed);
                    }
                }
                n_frames.fetch_add(img.frames.len(), Relaxed);
                n_files.fetch_add(1, Relaxed);
                Ok(())
            };
            run().err().map(|e| format!("{name}: {e:#}"))
        })
        .collect();
    eprintln!(
        "文件 {} · 帧 {} · 像素 {} · 重编码帧 {} · 跳过 {} · 失败 {} · {:.1?}",
        n_files.load(Relaxed),
        n_frames.load(Relaxed),
        n_px.load(Relaxed),
        n_re.load(Relaxed),
        skipped.load(Relaxed),
        fails.len(),
        t.elapsed()
    );
    for f in fails.iter().take(20) {
        eprintln!("{f}");
    }
    assert!(fails.is_empty());
}

/// 用 PNG 目录走一遍导出 → 原样导入 → 改像素导入。
/// `VNAB_CS_HG_DIR_FILES` 分号分隔的散文件（默认游戏的 boot.hg3 和 image.int 里的几个成员），
/// 输出到 `VNAB_CS_HG_OUT`（默认系统临时目录下）。
#[test]
#[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
fn sample_hg_dir_round_trip() {
    // 默认写到唯一的临时目录，测试结束删掉。
    let tmp = crate::samples::temp_dir("hg-dir");
    let out = std::env::var_os("VNAB_CS_HG_OUT").map_or_else(|| tmp.0.clone(), std::path::PathBuf::from);
    let samples: Vec<(String, Vec<u8>)> = match std::env::var("VNAB_CS_HG_DIR_FILES") {
        Ok(list) => list
            .split(';')
            .filter(|s| !s.is_empty())
            .map(|p| {
                let p = std::path::Path::new(p);
                (p.file_name().unwrap().to_str().unwrap().to_owned(), std::fs::read(p).unwrap())
            })
            .collect(),
        Err(_) => {
            let mut v = Vec::new();
            if let Ok(b) = std::fs::read(crate::samples::dir().join("boot.hg3")) {
                v.push(("boot.hg3".to_owned(), b));
            }
            for n in ["gg_noise.hg3", "ca01L_001.hg3", "bg01a_111.hg3"] {
                v.push((n.to_owned(), crate::samples::member("image.int", n)));
            }
            v
        }
    };
    for (name, bytes) in &samples {
        let (name, bytes) = (name.as_str(), bytes.as_slice());
        let img = Image::parse(bytes).unwrap();
        export_dir(&img, name, &out).unwrap();
        assert_eq!(import_dir(bytes, name, &out).unwrap(), bytes, "{name} 原样导入");
        // 改中间帧（单帧就是唯一一帧）的左上角像素后再导入。
        let i = img.frames.len() / 2;
        let f = &img.frames[i];
        let mut px = img.decode(i).unwrap();
        for (k, b) in px.iter_mut().take(4 * f.width as usize).enumerate() {
            *b = (k * 31) as u8;
        }
        let png = png_encode(&px, f.width, f.height).unwrap();
        let path = if img.frames.len() == 1 { out.join(format!("{name}.png")) } else { out.join(name).join(png_name(i, f.id)) };
        fsx::write(&path, &png).unwrap();
        let edited = Image::parse(&import_dir(bytes, name, &out).unwrap()).unwrap();
        assert_eq!(edited.decode(i).unwrap(), px, "{name} 改后像素");
        for (j, (a, b)) in edited.frames.iter().zip(&img.frames).enumerate() {
            if j != i {
                assert_eq!(a, b, "{name} 帧 {j} 未改");
            } else {
                assert_eq!(a.tags().iter().filter(|t| !t.is_image()).collect::<Vec<_>>().len(), b.tags().iter().filter(|t| !t.is_image()).count());
            }
        }
        eprintln!("{name}: {} 帧 ok", img.frames.len());
    }
}

#[test]
#[ignore = "requires VNAB_CS_HG_FILE; decode every frame without exporting game images"]
fn sample_file_all_frames() {
    let path = std::env::var_os("VNAB_CS_HG_FILE").expect("VNAB_CS_HG_FILE");
    let bytes = std::fs::read(path).unwrap();
    let image = Image::parse(&bytes).unwrap();
    assert!(!image.frames.is_empty());
    for (i, frame) in image.frames.iter().enumerate() {
        let pixels = image.decode(i).unwrap();
        assert_eq!(pixels.len(), frame.width as usize * frame.height as usize * 4);
    }
    println!("HG_ALL_FRAMES {} frames passed", image.frames.len());
}

#[test]
fn terminal_hg3_link_may_point_exactly_to_eof_and_round_trips() {
    let (mut bytes, pixels) = synth(Version::Hg3(0x300), &[(9, 5), (7, 3)]);
    let first_size = u32::from_le_bytes(bytes[12..16].try_into().unwrap()) as usize;
    let last = 12 + first_size;
    let length = (bytes.len() - last) as u32;
    bytes[last..last + 4].copy_from_slice(&length.to_le_bytes());
    let image = Image::parse(&bytes).unwrap();
    assert_eq!(image.frames.len(), 2);
    assert_eq!(image.decode(0).unwrap(), pixels[0]);
    assert_eq!(image.decode(1).unwrap(), pixels[1]);
    assert_eq!(image.build().unwrap(), bytes);
    bytes[last..last + 4].copy_from_slice(&(length + 1).to_le_bytes());
    assert!(Image::parse(&bytes).is_err());
}
