//! MPRESS（x86 / x64，支持 LZMA1 与 LZMAT）纯净静态脱壳器。
//!
//! 已对照真实加壳 PE（`.MPRESS1` + `.MPRESS2`）核验：
//! 1. `.MPRESS1` 以 6 字节头开始（`unpacked_pages: u16 << 12`、`packed_size: u32`）：
//!    - LZMA1 变体：`[6..8]` 编码 `pb = (b0 >> 4) & 0xF`、`lp = b0 & 0xF`、`lc = b1`，
//!      后接裸 LZMA1 比特流（5 字节区间编码器头 + 载荷）。
//!    - LZMAT 变体：`[6..]` 直接为 LZMAT 压缩流。
//! 2. 对 `0..unpacked_size - 0x1000` 逆向还原 E8/E9 CALL/JMP 相对地址滤波。
//! 3. 跟随 `.MPRESS2` 桩末尾的 `JMP rel32` 进入解压后 `.MPRESS1` 内的 stage-2 桩，
//!    提取真实 OEP（x86 为 `POPAD; JMP rel32`，x64 为 `JMP rel32`）并解析 MPRESS 紧凑导入表
//!    （`delta_iat`、DLL 名、函数名或 `<= 0x20` + `u16` 序号，`-1` 结束）。
//! 4. 重建标准 PE 映像（含 `.idata` 导入目录与就地 FirstThunk 槽位），
//!    保持 `.rsrc` 原 RVA 与附加 overlay 不变。

use anyhow::{Context as _, Result, bail, ensure};

use super::codec::{lzma1_decompress, lzmat_decompress};
use super::pe_util::{
    ImportDll, ImportFunc, PeInfo, RebuiltSection, SCN_CNT_CODE, SCN_CNT_INITIALIZED_DATA, SCN_MEM_EXECUTE, SCN_MEM_READ, SCN_MEM_WRITE, i32_le, rebuild_pe,
    u16_le, u32_le,
};
use super::{PackerInfo, PackerKind, SectionSummary, UnpackReport, UnpackedExe};

/// 严格依据 `.MPRESS1` + `.MPRESS2` 节表项及位于 `.MPRESS2` 内的入口点检测 MPRESS。
#[must_use]
pub fn detect(bytes: &[u8], pe: &PeInfo) -> Option<PackerInfo> {
    let m1 = pe.sections.iter().find(|s| s.name == ".MPRESS1")?;
    let m2 = pe.sections.iter().find(|s| s.name == ".MPRESS2")?;
    // 入口点必须位于 `.MPRESS2` 节内。
    let m2_span = m2.virtual_size.max(m2.raw_size);
    if pe.entry_point < m2.virtual_address || pe.entry_point >= m2.virtual_address.saturating_add(m2_span) {
        return None;
    }
    let m1_raw = bytes.get(m1.raw_offset as usize..(m1.raw_offset as usize).saturating_add(m1.raw_size as usize))?;
    if m1_raw.len() < 16 {
        return None;
    }
    let arch = if pe.is_64 { "x64" } else { "x86" };
    let algo = if is_lzma_stub(bytes, pe, m2) { "LZMA" } else { "LZMAT" };
    Some(PackerInfo {
        kind: PackerKind::Mpress,
        name: "MPRESS".to_owned(),
        version: format!("v2.x ({arch}, {algo})"),
        detail: trf!(
            "节 .MPRESS1（压缩 0x{:X} → 展开 0x{:X}）+ 入口在 .MPRESS2 (RVA 0x{:X})",
            ".MPRESS1 (packed 0x{:X} -> unpacked 0x{:X}) + EP in .MPRESS2 (RVA 0x{:X})",
            m1.raw_size,
            m1.virtual_size,
            pe.entry_point
        ),
    })
}

