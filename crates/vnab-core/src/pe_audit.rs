//! PE（`.exe` / `.dll`）保存前自动审查、失效数字签名清理、CheckSum 重算与控制台规范化报告。
//!
//! 覆盖修改或静态脱壳输出 PE 时可能出现的全部结构风险：
//! 1. MZ / PE32 / PE32+ 头、节表边界、`SizeOfImage` 与虚拟地址重叠；
//! 2. 入口点（`AddressOfEntryPoint`）落在合法可执行节内；
//! 3. 数据目录（导入表 / 资源 / 重定位 / TLS / LoadConfig / IAT / 异常 / 调试等）RVA 解析与导入 DLL 可读性；
//! 4. `UpdateResourceW` 等操作导致 `.rsrc` 之后节区（如 `.reloc` / `.bind` / 自定义节）虚拟地址移动时，
//!    精准扫描基线入口点、全部数据目录与重定位项，判断是否造成悬空引用（有引用则拦截报错，无引用则告警说明）；
//! 5. 失效 Authenticode 数字签名目录（`DataDirectory[4]`）自动清除与尾部证书剥离（仅在确认 `WIN_CERTIFICATE` 结构后截断，绝不破坏普通附加数据）；
//! 6. 非零 `OptionalHeader.CheckSum` 自动按 Windows PE 算法重算；
//! 7. 尾部附加数据（Overlay）完整性核验；
//! 8. 脱壳态保持（确认未回退到加壳映像）。

use std::path::{Path, PathBuf};

use crate::log::{Cat, Group, Line, Pairs, Record, Table, path as log_path, size};
pub use crate::unpack::pe_util::compute_pe_checksum;
use crate::unpack::pe_util::{
    IMAGE_DIRECTORY_ENTRY_BASERELOC, IMAGE_DIRECTORY_ENTRY_EXPORT, IMAGE_DIRECTORY_ENTRY_IAT, IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_DIRECTORY_ENTRY_RESOURCE,
    IMAGE_DIRECTORY_ENTRY_TLS, IMAGE_FILE_DLL, PeInfo, PeSection, SCN_MEM_EXECUTE, align_up, read_ascii_cstr, u16_le, u32_le, u64_le,
};

const IMAGE_DIRECTORY_ENTRY_EXCEPTION: usize = 3;
const IMAGE_DIRECTORY_ENTRY_SECURITY: usize = 4;
const IMAGE_DIRECTORY_ENTRY_DEBUG: usize = 6;
const IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG: usize = 10;
const IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT: usize = 13;
const IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR: usize = 14;

/// 单项自动审查结果级别。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuditLevel {
    Ok,
    Warn,
    Error,
}

impl AuditLevel {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => tr!("通过", "OK"),
            Self::Warn => tr!("警告", "Warn"),
            Self::Error => tr!("失败", "Error"),
        }
    }
}

/// 单条审查记录。
#[derive(Debug, Clone)]
pub struct AuditItem {
    pub name: String,
    pub level: AuditLevel,
    pub detail: String,
}

/// PE 保存自动审查报告（支持附加引擎专属载荷审查项并输出为规范化控制台 `Group`）。
#[derive(Debug, Clone)]
pub struct PeAuditReport {
    pub target_path: PathBuf,
    pub base_label: String,
    pub input_size: u64,
    pub output_size: u64,
    pub arch: String,
    pub section_count: usize,
    pub entry_point: u32,
    pub entry_section: String,
    pub overlay_note: String,
    pub security_note: String,
    pub payload_note: Option<String>,
    pub items: Vec<AuditItem>,
}

impl PeAuditReport {
    /// 新增一条引擎专属或上下文审查项（如 TJS2 寄存器帧 / Hxv4 解密回读 / 资源字节一致）。
    pub fn push_item(&mut self, name: impl Into<String>, level: AuditLevel, detail: impl Into<String>) {
        self.items.push(AuditItem { name: name.into(), level, detail: detail.into() });
    }

    #[must_use]
    pub fn has_errors(&self) -> bool {
        self.items.iter().any(|i| i.level == AuditLevel::Error)
    }

    #[must_use]
    pub fn has_warnings(&self) -> bool {
        self.items.iter().any(|i| i.level == AuditLevel::Warn)
    }

    #[must_use]
    pub fn first_error(&self) -> Option<&str> {
        self.items.iter().find(|i| i.level == AuditLevel::Error).map(|i| i.detail.as_str())
    }

