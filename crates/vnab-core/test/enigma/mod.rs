use super::common::{codec, crypto, idea::Idea};
use super::unpack::config::Descriptor;
use super::unpack::extract::{StoredSection, decode};
use super::unpack::imports::{Import, parse_records_with};

fn enc_name(idea: &Idea, s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let data = s.as_bytes();
    // 加密辅助：与 Idea::decrypt（CBC + 尾块 OFB）互逆
    let mut feedback = idea.encrypt_block(&[0; 8]);
    let mut enc = Vec::with_capacity(data.len());
    for chunk in data.chunks(8) {
        if let Ok(plain) = <&[u8; 8]>::try_from(chunk) {
            let mut x = [0u8; 8];
            for i in 0..8 {
                x[i] = plain[i] ^ feedback[i];
            }
            let c = idea.encrypt_block(&x);
            enc.extend_from_slice(&c);
            feedback = c;
        } else {
            let ks = idea.encrypt_block(&feedback);
            for (b, k) in chunk.iter().zip(ks) {
                enc.push(b ^ k);
            }
        }
    }
    out.extend_from_slice(&(enc.len() as u16).to_le_bytes());
    out.extend_from_slice(&enc);
    out
}

#[test]
fn modern_and_legacy_4byte_import_records_parse() {
    let key = [0x11u8, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x01];
    let idea = Idea::new(&key);

    // 旧版 4 字节标志：含全零占位引用、零值混合引用与重复操作数 RVA
    let mut legacy = Vec::new();
    legacy.extend_from_slice(&1u32.to_le_bytes());
    legacy.extend_from_slice(&enc_name(&idea, "kernel32.dll"));
    // 第一条 API 只有 0 引用，旧版模式应合法跳过而不报错
    legacy.extend_from_slice(&4u32.to_le_bytes());
    legacy.extend_from_slice(&enc_name(&idea, "UnusedApi"));
    legacy.extend_from_slice(&1u16.to_le_bytes());
    legacy.extend_from_slice(&0u32.to_le_bytes());
    legacy.extend_from_slice(&0u32.to_le_bytes());
    // 第二条 API 含 0 与两个代码节操作数引用（含重复）
    legacy.extend_from_slice(&4u32.to_le_bytes());
    legacy.extend_from_slice(&enc_name(&idea, "GetTickCount"));
    legacy.extend_from_slice(&3u16.to_le_bytes());
    for rva in [0u32, 0x1010, 0x1010] {
        legacy.extend_from_slice(&0u32.to_le_bytes());
        legacy.extend_from_slice(&rva.to_le_bytes());
    }
    legacy.extend_from_slice(&u32::MAX.to_le_bytes());

    let syms = parse_records_with(&legacy, &key, 4, false, true, |r| Ok(r.to_vec())).unwrap();
    assert_eq!(syms.len(), 1);
    assert_eq!(syms[0], Import { dll: "kernel32.dll".to_owned(), name: Some("GetTickCount".to_owned()), ordinal: None, iat_rva: 0x1010 });
}

#[test]
#[ignore = "requires a D3D11 GPU; run explicitly on a hardware-capable host"]
fn cpu_and_d3d11_salt_search_match_synthetic_section() {
    // 构造一个 10 字节极简合法 aPLib 流（首个字面字节 + 8 个字面字节 + 结束符）并用 salt=0x0000_1234 RC4 加密
    let mut packed = vec![0x55u8]; // literal byte 0
    packed.push(0x00); // 8 个 0 bit -> 后续 8 个字面字节
    packed.extend_from_slice(b"ABCD1234");
    packed.push(0xC0); // 110 -> short match，随后 0x00 -> 终止
    packed.push(0x00);
    let expanded = codec::decompress(&packed, 9, true).unwrap();
    assert_eq!(expanded, b"\x55ABCD1234");

    let seed = [0xA5u8; 16];
    let salt = 0x0000_1234u32;
    let key = crypto::section_key(&seed, salt);
    let cipher = crypto::decipher(&packed, &key);
    let section = StoredSection {
        descriptor: Descriptor {
            index: 0,
            enabled: true,
            flags: 0x09, // compressed + RC4
            packed_size: cipher.len(),
            expanded_size: expanded.len(),
            rva: 0x1000,
            characteristics: 0x6000_0020,
            seed,
            crc32: crc32fast::hash(&packed),
        },
        ciphertext: cipher,
    };

    assert!(decode(&section, None, false).is_err());
    assert_eq!(decode(&section, Some(salt), false).unwrap(), expanded);

    let probe = crypto::SectionProbe::new(seed);
    assert!(super::unpack::cpu_search::screen_matches(&section, probe.cipher(salt)));

    #[cfg(windows)]
    {
        let mut gpu = super::unpack::d3d11_search::D3d11Probe::new(&section).expect("D3D11 GPU probe must initialize");
        eprintln!("D3D11 GPU probe initialized: {}", gpu.adapter_name);
        let hits = gpu.scan(0, 0x10000).unwrap();
        assert!(hits.contains(&salt), "D3D11 GPU shader missed expected salt {salt:#x}; hits={hits:?}");
    }
}

#[test]
#[ignore = "需要环境变量 VNAB_ENIGMA_SAMPLES（分号分隔的 Enigma 加壳可执行文件路径，只读）"]
fn real_enigma_samples_with_gpu_salt_and_legacy_imports() {
    let raw = std::env::var("VNAB_ENIGMA_SAMPLES").expect("样本测试需要环境变量 VNAB_ENIGMA_SAMPLES 指向 Enigma 样本路径（分号分隔）");
    let samples: Vec<std::path::PathBuf> = std::env::split_paths(&raw).filter(|p| !p.as_os_str().is_empty()).collect();
    assert!(!samples.is_empty(), "VNAB_ENIGMA_SAMPLES 未提供任何样本路径");
    let mut failed = Vec::new();
    for p in &samples {
        assert!(p.is_file(), "样本文件不存在：{}", p.display());
        let bytes = std::fs::read(p).unwrap();
        let pe = crate::unpack::pe_util::PeInfo::parse(&bytes).unwrap();
        let t0 = std::time::Instant::now();
        match super::unpack(&bytes, &pe, &crate::Task::silent()) {
            Ok(res) => {
                let out_pe = crate::unpack::pe_util::PeInfo::parse(&res.bytes).unwrap();
                let audit = crate::pe_audit::audit_pe(None, &res.bytes, p, "test", false, None, None);
                assert!(!audit.has_errors(), "{} failed PE audit: {:?}", p.display(), audit.first_error());
                eprintln!(
                    "OK [{:.2}s] {} -> OEP=0x{:X} secs={} {} evb={} extra={:?}",
                    t0.elapsed().as_secs_f64(),
                    p.display(),
                    out_pe.entry_point,
                    out_pe.sections.len(),
                    res.report.iat_summary,
                    res.evb_files.len(),
                    res.report.extra
                );
            }
            Err(err) => {
                eprintln!("ERR [{:.2}s] {}: {err:#}", t0.elapsed().as_secs_f64(), p.display());
                failed.push(format!("{}: {err:#}", p.display()));
            }
        }
    }
    assert!(failed.is_empty(), "Enigma failures:\n{}", failed.join("\n"));
}
