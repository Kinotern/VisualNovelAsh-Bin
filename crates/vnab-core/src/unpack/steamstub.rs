//! SteamStub 3.1（`.bind`）纯净静态脱壳器。
//!
//! 已对照真实 `.bind` 与 `drmp.dll` 反汇编核验（`0x918390`、`0x10003FA7`、`0x10001030`）：
//! - 头部（`0xF0` 字节）紧邻 `.bind` 桩入口之前（`ep_off - 0xF0..ep_off`）。
//! - 滚动 XOR 解密：`key = u32[0]; for each u32 d in [1..]: plain = d ^ key; key = d`。
//! - `+0x04` 处签名恒为 `0xC0DEC0DF`。
//! - 关键字段：
//!   - `+0x10`（`u64`）：桩入口 RVA
//!   - `+0x20`（`u64`）：原始入口点 RVA（OEP）
//!   - `+0x38`（`u32`）：Steam AppID
//!   - `+0x3C`（`u32`）：DRM 标志位（`0x04` = `NoEncryption`）
//!   - `+0x48`（`u64`）：加密代码节 RVA
//!   - `+0x50`（`u64`）：加密代码节大小
//!   - `+0x58`（`[u8; 32]`）：AES-256 密钥
//!   - `+0x78`（`[u8; 16]`）：经 AES-256-ECB 加密的 CBC IV
//!   - `+0x88`（`[u8; 16]`）：前置 16 字节密文块（使 CBC + PKCS#7 解密长度恰好为 `code_size`）
//! - 解密步骤：
//!   1. `iv = AES256_ECB_Decrypt(aes_key, header[0x78..0x88])`
//!   2. `ct = header[0x88..0x98] || code_section[0..code_size]`
//!   3. `plaintext = AES256_CBC_PKCS7_Decrypt(aes_key, iv, ct)`（长度等于 `code_size`）
//!   4. 将 `plaintext` 回写代码节、恢复 `OEP`，并剥离末尾 `.bind` 节。

use anyhow::{Context as _, Result, ensure};

use super::codec::Aes256;
use super::pe_util::{PeInfo, RebuiltSection, rebuild_pe, u32_le, u64_le};
use super::{PackerInfo, PackerKind, SectionSummary, UnpackReport, UnpackedExe};

pub const STEAMSTUB31_MAGIC: u32 = 0xC0DE_C0DF;
const HEADER_SIZE: usize = 0xF0;
const FLAG_NO_ENCRYPTION: u32 = 0x04;

#[derive(Debug, Clone)]
pub struct SteamStub31Header {
    pub xor_key: u32,
    pub image_base: u64,
    pub stub_ep_rva: u64,
    pub bind_section_offset: u32,
    pub stub_size: u32,
    pub oep_rva: u64,
    pub steam_app_id: u32,
    pub flags: u32,
    pub code_rva: u64,
    pub code_size: u64,
    pub aes_key: [u8; 32],
    pub aes_iv_enc: [u8; 16],
    pub stolen_cipher: [u8; 16],
}