    /// 生成结构化控制台记录（`Group` + `Pairs` + `Table`）。
    #[must_use]
    pub fn to_log_records(&self, title: &str, bases: &[&Path]) -> Vec<Record> {
        let errs = self.items.iter().filter(|i| i.level == AuditLevel::Error).count();
        let warns = self.items.iter().filter(|i| i.level == AuditLevel::Warn).count();
        let ok_cnt = self.items.iter().filter(|i| i.level == AuditLevel::Ok).count();
        let summary_val = if self.input_size > 0 && self.input_size != self.output_size {
            format!("{} → {}", size(self.input_size), size(self.output_size))
        } else {
            size(self.output_size)
        };
        let head = if errs > 0 {
            Line::error(Cat::Verify, trf!("{title}（审查未通过：{errs} 项失败）", "{title} (audit failed: {errs} errors)")).value(summary_val)
        } else if warns > 0 {
            Line::warn(Cat::Save, trf!("{title}（审查通过，{warns} 项警告）", "{title} (audit passed with {warns} warnings)")).value(summary_val)
        } else {
            Line::ok(Cat::Save, trf!("{title}（审查 {ok_cnt} 项全部通过）", "{title} ({ok_cnt} audit checks passed)")).value(summary_val)
        };

        let mut pairs = Pairs::new(tr!("PE 保存自动审查", "PE Save Auto-Audit"));
        pairs.add(tr!("输出文件", "Output file"), log_path(&self.target_path, bases));
        if !self.base_label.is_empty() {
            pairs.add(tr!("基底来源", "Base PE"), &self.base_label);
        }
        if let Some(p) = &self.payload_note {
            pairs.add(tr!("目标载荷", "Target payload"), p);
        }
        let ep_desc = if self.entry_point == 0 {
            tr!("无（DLL/无入口）", "None (DLL)").to_owned()
        } else if self.entry_section.is_empty() {
            format!("0x{:X}", self.entry_point)
        } else {
            format!("0x{:X} ({})", self.entry_point, self.entry_section)
        };
        pairs.add(tr!("PE 结构", "PE layout"), format!("{} · {} · EP {ep_desc}", self.arch, crate::log::items(self.section_count, "个节", "sections")));
        if !self.overlay_note.is_empty() {
            pairs.add(tr!("附加数据", "Overlay"), &self.overlay_note);
        }
        if !self.security_note.is_empty() {
            pairs.add(tr!("校验和 / 签名", "CheckSum / Sig"), &self.security_note);
        }

        let mut group = Group::new(head).open().all().with(pairs);
        if !self.items.is_empty() {
            let mut tbl = Table::new(&[tr!("审查项", "Check"), tr!("结果", "Status"), tr!("详情", "Detail")]);
            for item in &self.items {
                tbl.row([item.name.clone(), item.level.label().to_owned(), item.detail.clone()]);
            }
            group = group.with(tbl);
        }
        vec![group.into()]
    }
}

/// 生成修改后 PE 的默认 `.crack.<ext>` 输出文件名（若原文件已以 `.crack.<ext>` 结尾则不重复拼接）。
#[must_use]
pub fn default_crack_name(src: &Path) -> String {
    let stem = src.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "out".to_owned());
    let ext = src.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_else(|| "exe".to_owned());
    if stem.to_ascii_lowercase().ends_with(".crack") { format!("{stem}.{ext}") } else { format!("{stem}.crack.{ext}") }
}

/// 判断两路径是否指向磁盘上同一个文件（用于严格阻止覆盖原始游戏 PE）。
#[must_use]
pub fn is_same_file_path(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => {
            #[cfg(windows)]
            {
                a.to_string_lossy().eq_ignore_ascii_case(&b.to_string_lossy())
            }
            #[cfg(not(windows))]
            {
                false
            }
        }
    }
}

/// 将已通过自动审查的 PE 字节原子写入用户选定的输出路径 `out_path`（可位于工作目录或游戏根目录的 `xxx.crack.exe`）。
///
/// 严格禁止覆盖原始 PE `orig_path`；显式用户保存不经 `fsx::protect` 拦截（与静态脱壳 `unpack::unpack_file` 一致）。
pub fn write_pe_output(out_path: &Path, orig_path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    use anyhow::Context as _;
    anyhow::ensure!(
        !is_same_file_path(out_path, orig_path),
        "{}",
        tr!(
            "拒绝覆盖原可执行文件，请保存到工作目录或其他文件名（如 xxx.crack.exe）",
            "Refusing to overwrite original executable; save to work folder or another filename (e.g. xxx.crack.exe)"
        )
    );
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).with_context(|| trf!("无法创建目录 {}", "cannot create directory {}", parent.display()))?;
    }
    let stem = out_path.file_name().map_or_else(|| "patched.exe".to_owned(), |n| n.to_string_lossy().into_owned());
    let nonce = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = out_path.with_file_name(format!(".{stem}.{}.{nonce}.tmp", std::process::id()));
    if let Err(e) = std::fs::write(&tmp, bytes).with_context(|| trf!("无法写入临时文件 {}", "cannot write temp file {}", tmp.display())) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if out_path.exists()
        && let Err(e) = std::fs::remove_file(out_path)
            .with_context(|| trf!("无法替换目标文件 {}（可能正在运行）", "cannot replace {} (file may be in use)", out_path.display()))
    {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, out_path).with_context(|| trf!("无法写入 {}", "cannot write {}", out_path.display())) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// 若 PE 带有 Authenticode 数字签名目录（`DataDirectory[4]`），修改 PE 后原签名必然失效；
