//! SoftDenchi SdWrap（`SdW\0`、`SdW2`..`SdW7`）纯净静态脱壳器。
//!
//! SdWrap 容器布局：
//! - 外层 PE 为小型 SoftDenchi 启动器，结束于 `pe_end = max(raw_offset + raw_size)`。
//! - 紧接 `pe_end` 处为 SdWrap 头部：
//!   - `SdW\0`：`0x1000` 字节
//!   - `SdW2`、`SdW3`：`0x2000` 字节
//!   - `SdW4`..`SdW7`：`0x10000` 字节（`[0..4]` 魔数、`[4..8]` CRC-32、`[8..12]` GFSR 种子、
//!     `[0x10..0x9550]` 为 521 字 GFSR PRNG 加密的 0x9540 字节载荷、
//!     `[0x9550..]` 为明文运行时提示与 URL 字符串）。
//! - 紧接 `pe_end + header_size` 处即为完好的原始 PE 映像（`MZ` + `PE\0\0`）。

use anyhow::{Context as _, Result, ensure};

use super::codec::{crc32_sdwrap, sdw_prng_xor};
use super::pe_util::{PeInfo, u32_le};
use super::{PackerInfo, PackerKind, SectionSummary, UnpackReport, UnpackedExe};

struct SdHeaderMeta {
    tag: &'static str,
    header_size: usize,
    crc_stored: u32,
    seed: u32,
    has_gfsr_block: bool,
}

fn parse_header(bytes: &[u8], pe_end: usize) -> Option<SdHeaderMeta> {
    let hdr = bytes.get(pe_end..pe_end.checked_add(16)?)?;
    let (tag, header_size, has_gfsr_block) = match &hdr[..4] {
        b"SdW\0" => ("SdW0", 0x1000usize, false),
        b"SdW2" => ("SdW2", 0x2000usize, false),
        b"SdW3" => ("SdW3", 0x2000usize, false),
        b"SdW4" => ("SdW4", 0x10000usize, true),
        b"SdW5" => ("SdW5", 0x10000usize, true),
        b"SdW6" => ("SdW6", 0x10000usize, true),
        b"SdW7" => ("SdW7", 0x10000usize, true),
        _ => return None,
    };
    let inner_start = pe_end.checked_add(header_size)?;
    let inner = bytes.get(inner_start..)?;
    if inner.get(..2) != Some(b"MZ") {
        return None;
    }
    // 校验内层 PE 具备合法 `PE\0\0` 签名，避免误判。
    let inner_pe_off = u32_le(inner, 0x3C)? as usize;
    if inner.get(inner_pe_off..inner_pe_off.checked_add(4)?) != Some(b"PE\0\0") {
        return None;
    }
    Some(SdHeaderMeta { tag, header_size, crc_stored: u32_le(hdr, 4)?, seed: u32_le(hdr, 8)?, has_gfsr_block })
}

#[must_use]
pub fn detect(bytes: &[u8], pe: &PeInfo) -> Option<PackerInfo> {
    let meta = parse_header(bytes, pe.file_end)?;
    Some(PackerInfo {
        kind: PackerKind::SdWrap,
        name: "SdWrap".to_owned(),
        version: meta.tag.to_owned(),
        detail: trf!(
            "外壳 PE 结束于 0x{:X}，后接 {} 头（0x{:X} 字节）与内层完整 PE",
            "outer PE ends at 0x{:X}, followed by {} header (0x{:X} bytes) and intact inner PE",
            pe.file_end,
            meta.tag,
            meta.header_size
        ),
    })
}

fn read_sjis_cstr(buf: &[u8], off: usize) -> Option<String> {
    let slice = buf.get(off..)?;
    let end = slice.iter().position(|&b| b == 0).unwrap_or(slice.len()).min(256);
    if end == 0 {
        return None;
    }
    let (decoded, _, _) = encoding_rs::SHIFT_JIS.decode(&slice[..end]);
    let s = decoded.trim().to_owned();
    (!s.is_empty()).then_some(s)
}