/// 解密位于 `bytes[hdr_off..hdr_off+0xF0]` 的 `0xF0` 字节滚动 XOR SteamStub 3.1 头部。
pub fn parse_header_at(bytes: &[u8], hdr_off: usize) -> Option<SteamStub31Header> {
    let raw = bytes.get(hdr_off..hdr_off.checked_add(HEADER_SIZE)?)?;
    let mut dec = [0u8; HEADER_SIZE];
    let xor_key = u32_le(raw, 0)?;
    dec[..4].copy_from_slice(&xor_key.to_le_bytes());
    let mut key = xor_key;
    for off in (4..HEADER_SIZE).step_by(4) {
        let enc = u32_le(raw, off)?;
        let plain = enc ^ key;
        dec[off..off + 4].copy_from_slice(&plain.to_le_bytes());
        key = enc;
    }
    if u32_le(&dec, 4)? != STEAMSTUB31_MAGIC {
        return None;
    }
    let mut aes_key = [0u8; 32];
    aes_key.copy_from_slice(&dec[0x58..0x78]);
    let mut aes_iv_enc = [0u8; 16];
    aes_iv_enc.copy_from_slice(&dec[0x78..0x88]);
    let mut stolen_cipher = [0u8; 16];
    stolen_cipher.copy_from_slice(&dec[0x88..0x98]);
    Some(SteamStub31Header {
        xor_key,
        image_base: u64_le(&dec, 0x08)?,
        stub_ep_rva: u64_le(&dec, 0x10)?,
        bind_section_offset: u32_le(&dec, 0x18)?,
        stub_size: u32_le(&dec, 0x1C)?,
        oep_rva: u64_le(&dec, 0x20)?,
        steam_app_id: u32_le(&dec, 0x38)?,
        flags: u32_le(&dec, 0x3C)?,
        code_rva: u64_le(&dec, 0x48)?,
        code_size: u64_le(&dec, 0x50)?,
        aes_key,
        aes_iv_enc,
        stolen_cipher,
    })
}

/// 严格检测活跃 SteamStub 3.1：PE 含 `.bind` 节、`AddressOfEntryPoint` 位于 `.bind` 内，
/// 且 EP 紧前的 `0xF0` 字节头解密后签名为 `0xC0DEC0DF`。
#[must_use]
pub fn detect(bytes: &[u8], pe: &PeInfo) -> Option<PackerInfo> {
    let bind = pe.sections.iter().find(|s| s.name == ".bind")?;
    let bind_span = bind.virtual_size.max(bind.raw_size);
    if pe.entry_point < bind.virtual_address || pe.entry_point >= bind.virtual_address.saturating_add(bind_span) {
        return None;
    }
    let ep_off = pe.rva_to_offset(pe.entry_point)?;
    let hdr_off = ep_off.checked_sub(HEADER_SIZE)?;
    let hdr = parse_header_at(bytes, hdr_off)?;
    let arch = if pe.is_64 { "x64" } else { "x86" };
    Some(PackerInfo {
        kind: PackerKind::SteamStub,
        name: "SteamStub".to_owned(),
        version: format!("v3.1 ({arch}, AppID {})", hdr.steam_app_id),
        detail: trf!(
            "入口在 .bind (RVA 0x{:X})，AES-256-CBC 加密代码段 RVA 0x{:X}（0x{:X} 字节）",
            "EP in .bind (RVA 0x{:X}), AES-256-CBC encrypted code RVA 0x{:X} (0x{:X} bytes)",
            pe.entry_point,
            hdr.code_rva,
            hdr.code_size
        ),
    })
}

/// 检视 `.bind` 节（即使 PE 入口点已恢复至 OEP，如已脱壳但残留 `.bind` 节的 Steam 可执行文件）。
#[must_use]
pub fn inspect_residual(bytes: &[u8], pe: &PeInfo) -> Option<SteamStub31Header> {
    let bind = pe.sections.iter().find(|s| s.name == ".bind")?;
    let start = bind.raw_offset as usize;
    let end = start.saturating_add(bind.raw_size as usize).min(bytes.len());
    let slice = bytes.get(start..end)?;
    // 扫描紧接有效 `0xF0` 滚动 XOR 头之后的 `call $+5`（`E8 00 00 00 00`）桩入口。
    let mut i = HEADER_SIZE;
    while i + 5 <= slice.len() {
        if slice[i..i + 5] == [0xE8, 0x00, 0x00, 0x00, 0x00]
            && let Some(h) = parse_header_at(bytes, start + i - HEADER_SIZE)
        {
            return Some(h);
        }
        i += 1;
    }
    None
}

fn hex_bytes(b: &[u8]) -> String {
    let mut s = String::with_capacity(b.len() * 2);
    for &x in b {
        use std::fmt::Write as _;
        let _ = write!(s, "{x:02X}");
    }
    s
}

