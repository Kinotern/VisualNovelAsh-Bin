//! INT 封包解析、加解密重建、流式编辑与 V_CODE2 密钥推导单元测试。

use super::*;

const KEY: NameKey = NameKey(0x1234_5678);

fn members() -> Vec<(String, Vec<u8>)> {
    vec![
        ("bg01.hg3".into(), b"HG-3\x0c\0\0\0hello image".to_vec()),
        ("sub/ほげ.cst".into(), b"CatScene\0\0\0\0\0\0\0\0".to_vec()),
        ("Music.OGG".into(), b"OggS0123456789abcdefghijklmn".to_vec()),
        ("empty.txt".into(), Vec::new()),
        ("odd.dat".into(), b"1234567".to_vec()),
    ]
}

fn check_roundtrip(layout: Layout, key: Option<NameKey>) {
    let src = members();
    let bytes = Archive::build(&src, layout, key).unwrap();
    assert!(is_int(&bytes));
    let arc = Archive::parse(&bytes, key).unwrap();
    assert_eq!(arc.entries.len(), src.len());
    assert_eq!(arc.encrypted(), matches!(layout, Layout::Encrypted { .. }));
    for (i, (name, data)) in src.iter().enumerate() {
        assert_eq!(arc.entries[i].name, name.replace('/', "\\"));
        assert_eq!(&arc.read(&bytes, i).unwrap(), data);
    }
    // 不改 → 逐字节相同
    assert_eq!(arc.rebuild(&bytes, &BTreeMap::new()).unwrap(), bytes);
    // 替换一个成员（变长），其余不变
    let new = b"CatScene changed and longer than before".to_vec();
    let out = arc.rebuild(&bytes, &BTreeMap::from([(1, new.clone())])).unwrap();
    let arc2 = Archive::parse(&out, key).unwrap();
    for (i, (name, data)) in src.iter().enumerate() {
        assert_eq!(arc2.entries[i].name, name.replace('/', "\\"));
        assert_eq!(arc2.read(&out, i).unwrap(), if i == 1 { new.clone() } else { data.clone() });
    }
    // 重封的结果与直接新建的相同（间隔里的行副本也跟着更新了）
    let mut src2 = src.clone();
    src2[1].1 = new;
    assert_eq!(out, Archive::build(&src2, layout, key).unwrap());
}

#[test]
fn roundtrip_plain() {
    check_roundtrip(Layout::Plain, None);
}

#[test]
fn roundtrip_encrypted() {
    check_roundtrip(Layout::Encrypted { seed: 0x5767_94a0 }, Some(KEY));
}

/// 被截断的封包、空名字都打不开；32 字节名字的明文索引按 64 字节不匹配、按 32 匹配，试出来。
#[test]
fn broken_archives_are_errors() {
    for (layout, key) in [(Layout::Plain, None), (Layout::Encrypted { seed: 9 }, Some(KEY))] {
        let bytes = Archive::build(&members(), layout, key).unwrap();
        for cut in [1, 20, bytes.len() - 12] {
            assert!(Archive::parse(&bytes[..bytes.len() - cut], key).is_err(), "{layout:?} -{cut}");
        }
        assert!(Archive::parse(&bytes, key).is_ok());
    }
    // 32 字节名字的索引：按 64 字节读位置不对，按 32 字节正好。
    let mut old = b"KIF\0\x02\0\0\0".to_vec();
    for i in 0..2u32 {
        let mut name = format!("file{i}.txt").into_bytes();
        name.resize(32, 0);
        old.extend(name);
        old.extend((8 + 80 + i).to_le_bytes());
        old.extend(1u32.to_le_bytes());
    }
    old.extend(b"ab");
    old.resize(400, b'x');
    let a = Archive::parse(&old, None).unwrap();
    assert_eq!(a.name_len, 32);
    assert_eq!(a.entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["file0.txt", "file1.txt"]);
    assert_eq!(a.read(&old, 1).unwrap(), b"b");
    assert_eq!(a.rebuild(&old, &BTreeMap::new()).unwrap(), old);
    let out = a.rebuild(&old, &BTreeMap::from([(0, b"xyz".to_vec())])).unwrap();
    let b = Archive::parse(&out, None).unwrap();
    assert_eq!((b.read(&out, 0).unwrap(), b.read(&out, 1).unwrap()), (b"xyz".to_vec(), b"b".to_vec()));
    let mut blank = Archive::build(&members(), Layout::Plain, None).unwrap();
    blank[8..8 + 64].fill(0);
    assert!(Archive::parse(&blank, None).is_err());
}

#[test]
fn encrypted_needs_a_key() {
    let bytes = Archive::build(&members(), Layout::Encrypted { seed: 7 }, Some(KEY)).unwrap();
    let e = Archive::parse(&bytes, None).err().unwrap();
    assert!(format!("{e:#}").contains("--name-key"));
    let arc = Archive::parse(&bytes, Some(KEY)).unwrap();
    // 名字确实被加密了
    assert_ne!(arc.entries[0].raw_name, b"bg01.hg3");
}