/// 判断 `.MPRESS2` 桩是否使用 LZMA 解压（匹配 `(b0 & 0xF0, b0 & 0x0F, b1)` 属性解包指令
/// `and cl, 0xF0; and al, 0x0F` = `80 E1 F0 24 0F` 或其 x64 等价序列）。
fn is_lzma_stub(bytes: &[u8], pe: &PeInfo, m2: &super::pe_util::PeSection) -> bool {
    let Some(ep_off) = pe.rva_to_offset(pe.entry_point) else {
        return true;
    };
    let m2_end = (m2.raw_offset as usize).saturating_add(m2.raw_size as usize).min(bytes.len());
    let stub = bytes.get(ep_off..m2_end.min(ep_off.saturating_add(0x100))).unwrap_or_default();
    // x86 MPRESS LZMA 桩用 `80 E1 F0 24 0F` 解码 `(pb<<4|lp)`；x64 用 `80 E1 F0 24 0F` 或 `40 80 E1 F0`。
    if stub.windows(5).any(|w| w == [0x80, 0xE1, 0xF0, 0x24, 0x0F]) {
        return true;
    }
    // 同时检查 `.MPRESS1` 头部：LZMA 流的 `byte[8]` 恒为 `0x00`（区间编码器前导零）且 `lc/lp/pb` 合法。
    if let Some(m1) = pe.sections.iter().find(|s| s.name == ".MPRESS1")
        && let Some(m1_data) = bytes.get(m1.raw_offset as usize..(m1.raw_offset as usize).saturating_add(16))
    {
        let b0 = m1_data[6];
        let b1 = m1_data[7];
        let pb = (b0 >> 4) & 0x0F;
        let lp = b0 & 0x0F;
        let lc = b1;
        return pb <= 4 && lp <= 4 && lc <= 8 && m1_data[8] == 0;
    }
    false
}

/// 逆向还原 MPRESS 的 E8/E9 相对 CALL/JMP 地址滤波（对照 `0x88B3AF..0x88B3DE`）。
fn reverse_e8_e9(buf: &mut [u8], unpacked_size: usize) -> usize {
    let limit = unpacked_size.saturating_sub(0x1000).min(buf.len());
    let mut fixups = 0usize;
    let mut i = 0usize;
    while i < limit {
        let op = buf[i];
        i += 1;
        if (op & 0xFE) != 0xE8 {
            continue;
        }
        if i + 4 > buf.len() {
            break;
        }
        let ebx = i as i32;
        let edx = limit as i32;
        let Some(val) = i32_le(buf, i) else { break };
        let patched = if val >= 0 {
            if val < edx { Some(val.wrapping_sub(ebx)) } else { None }
        } else if val.wrapping_add(ebx) >= 0 {
            Some(val.wrapping_add(edx).wrapping_sub(ebx))
        } else {
            None
        };
        if let Some(v) = patched {
            buf[i..i + 4].copy_from_slice(&v.to_le_bytes());
            fixups += 1;
        }
        i += 4;
    }
    fixups
}

