//! 测试用的极小字体：5 个字形（.notdef 和 A、あ、吾、猫 各一个方块），表都在这里按规范逐字节写出来；
//! 再包成 WOFF、WOFF2（不变换 / glyf + hmtx 变换）核对解出来的一样。

use std::io::Write as _;

use super::*;

fn be16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_be_bytes());
}

fn bei16(v: &mut Vec<u8>, x: i16) {
    v.extend_from_slice(&x.to_be_bytes());
}

fn be32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}

/// 字形 g 的方块：(x0, 0) – (x0 + 500, 700)。
fn square(g: u16) -> [(i16, i16); 4] {
    let x0 = 50 + 10 * g.cast_signed();
    [(x0, 0), (x0, 700), (x0 + 500, 700), (x0 + 500, 0)]
}

const CHARS: [(u16, u16); 4] = [(0x41, 1), (0x3042, 2), (0x543E, 3), (0x732B, 4)];

fn glyf_loca() -> (Vec<u8>, Vec<u8>) {
    let mut glyf = Vec::new();
    let mut loca = Vec::new();
    for g in 0..5u16 {
        be16(&mut loca, u16::try_from(glyf.len() / 2).unwrap_or(0));
        let p = square(g);
        bei16(&mut glyf, 1);
        for v in [p[0].0, 0, p[2].0, 700] {
            bei16(&mut glyf, v);
        }
        be16(&mut glyf, 3);
        be16(&mut glyf, 0);
        glyf.extend_from_slice(&[1, 1, 1, 1]);
        let (mut px, mut py) = (0, 0);
        let mut ys = Vec::new();
        for (x, y) in p {
            bei16(&mut glyf, x - px);
            bei16(&mut ys, y - py);
            (px, py) = (x, y);
        }
        glyf.extend_from_slice(&ys);
    }
    be16(&mut loca, u16::try_from(glyf.len() / 2).unwrap_or(0));
    (glyf, loca)
}

fn head() -> Vec<u8> {
    let mut v = Vec::new();
    be32(&mut v, 0x0001_0000);
    be32(&mut v, 0x0001_8000);
    be32(&mut v, 0);
    be32(&mut v, 0x5F0F_3CF5);
    be16(&mut v, 0x000B);
    be16(&mut v, 1000);
    v.extend_from_slice(&3_786_912_000i64.to_be_bytes()); // 2024-01-01
    v.extend_from_slice(&3_786_912_000i64.to_be_bytes());
    for x in [50i16, 0, 590, 700] {
        bei16(&mut v, x);
    }
    be16(&mut v, 0);
    be16(&mut v, 8);
    bei16(&mut v, 2);
    bei16(&mut v, 0);
    bei16(&mut v, 0);
    v
}

fn hhea() -> Vec<u8> {
    let mut v = Vec::new();
    be32(&mut v, 0x0001_0000);
    for x in [880i16, -120, 0] {
        bei16(&mut v, x);
    }
    be16(&mut v, 700);
    for x in [50i16, 110, 590, 1, 0, 0, 0, 0, 0, 0, 0] {
        bei16(&mut v, x);
    }
    be16(&mut v, 5);
    v
}

fn maxp() -> Vec<u8> {
    let mut v = Vec::new();
    be32(&mut v, 0x0001_0000);
    for x in [5u16, 4, 1, 0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0] {
        be16(&mut v, x);
    }
    v
}

fn hmtx() -> Vec<u8> {
    let mut v = Vec::new();
    for g in 0..5u16 {
        be16(&mut v, 700);
        bei16(&mut v, square(g)[0].0);
    }
    v
}

/// cmap：一个 (3, 1) 格式 4 子表；`bad` 时把 A 映射到不存在的字形 9。
fn cmap(bad: bool) -> Vec<u8> {
    let mut segs: Vec<(u16, u16)> = CHARS.to_vec();
    if bad {
        segs[0].1 = 9;
    }
    segs.push((0xFFFF, 0));
    let n = u16::try_from(segs.len()).unwrap_or(0);
    let mut sub = Vec::new();
    be16(&mut sub, 4);
    be16(&mut sub, 16 + 8 * n);
    be16(&mut sub, 0);
    be16(&mut sub, 2 * n);
    let (range, sel, shift) = sfnt::search_fields(usize::from(n));
    be16(&mut sub, range / 8);
    be16(&mut sub, sel);
    be16(&mut sub, shift / 8);
    for (c, _) in &segs {
        be16(&mut sub, *c);
    }
    be16(&mut sub, 0);
    for (c, _) in &segs {
        be16(&mut sub, *c);
    }
    for (c, g) in &segs {
        be16(&mut sub, if *c == 0xFFFF { 1 } else { g.wrapping_sub(*c) });
    }
    for _ in &segs {
        be16(&mut sub, 0);
    }
    let mut v = Vec::new();
    be16(&mut v, 0);
    be16(&mut v, 1);
    be16(&mut v, 3);
    be16(&mut v, 1);
    be32(&mut v, 12);
    v.extend_from_slice(&sub);
    v
}