/// 本函数清零该目录项，并在证书块位于文件最末尾且头部符合标准 `WIN_CERTIFICATE` 结构时安全剥离证书字节。
pub fn strip_stale_authenticode(pe: &mut Vec<u8>) -> Option<(u32, u32)> {
    let info = PeInfo::parse(pe).ok()?;
    if info.data_dir_count <= IMAGE_DIRECTORY_ENTRY_SECURITY {
        return None;
    }
    let dd_off = info.data_dirs_offset + IMAGE_DIRECTORY_ENTRY_SECURITY * 8;
    let cert_off = u32_le(pe, dd_off)?;
    let cert_sz = u32_le(pe, dd_off + 4)?;
    if cert_off == 0 && cert_sz == 0 {
        return None;
    }
    if let Some(slot) = pe.get_mut(dd_off..dd_off + 8) {
        slot.fill(0);
    }
    let off_u = cert_off as usize;
    let sz_u = cert_sz as usize;
    if off_u >= info.file_end && off_u.checked_add(sz_u) == Some(pe.len()) && pe.get(off_u..).is_some_and(|tail| looks_like_win_certificate(tail, sz_u)) {
        pe.truncate(off_u);
    }
    Some((cert_off, cert_sz))
}

fn looks_like_win_certificate(tail: &[u8], dir_size: usize) -> bool {
    let Some(dw_len) = u32_le(tail, 0).map(|v| v as usize) else { return false };
    let Some(w_rev) = u16_le(tail, 4) else { return false };
    let Some(w_type) = u16_le(tail, 6) else { return false };
    (8..=dir_size).contains(&dw_len) && matches!(w_rev, 0x0100 | 0x0200) && matches!(w_type, 1..=4)
}

fn checksum_field(pe: &[u8], info: &PeInfo) -> Option<(usize, u32)> {
    let opt = info.pe_offset + 24;
    let off = opt + 64;
    Some((off, u32_le(pe, off)?))
}

/// 若 PE 原本设置了非零 `OptionalHeader.CheckSum`，按新文件内容重算并回写，返回 `Some((旧值, 新值))`。
pub fn recompute_checksum_if_nonzero(pe: &mut [u8]) -> Option<(u32, u32)> {
    let info = PeInfo::parse(pe).ok()?;
    let (off, old) = checksum_field(pe, &info)?;
    if old == 0 {
        return None;
    }
    let new = compute_pe_checksum(pe, off);
    if let Some(slot) = pe.get_mut(off..off + 4) {
        slot.copy_from_slice(&new.to_le_bytes());
    }
    Some((old, new))
}

fn section_span(s: &PeSection, align: u32) -> u32 {
    let sz = s.virtual_size.max(s.raw_size);
    if align > 0 { align_up(sz.max(1), align) } else { sz }
}