/// 没有资源的文件没有密钥；`V_CODE2` 写坏了报错。
#[test]
fn exe_without_resources() {
    assert_eq!(exe_keys(b"not an exe").unwrap(), None);
    assert!(exe_keys(b"MZ").is_err());
    assert_eq!(exe_version(b"not an exe").unwrap(), None);
}

/// 用户指定的密钥优先。
#[test]
fn given_key_wins() {
    let tmp = crate::samples::temp_dir("key");
    assert_eq!(game_key(&tmp.0).unwrap(), None);
    set_game_key(&tmp.0, KEY);
    assert_eq!(game_key(&tmp.0).unwrap(), Some(KEY));
    assert!(game_key(&tmp.0.join("nope")).is_err());
}

/// 成员带签名的加密封包：`n` 个成员，扩展名按签名轮流。
fn signed(n: usize, seed: u32, key: NameKey) -> Vec<u8> {
    let exts = ["ogg", "hg3", "cst", "kcs", "fes", "qdb"];
    let src: Vec<(String, Vec<u8>)> = (0..n)
        .map(|i| {
            let ext = exts[i % exts.len()];
            let sig: &[u8] = match ext {
                "ogg" => b"OggS",
                "hg3" => b"HG-3",
                "cst" => b"CatScene",
                "kcs" => b"KCS\0",
                "fes" => b"FES\0",
                _ => b"KCDB",
            };
            (format!("file{i:02}.{ext}"), [sig, b"padding-padding-"].concat())
        })
        .collect();
    Archive::build(&src, Layout::Encrypted { seed }, Some(key)).unwrap()
}

/// 按内容签名反推：唯一的那个就是原密钥；约束不够报错；错的密钥核对不过。
#[test]
fn find_key_synthetic() {
    let a = signed(18, 99, KEY);
    let b = signed(9, 5, KEY);
    assert_eq!(find_key(&[&a, &b]).unwrap(), KEY);
    assert!(verify_key(&[&a, &b], KEY).is_ok());
    assert!(verify_key(&[&a, &b], NameKey(KEY.0 ^ 1)).is_err());
    // 认得出签名的成员太少
    let few = signed(6, 1, KEY);
    assert!(format!("{:#}", find_key(&[&few]).err().unwrap()).contains("--name-key"));
    // 没有加密封包
    let plain = Archive::build(&members(), Layout::Plain, None).unwrap();
    assert!(find_key(&[&plain]).is_err());
}

/// exe 里没有密钥：从游戏目录的封包反推；没有加密封包时用不着。
#[test]
fn game_key_from_contents() {
    let tmp = crate::samples::temp_dir("key-find");
    std::fs::write(tmp.0.join("game.exe"), b"not a pe").unwrap();
    std::fs::write(tmp.0.join("a.int"), Archive::build(&members(), Layout::Plain, None).unwrap()).unwrap();
    assert_eq!(game_key_source(&tmp.0).unwrap(), None);
    std::fs::write(tmp.0.join("b.int"), signed(18, 3, KEY)).unwrap();
    assert_eq!(game_key_source(&tmp.0).unwrap(), Some((KEY, KeySource::Found)));
}

#[test]
fn backup_keys_require_archive_evidence() {
    let arc = signed(18, 31, KEY);
    let found = key::verified_exe_key(&[&arc], vec![("wrong.exe".into(), NameKey(KEY.0 ^ 1)), ("backup.exe".into(), KEY)]).unwrap();
    assert_eq!(found, Some((KEY, KeySource::Exe("backup.exe".into()))));
    assert!(key::verified_exe_key(&[&arc], vec![("wrong.exe".into(), NameKey(KEY.0 ^ 1))]).unwrap().is_none());
}

#[test]
fn backup_executable_search_is_depth_bounded() {
    let tmp = crate::samples::temp_dir("backup-search");
    let dir = tmp.0.join("patch/backup");
    std::fs::create_dir_all(dir.join("too-deep")).unwrap();
    for path in [tmp.0.join("root.exe"), dir.join("game.EXE"), dir.join("too-deep/ignored.exe")] {
        std::fs::write(path, b"not executed").unwrap();
    }
    assert_eq!(key::backup_exes(&tmp.0).unwrap(), [dir.join("game.EXE")]);
}

#[test]
fn build_rejects_bad_names() {
    let long = vec![("a".repeat(64), vec![])];
    assert!(Archive::build(&long, Layout::Plain, None).is_err());
    let dup = vec![("A.txt".to_string(), vec![]), ("a.TXT".to_string(), vec![])];
    assert!(Archive::build(&dup, Layout::Plain, None).is_err());
    assert!(Archive::build(&members(), Layout::Encrypted { seed: 1 }, None).is_err());
}