fn name() -> Vec<u8> {
    let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    let recs: Vec<(u16, u16, u16, u16, Vec<u8>)> = vec![
        (1, 0, 0, 1, b"Vnab Test".to_vec()),
        (3, 1, 0x0409, 0, utf16("Copyright test")),
        (3, 1, 0x0409, 1, utf16("Vnab Test")),
        (3, 1, 0x0409, 2, utf16("Regular")),
        (3, 1, 0x0409, 4, utf16("Vnab Test Regular")),
        (3, 1, 0x0409, 6, utf16("VnabTest-Regular")),
        (3, 1, 0x0409, 14, utf16("https://example.com/license")),
        (3, 1, 0x0411, 1, utf16("ブナブ テスト")),
    ];
    let mut v = Vec::new();
    be16(&mut v, 0);
    be16(&mut v, u16::try_from(recs.len()).unwrap_or(0));
    be16(&mut v, u16::try_from(6 + 12 * recs.len()).unwrap_or(0));
    let mut storage = Vec::new();
    for (p, e, l, id, s) in &recs {
        for x in [*p, *e, *l, *id, u16::try_from(s.len()).unwrap_or(0), u16::try_from(storage.len()).unwrap_or(0)] {
            be16(&mut v, x);
        }
        storage.extend_from_slice(s);
    }
    v.extend_from_slice(&storage);
    v
}

fn os2() -> Vec<u8> {
    let mut v = vec![0u8; 96];
    v[0..2].copy_from_slice(&4u16.to_be_bytes());
    v[4..6].copy_from_slice(&400u16.to_be_bytes());
    v[6..8].copy_from_slice(&5u16.to_be_bytes());
    v[8..10].copy_from_slice(&8u16.to_be_bytes());
    v[58..62].copy_from_slice(b"TEST");
    v[62..64].copy_from_slice(&0x0040u16.to_be_bytes());
    v[64..66].copy_from_slice(&0x41u16.to_be_bytes());
    v[66..68].copy_from_slice(&0x732Bu16.to_be_bytes());
    v[68..70].copy_from_slice(&880i16.to_be_bytes());
    v[70..72].copy_from_slice(&(-120i16).to_be_bytes());
    v[74..76].copy_from_slice(&880u16.to_be_bytes());
    v[76..78].copy_from_slice(&120u16.to_be_bytes());
    v
}

fn post() -> Vec<u8> {
    let mut v = vec![0u8; 32];
    v[0..4].copy_from_slice(&0x0003_0000u32.to_be_bytes());
    v
}

fn tables(bad_cmap: bool) -> Vec<([u8; 4], Vec<u8>)> {
    let (glyf, loca) = glyf_loca();
    vec![
        (*b"OS/2", os2()),
        (*b"cmap", cmap(bad_cmap)),
        (*b"glyf", glyf),
        (*b"head", head()),
        (*b"hhea", hhea()),
        (*b"hmtx", hmtx()),
        (*b"loca", loca),
        (*b"maxp", maxp()),
        (*b"name", name()),
        (*b"post", post()),
    ]
}

fn font_of(t: &[([u8; 4], Vec<u8>)]) -> Vec<u8> {
    let refs: Vec<([u8; 4], &[u8])> = t.iter().map(|(t, d)| (*t, d.as_slice())).collect();
    sfnt::write([0, 1, 0, 0], &refs)
}

/// 测试字体（TrueType）。
fn tiny() -> Vec<u8> {
    font_of(&tables(false))
}