pub fn unpack(bytes: &[u8], pe: &PeInfo, task: &crate::Task) -> Result<UnpackedExe> {
    use crate::log::{Cat, Line};

    task.stage(tr!("SteamStub 3.1：解密 .bind 头部", "SteamStub 3.1: decrypting .bind header"), 0);
    task.check()?;
    let bind_idx = pe.sections.iter().position(|s| s.name == ".bind").context(tr!("缺少 .bind 节", "missing .bind section"))?;
    let bind = &pe.sections[bind_idx];
    let bind_span = bind.virtual_size.max(bind.raw_size);
    ensure!(
        pe.entry_point >= bind.virtual_address && pe.entry_point < bind.virtual_address.saturating_add(bind_span),
        "{}",
        tr!("该程序的入口已不在 .bind 节内（可能已解壳，仅残留 .bind 节）", "entry point is not in .bind (may already be unpacked with residual .bind)")
    );
    let ep_off = pe.rva_to_offset(pe.entry_point).context(tr!("无法定位 .bind 入口", "cannot locate .bind entry offset"))?;
    let hdr_off = ep_off.checked_sub(HEADER_SIZE).context(tr!("SteamStub 头位置越界", "SteamStub header offset underflow"))?;
    let hdr = parse_header_at(bytes, hdr_off).context(tr!("SteamStub 3.1 头校验（0xC0DEC0DF）失败", "SteamStub 3.1 header magic (0xC0DEC0DF) mismatch"))?;

    let oep = u32::try_from(hdr.oep_rva).context(tr!("SteamStub OEP 超出 32 位 RVA 范围", "SteamStub OEP out of 32-bit RVA range"))?;
    let code_rva = u32::try_from(hdr.code_rva).context(tr!("代码段 RVA 越界", "code section RVA out of range"))?;
    let code_size = usize::try_from(hdr.code_size).context(tr!("代码段大小越界", "code section size out of range"))?;
    task.put(
        Line::info(Cat::Unpack, tr!("滚轮 XOR 解密 .bind 头完成", "Decrypted .bind header (rolling XOR)"))
            .value(format!("AppID={} · OEP=0x{oep:X} · code=0x{code_rva:X} (0x{code_size:X} B)", hdr.steam_app_id)),
    );

    task.stage(tr!("SteamStub 3.1：AES-256-CBC 解密代码段并剥离 .bind", "SteamStub 3.1: decrypting code & stripping .bind"), 0);
    task.check()?;
    let encrypted = (hdr.flags & FLAG_NO_ENCRYPTION) == 0 && code_size > 0;
    let aes = Aes256::new(&hdr.aes_key);
    let real_iv = aes.decrypt_block(&hdr.aes_iv_enc);

    let mut new_sections = Vec::with_capacity(pe.sections.len());
    let mut decrypted_sec_name = String::new();
    for (idx, s) in pe.sections.iter().enumerate() {
        // 标准 SteamStub 布局下 `.bind` 为最后一节，脱壳时将其剥离。
        if idx == bind_idx && idx + 1 == pe.sections.len() {
            continue;
        }
        let mut s_data = if s.raw_size > 0 {
            bytes.get(s.raw_offset as usize..(s.raw_offset as usize).saturating_add(s.raw_size as usize)).unwrap_or_default().to_vec()
        } else {
            Vec::new()
        };
        if encrypted && code_rva >= s.virtual_address && code_rva < s.virtual_address.saturating_add(s.virtual_size.max(s.raw_size)) {
            let delta = (code_rva - s.virtual_address) as usize;
            ensure!(
                delta.saturating_add(code_size) <= s_data.len(),
                "{}",
                tr!("SteamStub 加密代码区超出所在节大小", "SteamStub encrypted code range exceeds section size")
            );
            let mut ct = Vec::with_capacity(16 + code_size);
            ct.extend_from_slice(&hdr.stolen_cipher);
            ct.extend_from_slice(&s_data[delta..delta + code_size]);
            let plain = aes.decrypt_cbc_pkcs7(&real_iv, &ct).context(tr!("SteamStub AES-256-CBC 代码段解密失败", "SteamStub AES-256-CBC decryption failed"))?;
            ensure!(
                plain.len() == code_size,
                "{}",
                trf!(
                    "SteamStub 解密后长度不符（得到 {}，期望 {code_size}）",
                    "SteamStub decrypted length mismatch (got {}, expected {code_size})",
                    plain.len()
                )
            );
            s_data[delta..delta + code_size].copy_from_slice(&plain);
            decrypted_sec_name = s.name.clone();
        }
        new_sections.push(RebuiltSection {
            raw_name: s.raw_name,
            virtual_address: s.virtual_address,
            virtual_size: s.virtual_size,
            data: s_data,
            characteristics: s.characteristics,
        });
    }

    ensure!(
        !encrypted || !decrypted_sec_name.is_empty(),
        "{}",
        trf!("未找到对应代码段 RVA 0x{code_rva:X}", "cannot find section containing code RVA 0x{code_rva:X}")
    );

    let out_bytes = rebuild_pe(bytes, pe, new_sections, oep, None, false, true)?;
    let out_pe = PeInfo::parse(&out_bytes)?;
    let (dlls, funcs) = out_pe.count_imports(&out_bytes);

    let mut sec_rows = Vec::new();
    for s in &out_pe.sections {
        let note = if s.name == decrypted_sec_name && encrypted {
            tr!("已 AES-256-CBC 解密", "AES-256-CBC decrypted").to_owned()
        } else {
            tr!("保留原节", "preserved").to_owned()
        };
        sec_rows.push(SectionSummary {
            name: s.name.clone(),
            rva: s.virtual_address,
            packed_size: u64::from(s.raw_size),
            unpacked_size: u64::from(s.virtual_size.max(s.raw_size)),
            note,
        });
    }
    sec_rows.push(SectionSummary {
        name: ".bind".to_owned(),
        rva: bind.virtual_address,
        packed_size: u64::from(bind.raw_size),
        unpacked_size: 0,
        note: tr!("已剥离", "stripped").to_owned(),
    });

    let report = UnpackReport {
        packer: PackerKind::SteamStub,
        packer_name: "SteamStub".to_owned(),
        packer_version: format!("v3.1 ({}, AppID {})", if pe.is_64 { "x64" } else { "x86" }, hdr.steam_app_id),
        compression: if encrypted {
            "AES-256-CBC + PKCS#7".to_owned()
        } else {
            tr!("无加密（NoEncryption 标志）", "Unencrypted (NoEncryption flag)").to_owned()
        },
        key_summary: format!("XOR=0x{:08X}, AES256={}, IV={}", hdr.xor_key, hex_bytes(&hdr.aes_key), hex_bytes(&real_iv)),
        key_source: format!(".bind+0x{:X} (0xF0 header before EP 0x{:X})", hdr_off.saturating_sub(bind.raw_offset as usize), pe.entry_point),
        oep,
        packed_ep: pe.entry_point,
        iat_summary: trf!("原 PE 导入表完好（{dlls} 个 DLL，{funcs} 个函数）", "original IAT intact ({dlls} DLLs, {funcs} functions)"),
        sections: sec_rows,
        extra: vec![
            ("Steam AppID".to_owned(), hdr.steam_app_id.to_string()),
            ("DRM Flags".to_owned(), format!("0x{:08X}", hdr.flags)),
            (tr!("加密代码段", "Code section").to_owned(), format!("RVA 0x{code_rva:X} (0x{code_size:X} bytes)")),
        ],
        input_size: bytes.len() as u64,
        output_size: out_bytes.len() as u64,
        output_path: None,
        evb_count: 0,
    };

    Ok(UnpackedExe { bytes: out_bytes, report, evb_files: Vec::new() })
}