/// 追踪 `.MPRESS2` 桩以定位 `.MPRESS1` 内的 stage-2 桩 RVA。
fn find_stage2_rva(bytes: &[u8], pe: &PeInfo, m1_va: u32, m1_end: u32, m2: &super::pe_util::PeSection) -> Result<u32> {
    let ep_off = pe.rva_to_offset(pe.entry_point).context(tr!("找不到 .MPRESS2 入口偏移", "cannot locate .MPRESS2 entry offset"))?;
    let m2_raw = m2.raw_offset as usize;
    let m2_end = m2_raw.saturating_add(m2.raw_size as usize).min(bytes.len());

    // 在 `.MPRESS2` 解压桩末尾附近查找 `call $+5; pop eax; add eax, imm32; jmp rel32`
    // （`E8 00 00 00 00 58 05 xx xx xx xx E9 yy yy yy yy`）。
    let scan_end = ep_off.saturating_add(0x200).min(m2_end);
    let stub = bytes.get(ep_off..scan_end).unwrap_or_default();
    let mut jump_target_rva: Option<u32> = None;
    for k in 0..stub.len().saturating_sub(15) {
        if stub[k..k + 6] == [0xE8, 0x00, 0x00, 0x00, 0x00, 0x58] && stub[k + 6] == 0x05 && stub[k + 11] == 0xE9 {
            let jmp_rva = pe.entry_point + (k as u32) + 11;
            if let Some(rel) = i32_le(stub, k + 12) {
                let target = jmp_rva.wrapping_add(5).wrapping_add_signed(rel);
                jump_target_rva = Some(target);
                break;
            }
        }
    }
    // 若目标为 `.MPRESS2` 内的一跳跳板（如 `0x48BE8C: jmp rel32`），则再跟进一次 `E9`。
    if let Some(t1) = jump_target_rva {
        if t1 >= m1_va && t1 < m1_end {
            return Ok(t1);
        }
        if let Some(t1_off) = pe.rva_to_offset(t1)
            && bytes.get(t1_off) == Some(&0xE9)
            && let Some(rel) = i32_le(bytes, t1_off + 1)
        {
            let t2 = t1.wrapping_add(5).wrapping_add_signed(rel);
            if t2 >= m1_va && t2 < m1_end {
                return Ok(t2);
            }
        }
    }

    // 严格回退（非启发式）：检查 EP 处 `call $+5; pop eax; add eax, imm32` 所指 `.MPRESS2` 描述符紧前的 `E9 rel32`。
    if stub.len() >= 12
        && stub[1..7] == [0xE8, 0x00, 0x00, 0x00, 0x00, 0x58]
        && stub[7] == 0x05
        && let Some(imm) = i32_le(stub, 8)
    {
        let desc_rva = pe.entry_point.wrapping_add(6).wrapping_add_signed(imm);
        if let Some(desc_off) = pe.rva_to_offset(desc_rva)
            && desc_off >= 5
            && bytes.get(desc_off - 5) == Some(&0xE9)
            && let Some(rel) = i32_le(bytes, desc_off - 4)
        {
            let t = desc_rva.wrapping_add_signed(rel);
            if t >= m1_va && t < m1_end {
                return Ok(t);
            }
        }
    }

    bail!("{}", tr!("无法从 .MPRESS2 壳入口定位二阶段解包桩", "cannot locate stage-2 stub from .MPRESS2 entry"))
}

/// 从解压后 `.MPRESS1` 的 MPRESS stage-2 桩中提取真实 OEP 与紧凑导入表 RVA。
fn parse_stage2(unpacked: &[u8], m1_va: u32, stage2_rva: u32) -> Result<(u32, Option<u32>)> {
    let off = (stage2_rva - m1_va) as usize;
    let win = unpacked.get(off..off.saturating_add(0x200).min(unpacked.len())).context(tr!("二阶段桩越界", "stage-2 stub out of bounds"))?;

    // 1. OEP：x86 以 `popad; jmp rel32`（`61 E9 xx xx xx xx`）收尾。
    let mut oep: Option<u32> = None;
    for k in 0..win.len().saturating_sub(6) {
        if win[k] == 0x61
            && win[k + 1] == 0xE9
            && let Some(rel) = i32_le(win, k + 2)
        {
            let target = stage2_rva.wrapping_add(k as u32 + 6).wrapping_add_signed(rel);
            if target >= m1_va && target < m1_va + unpacked.len() as u32 {
                oep = Some(target);
                break;
            }
        }
    }
    // x64 变体：`popfq` / `pop r15..rax` 后接 `E9 rel32`
    if oep.is_none() {
        for k in 0..win.len().saturating_sub(5) {
            if win[k] == 0xE9
                && k >= 2
                && (win[k - 1] == 0x58 || win[k - 1] == 0x5D || win[k - 1] == 0x9D)
                && let Some(rel) = i32_le(win, k + 1)
            {
                let target = stage2_rva.wrapping_add(k as u32 + 5).wrapping_add_signed(rel);
                if target >= m1_va && target < m1_va + unpacked.len() as u32 {
                    oep = Some(target);
                    break;
                }
            }
        }
    }
    let oep = oep.context(tr!("无法在 MPRESS 二阶段桩中找到原入口点（OEP）", "cannot locate OEP in MPRESS stage-2 stub"))?;

    // 2. 紧凑导入表指针：`call $+5; pop eax; add eax, imm32; mov esi, [eax]; add esi, eax`
    // （`E8 00 00 00 00 58 05 xx xx xx xx 8B 30 03 F0`）
    let mut imp_rva: Option<u32> = None;
    for k in 0..win.len().saturating_sub(15) {
        if win[k..k + 7] == [0xE8, 0x00, 0x00, 0x00, 0x00, 0x58, 0x05]
            && win[k + 11..k + 15] == [0x8B, 0x30, 0x03, 0xF0]
            && let Some(imm) = i32_le(win, k + 7)
        {
            let ptr_rva = stage2_rva.wrapping_add(k as u32 + 5).wrapping_add_signed(imm);
            if ptr_rva >= m1_va {
                let ptr_off = (ptr_rva - m1_va) as usize;
                if let Some(delta) = i32_le(unpacked, ptr_off) {
                    let table_rva = ptr_rva.wrapping_add_signed(delta);
                    if table_rva >= m1_va && table_rva < m1_va + unpacked.len() as u32 {
                        imp_rva = Some(table_rva);
                        break;
                    }
                }
            }
        }
    }

    Ok((oep, imp_rva))
}