fn check_tiny(f: &FontFile) {
    assert_eq!(f.faces.len(), 1);
    let face = &f.faces[0];
    assert_eq!(face.display_name(1).as_deref(), Some("Vnab Test"));
    assert_eq!(face.name(1).len(), 2, "英文、日文两种家族名");
    assert!(face.name(1).iter().any(|(s, l)| s == "ブナブ テスト" && l == &["ja-JP".to_owned()]));
    assert!(face.name(1).iter().any(|(s, l)| s == "Vnab Test" && l.contains(&"en".to_owned()) && l.contains(&"en-US".to_owned())));
    assert_eq!(face.display_name(14).as_deref(), Some("https://example.com/license"));
    assert_eq!(face.head.units_per_em, 1000);
    assert!((face.head.revision - 1.5).abs() < 1e-9);
    assert_eq!(date(face.head.created), "2024-01-01 00:00:00");
    assert_eq!((face.hhea.ascender, face.hhea.descender, face.hhea.line_gap), (880, -120, 0));
    let os2 = face.os2.as_ref().map(|o| (o.weight, o.width, o.fs_type, o.vendor));
    assert_eq!(os2, Some((400, 5, 8, *b"TEST")));
    assert_eq!(face.glyphs, 5);
    assert_eq!(face.outline, Outline::TrueType);
    assert_eq!(face.cmaps.len(), 1);
    assert_eq!((face.cmaps[0].platform, face.cmaps[0].encoding, face.cmaps[0].format, face.cmaps[0].count), (3, 1, 4, 4));
    assert_eq!(face.chars, vec![0x41, 0x3042, 0x543E, 0x732B]);
    assert!(face.tables.iter().all(|t| t.checksum == t.computed));
}

#[test]
fn reads_the_tiny_font() -> Result<()> {
    let b = tiny();
    assert_eq!(sniff(&b), Some(Container::Sfnt));
    let f = read(Arc::new(b))?;
    check_tiny(&f);
    assert_eq!(f.faces[0].whole_checksum, Some(true));
    assert_eq!(f.faces[0].tables.len(), 10);
    assert_eq!(f.suggested_ext(), "ttf");
    assert_eq!(f.sfnt_bytes()?, tiny());
    Ok(())
}

#[test]
fn name_format1_accepts_lang_tag_on_all_platforms() -> Result<()> {
    let utf16 = |s: &str| s.encode_utf16().flat_map(u16::to_be_bytes).collect::<Vec<u8>>();
    let tag_bytes = utf16("ja-Hira");
    let mac_str = b"Vnab Mac".to_vec();
    let win_str = utf16("Vnab Win");
    let recs: Vec<(u16, u16, u16, u16, Vec<u8>)> = vec![(1, 0, 0x8000, 1, mac_str), (3, 1, 0x8000, 1, win_str)];
    let storage_off = 6 + 12 * recs.len() + 2 + 4;
    let mut n = Vec::new();
    be16(&mut n, 1); // 格式 1（format 1）
    be16(&mut n, u16::try_from(recs.len()).unwrap_or(0));
    be16(&mut n, u16::try_from(storage_off).unwrap_or(0));
    let mut storage = Vec::new();
    for (p, e, l, id, s) in &recs {
        for x in [*p, *e, *l, *id, u16::try_from(s.len()).unwrap_or(0), u16::try_from(storage.len()).unwrap_or(0)] {
            be16(&mut n, x);
        }
        storage.extend_from_slice(s);
    }
    be16(&mut n, 1); // 语言标签数 langTagCount
    be16(&mut n, u16::try_from(tag_bytes.len()).unwrap_or(0));
    be16(&mut n, u16::try_from(storage.len()).unwrap_or(0));
    storage.extend_from_slice(&tag_bytes);
    n.extend_from_slice(&storage);

    let mut t = tables(false);
    if let Some((_, tbl)) = t.iter_mut().find(|(tag, _)| tag == b"name") {
        *tbl = n;
    }
    let f = read(Arc::new(font_of(&t)))?;
    let names = &f.faces[0].names;
    assert_eq!(names.len(), 2);
    assert_eq!(names[0].lang, "ja-Hira");
    assert_eq!(names[0].value.as_deref(), Some("Vnab Mac"));
    assert_eq!(names[1].lang, "ja-Hira");
    assert_eq!(names[1].value.as_deref(), Some("Vnab Win"));
    Ok(())
}

/// 构造只含单个格式 12 或 13 子表的 cmap 表。
fn cmap_groups(fmt: u16, groups: &[(u32, u32, u32)]) -> Vec<u8> {
    let mut sub = Vec::new();
    be16(&mut sub, fmt);
    be16(&mut sub, 0);
    be32(&mut sub, u32::try_from(16 + 12 * groups.len()).unwrap_or(0));
    be32(&mut sub, 0);
    be32(&mut sub, u32::try_from(groups.len()).unwrap_or(0));
    for &(s, e, g) in groups {
        be32(&mut sub, s);
        be32(&mut sub, e);
        be32(&mut sub, g);
    }
    let mut v = Vec::new();
    be16(&mut v, 0);
    be16(&mut v, 1);
    be16(&mut v, 3);
    be16(&mut v, 10);
    be32(&mut v, 12);
    v.extend_from_slice(&sub);
    v
}