/// 扫描基线 PE 中是否存在指向 `[old_va, old_va + old_span)` 的入口点、数据目录或重定位绝对地址引用。
fn count_refs_into_va_range(b: &[u8], info: &PeInfo, old_va: u32, old_span: u32) -> (usize, Vec<String>) {
    let va_end = old_va.saturating_add(old_span);
    let mut hits = 0usize;
    let mut notes = Vec::new();
    if info.entry_point >= old_va && info.entry_point < va_end {
        hits += 1;
        notes.push(format!("EP=0x{:X}", info.entry_point));
    }
    const DIR_NAMES: &[(usize, &str)] = &[
        (IMAGE_DIRECTORY_ENTRY_EXPORT, "EXPORT"),
        (IMAGE_DIRECTORY_ENTRY_IMPORT, "IMPORT"),
        (IMAGE_DIRECTORY_ENTRY_RESOURCE, "RESOURCE"),
        (IMAGE_DIRECTORY_ENTRY_EXCEPTION, "EXCEPTION"),
        (IMAGE_DIRECTORY_ENTRY_BASERELOC, "BASERELOC"),
        (IMAGE_DIRECTORY_ENTRY_DEBUG, "DEBUG"),
        (IMAGE_DIRECTORY_ENTRY_TLS, "TLS"),
        (IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG, "LOAD_CONFIG"),
        (IMAGE_DIRECTORY_ENTRY_IAT, "IAT"),
        (IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT, "DELAY_IMPORT"),
        (IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR, "CLR"),
    ];
    for &(idx, name) in DIR_NAMES {
        if let Some((rva, _)) = info.data_dir_nonzero(b, idx)
            && rva >= old_va
            && rva < va_end
        {
            hits += 1;
            notes.push(format!("{name}@0x{rva:X}"));
        }
    }
    if let Some((rel_rva, rel_sz)) = info.data_dir_nonzero(b, IMAGE_DIRECTORY_ENTRY_BASERELOC)
        && let Some(start) = info.rva_to_offset(rel_rva)
    {
        let end = start.saturating_add(rel_sz as usize).min(b.len());
        let abs_lo = info.image_base.saturating_add(u64::from(old_va));
        let abs_hi = info.image_base.saturating_add(u64::from(va_end));
        let mut off = start;
        let mut reloc_hits = 0usize;
        while off + 8 <= end {
            let page = u32_le(b, off).unwrap_or(0);
            let bsz = u32_le(b, off + 4).unwrap_or(0) as usize;
            if bsz < 8 || off + bsz > end {
                break;
            }
            let mut j = 8usize;
            while j + 2 <= bsz {
                let entry = u16_le(b, off + j).unwrap_or(0);
                let typ = entry >> 12;
                let delta = u32::from(entry & 0x0FFF);
                let site_rva = page.saturating_add(delta);
                if (typ == 3 || typ == 10)
                    && let Some(raw) = info.rva_to_offset(site_rva)
                {
                    let target = if typ == 10 { u64_le(b, raw) } else { u32_le(b, raw).map(u64::from) };
                    if target.is_some_and(|v| v >= abs_lo && v < abs_hi) {
                        reloc_hits += 1;
                    }
                }
                j += 2;
            }
            off += bsz;
        }
        if reloc_hits > 0 {
            hits += reloc_hits;
            notes.push(trf!("重定位引用 {reloc_hits} 处", "{reloc_hits} reloc refs"));
        }
    }
    (hits, notes)
}