#[test]
fn vcode_hash() {
    // 空口令：初值取反
    assert_eq!(key_from_vcode(b""), NameKey(u32::MAX));
    assert_eq!(key_from_vcode(b"A").0, {
        let mut k = u32::MAX ^ (0x41 << 24);
        for _ in 0..8 {
            k = (k << 1) ^ ((k >> 31) * 0x04c1_1db7);
        }
        !k
    });
}

#[test]
fn first_mt_matches_full_generator() {
    // 早期 MT19937：sgenrand 用 69069 的 LCG 填表，然后正常出第一个字。
    fn reference(mut seed: u32) -> u32 {
        let mut mt = [0u32; 624];
        for w in &mut mt {
            let hi = seed & 0xffff_0000;
            seed = seed.wrapping_mul(69069).wrapping_add(1);
            *w = hi | (seed >> 16);
            seed = seed.wrapping_mul(69069).wrapping_add(1);
        }
        let y = (mt[0] & 0x8000_0000) | (mt[1] & 0x7fff_ffff);
        key::temper(mt[397] ^ (y >> 1) ^ ((y & 1) * 0x9908_b0df))
    }
    for seed in [0, 1, 4357, 0x5767_94a0, 0xE760_BE36, u32::MAX] {
        assert_eq!(key::first_mt(seed), reference(seed));
    }
}

/// 样本全量验证（只读，设 `VNAB_CS_SAMPLES`）：`cargo test --lib int::tests::sample_archives -- --ignored --nocapture`
#[test]
#[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
fn sample_archives() {
    let dir = &crate::samples::dir();
    let exe = std::fs::read(dir.join("cs2.exe")).unwrap();
    let key = key_from_exe(&exe).unwrap().unwrap();
    assert_eq!(exe_version(&exe).unwrap(), Some(("2.6.1.29".to_owned(), 0x411)));
    eprintln!("exe key = {:#010x}", key.0);
    assert_eq!(key, NameKey(0xE760_BE36));
    assert_eq!(game_key(dir).unwrap(), Some(key));

    let mut paths: Vec<_> =
        std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("int"))).collect();
    paths.sort();
    // 原版 29 个；装了更新补丁的还有 update*.int。
    assert!(paths.len() >= 29, "{}", paths.len());
    let maps: Vec<memmap2::Mmap> = paths.iter().map(|p| unsafe { memmap2::Mmap::map(&std::fs::File::open(p).unwrap()).unwrap() }).collect();

    let (mut total, mut unique, mut bytes_total) = (0, 0, 0u64);
    for (path, map) in paths.iter().zip(&maps) {
        let file = path.file_name().unwrap().to_str().unwrap();
        let arc = Archive::parse(map, Some(key)).unwrap();
        let mut seen = std::collections::HashSet::new();
        for (i, e) in arc.entries.iter().enumerate() {
            assert!(!e.name.contains("{\\x"), "{file}: {}", e.name);
            arc.read(map, i).unwrap();
            // 名字不分大小写不重复。
            assert!(seen.insert(e.name.to_ascii_lowercase()), "{file}: 重名 {}", e.name);
            unique += 1;
        }
        // 不改时重封逐字节相同（边写边比，不在内存里留第二份）
        let mut cmp = Compare { orig: map, pos: 0 };
        arc.rebuild_to(map, &BTreeMap::new(), &mut cmp).unwrap();
        assert_eq!(cmp.pos, map.len(), "{file}");
        total += arc.entries.len();
        bytes_total += map.len() as u64;
    }
    eprintln!("{} 个封包 {total} 个成员 {bytes_total} 字节；名字不重复 {unique} 个", paths.len());

    let t = std::time::Instant::now();
    let slices: Vec<&[u8]> = maps.iter().map(|m| &m[..]).collect();
    assert_eq!(find_key(&slices).unwrap(), key);
    eprintln!("find_key {:?}", t.elapsed());

    // 替换 config.int 的一个成员后重新解析
    let i = paths.iter().position(|p| p.ends_with("config.int")).unwrap();
    let arc = Archive::parse(&maps[i], Some(key)).unwrap();
    let new = b"<?xml version=\"1.0\"?>\r\n<replaced/>\r\n".to_vec();
    let out = arc.rebuild(&maps[i], &BTreeMap::from([(2, new.clone())])).unwrap();
    let arc2 = Archive::parse(&out, Some(key)).unwrap();
    for (j, e) in arc.entries.iter().enumerate() {
        assert_eq!(arc2.entries[j].name, e.name);
        let want = if j == 2 { new.clone() } else { arc.read(&maps[i], j).unwrap() };
        assert_eq!(arc2.read(&out, j).unwrap(), want);
    }
}