#[test]
fn cmap_format12_and_13_validate_and_skip_zero() -> Result<()> {
    // 合法格式 12：含 gid == 0 的区间首项与非零区间。
    let mut t = tables(false);
    if let Some((_, c)) = t.iter_mut().find(|(tag, _)| tag == b"cmap") {
        *c = cmap_groups(12, &[(0x40, 0x42, 0), (0x1_F600, 0x1_F601, 3)]);
    }
    let f = read(Arc::new(font_of(&t)))?;
    assert_eq!(f.faces[0].cmaps[0].format, 12);
    assert_eq!(f.faces[0].cmaps[0].count, 4);
    assert_eq!(f.faces[0].chars, vec![0x41, 0x42, 0x1_F600, 0x1_F601]);

    // 合法格式 13：gid == 0 整段跳过，非零正常统计。
    let mut t13 = tables(false);
    if let Some((_, c)) = t13.iter_mut().find(|(tag, _)| tag == b"cmap") {
        *c = cmap_groups(13, &[(0x0000, 0x0FFF, 0), (0x41, 0x43, 2)]);
    }
    let f13 = read(Arc::new(font_of(&t13)))?;
    assert_eq!(f13.faces[0].cmaps[0].format, 13);
    assert_eq!(f13.faces[0].cmaps[0].count, 3);
    assert_eq!(f13.faces[0].chars, vec![0x41, 0x42, 0x43]);

    // 畸形 42.9 亿码位分组必须立刻报错而非 OOM。
    for fmt in [12u16, 13u16] {
        let mut bad = tables(false);
        if let Some((_, c)) = bad.iter_mut().find(|(tag, _)| tag == b"cmap") {
            *c = cmap_groups(fmt, &[(0, u32::MAX, 1)]);
        }
        assert!(read(Arc::new(font_of(&bad))).is_err());

        // start > end 也必须报错。
        let mut rev = tables(false);
        if let Some((_, c)) = rev.iter_mut().find(|(tag, _)| tag == b"cmap") {
            *c = cmap_groups(fmt, &[(0x50, 0x40, 1)]);
        }
        assert!(read(Arc::new(font_of(&rev))).is_err());

        // 映射超出字形总数（5）必须报错。
        let mut oob = tables(false);
        if let Some((_, c)) = oob.iter_mut().find(|(tag, _)| tag == b"cmap") {
            let group = if fmt == 12 { (0x41, 0x45, 3) } else { (0x41, 0x45, 5) };
            *c = cmap_groups(fmt, &[group]);
        }
        assert!(read(Arc::new(font_of(&oob))).is_err());
    }
    Ok(())
}

#[test]
fn woff_and_woff2_reject_bombs_and_malformed_transforms() {
    // WOFF 压缩炸弹：zlib 实际解压出 64 字节但表头声称只有 16 字节。
    let bomb_z = zlib(&[0u8; 64]);
    let start = 44 + 20;
    let total = (start + bomb_z.len()).next_multiple_of(4);
    let mut w = Vec::new();
    w.extend_from_slice(b"wOFF");
    be32(&mut w, 0x0001_0000);
    be32(&mut w, u32::try_from(total).unwrap_or(0));
    be16(&mut w, 1);
    be16(&mut w, 0);
    be32(&mut w, 44);
    be16(&mut w, 1);
    be16(&mut w, 0);
    for _ in 0..5 {
        be32(&mut w, 0);
    }
    w.extend_from_slice(b"name");
    be32(&mut w, u32::try_from(start).unwrap_or(0));
    be32(&mut w, u32::try_from(bomb_z.len()).unwrap_or(0));
    be32(&mut w, 16); // 小于实际 64 字节，且 > comp 触发 zlib 解压分支
    be32(&mut w, 0);
    w.extend_from_slice(&bomb_z);
    w.resize(total, 0);
    assert!(woff::decode(&w).is_err());

    // WOFF2 解压炸弹：Brotli 数据超出表目录声称长度。
    let mut dir = Vec::new();
    dir.push(super::woff2::tests_known(b"name"));
    base128(&mut dir, 4);
    let comp = brotli_stored(&[0u8; 32]);
    let padded = (48 + dir.len() + comp.len()).next_multiple_of(4);
    let mut w2 = Vec::new();
    w2.extend_from_slice(b"wOF2");
    be32(&mut w2, 0x0001_0000);
    be32(&mut w2, u32::try_from(padded).unwrap_or(0));
    be16(&mut w2, 1);
    be16(&mut w2, 0);
    be32(&mut w2, 32);
    be32(&mut w2, u32::try_from(comp.len()).unwrap_or(0));
    be16(&mut w2, 1);
    be16(&mut w2, 0);
    for _ in 0..5 {
        be32(&mut w2, 0);
    }
    w2.extend_from_slice(&dir);
    w2.extend_from_slice(&comp);
    w2.resize(padded, 0);
    assert!(woff2::decode(&w2).is_err());

    // WOFF2 集合里第二个字体只变换了 glyf 没变换 loca：按 FontEntry 校验报错。
    let mut dir = Vec::new();
    // 0：glyf（已变换），1：loca（已变换），2：glyf（未变换，version 3）
    dir.push(super::woff2::tests_known(b"glyf"));
    base128(&mut dir, 10);
    base128(&mut dir, 0);
    dir.push(super::woff2::tests_known(b"loca"));
    base128(&mut dir, 10);
    base128(&mut dir, 0);
    dir.push(super::woff2::tests_known(b"glyf") | (3 << 6));
    base128(&mut dir, 0);
    // TTC 目录：版本 1.0，共 2 个字体；字体 0 使用 [0, 1]（正常），字体 1 使用 [2, 1]（变换版本不匹配）
    let mut col = Vec::new();
    be32(&mut col, 0x0001_0000);
    col.push(2); // 2 个字体
    col.push(2);
    be32(&mut col, 0x0001_0000);
    col.extend_from_slice(&[0, 1]);
    col.push(2);
    be32(&mut col, 0x0001_0000);
    col.extend_from_slice(&[2, 1]);
    let comp = brotli_stored(&[]);
    let padded = (48 + dir.len() + col.len() + comp.len()).next_multiple_of(4);
    let mut ttc2 = Vec::new();
    ttc2.extend_from_slice(b"wOF2");
    ttc2.extend_from_slice(b"ttcf");
    be32(&mut ttc2, u32::try_from(padded).unwrap_or(0));
    be16(&mut ttc2, 3);
    be16(&mut ttc2, 0);
    be32(&mut ttc2, 64);
    be32(&mut ttc2, u32::try_from(comp.len()).unwrap_or(0));
    be16(&mut ttc2, 1);
    be16(&mut ttc2, 0);
    for _ in 0..5 {
        be32(&mut ttc2, 0);
    }
    ttc2.extend_from_slice(&dir);
    ttc2.extend_from_slice(&col);
    ttc2.extend_from_slice(&comp);
    ttc2.resize(padded, 0);
    assert!(woff2::decode(&ttc2).is_err());
}