/// 解析位于 `unpacked`（基址 `m1_va`）内 `imp_rva` 处的 MPRESS 紧凑导入表。
fn parse_compact_imports(unpacked: &[u8], m1_va: u32, imp_rva: u32, is_64: bool) -> Result<Vec<ImportDll>> {
    let mut pos = (imp_rva - m1_va) as usize;
    let mut edi = imp_rva;
    let ptr_step = if is_64 { 8u32 } else { 4u32 };
    let mut dlls = Vec::new();

    while pos + 4 <= unpacked.len() {
        let Some(delta) = i32_le(unpacked, pos) else { break };
        pos += 4;
        if delta == -1 {
            break;
        }
        edi = edi.wrapping_add_signed(delta);
        let first_thunk_rva = edi;

        let Some(rel_end) = unpacked.get(pos..).and_then(|s| s.iter().position(|&b| b == 0)) else {
            bail!("{}", tr!("MPRESS 导入表 DLL 名缺少终止符", "unterminated DLL name in MPRESS import table"));
        };
        let dll_name = String::from_utf8_lossy(&unpacked[pos..pos + rel_end]).into_owned();
        pos += rel_end + 1;

        let mut funcs = Vec::new();
        while pos < unpacked.len() {
            let b = unpacked[pos];
            pos += 1;
            if b == 0 {
                break;
            }
            if b <= 0x20 {
                let ord = u16_le(unpacked, pos).context(tr!("MPRESS 序号导入截断", "truncated MPRESS ordinal import"))?;
                pos += 2;
                funcs.push(ImportFunc::Ordinal(ord));
            } else {
                let start = pos - 1;
                let Some(fend) = unpacked.get(start..).and_then(|s| s.iter().position(|&c| c == 0)) else {
                    bail!("{}", tr!("MPRESS 导入表函数名缺少终止符", "unterminated proc name in MPRESS import table"));
                };
                let name = String::from_utf8_lossy(&unpacked[start..start + fend]).into_owned();
                pos = start + fend + 1;
                funcs.push(ImportFunc::Name(name));
            }
            edi = edi.wrapping_add(ptr_step);
        }
        if !dll_name.is_empty() && !funcs.is_empty() {
            dlls.push(ImportDll { dll_name, first_thunk_rva, funcs });
        }
    }
    Ok(dlls)
}