/// 把写入的内容逐段与原文件比较。
struct Compare<'a> {
    orig: &'a [u8],
    pos: usize,
}

impl Write for Compare<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let end = self.pos + buf.len();
        if self.orig.get(self.pos..end) != Some(buf) {
            return Err(std::io::Error::other(format!("在 {:#x} 附近不同", self.pos)));
        }
        self.pos = end;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn read_at_matches_whole_member() {
    let mut src = members();
    src.push(("long.mpg".into(), (0..1003u32).map(|i| (i * 7 + i / 13) as u8).collect()));
    for layout in [Layout::Encrypted { seed: 3 }, Layout::Plain] {
        let bytes = Archive::build(&src, layout, Some(KEY)).unwrap();
        let a = Archive::parse(&bytes, Some(KEY)).unwrap();
        for i in 0..a.entries.len() {
            let whole = a.read(&bytes, i).unwrap();
            for (pos, len) in [(0, 1), (0, 4096), (3, 9), (7, 2), (8, 8), (995, 20), (1000, 3), (1003, 5)] {
                let mut buf = vec![0; len];
                let n = a.read_at(&bytes, i, pos, &mut buf).unwrap();
                let want = whole.get(pos as usize..whole.len().min(pos as usize + len)).unwrap_or_default();
                assert_eq!(&buf[..n], want, "{layout:?} #{i} @{pos}+{len}");
            }
        }
    }
}

/// 流式 add_member / delete_member / replace_member：未改动成员直接拷贝密文，结果与全量重建等价且全部成员可读。
#[test]
fn streaming_add_delete_replace_roundtrip() {
    for (layout, key) in [(Layout::Plain, None), (Layout::Encrypted { seed: 0x5767_94a0 }, Some(KEY))] {
        let src = members();
        let bytes = Archive::build(&src, layout, key).unwrap();
        let arc = Archive::parse(&bytes, key).unwrap();

        // 新增一个成员（含跨 8 字节边界与不足 8 字节尾巴）
        let added_data: Vec<u8> = (0..259u32).map(|i| (i * 13 + 7) as u8).collect();
        let with_add = arc.add_member(&bytes, "extra/added.bin", added_data.clone()).unwrap();
        let arc_add = Archive::parse(&with_add, key).unwrap();
        assert_eq!(arc_add.entries.len(), src.len() + 1);
        for (i, (name, data)) in src.iter().enumerate() {
            assert_eq!(arc_add.entries[i].name, name.replace('/', "\\"));
            assert_eq!(&arc_add.read(&with_add, i).unwrap(), data);
        }
        assert_eq!(arc_add.entries[src.len()].name, "extra\\added.bin");
        assert_eq!(arc_add.read(&with_add, src.len()).unwrap(), added_data);
        let mut expected_add = src.clone();
        expected_add.push(("extra\\added.bin".into(), added_data));
        assert_eq!(with_add, Archive::build(&expected_add, layout, key).unwrap());

        // 覆盖已有成员（大小写不同）
        let overwritten = b"overwritten content!!".to_vec();
        let with_over = arc.add_member(&bytes, "MUSIC.ogg", overwritten.clone()).unwrap();
        let arc_over = Archive::parse(&with_over, key).unwrap();
        assert_eq!(arc_over.entries.len(), src.len());
        assert_eq!(arc_over.read(&with_over, 2).unwrap(), overwritten);
        assert_eq!(arc_over.read(&with_over, 0).unwrap(), src[0].1);

        // 删除靠前的成员：后续成员行号左移，名字仍可正确解密，密文数据仍可正确读取
        let with_del = arc.delete_member(&bytes, 1).unwrap();
        let arc_del = Archive::parse(&with_del, key).unwrap();
        assert_eq!(arc_del.entries.len(), src.len() - 1);
        let expected_del: Vec<(String, Vec<u8>)> = src.iter().enumerate().filter(|(i, _)| *i != 1).map(|(_, x)| x.clone()).collect();
        for (i, (name, data)) in expected_del.iter().enumerate() {
            assert_eq!(arc_del.entries[i].name, name.replace('/', "\\"));
            assert_eq!(&arc_del.read(&with_del, i).unwrap(), data);
        }
        assert_eq!(with_del, Archive::build(&expected_del, layout, key).unwrap());

        // 替换指定下标成员
        let rep = b"replaced member payload 1234567890".to_vec();
        let with_rep = arc.replace_member(&bytes, 0, &rep).unwrap();
        let arc_rep = Archive::parse(&with_rep, key).unwrap();
        assert_eq!(arc_rep.read(&with_rep, 0).unwrap(), rep);
        for (i, (_, data)) in src.iter().enumerate().skip(1) {
            assert_eq!(&arc_rep.read(&with_rep, i).unwrap(), data);
        }
    }
}