#[test]
fn missing_glyphs_are_listed() -> Result<()> {
    let f = read(Arc::new(tiny()))?;
    let face = &f.faces[0];
    assert!(face.has('吾') && face.has('猫') && face.has('A'));
    assert!(!face.has('辈') && !face.has('是'));
    assert_eq!(face.missing("吾辈是猫，\n吾辈"), vec!['辈', '是', '，']);
    assert!(face.missing("A吾猫あ").is_empty());
    let cov = coverage(&face.chars);
    let block = |i: Option<usize>| i.map(|i| BLOCKS[i].3);
    assert_eq!(
        cov.iter().map(|(i, n)| (block(*i), *n)).collect::<Vec<_>>(),
        vec![(Some("Basic Latin"), 1), (Some("Hiragana"), 1), (Some("CJK Unified Ideographs"), 2)]
    );
    Ok(())
}

#[test]
fn broken_fonts_are_errors() {
    let b = tiny();
    // 截断：表目录还在，表越界。
    assert!(read(Arc::new(b[..b.len() - 40].to_vec())).is_err());
    // cmap 映射到不存在的字形。
    assert!(read(Arc::new(font_of(&tables(true)))).is_err());
    // head 的 magicNumber 不对。
    let mut t = tables(false);
    if let Some((_, h)) = t.iter_mut().find(|(t, _)| t == b"head") {
        h[12] = 0;
    }
    assert!(read(Arc::new(font_of(&t))).is_err());
    // 读不了的表（OS/2 只有 10 字节）。
    let mut t = tables(false);
    if let Some((_, o)) = t.iter_mut().find(|(t, _)| t == b"OS/2") {
        o.truncate(10);
    }
    assert!(read(Arc::new(font_of(&t))).is_err());
}

#[test]
fn sniff_needs_the_whole_header() {
    assert_eq!(sniff(b"true story, this is a text file"), None);
    assert_eq!(sniff(b"OTTO"), None);
    assert_eq!(sniff(b"wOFF\0\0\0\0\0\0\0\x10"), None);
    assert_eq!(sniff(b"PK\x03\x04"), None);
}

#[test]
fn display_font_has_only_the_given_family() -> Result<()> {
    let f = read(Arc::new(tiny()))?;
    let d = f.faces[0].display_font(&f.data, "vnab 0123456789abcdef");
    let back = read(Arc::new(d))?;
    let face = &back.faces[0];
    assert_eq!(face.display_name(1).as_deref(), Some("vnab 0123456789abcdef"));
    assert_eq!(face.name(1).len(), 1);
    assert_eq!(face.chars, f.faces[0].chars);
    assert_eq!(face.whole_checksum, Some(true));
    Ok(())
}

