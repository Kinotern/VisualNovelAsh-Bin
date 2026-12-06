//! Enigma Protector（x86 / x64）纯静态检测与脱壳模块。
//!
//! 静态解包、配置投影推导、32 位节盐值搜索、IDEA-128 导入表恢复、入口 VM 反虚拟化与加密 EVB 提取
//! 移植自 [enigma-rs](https://github.com/bfloat16/enigma_rs)（Apache-2.0），并合并旧版 4 字节导入标志
//! 格式兼容处理与基于 Windows Direct3D 11 Compute Shader（`cs_5_0`）的零外部依赖 GPU 盐值加速。
//!
//! 从输入字节静态恢复 Loader 的数据流，不启动受保护程序或调用其授权、试用、反调试逻辑。

pub(crate) mod common;
pub(crate) mod devirt;
pub(crate) mod evb;
pub(crate) mod unpack;

use anyhow::{Context as _, Result, ensure};

use super::evb as plain_evb;
use super::pe_util::{PeInfo, u32_le};
use super::{EvbFile, PackerInfo, PackerKind, SectionSummary, UnpackReport, UnpackedExe};
use crate::Task;
use crate::log::{Cat, Line};

pub use devirt::{Architecture as VmArchitecture, NativeCode as VmCode};

/// Find switch-VM entries in a protected PE or an extracted RVA-mapped Loader.
pub fn scan_vm(bytes: &[u8], task: &Task) -> Result<Vec<u32>> {
    let _scope = devirt::budget::task_scope(task);
    task.stage(tr!("Enigma：扫描 VM 入口", "Enigma: scanning VM entries"), 0);
    task.check()?;
    let analysis = devirt::Analysis::parse(bytes);
    task.check()?;
    let entries = analysis?.entries();
    task.put(Line::info(Cat::Unpack, trf!("已找到 {} 个 VM 入口", "Found {} VM entries", entries.len())));
    Ok(entries)
}

/// Recover native code and an Intel-syntax listing for one VM entry.
/// External addresses still refer to the input image; this is not a standalone executable.
pub fn devirtualize_vm(bytes: &[u8], rva: u32, task: &Task) -> Result<VmCode> {
    let _scope = devirt::budget::task_scope(task);
    task.stage(&trf!("Enigma：还原 VM 入口 0x{rva:X}", "Enigma: devirtualizing VM entry 0x{rva:X}"), 0);
    task.check()?;
    let code = devirt::Analysis::parse(bytes).and_then(|analysis| analysis.devirtualize(rva));
    task.check()?;
    let code = code?;
    task.put(
        Line::ok(Cat::Unpack, trf!("已还原 {} 原生代码", "Recovered {} native code", code.architecture.name()))
            .value(crate::log::size(code.bytes().len() as u64)),
    );
    Ok(code)
}

/// 严格依据入口桩与 Taggant / 加载器特征检测 Enigma Protector（绝不凭空节名猜测）。
#[must_use]
pub fn detect(bytes: &[u8], pe: &PeInfo) -> Option<PackerInfo> {
    if pe.sections.len() < 4 {
        return None;
    }
    let last = pe.sections.last()?;
    let last_span = last.virtual_size.max(last.raw_size);
    if pe.entry_point < last.virtual_address || pe.entry_point >= last.virtual_address.saturating_add(last_span) {
        return None;
    }
    let ep_off = pe.rva_to_offset(pe.entry_point)?;
    let head = bytes.get(ep_off..ep_off.checked_add(32)?)?;
    // 严格的 Enigma Protector 桩头：`EB 08 <u32 == last.raw_offset> 00 00 00 00`
    if head[0] != 0xEB || head[1] != 0x08 || u32_le(head, 2)? != last.raw_offset || u32_le(head, 6)? != 0 {
        return None;
    }
    let x86_sig = !pe.is_64 && head.get(10..17) == Some(&[0x60, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x5D]);
    let x64_sig = pe.is_64 && head.get(10..19) == Some(&[0x50, 0x51, 0x52, 0x53, 0x55, 0x56, 0x57, 0x41, 0x50]);
    if !x86_sig && !x64_sig {
        return None;
    }
    let last_slice = bytes.get(last.raw_offset as usize..(last.raw_offset as usize).saturating_add(last.raw_size.min(0x2000) as usize))?;
    let has_tagg = last_slice.get(..4) == Some(b"TAGG") && last_slice.windows(6).any(|w| w == b"Enigma");
    let has_s1 = !pe.is_64 && bytes.get(ep_off..ep_off.checked_add(0x70)?).is_some_and(|w| w.windows(4).any(|p| p == [0x30, 0x10, 0x40, 0x49]));
    if !has_tagg && !has_s1 {
        return None;
    }

    let arch = if pe.is_64 { "x64" } else { "x86" };
    Some(PackerInfo {
        kind: PackerKind::EnigmaProtector,
        name: "Enigma Protector".to_owned(),
        version: arch.to_owned(),
        detail: trf!(
            "末节含 Enigma Taggant 与自解密入口桩 (RVA 0x{:X})，保护 {} 个宿主节",
            "final section contains Enigma Taggant and loader stub (RVA 0x{:X}), protecting {} host sections",
            pe.entry_point,
            pe.sections.len().saturating_sub(2)
        ),
    })
}