pub fn unpack(bytes: &[u8], pe: &PeInfo, task: &crate::Task) -> Result<UnpackedExe> {
    use crate::log::{Cat, Line, size};

    task.stage(tr!("SdWrap：解析外壳头与 GFSR-521 校验", "SdWrap: parsing header & verifying GFSR-521"), 0);
    task.check()?;
    let meta = parse_header(bytes, pe.file_end).context(tr!("未检测到有效的 SdWrap 外壳头与内层 PE", "no valid SdWrap header and inner PE found"))?;
    let hdr_bytes = bytes.get(pe.file_end..pe.file_end + meta.header_size).context(tr!("SdWrap 头截断", "truncated SdWrap header"))?;
    task.put(Line::info(Cat::Unpack, trf!("定位 {} 容器头（偏移 0x{:X}）", "Located {} header (offset 0x{:X})", meta.tag, pe.file_end)).value(trf!(
        "外壳 {} · 头 {}",
        "outer {} · header {}",
        size(pe.file_end as u64),
        size(meta.header_size as u64)
    )));

    let mut extra = Vec::new();
    let (key_summary, key_source) = if meta.has_gfsr_block && hdr_bytes.len() >= 0x9550 {
        let mut block = hdr_bytes[0x10..0x9550].to_vec();
        sdw_prng_xor(&mut block, meta.seed);
        let crc_calc = crc32_sdwrap(&block);
        let crc_ok = crc_calc == meta.crc_stored;
        let crc_note = if crc_ok {
            trf!("校验通过 (0x{:08X})", "verified (0x{:08X})", crc_calc)
        } else {
            trf!("校验不一致：存储 0x{:08X} / 计算 0x{:08X}", "mismatch: stored 0x{:08X} / calc 0x{:08X}", meta.crc_stored, crc_calc)
        };
        let line = if crc_ok {
            Line::info(Cat::Unpack, trf!("GFSR-521 头解密完成（种子 0x{:08X}）", "GFSR-521 header decrypted (seed 0x{:08X})", meta.seed))
        } else {
            Line::warn(Cat::Unpack, trf!("GFSR-521 头 CRC-32 校验不一致（种子 0x{:08X}）", "GFSR-521 header CRC-32 mismatch (seed 0x{:08X})", meta.seed))
        };
        task.put(line.value(format!("CRC-32 {crc_note}")));
        extra.push((tr!("SdW 头 CRC-32", "SdW header CRC-32").to_owned(), crc_note));
        if let Some(url) = read_sjis_cstr(hdr_bytes, 0x9950) {
            extra.push((tr!("运行库地址", "Runtime URL").to_owned(), url));
        }
        if let Some(code) = read_sjis_cstr(hdr_bytes, 0xA190) {
            extra.push((tr!("区域代码", "Locale tag").to_owned(), code));
        }
        (
            trf!("GFSR-521 种子 0x{:08X}（仅加密 0x9540 字节头，内层 PE 明文）", "GFSR-521 seed 0x{:08X} (header only; inner PE plaintext)", meta.seed),
            format!("{} @ 0x{:X}+0x08", meta.tag, pe.file_end),
        )
    } else {
        (tr!("无（外壳直接拼接内层 PE）", "None (outer wrapper prepended to inner PE)").to_owned(), format!("{} @ 0x{:X}", meta.tag, pe.file_end))
    };

    task.stage(tr!("SdWrap：剥离外壳并提取内层 PE", "SdWrap: stripping wrapper & extracting inner PE"), 0);
    task.check()?;
    let inner_start = pe.file_end + meta.header_size;
    let inner_bytes = bytes.get(inner_start..).context(tr!("内层 PE 越界", "inner PE out of bounds"))?.to_vec();
    let inner_pe = PeInfo::parse(&inner_bytes).context(tr!("内层 PE 头解析失败", "failed to parse inner PE header"))?;
    let (dlls, funcs) = inner_pe.count_imports(&inner_bytes);
    ensure!(!inner_pe.sections.is_empty(), "{}", tr!("内层 PE 节表为空", "inner PE has no sections"));
    task.put(
        Line::info(
            Cat::Unpack,
            trf!(
                "提取内层明文 PE 完成：OEP=0x{:X} · {dlls} DLL / {funcs} 函数",
                "Extracted inner plaintext PE: OEP=0x{:X} · {dlls} DLLs / {funcs} funcs",
                inner_pe.entry_point
            ),
        )
        .value(size(inner_bytes.len() as u64)),
    );

    let mut sections = vec![
        SectionSummary {
            name: tr!("外壳 PE", "Outer stub").to_owned(),
            rva: 0,
            packed_size: pe.file_end as u64,
            unpacked_size: 0,
            note: tr!("已剥离", "stripped").to_owned(),
        },
        SectionSummary {
            name: trf!("{} 头", "{} header", meta.tag),
            rva: pe.file_end as u32,
            packed_size: meta.header_size as u64,
            unpacked_size: 0,
            note: tr!("已剥离", "stripped").to_owned(),
        },
    ];
    for s in &inner_pe.sections {
        sections.push(SectionSummary {
            name: if s.name.is_empty() { tr!("（未命名）", "(unnamed)").to_owned() } else { s.name.clone() },
            rva: s.virtual_address,
            packed_size: u64::from(s.raw_size),
            unpacked_size: u64::from(s.virtual_size.max(s.raw_size)),
            note: tr!("内层原节", "inner PE section").to_owned(),
        });
    }

    let report = UnpackReport {
        packer: PackerKind::SdWrap,
        packer_name: "SdWrap".to_owned(),
        packer_version: format!("SoftDenchi {} ({})", meta.tag, if inner_pe.is_64 { "x64" } else { "x86" }),
        compression: tr!("无（拼接外壳）", "None (concatenated wrapper)").to_owned(),
        key_summary,
        key_source,
        oep: inner_pe.entry_point,
        packed_ep: pe.entry_point,
        iat_summary: trf!("内层 PE 导入表完好（{dlls} 个 DLL，{funcs} 个函数）", "inner PE IAT intact ({dlls} DLLs, {funcs} functions)"),
        sections,
        extra,
        input_size: bytes.len() as u64,
        output_size: inner_bytes.len() as u64,
        output_path: None,
        evb_count: 0,
    };

    Ok(UnpackedExe { bytes: inner_bytes, report, evb_files: Vec::new() })
}