#[test]
fn collection_has_each_face() -> Result<()> {
    // 两个字体共用除 name 外的表。
    let t = tables(false);
    let mut t2 = t.clone();
    if let Some((_, n)) = t2.iter_mut().find(|(t, _)| t == b"name") {
        *n = name_table("Second");
    }
    let one = font_of(&t);
    let two = font_of(&t2);
    let mut ttc = Vec::new();
    ttc.extend_from_slice(b"ttcf");
    be32(&mut ttc, 0x0001_0000);
    be32(&mut ttc, 2);
    be32(&mut ttc, 20);
    be32(&mut ttc, 0);
    let at2 = 20 + one.len();
    ttc.extend_from_slice(&relocate(&one, 20));
    let pos = 16;
    ttc[pos..pos + 4].copy_from_slice(&u32::try_from(at2).unwrap_or(0).to_be_bytes());
    ttc.extend_from_slice(&relocate(&two, at2));
    assert_eq!(sniff(&ttc), Some(Container::Collection));
    let f = read(Arc::new(ttc))?;
    assert_eq!(f.faces.len(), 2);
    assert_eq!(f.faces[1].display_name(1).as_deref(), Some("Second"));
    assert_eq!(f.faces[0].whole_checksum, None);
    assert_eq!(f.suggested_ext(), "ttc");
    assert_eq!(sniff(&f.sfnt_bytes()?), Some(Container::Collection));
    Ok(())
}

/// sfnt 放到 `base` 处：表的偏移加上 `base`。
fn relocate(font: &[u8], base: usize) -> Vec<u8> {
    let mut v = font.to_vec();
    let n = usize::from(u16::from_be_bytes([v[4], v[5]]));
    for i in 0..n {
        let at = 12 + 16 * i + 8;
        let off = u32::from_be_bytes([v[at], v[at + 1], v[at + 2], v[at + 3]]) + u32::try_from(base).unwrap_or(0);
        v[at..at + 4].copy_from_slice(&off.to_be_bytes());
    }
    v
}

fn zlib(d: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    let _ = e.write_all(d);
    e.finish().unwrap_or_default()
}

#[test]
fn woff_decodes_to_the_same_font() -> Result<()> {
    let t = tables(false);
    let sfnt_size = tiny().len();
    let n = t.len();
    let mut dir = Vec::new();
    let mut data = Vec::new();
    let start = 44 + 20 * n;
    for (tag, d) in &t {
        let z = zlib(d);
        let stored = if z.len() < d.len() { z } else { d.clone() };
        dir.extend_from_slice(tag);
        be32(&mut dir, u32::try_from(start + data.len()).unwrap_or(0));
        be32(&mut dir, u32::try_from(stored.len()).unwrap_or(0));
        be32(&mut dir, u32::try_from(d.len()).unwrap_or(0));
        be32(&mut dir, if tag == b"head" { sfnt::head_checksum(d) } else { sfnt::checksum(d) });
        data.extend_from_slice(&stored);
        data.resize(data.len().next_multiple_of(4), 0);
    }
    let total = start + data.len();
    let mut w = Vec::new();
    w.extend_from_slice(b"wOFF");
    be32(&mut w, 0x0001_0000);
    be32(&mut w, u32::try_from(total).unwrap_or(0));
    be16(&mut w, u16::try_from(n).unwrap_or(0));
    be16(&mut w, 0);
    be32(&mut w, u32::try_from(sfnt_size).unwrap_or(0));
    be16(&mut w, 1);
    be16(&mut w, 0);
    for _ in 0..5 {
        be32(&mut w, 0);
    }
    w.extend_from_slice(&dir);
    w.extend_from_slice(&data);
    assert_eq!(sniff(&w), Some(Container::Woff));
    let f = read(Arc::new(w.clone()))?;
    check_tiny(&f);
    assert!(matches!(f.wrapper, Some(Wrapper::Woff(_))));
    assert_eq!(f.suggested_ext(), "ttf");
    assert_eq!(sniff(&f.sfnt_bytes()?), Some(Container::Sfnt));
    // 表的校验和不对：报错。
    let mut bad = w;
    let sum_at = 44 + 16;
    bad[sum_at] ^= 1;
    assert!(read(Arc::new(bad)).is_err());
    Ok(())
}