/// 纯静态提取 Enigma Protector 内嵌的加密 EVB 虚拟文件（不解密宿主节、不触发盐值搜索）。
pub fn read_encrypted_evb(bytes: &[u8]) -> Result<Vec<EvbFile>> {
    let pe = common::pe::Pe::parse(bytes)?;
    let config = unpack::config::parse(&pe)?;
    let res = evb::extract(&pe, &config)?;
    Ok(res
        .files
        .into_iter()
        .map(|f| EvbFile { path: f.path.to_string_lossy().replace('\\', "/"), original_size: f.data.len() as u64, data: f.data, compressed: false })
        .collect())
}

pub fn unpack(bytes: &[u8], pe_info: &PeInfo, task: &Task) -> Result<UnpackedExe> {
    let _scope = devirt::budget::task_scope(task);
    task.check()?;
    let result = unpack_inner(bytes, pe_info, task);
    // Alternative key/layout probes may reject their candidate on cancellation.
    // Preserve the caller's cancellation result rather than a probe diagnostic.
    task.check()?;
    result
}

fn unpack_inner(bytes: &[u8], pe_info: &PeInfo, task: &Task) -> Result<UnpackedExe> {
    ensure!(detect(bytes, pe_info).is_some(), "{}", tr!("未检测到有效的 Enigma Protector 壳特征", "no valid Enigma Protector signature found"));
    let arch = if pe_info.is_64 { "x64" } else { "x86" };

    task.stage(tr!("Enigma Protector：解析入口桩、Loader 与配置", "Enigma Protector: parsing stub, Loader & config"), 0);
    task.check()?;
    let pe = common::pe::Pe::parse(bytes).context(tr!("PE 结构校验失败", "PE structure validation failed"))?;
    let config = unpack::config::parse(&pe).context(tr!("解析 Enigma Loader 与元数据配置失败", "failed to parse Enigma Loader and metadata config"))?;
    let ctx = config.ctx.as_ref().context(tr!("无法推导 Loader 配置上下文布局", "unknown Enigma Loader ctx layout"))?;
    let layout = config.layout.as_ref().context(tr!("无法推导 Loader 字段布局", "unknown Enigma Loader layout"))?;
    ensure!(
        *ctx.get(layout.machine_suffix).context("machine suffix flag outside Loader context")? == 0,
        "{}",
        tr!(
            "该样本启用了硬件特征绑定的节密钥后缀（machine-dependent suffix），纯静态脱壳无法脱离目标机还原",
            "machine-dependent section key suffix is enabled and cannot be recovered statically"
        )
    );

    let enabled_count = config.descriptors.iter().take_while(|d| d.rva != 0).filter(|d| d.enabled).count();
    task.put(
        Line::info(
            Cat::Unpack,
            trf!(
                "已解析 Enigma Loader ({arch}) 与配置：{} 个启用节 · 投影段 {} 组",
                "Parsed Enigma Loader ({arch}) and config: {} enabled sections · {} projection slices",
                enabled_count,
                layout.copies.len()
            ),
        )
        .value(format!("ctx {} B", ctx.len())),
    );

    task.stage(tr!("Enigma Protector：提取加密节并校验密钥", "Enigma Protector: extracting sections & verifying key"), 0);
    task.check()?;
    let stored = unpack::extract::stored_sections(&pe, &config).context(tr!("提取宿主加密节失败", "failed to extract stored host sections"))?;
    let salt_hit = unpack::search::search(&stored, task)?;
    let salt = salt_hit.as_ref().map(|h| h.salt);
    if let Some(hit) = &salt_hit {
        let mps = hit.checked as f64 / hit.elapsed_secs.max(1e-3) / 1_000_000.0;
        task.put(
            Line::ok(
                Cat::Key,
                trf!(
                    "命中节密钥盐值：0x{:08X} · {} ({:.2} s · {:.1} M/s)",
                    "Found section key salt: 0x{:08X} · {} ({:.2} s · {:.1} M/s)",
                    hit.salt,
                    hit.backend,
                    hit.elapsed_secs,
                    mps
                ),
            )
            .value(format!("0x{:08X}", hit.salt)),
        );
    } else {
        task.put(Line::info(
            Cat::Key,
            tr!("无附加盐值，16 字节配置种子直接通过全部节 CRC-32 校验", "No salt required; 16-byte config seeds passed all section CRC-32 checks"),
        ));
    }

    task.stage(tr!("Enigma Protector：解密解压宿主节并重建 PE", "Enigma Protector: recovering sections & rebuilding PE"), 0);
    task.check()?;
    let recovered = unpack::extract::recover(&stored, salt).context(tr!("解密或解压宿主节失败", "failed to recover host sections"))?;
    drop(stored);
    task.stage(tr!("Enigma Protector：恢复导入表、VM 入口与 PE 目录", "Enigma Protector: recovering imports, VM entry & PE directories"), 0);
    task.check()?;
    let rebuilt = unpack::rebuild::rebuild(&pe, &config, &recovered)
        .context(tr!("重建宿主 PE、导入表或反虚拟化入口失败", "failed to rebuild PE, imports, or devirtualize entry"))?;
    task.check()?;
    if let Some(devirt) = &rebuilt.devirt_summary {
        task.put(Line::info(Cat::Unpack, trf!("已静态反虚拟化入口 VM：{devirt}", "Devirtualized entry VM: {devirt}")));
    }
    task.put(
        Line::info(
            Cat::Unpack,
            trf!(
                "PE 重建完成：OEP=0x{:X} · {} 个 DLL / {} 个导入 · {} 条重定位",
                "Rebuilt PE: OEP=0x{:X} · {} DLLs / {} imports · {} relocations",
                rebuilt.oep,
                rebuilt.import_dlls,
                rebuilt.import_funcs,
                rebuilt.relocations
            ),
        )
        .value(crate::log::size(rebuilt.bytes.len() as u64)),
    );

    let recovered_sizes: std::collections::BTreeMap<_, _> = recovered.iter().map(|r| (r.rva, r.bytes.len() as u64)).collect();
    drop(recovered);

    // Release temporary host sections before materializing embedded files.
    task.stage(tr!("Enigma Protector：检查内嵌 EVB 虚拟容器", "Enigma Protector: checking embedded EVB container"), 0);
    task.check()?;
    let evb_res = evb::extract(&pe, &config)?;
    let (evb_files, evb_confirmed) = if evb_res.confirmed {
        let files: Vec<EvbFile> = evb_res
            .files
            .into_iter()
            .map(|f| EvbFile { path: f.path.to_string_lossy().replace('\\', "/"), original_size: f.data.len() as u64, data: f.data, compressed: false })
            .collect();
        task.put(Line::info(Cat::Unpack, trf!("已解密内嵌 EVB 容器：{} 个虚拟文件", "Decrypted embedded EVB container: {} virtual files", files.len())));
        (files, true)
    } else if let Some(off) = plain_evb::find_evb_offset(bytes, pe_info) {
        let files = plain_evb::parse_evb_container(&bytes[off..]).context(tr!("已定位的 EVB 容器解析失败", "failed to parse the located EVB container"))?;
        (files, true)
    } else {
        (Vec::new(), false)
    };

    // 整理各节摘要
    let loader_rva = config.loader.as_deref().and_then(|img| unpack::imports::engine_section(&pe, img).ok()).map_or(u32::MAX, |s| s.rva);
    let mut sec_rows = Vec::new();
    for s in &pe_info.sections {
        if s.virtual_address >= loader_rva {
            sec_rows.push(SectionSummary {
                name: if s.name.is_empty() { "(enigma)".to_owned() } else { s.name.clone() },
                rva: s.virtual_address,
                packed_size: u64::from(s.raw_size),
                unpacked_size: 0,
                note: tr!("已剥离壳节", "stripped loader section").to_owned(),
            });
            continue;
        }
        let rec = recovered_sizes.get(&s.virtual_address);
        let unpacked_size = rec.copied().unwrap_or(u64::from(s.raw_size));
        let note = if rec.is_some() {
            tr!("已静态解密展开", "statically decrypted & expanded").to_owned()
        } else if s.name == ".rsrc" {
            tr!("保留原资源节", "preserved .rsrc").to_owned()
        } else {
            tr!("保留原宿主节", "preserved host section").to_owned()
        };
        sec_rows.push(SectionSummary {
            name: if s.name.is_empty() { format!("sec@{:X}", s.virtual_address) } else { s.name.clone() },
            rva: s.virtual_address,
            packed_size: u64::from(s.raw_size),
            unpacked_size,
            note,
        });
    }

    let key_summary = match &salt_hit {
        Some(hit) => {
            trf!("元数据 MD5-XOR + 节 16B 种子 + Salt 0x{:08X}（MD5 拼接 32B RC4）", "Metadata MD5-XOR + 16B section seeds + Salt 0x{:08X} (32B RC4)", hit.salt)
        }
        None => tr!("元数据 MD5-XOR + 节 16B RC4 种子（无附加盐值）", "Metadata MD5-XOR + 16B RC4 section seeds (no salt)").to_owned(),
    };
    let key_source = match &salt_hit {
        Some(hit) => trf!("静态 Loader 投影 + {} 搜索命中", "Static Loader projection + {} search", hit.backend),
        None => tr!("静态 Loader Token VM 投影与节 MD5 校验", "Static Loader token VM projection & section MD5").to_owned(),
    };

    let mut extra = Vec::new();
    if let Some(hit) = &salt_hit {
        let mps = hit.checked as f64 / hit.elapsed_secs.max(1e-3) / 1_000_000.0;
        extra.push((tr!("盐值搜索", "Salt search").to_owned(), format!("0x{:08X} · {} ({:.2} s · {:.1} M/s)", hit.salt, hit.backend, hit.elapsed_secs, mps)));
    }
    if let Some(devirt) = rebuilt.devirt_summary {
        extra.push((tr!("入口 VM 反虚拟化", "Entry VM devirt").to_owned(), devirt));
    }
    if rebuilt.relocations > 0 {
        extra.push((tr!("重定位项", "Relocations").to_owned(), rebuilt.relocations.to_string()));
    }
    if rebuilt.runtime_functions > 0 {
        extra.push((tr!("x64 异常表 (.pdata)", "x64 runtime functions").to_owned(), rebuilt.runtime_functions.to_string()));
    }
    if !evb_confirmed {
        extra.push((
            tr!("EVB 状态", "EVB status").to_owned(),
            tr!("未检测到内嵌 EVB 容器（仅确认宿主 EXE 还原）", "no embedded EVB container detected (EXE recovery confirmed)").to_owned(),
        ));
    }

    let report = UnpackReport {
        packer: PackerKind::EnigmaProtector,
        packer_name: "Enigma Protector".to_owned(),
        packer_version: arch.to_owned(),
        compression: "RC4 + Enigma LZ (aPLib) + E8/E9/FF25 + IDEA-128".to_owned(),
        key_summary,
        key_source,
        oep: rebuilt.oep,
        packed_ep: pe_info.entry_point,
        iat_summary: trf!(
            "IDEA-128 静态还原（{} 个 DLL，{} 个函数）",
            "IDEA-128 static recovery ({} DLLs, {} functions)",
            rebuilt.import_dlls,
            rebuilt.import_funcs
        ),
        sections: sec_rows,
        extra,
        input_size: bytes.len() as u64,
        output_size: rebuilt.bytes.len() as u64,
        output_path: None,
        evb_count: evb_files.len(),
    };

    Ok(UnpackedExe { bytes: rebuilt.bytes, report, evb_files })
}

#[cfg(test)]
#[path = "../../../test/enigma/mod.rs"]
mod tests;