/// 对保存前的输出 PE 执行完整自动审查，返回详细报告（若 `has_errors()` 为真应拒绝提交落盘）。
#[must_use]
pub fn audit_pe(
    before: Option<&[u8]>, after: &[u8], target_path: &Path, base_label: &str, expect_overlay_unchanged: bool, stripped_sig: Option<(u32, u32)>,
    checksum_updated: Option<(u32, u32)>,
) -> PeAuditReport {
    let input_size = before.map_or(0, |b| b.len() as u64);
    let output_size = after.len() as u64;
    let mut report = PeAuditReport {
        target_path: target_path.to_path_buf(),
        base_label: base_label.to_owned(),
        input_size,
        output_size,
        arch: String::new(),
        section_count: 0,
        entry_point: 0,
        entry_section: String::new(),
        overlay_note: String::new(),
        security_note: String::new(),
        payload_note: None,
        items: Vec::new(),
    };

    // 1. 解析输出 PE 头与节表。
    let info = match PeInfo::parse(after) {
        Ok(i) => i,
        Err(e) => {
            report.push_item(tr!("PE 头与节表", "PE header & sections"), AuditLevel::Error, format!("{e:#}"));
            return report;
        }
    };
    report.arch = if info.is_64 { "PE32+".to_owned() } else { "PE32".to_owned() };
    report.section_count = info.sections.len();
    report.entry_point = info.entry_point;

    let mut sec_errs: Vec<String> = Vec::new();
    if info.section_alignment == 0 || info.file_alignment == 0 {
        sec_errs.push(tr!("对齐参数为 0", "zero section/file alignment").to_owned());
    }
    let mut max_va_end = info.size_of_headers;
    for (idx, s) in info.sections.iter().enumerate() {
        if s.raw_size > 0 {
            let end = (s.raw_offset as usize).saturating_add(s.raw_size as usize);
            if end > after.len() {
                sec_errs.push(trf!("节 {} 文件区间 0x{:X}..0x{:X} 超出文件末尾", "section {} raw range 0x{:X}..0x{:X} exceeds EOF", s.name, s.raw_offset, end));
            }
        }
        let span = section_span(s, info.section_alignment);
        max_va_end = max_va_end.max(s.virtual_address.saturating_add(span));
        for other in info.sections.iter().skip(idx + 1) {
            let o_span = section_span(other, info.section_alignment);
            let a0 = s.virtual_address;
            let a1 = a0.saturating_add(span);
            let b0 = other.virtual_address;
            let b1 = b0.saturating_add(o_span);
            if a0 < b1 && b0 < a1 {
                sec_errs.push(trf!("节 {} 与 {} 虚拟地址重叠", "sections {} and {} overlap in VA", s.name, other.name));
            }
        }
    }
    if info.size_of_image < max_va_end {
        sec_errs.push(trf!("SizeOfImage 0x{:X} 小于节尾 0x{:X}", "SizeOfImage 0x{:X} < max section end 0x{:X}", info.size_of_image, max_va_end));
    }
    if sec_errs.is_empty() {
        report.push_item(
            tr!("PE 头与节表", "PE header & sections"),
            AuditLevel::Ok,
            trf!(
                "{} · {} 个节 · SizeOfImage 0x{:X} · 无越界或重叠",
                "{} · {} sections · SizeOfImage 0x{:X} · valid",
                report.arch,
                info.sections.len(),
                info.size_of_image
            ),
        );
    } else {
        report.push_item(tr!("PE 头与节表", "PE header & sections"), AuditLevel::Error, sec_errs.join("；"));
    }

    // 2. 入口点合法性检查。
    let before_info = before.and_then(|b| PeInfo::parse(b).ok());
    if info.entry_point == 0 {
        let is_dll = (info.characteristics & IMAGE_FILE_DLL) != 0;
        let was_zero = before_info.as_ref().is_some_and(|b| b.entry_point == 0);
        if is_dll || was_zero {
            report.push_item(tr!("入口点", "Entry point"), AuditLevel::Ok, tr!("无入口点（与原映像一致）", "No entry point (matches original)"));
        } else {
            report.push_item(tr!("入口点", "Entry point"), AuditLevel::Error, tr!("AddressOfEntryPoint 为 0", "AddressOfEntryPoint is 0"));
        }
    } else if let Some((_, sec)) = info.section_containing_rva(info.entry_point) {
        report.entry_section = sec.name.clone();
        if sec.characteristics & SCN_MEM_EXECUTE == 0 {
            report.push_item(
                tr!("入口点", "Entry point"),
                AuditLevel::Warn,
                trf!("EP 0x{:X} 位于非可执行节 {}", "EP 0x{:X} is in non-executable section {}", info.entry_point, sec.name),
            );
        } else {
            report.push_item(
                tr!("入口点", "Entry point"),
                AuditLevel::Ok,
                trf!("EP 0x{:X} 位于可执行节 {}", "EP 0x{:X} in executable section {}", info.entry_point, sec.name),
            );
        }
    } else {
        report.push_item(
            tr!("入口点", "Entry point"),
            AuditLevel::Error,
            trf!("EP 0x{:X} 未落入任何节区", "EP 0x{:X} falls outside all sections", info.entry_point),
        );
    }

    // 3. 数据目录、导入表与重定位表完整性。
    let mut dd_errs: Vec<String> = Vec::new();
    let mut import_dlls = 0usize;
    let mut reloc_blocks = 0usize;
    const CHECK_DIRS: &[(usize, &str)] = &[
        (IMAGE_DIRECTORY_ENTRY_EXPORT, "EXPORT"),
        (IMAGE_DIRECTORY_ENTRY_IMPORT, "IMPORT"),
        (IMAGE_DIRECTORY_ENTRY_RESOURCE, "RESOURCE"),
        (IMAGE_DIRECTORY_ENTRY_EXCEPTION, "EXCEPTION"),
        (IMAGE_DIRECTORY_ENTRY_BASERELOC, "BASERELOC"),
        (IMAGE_DIRECTORY_ENTRY_DEBUG, "DEBUG"),
        (IMAGE_DIRECTORY_ENTRY_TLS, "TLS"),
        (IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG, "LOAD_CONFIG"),
        (IMAGE_DIRECTORY_ENTRY_IAT, "IAT"),
        (IMAGE_DIRECTORY_ENTRY_DELAY_IMPORT, "DELAY_IMPORT"),
        (IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR, "CLR"),
    ];
    for &(idx, name) in CHECK_DIRS {
        if let Some((rva, sz)) = info.data_dir_nonzero(after, idx) {
            if rva == 0 {
                continue;
            }
            if info.section_containing_rva(rva).is_none() {
                dd_errs.push(trf!("数据目录 {name} RVA 0x{rva:X} 未命中节区", "DataDirectory {name} RVA 0x{rva:X} out of sections"));
                continue;
            }
            if idx == IMAGE_DIRECTORY_ENTRY_IMPORT {
                if let Some(mut off) = info.rva_to_offset(rva) {
                    while off + 20 <= after.len() && import_dlls < 512 {
                        let name_rva = u32_le(after, off + 12).unwrap_or(0);
                        let first_thunk = u32_le(after, off + 16).unwrap_or(0);
                        if name_rva == 0 && first_thunk == 0 {
                            break;
                        }
                        if info.rva_to_offset(name_rva).and_then(|o| read_ascii_cstr(after, o, 260)).is_none() {
                            dd_errs.push(trf!(
                                "导入表第 {import_dlls} 项 DLL 名称 RVA 0x{name_rva:X} 无效",
                                "IMPORT[{import_dlls}] invalid DLL name RVA 0x{name_rva:X}"
                            ));
                            break;
                        }
                        import_dlls += 1;
                        off += 20;
                    }
                    if import_dlls == 0 {
                        dd_errs.push(tr!("导入表不含有效 DLL 项", "IMPORT directory contains 0 valid DLLs").to_owned());
                    }
                } else {
                    dd_errs.push(tr!("无法映射导入表文件偏移", "cannot map IMPORT directory raw offset").to_owned());
                }
            } else if idx == IMAGE_DIRECTORY_ENTRY_BASERELOC {
                if let Some(start) = info.rva_to_offset(rva) {
                    let end = start.saturating_add(sz as usize);
                    if end > after.len() {
                        dd_errs.push(tr!("重定位表超出文件末尾", "BASERELOC table exceeds EOF").to_owned());
                    } else {
                        let mut off = start;
                        while off + 8 <= end {
                            let bsz = u32_le(after, off + 4).unwrap_or(0) as usize;
                            if bsz < 8 || off + bsz > end {
                                dd_errs.push(trf!("重定位表在偏移 0x{off:X} 块长无效 ({bsz})", "BASERELOC invalid block size {bsz} at 0x{off:X}"));
                                break;
                            }
                            reloc_blocks += 1;
                            off += bsz;
                        }
                    }
                } else {
                    dd_errs.push(tr!("无法映射重定位表文件偏移", "cannot map BASERELOC raw offset").to_owned());
                }
            }
        }
    }
    if dd_errs.is_empty() {
        report.push_item(
            tr!("数据目录与导入表", "Data directories & imports"),
            AuditLevel::Ok,
            trf!(
                "导入 {import_dlls} 个 DLL · 重定位 {reloc_blocks} 块 · 全部目录 RVA 合法",
                "{import_dlls} imported DLLs · {reloc_blocks} reloc blocks · all dirs valid"
            ),
        );
    } else {
        report.push_item(tr!("数据目录与导入表", "Data directories & imports"), AuditLevel::Error, dd_errs.join("；"));
    }

    // 4. 节区虚拟地址偏移审查（检测 `.rsrc` 伸缩是否导致后续节区移动并破坏引用）。
    if let (Some(b_bytes), Some(b_info)) = (before, before_info.as_ref()) {
        let mut shifted_warn: Vec<String> = Vec::new();
        let mut shifted_err: Vec<String> = Vec::new();
        let mut reloc_shifted = false;
        for (idx, bs) in b_info.sections.iter().enumerate() {
            let Some(as_) = info.sections.get(idx).filter(|s| s.name == bs.name) else { continue };
            if bs.virtual_address == as_.virtual_address {
                continue;
            }
            if bs.name.eq_ignore_ascii_case(".reloc") {
                reloc_shifted = true;
                let rel_rva = info.data_dir_nonzero(after, IMAGE_DIRECTORY_ENTRY_BASERELOC).map_or(0, |d| d.0);
                if rel_rva != as_.virtual_address {
                    shifted_err.push(trf!(
                        ".reloc 移动至 0x{:X}，但 BASERELOC 目录仍指向 0x{rel_rva:X}",
                        ".reloc moved to 0x{:X} but BASERELOC points to 0x{rel_rva:X}",
                        as_.virtual_address
                    ));
                }
                continue;
            }
            let span = section_span(bs, b_info.section_alignment);
            let (hits, notes) = count_refs_into_va_range(b_bytes, b_info, bs.virtual_address, span);
            if hits > 0 {
                shifted_err.push(trf!(
                    "节 {} 从 0x{:X} 偏移至 0x{:X}，且存在引用（{}）",
                    "section {} shifted 0x{:X} -> 0x{:X} with live refs ({})",
                    bs.name,
                    bs.virtual_address,
                    as_.virtual_address,
                    notes.join(", ")
                ));
            } else {
                shifted_warn.push(trf!(
                    "节 {} 随资源区伸缩从 0x{:X} 移至 0x{:X}（经扫描无入口/目录/重定位引用）",
                    "section {} shifted 0x{:X} -> 0x{:X} after .rsrc resize (0 EP/dir/reloc refs)",
                    bs.name,
                    bs.virtual_address,
                    as_.virtual_address
                ));
            }
        }
        if !shifted_err.is_empty() {
            report.push_item(tr!("节区 RVA 偏移", "Section RVA stability"), AuditLevel::Error, shifted_err.join("；"));
        } else if !shifted_warn.is_empty() {
            report.push_item(tr!("节区 RVA 偏移", "Section RVA stability"), AuditLevel::Warn, shifted_warn.join("；"));
        } else if reloc_shifted {
            report.push_item(
                tr!("节区 RVA 偏移", "Section RVA stability"),
                AuditLevel::Ok,
                tr!("仅 .reloc 随资源区平移且 BASERELOC 目录已同步更新", "only .reloc shifted and BASERELOC directory updated"),
            );
        } else {
            report.push_item(tr!("节区 RVA 偏移", "Section RVA stability"), AuditLevel::Ok, tr!("全部节区虚拟地址未发生偏移", "all section RVAs unchanged"));
        }
    }

    // 5. 附加数据（Overlay）完整性审查。
    let after_ov = after.get(info.file_end..).unwrap_or_default();
    if let (Some(b_bytes), Some(b_info)) = (before, before_info.as_ref()) {
        let before_ov = b_bytes.get(b_info.file_end..).unwrap_or_default();
        if before_ov.is_empty() && after_ov.is_empty() {
            report.overlay_note = tr!("无", "None").to_owned();
        } else if expect_overlay_unchanged {
            if before_ov == after_ov {
                report.overlay_note = trf!("保留 {}（逐字节一致）", "preserved {} (byte-exact)", size(after_ov.len() as u64));
                report.push_item(tr!("附加数据 (Overlay)", "Tail overlay"), AuditLevel::Ok, report.overlay_note.clone());
            } else {
                report.overlay_note = trf!("长度变化 {} → {}", "changed {} -> {}", size(before_ov.len() as u64), size(after_ov.len() as u64));
                report.push_item(
                    tr!("附加数据 (Overlay)", "Tail overlay"),
                    AuditLevel::Error,
                    trf!("附加数据未保持一致（原 {} B，现 {} B）", "overlay mismatch (was {} B, now {} B)", before_ov.len(), after_ov.len()),
                );
            }
        } else {
            report.overlay_note = trf!("{} → {}", "{} -> {}", size(before_ov.len() as u64), size(after_ov.len() as u64));
            report.push_item(tr!("附加数据 (Overlay)", "Tail overlay"), AuditLevel::Ok, report.overlay_note.clone());
        }
    } else if !after_ov.is_empty() {
        report.overlay_note = size(after_ov.len() as u64);
    } else {
        report.overlay_note = tr!("无", "None").to_owned();
    }

    // 6. 校验和与数字签名目录审查。
    let sec_dir = info.data_dir_nonzero(after, IMAGE_DIRECTORY_ENTRY_SECURITY);
    let mut sec_parts: Vec<String> = Vec::new();
    if let Some((old, new)) = checksum_updated {
        sec_parts.push(trf!("CheckSum 已重算 0x{old:08X} → 0x{new:08X}", "CheckSum updated 0x{old:08X} -> 0x{new:08X}"));
    } else if let Some((off, cur)) = checksum_field(after, &info) {
        if cur == 0 {
            sec_parts.push("CheckSum=0".to_owned());
        } else {
            let want = compute_pe_checksum(after, off);
            if cur == want {
                sec_parts.push(format!("CheckSum=0x{cur:08X}"));
            } else {
                sec_parts.push(trf!("CheckSum 不一致（0x{cur:08X} ≠ 0x{want:08X}）", "CheckSum mismatch (0x{cur:08X} != 0x{want:08X})"));
                report.push_item(
                    tr!("PE 校验和", "PE CheckSum"),
                    AuditLevel::Error,
                    trf!("PE CheckSum 0x{cur:08X} 与计算值 0x{want:08X} 不一致", "PE CheckSum 0x{cur:08X} != computed 0x{want:08X}"),
                );
            }
        }
    }
    if let Some((_, sz)) = stripped_sig {
        sec_parts.push(trf!("已清除失效数字签名目录（原 {}）", "cleared stale Authenticode dir ({})", size(u64::from(sz))));
    } else if let Some((off, sz)) = sec_dir {
        sec_parts.push(trf!("存在未清除的签名目录 (0x{off:X}, {sz} B)", "stale SECURITY dir (0x{off:X}, {sz} B)"));
        report.push_item(
            tr!("数字签名目录", "Authenticode dir"),
            AuditLevel::Warn,
            tr!("修改后仍保留原数字签名目录，可能导致系统校验告警", "SECURITY directory remains set after PE modification"),
        );
    } else {
        sec_parts.push(tr!("无数字签名", "no signature").to_owned());
    }
    report.security_note = sec_parts.join(" · ");

    // 7. 脱壳态复核：若基底未加壳，确认输出映像也未出现受支持外壳。
    if before.is_some_and(|b| crate::unpack::detect(b).is_none_or(|p| p.kind == crate::unpack::PackerKind::EnigmaEvb))
        && let Some(pk) = crate::unpack::detect(after).filter(|p| p.kind != crate::unpack::PackerKind::EnigmaEvb)
    {
        report.push_item(
            tr!("外壳状态", "Packer status"),
            AuditLevel::Error,
            trf!("输出映像仍检测到外壳：{}", "output image still triggers packer detection: {}", pk.name),
        );
    }

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pe(checksum: u32) -> Vec<u8> {
        let mut pe = vec![0u8; 0x400];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes());
        let opt = 0x98usize;
        pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
        pe[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 64..opt + 68].copy_from_slice(&checksum.to_le_bytes());
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sec = opt + 0xE0;
        pe[sec..sec + 5].copy_from_slice(b".text");
        pe[sec + 8..sec + 12].copy_from_slice(&0x100u32.to_le_bytes());
        pe[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sec + 16..sec + 20].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sec + 36..sec + 40].copy_from_slice(&(SCN_MEM_EXECUTE | 0x4000_0020).to_le_bytes());
        pe[0x200] = 0xC3;
        pe
    }

    #[test]
    fn checksum_and_authenticode_strip_and_audit_work() {
        let mut pe = minimal_pe(1);
        let updated = recompute_checksum_if_nonzero(&mut pe).expect("nonzero checksum should update");
        assert_ne!(updated.1, 0);
        let rep = audit_pe(Some(&pe), &pe, Path::new("game.crack.exe"), "原文件", true, None, Some(updated));
        assert!(!rep.has_errors(), "{:?}", rep.items);

        let cert_off = pe.len() as u32;
        // 标准 WIN_CERTIFICATE 头：dwLength=16, wRevision=0x0200, wCertificateType=0x0002 (PKCS_SIGNED_DATA)
        pe.extend_from_slice(&[0x10, 0x00, 0x00, 0x00, 0x00, 0x02, 0x02, 0x00, 0x30, 0x82, 0x00, 0x04, 0xAA, 0xBB, 0xCC, 0xDD]);
        let dd4 = 0x98 + 96 + 4 * 8;
        pe[dd4..dd4 + 4].copy_from_slice(&cert_off.to_le_bytes());
        pe[dd4 + 4..dd4 + 8].copy_from_slice(&16u32.to_le_bytes());
        let stripped = strip_stale_authenticode(&mut pe);
        assert_eq!(stripped, Some((cert_off, 16)));
        assert_eq!(pe.len(), cert_off as usize);
        assert_eq!(&pe[dd4..dd4 + 8], &[0u8; 8]);

        // 非 WIN_CERTIFICATE 结构的尾部附加数据绝不被截断（仅清零 SECURITY 目录）。
        let mut pe_ov = minimal_pe(0);
        let ov_off = pe_ov.len() as u32;
        pe_ov.extend_from_slice(b"NOT_A_WIN_CERT_OVERLAY");
        pe_ov[dd4..dd4 + 4].copy_from_slice(&ov_off.to_le_bytes());
        pe_ov[dd4 + 4..dd4 + 8].copy_from_slice(&22u32.to_le_bytes());
        let stripped_ov = strip_stale_authenticode(&mut pe_ov);
        assert_eq!(stripped_ov, Some((ov_off, 22)));
        assert_eq!(pe_ov.len(), ov_off as usize + 22);
        assert_eq!(&pe_ov[dd4..dd4 + 8], &[0u8; 8]);
    }

    #[test]
    fn default_crack_name_avoids_double_suffix() {
        assert_eq!(default_crack_name(Path::new("game.exe")), "game.crack.exe");
        assert_eq!(default_crack_name(Path::new("game.crack.exe")), "game.crack.exe");
        assert_eq!(default_crack_name(Path::new("plugin/foo.dll")), "foo.crack.dll");
    }

    #[test]
    fn audit_catches_corrupt_ep_and_lost_overlay() {
        let mut base = minimal_pe(0);
        base.extend_from_slice(b"CUSTOM_TEST_OVERLAY_DATA");
        let mut broken = minimal_pe(0);
        broken[0x98 + 16..0x98 + 20].copy_from_slice(&0x9999_0000u32.to_le_bytes());
        let rep = audit_pe(Some(&base), &broken, Path::new("out.crack.exe"), "原文件", true, None, None);
        assert!(rep.has_errors());
        assert!(rep.items.iter().any(|i| i.level == AuditLevel::Error && i.detail.contains("0x99990000")));
        assert!(rep.items.iter().any(|i| i.level == AuditLevel::Error && i.name.to_ascii_lowercase().contains("overlay")));
    }
}