/// Brotli 流：只用不压缩的元块（RFC 7932 9.2），够测试用。
fn brotli_stored(d: &[u8]) -> Vec<u8> {
    struct Bits {
        out: Vec<u8>,
        bit: usize,
    }
    impl Bits {
        fn put(&mut self, v: u32, n: usize) {
            for i in 0..n {
                if self.bit.is_multiple_of(8) {
                    self.out.push(0);
                }
                if v >> i & 1 != 0 {
                    let last = self.out.len() - 1;
                    self.out[last] |= 1 << (self.bit % 8);
                }
                self.bit += 1;
            }
        }
        fn align(&mut self) {
            self.bit = self.bit.next_multiple_of(8);
        }
    }
    let mut b = Bits { out: Vec::new(), bit: 0 };
    b.put(0, 1); // 窗口大小 WBITS = 16
    for chunk in d.chunks(1 << 16) {
        b.put(0, 1); // 非末尾块（ISLAST = 0）
        b.put(0, 2); // 块长半字节数 MNIBBLES = 4
        b.put(u32::try_from(chunk.len() - 1).unwrap_or(0), 16);
        b.put(1, 1); // 未压缩元块（ISUNCOMPRESSED = 1）
        b.align();
        b.out.extend_from_slice(chunk);
        b.bit = b.out.len() * 8;
    }
    b.put(1, 1); // 末尾块（ISLAST = 1）
    b.put(1, 1); // 空末尾块（ISLASTEMPTY = 1）
    b.out
}

fn base128(v: &mut Vec<u8>, x: u32) {
    let mut parts = vec![(x & 0x7F) as u8];
    let mut x = x >> 7;
    while x > 0 {
        parts.push((x & 0x7F) as u8 | 0x80);
        x >>= 7;
    }
    v.extend(parts.iter().rev());
}

/// 规范 5.2 的 glyf 变换（只有简单字形，坐标一律用 4 字节的三元组）。
fn transform_glyf() -> Vec<u8> {
    let (mut nc, mut np, mut fl, mut gs) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for g in 0..5u16 {
        bei16(&mut nc, 1);
        np.push(4);
        let (mut px, mut py) = (0i16, 0i16);
        for (x, y) in square(g) {
            let (dx, dy) = (x - px, y - py);
            (px, py) = (x, y);
            fl.push(124 + u8::from(dx >= 0) + 2 * u8::from(dy >= 0));
            be16(&mut gs, dx.unsigned_abs());
            be16(&mut gs, dy.unsigned_abs());
        }
        gs.push(0); // 指令长度 instructionLength
    }
    let bbox = vec![0u8; 4]; // 位图：都按点算包围盒
    let mut v = Vec::new();
    be16(&mut v, 0);
    be16(&mut v, 0);
    be16(&mut v, 5);
    be16(&mut v, 0);
    for s in [&nc, &np, &fl, &gs, &Vec::new(), &bbox, &Vec::new()] {
        be32(&mut v, u32::try_from(s.len()).unwrap_or(0));
    }
    for s in [nc, np, fl, gs, Vec::new(), bbox] {
        v.extend_from_slice(&s);
    }
    v
}

fn woff2_of(transformed: bool) -> Vec<u8> {
    let t = tables(false);
    let mut dir = Vec::new();
    let mut stream = Vec::new();
    for (tag, d) in &t {
        let idx = super::woff2::tests_known(tag);
        let (version, data): (u8, Vec<u8>) = match (tag, transformed) {
            (b"glyf", true) => (0, transform_glyf()),
            (b"loca", true) => (0, Vec::new()),
            (b"hmtx", true) => {
                let mut h = vec![3u8];
                for _ in 0..5 {
                    be16(&mut h, 700);
                }
                (1, h)
            }
            (b"glyf" | b"loca", false) => (3, d.clone()),
            _ => (0, d.clone()),
        };
        dir.push(idx | (version << 6));
        base128(&mut dir, u32::try_from(d.len()).unwrap_or(0));
        let has_len = if tag == b"glyf" || tag == b"loca" { version == 0 } else { version != 0 };
        if has_len {
            base128(&mut dir, u32::try_from(data.len()).unwrap_or(0));
        }
        stream.extend_from_slice(&data);
    }
    let comp = brotli_stored(&stream);
    let total = 48 + dir.len() + comp.len();
    let padded = total.next_multiple_of(4);
    let mut w = Vec::new();
    w.extend_from_slice(b"wOF2");
    be32(&mut w, 0x0001_0000);
    be32(&mut w, u32::try_from(padded).unwrap_or(0));
    be16(&mut w, u16::try_from(t.len()).unwrap_or(0));
    be16(&mut w, 0);
    be32(&mut w, u32::try_from(tiny().len()).unwrap_or(0));
    be32(&mut w, u32::try_from(comp.len()).unwrap_or(0));
    be16(&mut w, 1);
    be16(&mut w, 0);
    for _ in 0..5 {
        be32(&mut w, 0);
    }
    w.extend_from_slice(&dir);
    w.extend_from_slice(&comp);
    w.resize(padded, 0);
    w
}