pub fn unpack(bytes: &[u8], pe: &PeInfo, task: &crate::Task) -> Result<UnpackedExe> {
    use crate::log::{Cat, Line, size};

    let m1 = pe.sections.iter().find(|s| s.name == ".MPRESS1").context(tr!("缺少 .MPRESS1 节", "missing .MPRESS1 section"))?;
    let m2 = pe.sections.iter().find(|s| s.name == ".MPRESS2").context(tr!("缺少 .MPRESS2 节", "missing .MPRESS2 section"))?;
    let m1_start = m1.raw_offset as usize;
    let m1_end = m1_start.saturating_add(m1.raw_size as usize);
    let m1_raw = bytes.get(m1_start..m1_end).context(tr!(".MPRESS1 原始数据越界", ".MPRESS1 raw data out of bounds"))?;
    ensure!(m1_raw.len() >= 16, "{}", tr!(".MPRESS1 头不完整", "truncated .MPRESS1 header"));

    let unp_pages = u16_le(m1_raw, 0).unwrap_or(0) as usize;
    let unpacked_size = unp_pages << 12;
    let packed_size = u32_le(m1_raw, 2).unwrap_or(0) as usize;
    ensure!(
        unpacked_size > 0 && unpacked_size <= (256 << 20),
        "{}",
        trf!(".MPRESS1 展开大小异常（0x{unpacked_size:X}）", "invalid .MPRESS1 unpacked size (0x{unpacked_size:X})")
    );
    ensure!(
        6 + packed_size <= m1_raw.len(),
        "{}",
        trf!(".MPRESS1 压缩数据截断（需要 {}，仅有 {}）", ".MPRESS1 packed payload truncated (need {}, have {})", 6 + packed_size, m1_raw.len())
    );

    task.stage(tr!("MPRESS：解压 .MPRESS1 载荷", "MPRESS: decompressing .MPRESS1 payload"), 0);
    task.check()?;
    let lzma_mode = is_lzma_stub(bytes, pe, m2);
    let (mut unpacked, algo_desc) = if lzma_mode {
        let b0 = m1_raw[6];
        let b1 = m1_raw[7];
        let pb = (b0 >> 4) & 0x0F;
        let lp = b0 & 0x0F;
        let lc = b1;
        let stream = &m1_raw[8..6 + packed_size];
        let dec = lzma1_decompress(stream, unpacked_size, lc, lp, pb).context(tr!("MPRESS LZMA1 解压失败", "MPRESS LZMA1 decompression failed"))?;
        (dec, format!("LZMA1 (lc={lc}, lp={lp}, pb={pb})"))
    } else {
        let stream = &m1_raw[6..6 + packed_size];
        let dec = lzmat_decompress(stream, unpacked_size).context(tr!("MPRESS LZMAT 解压失败", "MPRESS LZMAT decompression failed"))?;
        (dec, "LZMAT".to_owned())
    };
    task.put(Line::info(Cat::Unpack, trf!("解压 .MPRESS1 完成（{algo_desc}）", "Decompressed .MPRESS1 ({algo_desc})")).value(format!(
        "{} → {}",
        size(packed_size as u64),
        size(unpacked.len() as u64)
    )));

    task.check()?;
    let fixups = reverse_e8_e9(&mut unpacked, unpacked_size);
    let stage2_rva = find_stage2_rva(bytes, pe, m1.virtual_address, m1.virtual_address + unpacked.len() as u32, m2)?;
    let (oep, compact_imp_rva) = parse_stage2(&unpacked, m1.virtual_address, stage2_rva)?;
    task.put(
        Line::info(
            Cat::Unpack,
            trf!(
                "逆 E8/E9 过滤完成并定位二阶段桩：stage2=0x{stage2_rva:X} · OEP=0x{oep:X}",
                "Reversed E8/E9 filter & located stage-2: stage2=0x{stage2_rva:X} · OEP=0x{oep:X}"
            ),
        )
        .value(trf!("还原 {fixups} 处", "{fixups} fixups")),
    );

    task.stage(tr!("MPRESS：解析紧缩导入表并重建 PE", "MPRESS: parsing compact imports & rebuilding PE"), 0);
    let imports = match compact_imp_rva {
        Some(rva) => parse_compact_imports(&unpacked, m1.virtual_address, rva, pe.is_64)?,
        None => Vec::new(),
    };
    let dll_count = imports.len();
    let func_count: usize = imports.iter().map(|d| d.funcs.len()).sum();
    task.put(
        Line::info(Cat::Unpack, trf!("解析紧缩导入表完成（RVA 0x{:X}）", "Parsed compact import table (RVA 0x{:X})", compact_imp_rva.unwrap_or(0)))
            .value(trf!("{dll_count} DLL / {func_count} 函数", "{dll_count} DLLs / {func_count} funcs")),
    );

    // 组装输出节表：解压后的 `.MPRESS1`（命名为 `.text`）+ 其余非 MPRESS 节（`.rsrc` 等）
    let mut new_sections = Vec::new();
    new_sections.push(RebuiltSection::named(
        ".text",
        m1.virtual_address,
        m1.virtual_size.max(unpacked.len() as u32),
        unpacked,
        SCN_CNT_CODE | SCN_CNT_INITIALIZED_DATA | SCN_MEM_EXECUTE | SCN_MEM_READ | SCN_MEM_WRITE,
    ));
    for s in &pe.sections {
        if s.name == ".MPRESS1" || s.name == ".MPRESS2" {
            continue;
        }
        let s_raw = if s.raw_size > 0 {
            bytes.get(s.raw_offset as usize..(s.raw_offset as usize).saturating_add(s.raw_size as usize)).unwrap_or_default().to_vec()
        } else {
            Vec::new()
        };
        new_sections.push(RebuiltSection {
            raw_name: s.raw_name,
            virtual_address: s.virtual_address,
            virtual_size: s.virtual_size,
            data: s_raw,
            characteristics: s.characteristics,
        });
    }

    let out_bytes = rebuild_pe(bytes, pe, new_sections, oep, (!imports.is_empty()).then_some(imports.as_slice()), true, true)?;
    let out_pe = PeInfo::parse(&out_bytes)?;

    let mut sec_rows = vec![SectionSummary {
        name: ".MPRESS1 → .text".to_owned(),
        rva: m1.virtual_address,
        packed_size: packed_size as u64,
        unpacked_size: unpacked_size as u64,
        note: trf!("E8/E9 还原 {fixups} 处", "{fixups} E8/E9 fixups"),
    }];
    for s in &out_pe.sections {
        if s.name != ".text" {
            sec_rows.push(SectionSummary {
                name: s.name.clone(),
                rva: s.virtual_address,
                packed_size: u64::from(s.raw_size),
                unpacked_size: u64::from(s.virtual_size.max(s.raw_size)),
                note: if s.name == ".idata" {
                    trf!("重建导入表（{dll_count} DLL / {func_count} 函数）", "rebuilt IAT ({dll_count} DLLs / {func_count} funcs)")
                } else {
                    tr!("保留原节", "preserved").to_owned()
                },
            });
        }
    }

    let report = UnpackReport {
        packer: PackerKind::Mpress,
        packer_name: "MPRESS".to_owned(),
        packer_version: format!("v2.x ({})", if pe.is_64 { "x64" } else { "x86" }),
        compression: algo_desc,
        key_summary: tr!("无（仅压缩 + E8/E9 变换）", "None (compression + E8/E9 filter)").to_owned(),
        key_source: format!(".MPRESS1+0x06 / .MPRESS2 EP 0x{:X}", pe.entry_point),
        oep,
        packed_ep: pe.entry_point,
        iat_summary: if dll_count > 0 {
            trf!(
                "已重建标准 .idata（{dll_count} 个 DLL，{func_count} 个函数，紧缩表 RVA 0x{:X}）",
                "rebuilt .idata ({dll_count} DLLs, {func_count} functions, compact table RVA 0x{:X})",
                compact_imp_rva.unwrap_or(0)
            )
        } else {
            tr!("未检测到紧缩导入表（保留原表）", "no compact import table found (original kept)").to_owned()
        },
        sections: sec_rows,
        extra: vec![(tr!("二阶段桩 RVA", "Stage-2 stub RVA").to_owned(), format!("0x{stage2_rva:X}"))],
        input_size: bytes.len() as u64,
        output_size: out_bytes.len() as u64,
        output_path: None,
        evb_count: 0,
    };

    Ok(UnpackedExe { bytes: out_bytes, report, evb_files: Vec::new() })
}