#[test]
fn woff2_decodes_to_the_same_font() -> Result<()> {
    for transformed in [false, true] {
        let w = woff2_of(transformed);
        assert_eq!(sniff(&w), Some(Container::Woff2));
        let f = read(Arc::new(w))?;
        check_tiny(&f);
        assert!(matches!(f.wrapper, Some(Wrapper::Woff2(_))));
        // 重建出的字形轮廓、度量和原来的一样（glyf 的字节可以不同：坐标的写法有长短两种）。
        assert_eq!(glyphs(&f.data)?, glyphs(&tiny())?, "transformed={transformed}");
        let got = f.faces[0].dir.find(b"hmtx").map(|r| r.data(&f.data).to_vec());
        assert_eq!(got, Some(hmtx()));
        assert_eq!(f.suggested_ext(), "ttf");
        let sfnt = f.sfnt_bytes()?;
        assert_eq!(sniff(&sfnt), Some(Container::Sfnt));
        assert_eq!(glyphs(&sfnt)?, glyphs(&tiny())?);
    }
    Ok(())
}

/// 每个字形的包围盒、轮廓、前进宽度、左侧距。
/// 一个字形：包围盒、轮廓、前进宽度、左侧距。
type Glyph = (Option<ttf_parser::Rect>, Vec<String>, Option<u16>, Option<i16>);

fn glyphs(data: &[u8]) -> Result<Vec<Glyph>> {
    let f = ttf_parser::Face::parse(data, 0).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok((0..f.number_of_glyphs())
        .map(|g| {
            let id = ttf_parser::GlyphId(g);
            let mut o = Path::default();
            let b = f.outline_glyph(id, &mut o);
            (b, o.0, f.glyph_hor_advance(id), f.glyph_hor_side_bearing(id))
        })
        .collect())
}

#[derive(Default)]
struct Path(Vec<String>);

impl ttf_parser::OutlineBuilder for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.0.push(format!("M{x},{y}"));
    }
    fn line_to(&mut self, x: f32, y: f32) {
        self.0.push(format!("L{x},{y}"));
    }
    fn quad_to(&mut self, a: f32, b: f32, x: f32, y: f32) {
        self.0.push(format!("Q{a},{b},{x},{y}"));
    }
    fn curve_to(&mut self, a: f32, b: f32, c: f32, d: f32, x: f32, y: f32) {
        self.0.push(format!("C{a},{b},{c},{d},{x},{y}"));
    }
    fn close(&mut self) {
        self.0.push("Z".into());
    }
}

/// 真实的 WOFF / WOFF2（同一字体的两种包装）：解出来的字形轮廓逐个一样。
/// 运行示例：`VNAB_FONT_PAIRS=a.woff;a.woff2;b.woff;b.woff2 cargo test -p vnab-media font -- --ignored`
#[test]
#[ignore = "要本机的字体文件"]
fn real_woff_pairs_match() -> Result<()> {
    let list = std::env::var("VNAB_FONT_PAIRS").unwrap_or_default();
    let paths: Vec<&str> = list.split(';').filter(|s| !s.is_empty()).collect();
    for pair in paths.chunks(2) {
        let [a, b] = pair else { continue };
        let fa = read(Arc::new(std::fs::read(a)?))?;
        let fb = read(Arc::new(std::fs::read(b)?))?;
        assert_eq!(fa.faces[0].chars, fb.faces[0].chars, "{a}");
        assert_eq!(glyphs(&fa.data)?, glyphs(&fb.data)?, "{a}");
    }
    Ok(())
}

/// 一个目录里的全部字体都读得了（核对严格读取不会把正常的字体当坏的）。
/// 运行示例：`VNAB_FONT_DIR=C:\Windows\Fonts cargo test -p vnab-media font -- --ignored`
#[test]
#[ignore = "要本机的字体目录"]
fn font_dir_reads() -> Result<()> {
    let Ok(dir) = std::env::var("VNAB_FONT_DIR") else { return Ok(()) };
    let mut bad = Vec::new();
    let mut n = 0;
    for e in std::fs::read_dir(&dir)? {
        let p = e?.path();
        let b = std::fs::read(&p)?;
        if sniff(&b).is_none() {
            continue;
        }
        n += 1;
        if let Err(e) = read(Arc::new(b)) {
            bad.push(format!("{}: {e:#}", p.display()));
        }
    }
    assert!(bad.is_empty(), "{n} 个字体里无法读取的：\n{}", bad.join("\n"));
    Ok(())
}
