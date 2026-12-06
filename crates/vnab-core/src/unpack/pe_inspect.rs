//! 静态 PE32 / PE32+ 检视器与基于真实特征的加壳 / 保护检测器。
//!
//! 由 GUI PE 检视视图、Studio 元数据面板与 CLI（`vnab pe` / `vnab unpack --info`）共用。
//! 严格只读静态分析：绝不执行、注入或修改目标二进制，且仅报告真实结构特征（绝不猜测未知壳）。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};

pub use super::pe_util::compute_pe_checksum;
use super::pe_util::{
    IMAGE_DIRECTORY_ENTRY_EXPORT, IMAGE_DIRECTORY_ENTRY_IMPORT, IMAGE_DIRECTORY_ENTRY_RESOURCE, IMAGE_DIRECTORY_ENTRY_TLS, PeInfo, SCN_MEM_EXECUTE,
    SCN_MEM_READ, SCN_MEM_WRITE, u16_le, u32_le, u64_le,
};
use super::{PackerInfo, PackerKind, detect_non_evb, evb, sibling_crack_path, steamstub};
use crate::inspect::{InspectReport, MetaSection};
use crate::log::{Cat, Group, Line, Pairs, Record, Table, size};

const IMAGE_DIRECTORY_ENTRY_SECURITY: usize = 4;
const IMAGE_DIRECTORY_ENTRY_DEBUG: usize = 6;
const IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR: usize = 14;

/// 同步计算全文件 PE CheckSum 的最大文件大小阈值（64 MiB）。
const MAX_CHECKSUM_BYTES: usize = 64 << 20;
/// 计算全文件 / overlay 香农熵时的最大采样字节数。
const MAX_ENTROPY_SAMPLE: usize = 16 << 20;

/// 检测到的加壳 / 保护 / 包装器特征分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackerLevel {
    /// vnab 内置支持直接静态脱壳（`MPRESS` / `SdWrap` / `EVB` / `Enigma Protector` / `SteamStub 3.1`）。
    Supported,
    /// 命中已知壳或保护特征，但尚未实现静态脱壳。
    DetectedUnsupported,
    /// 结构包装器、运行时或残留元数据提示（`.NET / CLR`、残留 `.bind`、安装包 overlay 等）。
    Notice,
}

#[derive(Debug, Clone)]
pub struct PackerFinding {
    pub level: PackerLevel,
    pub kind: Option<PackerKind>,
    pub name: String,
    pub version: String,
    pub evidence: String,
}

#[derive(Debug, Clone)]
pub struct PeSectionReport {
    pub name: String,
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub raw_offset: u32,
    pub raw_size: u32,
    pub characteristics: u32,
    pub perms: String,
    pub is_rwx: bool,
    pub has_ep: bool,
    pub entropy: f64,
}

#[derive(Debug, Clone)]
pub struct PeImportDll {
    pub dll_name: String,
    pub count: usize,
    pub funcs: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PeExportInfo {
    pub dll_name: String,
    pub total: usize,
    pub names: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PeDataDir {
    pub index: usize,
    pub name: String,
    pub rva: u32,
    pub size: u32,
}

#[derive(Debug, Clone)]
pub struct PeResourceType {
    pub name: String,
    pub count: usize,
    pub total_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct OverlayInfo {
    pub offset: u64,
    pub size: u64,
    pub entropy: f64,
    pub magic_hex: String,
    pub signature: Option<String>,
}

/// 完整的静态 PE 检视与加壳检测报告。
#[derive(Debug, Clone)]
pub struct PeReport {
    pub path: Option<PathBuf>,
    pub file_size: u64,
    pub pe_offset: usize,
    pub machine: u16,
    pub is_64: bool,
    pub arch: String,
    pub file_kind: String,
    pub subsystem: u16,
    pub subsystem_name: String,
    pub timestamp: u32,
    pub timestamp_utc: String,
    pub linker_version: (u8, u8),
    pub entry_point: u32,
    pub ep_section: Option<String>,
    pub ep_bytes: Vec<u8>,
    pub image_base: u64,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub characteristics: u16,
    pub dll_characteristics: u16,
    pub security_flags: Vec<String>,
    pub checksum_header: u32,
    pub checksum_computed: Option<u32>,
    pub whole_entropy: f64,
    pub signed: Option<(u32, u32)>,
    pub tls_callbacks: usize,
    pub pdb_path: Option<String>,
    pub is_dotnet: bool,
    pub unpackable: Option<PackerInfo>,
    pub sibling_crack: Option<PathBuf>,
    pub findings: Vec<PackerFinding>,
    pub high_entropy_sections: Vec<String>,
    pub overlay: Option<OverlayInfo>,
    pub sections: Vec<PeSectionReport>,
    pub imports: Vec<PeImportDll>,
    pub total_import_funcs: usize,
    pub exports: Option<PeExportInfo>,
    pub data_dirs: Vec<PeDataDir>,
    pub resource_types: Vec<PeResourceType>,
    pub version_info: Vec<(String, String)>,
    pub evb_files: Vec<(String, u64, bool)>,
    pub evb_error: Option<String>,
}

/// 快速检查原始字节是否以合法 `MZ` + `PE\0\0` 头开头。
#[must_use]
pub fn looks_like_pe(bytes: &[u8]) -> bool {
    if bytes.get(..2) != Some(b"MZ") {
        return false;
    }
    let Some(pe_off) = u32_le(bytes, 0x3C).map(|v| v as usize) else {
        return false;
    };
    bytes.get(pe_off..pe_off.saturating_add(4)) == Some(b"PE\0\0")
}

/// 通过只读内存映射检视磁盘 PE 文件（处理含大 overlay 文件时无需整文件拷贝）。
pub fn inspect_file(path: &Path) -> Result<PeReport> {
    let f = std::fs::File::open(path).with_context(|| trf!("无法打开 {}", "cannot open {}", path.display()))?;
    let len = f.metadata().with_context(|| trf!("无法读取元数据 {}", "cannot read metadata {}", path.display()))?.len();
    anyhow::ensure!(len >= 0x40, "{}", tr!("文件过小，不是有效的 PE 文件", "file too small to be a valid PE"));
    // SAFETY: read-only memory map of target file; we never mutate the underlying file.
    let map = unsafe { memmap2::Mmap::map(&f) }.with_context(|| trf!("无法映射 {}", "cannot map {}", path.display()))?;
    inspect_bytes(&map, Some(path))
}

/// 检视内存中的 PE 字节切片（可选传入磁盘路径以探测同级 `.crack.exe`）。
pub fn inspect_bytes(bytes: &[u8], path: Option<&Path>) -> Result<PeReport> {
    let pe = PeInfo::parse(bytes)?;
    let coff = pe.pe_offset + 4;
    let opt = coff + 20;

    let timestamp = u32_le(bytes, coff + 4).unwrap_or(0);
    let characteristics = u16_le(bytes, coff + 18).unwrap_or(0);
    let linker_major = bytes.get(opt + 2).copied().unwrap_or(0);
    let linker_minor = bytes.get(opt + 3).copied().unwrap_or(0);
    let checksum_header = u32_le(bytes, opt + 64).unwrap_or(0);
    let subsystem = u16_le(bytes, opt + 68).unwrap_or(0);
    let dll_characteristics = u16_le(bytes, opt + 70).unwrap_or(0);

    let arch = machine_label(pe.machine, pe.is_64);
    let file_kind = if characteristics & 0x2000 != 0 {
        "DLL".to_owned()
    } else if subsystem == 1 {
        tr!("SYS / 内核驱动", "SYS / Native driver").to_owned()
    } else {
        "EXE".to_owned()
    };
    let subsystem_name = subsystem_label(subsystem).to_owned();
    let timestamp_utc = format_timestamp(timestamp);
    let security_flags = parse_dll_characteristics(dll_characteristics);
    let checksum_computed = (bytes.len() <= MAX_CHECKSUM_BYTES).then(|| compute_pe_checksum(bytes, opt + 64));

    let ep_section = pe.section_containing_rva(pe.entry_point).map(|(_, s)| display_sec_name(&s.name));
    let ep_bytes = pe.rva_to_offset(pe.entry_point).and_then(|o| bytes.get(o..o.saturating_add(16).min(bytes.len()))).map_or_else(Vec::new, |s| s.to_vec());

    // 节表与各节香农熵
    let mut sections = Vec::with_capacity(pe.sections.len());
    let mut high_entropy_sections = Vec::new();
    for s in &pe.sections {
        let span = if s.virtual_size > 0 { s.virtual_size } else { s.raw_size };
        let has_ep = pe.entry_point >= s.virtual_address && pe.entry_point < s.virtual_address.saturating_add(span);
        let r = s.characteristics & SCN_MEM_READ != 0;
        let w = s.characteristics & SCN_MEM_WRITE != 0;
        let x = s.characteristics & SCN_MEM_EXECUTE != 0;
        let perms = format!("{}{}{}", if r { 'R' } else { '-' }, if w { 'W' } else { '-' }, if x { 'X' } else { '-' });
        let is_rwx = r && w && x;
        let slice = if s.raw_size > 0 {
            let start = s.raw_offset as usize;
            let end = start.saturating_add(s.raw_size as usize).min(bytes.len());
            bytes.get(start..end).unwrap_or(&[])
        } else {
            &[]
        };
        let entropy = shannon_entropy(slice);
        let disp = display_sec_name(&s.name);
        if s.raw_size >= 4096 && entropy >= 7.20 {
            high_entropy_sections.push(format!("{disp} ({entropy:.2})"));
        }
        sections.push(PeSectionReport {
            name: disp,
            virtual_address: s.virtual_address,
            virtual_size: s.virtual_size,
            raw_offset: s.raw_offset,
            raw_size: s.raw_size,
            characteristics: s.characteristics,
            perms,
            is_rwx,
            has_ep,
            entropy,
        });
    }

    let whole_entropy = shannon_entropy(bytes.get(..bytes.len().min(MAX_ENTROPY_SAMPLE)).unwrap_or(bytes));

    // 数据目录
    let mut data_dirs = Vec::new();
    for idx in 0..pe.data_dir_count {
        let (rva, sz) = pe.data_dir(bytes, idx);
        if rva != 0 || sz != 0 {
            data_dirs.push(PeDataDir { index: idx, name: data_dir_name(idx).to_owned(), rva, size: sz });
        }
    }
    let (sec_off, sec_sz) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_SECURITY);
    let signed = (sec_off != 0 && sec_sz != 0).then_some((sec_off, sec_sz));
    let (clr_rva, clr_sz) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_COM_DESCRIPTOR);
    let is_dotnet = clr_rva != 0 && clr_sz != 0;

    let tls_callbacks = count_tls_callbacks(bytes, &pe);
    let pdb_path = parse_debug_pdb(bytes, &pe);

    // Overlay
    let overlay = if pe.file_end < bytes.len() {
        let ov = &bytes[pe.file_end..];
        let sample = ov.get(..ov.len().min(MAX_ENTROPY_SAMPLE)).unwrap_or(ov);
        let entropy = shannon_entropy(sample);
        let magic_hex = format_hex_bytes(ov.get(..ov.len().min(12)).unwrap_or(ov));
        let signature = identify_overlay_signature(ov);
        Some(OverlayInfo { offset: pe.file_end as u64, size: ov.len() as u64, entropy, magic_hex, signature })
    } else {
        None
    };

    // 导入表、导出表、资源表与版本信息
    let (imports, total_import_funcs) = parse_imports(bytes, &pe);
    let exports = parse_exports(bytes, &pe);
    let (resource_types, version_info) = parse_resources_and_version(bytes, &pe);

    // EVB 虚拟文件摘要（仅解析索引元数据，零载荷解压；解析失败显式记录错误）
    let evb_off = evb::find_evb_offset(bytes, &pe);
    let (evb_entries, evb_error) = match evb_off.map(|off| evb::parse_evb_index(bytes, off)) {
        Some(Ok(v)) => (v, None),
        Some(Err(e)) => (Vec::new(), Some(format!("{e:#}"))),
        None => (Vec::new(), None),
    };
    let evb_files: Vec<(String, u64, bool)> = evb_entries.iter().map(|f| (f.path.clone(), f.original_size, f.compressed)).collect();

    // 加壳与保护特征检测（仅基于真实特征；复用已解析的 PE 与 EVB 索引）
    let unpackable = detect_non_evb(bytes, &pe).or_else(|| evb::detect_with_index(&pe, evb_off, evb_entries.len(), evb_error.as_deref()));
    let sibling_crack = path.and_then(sibling_crack_path);
    let findings = collect_packer_findings(bytes, &pe, unpackable.as_ref(), overlay.as_ref(), is_dotnet);

    Ok(PeReport {
        path: path.map(Path::to_path_buf),
        file_size: bytes.len() as u64,
        pe_offset: pe.pe_offset,
        machine: pe.machine,
        is_64: pe.is_64,
        arch,
        file_kind,
        subsystem,
        subsystem_name,
        timestamp,
        timestamp_utc,
        linker_version: (linker_major, linker_minor),
        entry_point: pe.entry_point,
        ep_section,
        ep_bytes,
        image_base: pe.image_base,
        size_of_image: pe.size_of_image,
        size_of_headers: pe.size_of_headers,
        section_alignment: pe.section_alignment,
        file_alignment: pe.file_alignment,
        characteristics,
        dll_characteristics,
        security_flags,
        checksum_header,
        checksum_computed,
        whole_entropy,
        signed,
        tls_callbacks,
        pdb_path,
        is_dotnet,
        unpackable,
        sibling_crack,
        findings,
        high_entropy_sections,
        overlay,
        sections,
        imports,
        total_import_funcs,
        exports,
        data_dirs,
        resource_types,
        version_info,
        evb_files,
        evb_error,
    })
}

impl PeReport {
    /// 加壳检测状态的单行简短摘要（供预览副标题与横幅展示）。
    #[must_use]
    pub fn packer_badge(&self) -> String {
        if let Some(p) = &self.unpackable {
            trf!("{} {}（支持静态脱壳）", "{} {} (statically unpackable)", p.name, p.version)
        } else if let Some(f) = self.findings.iter().find(|f| f.level == PackerLevel::DetectedUnsupported) {
            if f.version.is_empty() {
                trf!("{}（仅识别）", "{} (detected)", f.name)
            } else {
                trf!("{} {}（仅识别）", "{} {} (detected)", f.name, f.version)
            }
        } else if let Some(f) = self.findings.first() {
            if f.version.is_empty() { f.name.clone() } else { format!("{} {}", f.name, f.version) }
        } else {
            tr!("未检出已知加壳特征", "No known packer signature").to_owned()
        }
    }

    /// 转换为右侧 Studio 元数据面板使用的结构化 [`InspectReport`]。
    #[must_use]
    pub fn to_inspect_report(&self) -> InspectReport {
        let mut rep = InspectReport::default();

        // 1. 加壳与保护
        let mut s_pack = MetaSection::new("pe-packer", tr!("加壳与保护检测", "Packer & Protection"));
        if self.findings.is_empty() {
            s_pack.push(tr!("检测结论", "Status"), tr!("未检出已知加壳特征", "No known packer signature"));
        } else {
            for f in &self.findings {
                let val = if f.version.is_empty() { f.name.clone() } else { format!("{} {}", f.name, f.version) };
                match f.level {
                    PackerLevel::Supported => {
                        s_pack.push_detail(tr!("可静态脱壳", "Unpackable"), val, f.evidence.clone());
                    }
                    PackerLevel::DetectedUnsupported => {
                        s_pack.push_warn(tr!("已知加壳/保护", "Known packer"), val, Some(f.evidence.clone()));
                    }
                    PackerLevel::Notice => {
                        s_pack.push_detail(tr!("封装/运行环境", "Wrapper / runtime"), val, f.evidence.clone());
                    }
                }
            }
        }
        if let Some(crack) = &self.sibling_crack {
            let name = crack.file_name().map_or_else(|| crack.display().to_string(), |n| n.to_string_lossy().into_owned());
            s_pack.push_detail(tr!("已有解壳副本", "Sibling unpacked"), name, crack.display().to_string());
        }
        if let Some(err) = &self.evb_error {
            let msg = trf!("EVB 容器索引解析失败：{err}", "EVB container index parse failed: {err}");
            s_pack.push_warn(tr!("EVB 索引错误", "EVB index error"), msg.clone(), None);
            rep.warnings.push(msg);
        }
        if !self.high_entropy_sections.is_empty() {
            s_pack.push_warn(
                tr!("高熵节 (>=7.2)", "High-entropy sections"),
                self.high_entropy_sections.join(", "),
                Some(
                    tr!(
                        "高香农熵通常对应压缩或加密数据段（仅作客观统计，不推断壳名）",
                        "High Shannon entropy typically indicates compressed or encrypted data (factual metric only)"
                    )
                    .to_owned(),
                ),
            );
        }
        rep.push_section(s_pack);

        // 2. PE 头部与基础信息
        let mut s_hdr = MetaSection::new("pe-header", tr!("PE 基础信息", "PE Header"));
        s_hdr.push(tr!("架构 / 类型", "Arch / Kind"), format!("{} · {}", self.arch, self.file_kind));
        s_hdr.push(tr!("子系统", "Subsystem"), format!("{} ({})", self.subsystem_name, self.subsystem));
        s_hdr.push_detail(
            tr!("入口点 (EP)", "Entry point"),
            format!("0x{:08X}{}", self.entry_point, self.ep_section.as_ref().map_or_else(String::new, |s| format!(" ({s})"))),
            format!("VA 0x{:X} · {}", self.image_base.wrapping_add(u64::from(self.entry_point)), format_hex_bytes(&self.ep_bytes)),
        );
        s_hdr.push(tr!("映像基址", "ImageBase"), format!("0x{:X}", self.image_base));
        s_hdr.push(
            tr!("映像大小 / 头大小", "SizeOfImage / Headers"),
            format!("{} / {}", size(u64::from(self.size_of_image)), size(u64::from(self.size_of_headers))),
        );
        s_hdr.push(tr!("对齐（节 / 文件）", "Alignment (Sec / File)"), format!("0x{:X} / 0x{:X}", self.section_alignment, self.file_alignment));
        s_hdr.push(tr!("链接器版本", "Linker"), format!("{}.{:02}", self.linker_version.0, self.linker_version.1));
        s_hdr.push_detail(tr!("编译时间戳", "TimeDateStamp"), self.timestamp_utc.clone(), format!("0x{:08X}", self.timestamp));
        s_hdr.push(tr!("文件整体熵", "Whole-file entropy"), format!("{:.2} / 8.00", self.whole_entropy));
        let csum_text = match self.checksum_computed {
            Some(c) if self.checksum_header == 0 => trf!("0x00000000（未填，实算 0x{c:08X}）", "0x00000000 (unset, calc 0x{c:08X})"),
            Some(c) if c == self.checksum_header => trf!("0x{c:08X}（一致）", "0x{c:08X} (verified)"),
            Some(c) => trf!("头 0x{:08X} / 实算 0x{c:08X}（不一致）", "header 0x{:08X} / calc 0x{c:08X} (mismatch)", self.checksum_header),
            None => format!("0x{:08X}", self.checksum_header),
        };
        if self.checksum_header != 0 && self.checksum_computed.is_some_and(|c| c != self.checksum_header) {
            s_hdr.push_warn(tr!("PE 校验和", "PE CheckSum"), csum_text, None);
        } else {
            s_hdr.push(tr!("PE 校验和", "PE CheckSum"), csum_text);
        }
        s_hdr.push(
            tr!("安全缓解标志", "Security flags"),
            if self.security_flags.is_empty() { tr!("无", "None").to_owned() } else { self.security_flags.join(", ") },
        );
        match self.signed {
            Some((off, sz)) => {
                s_hdr.push_detail(tr!("Authenticode 签名", "Authenticode"), trf!("有（{}）", "Present ({})", size(u64::from(sz))), format!("offset 0x{off:X}"));
            }
            None => {
                s_hdr.push(tr!("Authenticode 签名", "Authenticode"), tr!("无", "None"));
            }
        }
        if self.tls_callbacks > 0 {
            s_hdr.push_warn(
                tr!("TLS 回调函数", "TLS callbacks"),
                self.tls_callbacks.to_string(),
                Some(
                    tr!(
                        "TLS 回调会在主入口点之前执行，常见于反调试或运行库初始化",
                        "TLS callbacks run before the entry point; common in protections or runtime init"
                    )
                    .to_owned(),
                ),
            );
        }
        if let Some(pdb) = &self.pdb_path {
            s_hdr.push(tr!("调试 PDB 路径", "Debug PDB"), pdb.clone());
        }
        rep.push_section(s_hdr);

        // 3. Overlay
        if let Some(ov) = &self.overlay {
            let mut s_ov = MetaSection::new("pe-overlay", tr!("附加数据（Overlay）", "Overlay"));
            s_ov.push(tr!("起始偏移 / 大小", "Offset / Size"), format!("0x{:X} / {}", ov.offset, size(ov.size)));
            s_ov.push(tr!("熵值", "Entropy"), format!("{:.2} / 8.00", ov.entropy));
            s_ov.push(tr!("前导字节", "Leading bytes"), ov.magic_hex.clone());
            if let Some(sig) = &ov.signature {
                s_ov.push(tr!("识别特征", "Signature"), sig.clone());
            }
            rep.push_section(s_ov);
        }

        // 4. 版本信息
        if !self.version_info.is_empty() {
            let mut s_ver = MetaSection::new("pe-version", tr!("版本信息（RT_VERSION）", "Version Info"));
            for (k, v) in &self.version_info {
                s_ver.push(k.clone(), v.clone());
            }
            rep.push_section(s_ver);
        }

        // 5. 节表摘要
        let mut s_sec = MetaSection::new("pe-sections", tr!("PE 节表", "Sections"));
        for s in &self.sections {
            let mut val = format!("RVA 0x{:X} · {} · {} · H={:.2}", s.virtual_address, size(u64::from(s.raw_size)), s.perms, s.entropy);
            if s.has_ep {
                val.push_str(" [EP]");
            }
            let detail = format!("VS=0x{:X}, RO=0x{:X}, RS=0x{:X}, Flags=0x{:08X}", s.virtual_size, s.raw_offset, s.raw_size, s.characteristics);
            if s.is_rwx {
                s_sec.push_warn(s.name.clone(), val, Some(detail));
            } else {
                s_sec.push_detail(s.name.clone(), val, detail);
            }
        }
        rep.push_section(s_sec);

        // 6. 导入 / 导出 / 资源
        if !self.imports.is_empty() {
            let mut s_imp = MetaSection::new("pe-imports", tr!("导入表", "Imports"));
            for dll in &self.imports {
                let sample: Vec<&str> = dll.funcs.iter().take(6).map(String::as_str).collect();
                let rem = dll.count.saturating_sub(sample.len());
                let suffix = if rem > 0 { format!(", … (+{rem})") } else { String::new() };
                s_imp.push_detail(dll.dll_name.clone(), trf!("{} 个函数", "{} funcs", dll.count), format!("{}{suffix}", sample.join(", ")));
            }
            rep.push_section(s_imp);
        }
        if let Some(exp) = &self.exports {
            let mut s_exp = MetaSection::new("pe-exports", tr!("导出表", "Exports"));
            s_exp.push(tr!("导出模块名", "Export name"), exp.dll_name.clone());
            s_exp.push(tr!("导出总数", "Export count"), exp.total.to_string());
            if !exp.names.is_empty() {
                let sample: Vec<&str> = exp.names.iter().take(12).map(String::as_str).collect();
                s_exp.push(tr!("代表符号", "Symbols"), sample.join(", "));
            }
            rep.push_section(s_exp);
        }
        if !self.resource_types.is_empty() {
            let mut s_res = MetaSection::new("pe-resources", tr!("PE 资源目录", "Resources"));
            for rt in &self.resource_types {
                s_res.push(rt.name.clone(), trf!("{} 项 · {}", "{} items · {}", rt.count, size(rt.total_bytes)));
            }
            rep.push_section(s_res);
        }
        rep
    }

    /// 为 CLI（`vnab pe` / `vnab unpack --info`）输出结构化控制台记录（`Group` + `Pairs` + `Table`）。
    #[must_use]
    pub fn to_log_records(&self, source_name: &str) -> Vec<Record> {
        let head = Line::ok(Cat::Check, trf!("PE 检测：{source_name} — {} · {}", "PE inspection: {source_name} — {} · {}", self.arch, self.packer_badge()))
            .value(size(self.file_size));

        let mut p_basic = Pairs::new(tr!("PE 基础信息", "PE basic info"));
        if let Some(path) = &self.path {
            p_basic.add(tr!("文件路径", "File path"), path.display().to_string());
        }
        p_basic.add(tr!("架构 / 类型 / 子系统", "Arch / Kind / Subsystem"), format!("{} / {} / {}", self.arch, self.file_kind, self.subsystem_name));
        p_basic.add(
            tr!("入口点 (EP)", "Entry point"),
            format!("RVA 0x{:08X} ({}) · {}", self.entry_point, self.ep_section.as_deref().unwrap_or("?"), format_hex_bytes(&self.ep_bytes)),
        );
        p_basic.add(
            tr!("基址 / 映像大小 / 文件大小", "ImageBase / SizeOfImage / File"),
            format!("0x{:X} / {} / {}", self.image_base, size(u64::from(self.size_of_image)), size(self.file_size)),
        );
        p_basic.add(tr!("编译时间 / 链接器", "Timestamp / Linker"), format!("{} / {}.{:02}", self.timestamp_utc, self.linker_version.0, self.linker_version.1));
        p_basic.add(
            tr!("校验和 / 整体熵", "CheckSum / Entropy"),
            format!(
                "0x{:08X}{} / {:.2}",
                self.checksum_header,
                match self.checksum_computed {
                    Some(c) if self.checksum_header == 0 => trf!(" (未填, 实算 0x{c:08X})", " (unset, calc 0x{c:08X})"),
                    Some(c) if c == self.checksum_header => tr!(" (一致)", " (ok)").to_owned(),
                    Some(c) => trf!(" (不一致, 实算 0x{c:08X})", " (mismatch, calc 0x{c:08X})"),
                    None => String::new(),
                },
                self.whole_entropy
            ),
        );
        p_basic.add(
            tr!("安全标志 / 签名 / TLS", "Security / Signed / TLS"),
            format!(
                "{} / {} / TLS={}",
                if self.security_flags.is_empty() { tr!("无", "None").to_owned() } else { self.security_flags.join(", ") },
                self.signed.map_or_else(|| tr!("无签名", "Unsigned").to_owned(), |(_, sz)| trf!("已签名 ({})", "Signed ({})", size(u64::from(sz)))),
                self.tls_callbacks
            ),
        );
        if let Some(pdb) = &self.pdb_path {
            p_basic.add(tr!("调试 PDB", "Debug PDB"), pdb);
        }
        if let Some(ov) = &self.overlay {
            let sig = ov.signature.as_deref().unwrap_or_else(|| tr!("无已知头特征", "no known magic"));
            p_basic.add(tr!("附加数据 (Overlay)", "Overlay"), format!("offset 0x{:X}, {} (H={:.2}, {sig})", ov.offset, size(ov.size), ov.entropy));
        }
        p_basic.add(
            tr!("导入 / 导出", "Imports / Exports"),
            format!(
                "{} / {}",
                trf!("{} 个 DLL ({} 函数)", "{} DLLs ({} funcs)", self.imports.len(), self.total_import_funcs),
                self.exports.as_ref().map_or_else(|| tr!("无导出", "none").to_owned(), |e| trf!("{} 个符号 ({})", "{} symbols ({})", e.total, e.dll_name))
            ),
        );

        let mut p_pack = Pairs::new(tr!("加壳与保护检测", "Packer & protection"));
        if self.findings.is_empty() {
            p_pack.add(tr!("状态", "Status"), tr!("未检出已知加壳特征", "No known packer signature"));
        } else {
            for f in &self.findings {
                let tag = match f.level {
                    PackerLevel::Supported => tr!("可静态脱壳", "Unpackable"),
                    PackerLevel::DetectedUnsupported => tr!("已识别（暂不支持脱壳）", "Detected (unsupported)"),
                    PackerLevel::Notice => tr!("封装 / 提示", "Notice"),
                };
                let title = if f.version.is_empty() { f.name.clone() } else { format!("{} {}", f.name, f.version) };
                p_pack.add(tag, format!("{title} — {}", f.evidence));
            }
        }
        if let Some(err) = &self.evb_error {
            p_pack.add(tr!("EVB 索引错误", "EVB index error"), err.clone());
        }
        if !self.high_entropy_sections.is_empty() {
            p_pack.add(tr!("高熵节 (>=7.2)", "High-entropy sections"), self.high_entropy_sections.join(", "));
        }
        if let Some(crack) = &self.sibling_crack {
            p_pack.add(tr!("同级已解壳文件", "Sibling unpacked"), crack.display().to_string());
        } else if let Some(src) = &self.path
            && self.unpackable.is_some()
        {
            p_pack.add(tr!("默认脱壳输出", "Default unpack output"), super::default_output_path(src).display().to_string());
        }

        let mut group = Group::new(head).open().all().with(p_pack).with(p_basic);

        if !self.version_info.is_empty() {
            let mut p_ver = Pairs::new(tr!("版本信息", "Version info"));
            for (k, v) in &self.version_info {
                p_ver.add(k, v);
            }
            group = group.with(p_ver);
        }

        if !self.sections.is_empty() {
            let mut tbl = Table::new(&[
                tr!("节名", "Section"),
                "RVA",
                tr!("虚拟大小", "VSize"),
                tr!("原始大小", "RawSize"),
                tr!("权限", "Perm"),
                tr!("熵", "Entropy"),
                tr!("标记", "Flags"),
            ]);
            for s in &self.sections {
                let mut flags = Vec::new();
                if s.has_ep {
                    flags.push("EP");
                }
                if s.is_rwx {
                    flags.push("RWX!");
                }
                if s.entropy >= 7.20 && s.raw_size >= 4096 {
                    flags.push(tr!("高熵", "HighH"));
                }
                tbl.row([
                    s.name.clone(),
                    format!("0x{:X}", s.virtual_address),
                    size(u64::from(s.virtual_size)),
                    size(u64::from(s.raw_size)),
                    s.perms.clone(),
                    format!("{:.2}", s.entropy),
                    flags.join(" "),
                ]);
            }
            group = group.with(tbl);
        }

        if !self.imports.is_empty() {
            let mut tbl = Table::new(&[tr!("导入 DLL", "Imported DLL"), tr!("函数数", "Funcs"), tr!("代表符号", "Sample symbols")]);
            for dll in self.imports.iter().take(24) {
                let sample: Vec<&str> = dll.funcs.iter().take(5).map(String::as_str).collect();
                let rem = dll.count.saturating_sub(sample.len());
                let more = if rem > 0 { format!(", … (+{rem})") } else { String::new() };
                tbl.row([dll.dll_name.clone(), dll.count.to_string(), format!("{}{more}", sample.join(", "))]);
            }
            if self.imports.len() > 24 {
                tbl.row([trf!("… 另有 {} 个 DLL", "... and {} more DLLs", self.imports.len() - 24), String::new(), String::new()]);
            }
            group = group.with(tbl);
        }

        vec![group.into()]
    }
}

// =========================================================================
// 严格基于特征的加壳 / 包装器 / 运行时检测
// =========================================================================

fn collect_packer_findings(bytes: &[u8], pe: &PeInfo, unpackable: Option<&PackerInfo>, overlay: Option<&OverlayInfo>, is_dotnet: bool) -> Vec<PackerFinding> {
    let mut out = Vec::new();

    if let Some(p) = unpackable {
        out.push(PackerFinding {
            level: PackerLevel::Supported,
            kind: Some(p.kind),
            name: p.name.clone(),
            version: p.version.clone(),
            evidence: p.detail.clone(),
        });
    }

    // 残留的 SteamStub 3.1 `.bind` 节（已脱壳且 EP 已恢复）
    if unpackable.is_none_or(|p| p.kind != PackerKind::SteamStub)
        && let Some(res) = steamstub::inspect_residual(bytes, pe)
    {
        out.push(PackerFinding {
            level: PackerLevel::Notice,
            kind: None,
            name: "SteamStub".to_owned(),
            version: format!("v3.1 ({})", trf!("残留 .bind，AppID {}", "residual .bind, AppID {}", res.steam_app_id)),
            evidence: trf!(
                "存在残留 .bind 节（AppID {}），但入口点 0x{:X} 已在正常代码段，无需再次脱壳",
                "residual .bind section (AppID {}), entry point 0x{:X} is already outside .bind",
                res.steam_app_id,
                pe.entry_point
            ),
        });
    }

    let has_sec = |want: &str| pe.sections.iter().any(|s| s.name.eq_ignore_ascii_case(want));
    let has_sec_prefix = |pfx: &str| {
        pe.sections.iter().any(|s| {
            let n = s.name.to_ascii_lowercase();
            n.starts_with(pfx)
        })
    };

    // UPX：真实 UPX0 + UPX1 节或头部 `UPX!` 魔数
    if (has_sec("UPX0") && has_sec("UPX1")) || bytes.get(..bytes.len().min(0x2000)).is_some_and(|h| h.windows(4).any(|w| w == b"UPX!")) {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "UPX".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 UPX0/UPX1 节或 UPX! 头部标记", "detected UPX0/UPX1 sections or UPX! marker").to_owned(),
        });
    }

    // VMProtect: `.vmp0` / `.vmp1` / `.vmp2`
    if has_sec(".vmp0") || has_sec(".vmp1") || has_sec(".vmp2") {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "VMProtect".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 .vmp0 / .vmp1 / .vmp2 虚拟化保护节", "detected .vmp0 / .vmp1 / .vmp2 protection section").to_owned(),
        });
    }

    // Themida / WinLicense: `.themida` / `.winlice` / `.oreans`
    if has_sec(".themida") || has_sec(".winlice") || has_sec(".oreans") {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "Themida / WinLicense".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 .themida / .winlice / .oreans 保护节", "detected .themida / .winlice / .oreans protection section").to_owned(),
        });
    }

    // ASPack：`.aspack` 节（或入口桩 `60 E8 03 00 00 00 E9 EB`）
    let ep_aspack = pe.rva_to_offset(pe.entry_point).and_then(|o| bytes.get(o..o + 8)) == Some(&[0x60, 0xE8, 0x03, 0x00, 0x00, 0x00, 0xE9, 0xEB]);
    if has_sec(".aspack") || ep_aspack {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "ASPack".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 .aspack 节或 ASPack 入口桩特征", "detected .aspack section or ASPack entry stub").to_owned(),
        });
    }

    // PECompact: `pec1` / `pec2` / `PEC2`
    if has_sec("pec1") || has_sec("pec2") || has_sec(".pec") {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "PECompact".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 pec1 / pec2 压缩节", "detected pec1 / pec2 packer section").to_owned(),
        });
    }

    // Petite / Obsidium / Armadillo / MoleBox
    if has_sec(".petite") {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "Petite".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 .petite 压缩节", "detected .petite section").to_owned(),
        });
    }
    if has_sec(".obsidiu") || has_sec(".obsidi") {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "Obsidium".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 .obsidiu 保护节", "detected .obsidiu protection section").to_owned(),
        });
    }
    if has_sec_prefix(".molebox") || has_sec(".mbx") {
        out.push(PackerFinding {
            level: PackerLevel::DetectedUnsupported,
            kind: None,
            name: "MoleBox".to_owned(),
            version: String::new(),
            evidence: tr!("检测到 MoleBox 虚拟打包节", "detected MoleBox virtualization section").to_owned(),
        });
    }

    // .NET / CLR 运行时
    if is_dotnet {
        out.push(PackerFinding {
            level: PackerLevel::Notice,
            kind: None,
            name: ".NET / CLR".to_owned(),
            version: String::new(),
            evidence: tr!("存在非空 CLR 运行时数据目录（#14）", "non-empty CLR runtime directory (#14)").to_owned(),
        });
    }

    // Overlay 安装包 / 封包提示（未被 SdWrap / EVB 处理时）
    if let Some(ov) = overlay
        && let Some(sig) = &ov.signature
        && unpackable.is_none_or(|p| !matches!(p.kind, PackerKind::SdWrap | PackerKind::EnigmaEvb))
    {
        out.push(PackerFinding {
            level: PackerLevel::Notice,
            kind: None,
            name: sig.clone(),
            version: tr!("附加数据", "Overlay").to_owned(),
            evidence: trf!("PE 尾部偏移 0x{:X} 附带 {} 数据（{}）", "PE overlay at 0x{:X} ({}, {})", ov.offset, size(ov.size), ov.magic_hex),
        });
    }

    out
}

// =========================================================================
// PE 细项解析辅助函数
// =========================================================================

fn display_sec_name(name: &str) -> String {
    if name.is_empty() { tr!("(空节名)", "(unnamed)").to_owned() } else { name.to_owned() }
}

fn machine_label(m: u16, is_64: bool) -> String {
    match m {
        0x014C => "PE32 (x86)".to_owned(),
        0x8664 => "PE32+ (x64)".to_owned(),
        0xAA64 => "PE32+ (ARM64)".to_owned(),
        0x01C4 => "PE32 (ARMv7)".to_owned(),
        _ => format!("{} (0x{m:04X})", if is_64 { "PE32+" } else { "PE32" }),
    }
}

fn subsystem_label(sub: u16) -> &'static str {
    match sub {
        1 => "Native",
        2 => "Windows GUI",
        3 => "Windows CUI",
        5 => "OS/2 CUI",
        7 => "POSIX CUI",
        9 => "Windows CE GUI",
        10 => "EFI Application",
        11 => "EFI Boot Driver",
        12 => "EFI Runtime Driver",
        14 => "Xbox",
        16 => "Windows Boot App",
        _ => "Unknown",
    }
}

fn parse_dll_characteristics(dc: u16) -> Vec<String> {
    const FLAGS: &[(u16, &str)] = &[
        (0x0020, "HighEntropyVA"),
        (0x0040, "ASLR"),
        (0x0080, "ForceIntegrity"),
        (0x0100, "DEP/NX"),
        (0x0200, "NoIsolation"),
        (0x0400, "NoSEH"),
        (0x0800, "NoBind"),
        (0x1000, "AppContainer"),
        (0x4000, "CFG"),
        (0x8000, "TSAware"),
    ];
    FLAGS.iter().filter(|&&(bit, _)| dc & bit != 0).map(|&(_, name)| name.to_owned()).collect()
}

fn data_dir_name(idx: usize) -> &'static str {
    match idx {
        0 => "Export",
        1 => "Import",
        2 => "Resource",
        3 => "Exception",
        4 => "Security",
        5 => "BaseReloc",
        6 => "Debug",
        7 => "Architecture",
        8 => "GlobalPtr",
        9 => "TLS",
        10 => "LoadConfig",
        11 => "BoundImport",
        12 => "IAT",
        13 => "DelayImport",
        14 => "CLR / .NET",
        15 => "Reserved",
        _ => "Other",
    }
}

/// 计算香农熵（单位 bit/byte，范围 `0.00..=8.00`）。
#[must_use]
pub fn shannon_entropy(data: &[u8]) -> f64 {
    if data.is_empty() {
        return 0.0;
    }
    let mut counts = [0u64; 256];
    for &b in data {
        counts[usize::from(b)] += 1;
    }
    let len = data.len() as f64;
    let mut h = 0.0f64;
    for &c in &counts {
        if c > 0 {
            let p = (c as f64) / len;
            h -= p * p.log2();
        }
    }
    h.clamp(0.0, 8.0)
}

/// 将 32 位 Unix 时间戳转为 `YYYY-MM-DD HH:MM:SS UTC`（Howard Hinnant 算法）。
#[must_use]
pub fn format_timestamp(ts: u32) -> String {
    if ts == 0 {
        return tr!("0（未记录 / 可重现构建）", "0 (unset / reproducible)").to_owned();
    }
    let secs = i64::from(ts);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02} {hh:02}:{mm:02}:{ss:02} UTC")
}

fn format_hex_bytes(b: &[u8]) -> String {
    let mut out = String::with_capacity(b.len() * 3);
    for (i, &x) in b.iter().enumerate() {
        use std::fmt::Write as _;
        if i > 0 {
            out.push(' ');
        }
        let _ = write!(out, "{x:02X}");
    }
    out
}

fn identify_overlay_signature(ov: &[u8]) -> Option<String> {
    if ov.len() >= 4 && &ov[..3] == b"SdW" && (ov[3] == 0 || (b'2'..=b'9').contains(&ov[3])) {
        return Some(format!("SdWrap ({})", String::from_utf8_lossy(&ov[..4]).trim_end_matches('\0')));
    }
    if ov.starts_with(b"EVB\0") {
        return Some("Enigma Virtual Box (EVB\\0)".to_owned());
    }
    if ov.len() >= 28 && &ov[8..20] == b"NullsoftInst" {
        return Some("NSIS Installer (NullsoftInst)".to_owned());
    }
    if ov.get(..ov.len().min(64)).is_some_and(|h| h.windows(10).any(|w| w == b"Inno Setup")) {
        return Some("Inno Setup".to_owned());
    }
    if ov.starts_with(b"PK\x03\x04") {
        return Some("ZIP Archive (PK\\x03\\x04)".to_owned());
    }
    if ov.starts_with(b"7z\xBC\xAF\x27\x1C") {
        return Some("7-Zip Archive".to_owned());
    }
    if ov.starts_with(b"Rar!\x1A\x07") {
        return Some("RAR Archive".to_owned());
    }
    if ov.starts_with(b"MSCF") {
        return Some("Microsoft CAB (MSCF)".to_owned());
    }
    if looks_like_pe(ov) {
        return Some(tr!("附加 PE 映像 (MZ+PE)", "Appended PE image (MZ+PE)").to_owned());
    }
    if ov.len() >= 24 && ov[ov.len().saturating_sub(24)..].starts_with(b"MEI\x0C\x0B\x0A\x0B\x0E") {
        return Some("PyInstaller CArchive (MEI)".to_owned());
    }
    None
}

fn count_tls_callbacks(bytes: &[u8], pe: &PeInfo) -> usize {
    let (tls_rva, tls_sz) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_TLS);
    if tls_rva == 0 || tls_sz == 0 {
        return 0;
    }
    let Some(off) = pe.rva_to_offset(tls_rva) else { return 0 };
    let cb_va = if pe.is_64 { u64_le(bytes, off + 24).unwrap_or(0) } else { u64::from(u32_le(bytes, off + 12).unwrap_or(0)) };
    if cb_va < pe.image_base {
        return 0;
    }
    let Ok(cb_rva) = u32::try_from(cb_va - pe.image_base) else { return 0 };
    let Some(mut cpos) = pe.rva_to_offset(cb_rva) else { return 0 };
    let step = if pe.is_64 { 8usize } else { 4usize };
    let mut n = 0usize;
    while cpos + step <= bytes.len() && n < 256 {
        let v = if pe.is_64 { u64_le(bytes, cpos).unwrap_or(0) } else { u64::from(u32_le(bytes, cpos).unwrap_or(0)) };
        if v == 0 {
            break;
        }
        n += 1;
        cpos += step;
    }
    n
}

fn parse_debug_pdb(bytes: &[u8], pe: &PeInfo) -> Option<String> {
    let (dbg_rva, dbg_sz) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_DEBUG);
    if dbg_rva == 0 || dbg_sz < 28 {
        return None;
    }
    let base = pe.rva_to_offset(dbg_rva)?;
    let count = ((dbg_sz as usize) / 28).min(32);
    for i in 0..count {
        let e = base + i * 28;
        let kind = u32_le(bytes, e + 12)?;
        if kind != 2 {
            // IMAGE_DEBUG_TYPE_CODEVIEW = 2
            continue;
        }
        let sz = u32_le(bytes, e + 16)? as usize;
        let raw_ptr = u32_le(bytes, e + 24)? as usize;
        let cv = bytes.get(raw_ptr..raw_ptr.saturating_add(sz.min(1024)))?;
        let name_bytes = if cv.starts_with(b"RSDS") && cv.len() > 24 {
            &cv[24..]
        } else if cv.starts_with(b"NB10") && cv.len() > 16 {
            &cv[16..]
        } else {
            continue;
        };
        let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
        let s = String::from_utf8_lossy(&name_bytes[..end]).trim().to_owned();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn read_cstr(bytes: &[u8], off: usize, max_len: usize) -> Option<String> {
    let slice = bytes.get(off..off.saturating_add(max_len).min(bytes.len()))?;
    let end = slice.iter().position(|&b| b == 0)?;
    if end == 0 {
        return None;
    }
    Some(String::from_utf8_lossy(&slice[..end]).into_owned())
}

fn parse_imports(bytes: &[u8], pe: &PeInfo) -> (Vec<PeImportDll>, usize) {
    let (imp_rva, _) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_IMPORT);
    if imp_rva == 0 {
        return (Vec::new(), 0);
    }
    let Some(mut pos) = pe.rva_to_offset(imp_rva) else { return (Vec::new(), 0) };
    let step = if pe.is_64 { 8usize } else { 4usize };
    let ord_flag = if pe.is_64 { 1u64 << 63 } else { 1u64 << 31 };
    let mut out = Vec::new();
    let mut total = 0usize;
    while pos + 20 <= bytes.len() && out.len() < 512 {
        let oft = u32_le(bytes, pos).unwrap_or(0);
        let name_rva = u32_le(bytes, pos + 12).unwrap_or(0);
        let ft = u32_le(bytes, pos + 16).unwrap_or(0);
        pos += 20;
        if name_rva == 0 {
            break;
        }
        let dll_name = pe.rva_to_offset(name_rva).and_then(|o| read_cstr(bytes, o, 256)).unwrap_or_else(|| format!("(RVA 0x{name_rva:X})"));
        let thunk_rva = if oft != 0 { oft } else { ft };
        let mut funcs = Vec::new();
        let mut count = 0usize;
        if let Some(mut tpos) = pe.rva_to_offset(thunk_rva) {
            while tpos + step <= bytes.len() && count < 4096 {
                let v = if pe.is_64 { u64_le(bytes, tpos).unwrap_or(0) } else { u64::from(u32_le(bytes, tpos).unwrap_or(0)) };
                tpos += step;
                if v == 0 {
                    break;
                }
                count += 1;
                if funcs.len() < 64 {
                    if v & ord_flag != 0 {
                        funcs.push(format!("#{}", v & 0xFFFF));
                    } else if let Ok(hn_rva) = u32::try_from(v)
                        && let Some(ho) = pe.rva_to_offset(hn_rva)
                        && let Some(fn_name) = read_cstr(bytes, ho.saturating_add(2), 256)
                    {
                        funcs.push(fn_name);
                    }
                }
            }
        }
        total += count;
        out.push(PeImportDll { dll_name, count, funcs });
    }
    (out, total)
}

fn parse_exports(bytes: &[u8], pe: &PeInfo) -> Option<PeExportInfo> {
    let (exp_rva, exp_sz) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_EXPORT);
    if exp_rva == 0 || exp_sz < 40 {
        return None;
    }
    let off = pe.rva_to_offset(exp_rva)?;
    let name_rva = u32_le(bytes, off + 12)?;
    let num_funcs = u32_le(bytes, off + 20)? as usize;
    let num_names = u32_le(bytes, off + 24)? as usize;
    let names_rva = u32_le(bytes, off + 32)?;
    let dll_name = pe.rva_to_offset(name_rva).and_then(|o| read_cstr(bytes, o, 256)).unwrap_or_default();
    let mut names = Vec::new();
    if num_names > 0
        && let Some(noff) = pe.rva_to_offset(names_rva)
    {
        for i in 0..num_names.min(64) {
            if let Some(nrva) = u32_le(bytes, noff + i * 4)
                && let Some(so) = pe.rva_to_offset(nrva)
                && let Some(s) = read_cstr(bytes, so, 256)
            {
                names.push(s);
            }
        }
    }
    Some(PeExportInfo { dll_name, total: num_funcs.max(num_names), names })
}

fn resource_type_name(id: u32) -> &'static str {
    match id {
        1 => "RT_CURSOR",
        2 => "RT_BITMAP",
        3 => "RT_ICON",
        4 => "RT_MENU",
        5 => "RT_DIALOG",
        6 => "RT_STRING",
        7 => "RT_FONTDIR",
        8 => "RT_FONT",
        9 => "RT_ACCELERATOR",
        10 => "RT_RCDATA",
        11 => "RT_MESSAGETABLE",
        12 => "RT_GROUP_CURSOR",
        14 => "RT_GROUP_ICON",
        16 => "RT_VERSION",
        24 => "RT_MANIFEST",
        _ => "",
    }
}

fn read_rsrc_utf16_name(rsrc: &[u8], off: usize) -> Option<String> {
    let len = usize::from(u16_le(rsrc, off)?);
    let raw = rsrc.get(off + 2..off + 2 + len.saturating_mul(2))?;
    let units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
    Some(String::from_utf16_lossy(&units))
}

fn walk_rsrc_leaves(rsrc: &[u8], dir_off: usize, depth: usize, count: &mut usize, total_bytes: &mut u64, leaves: &mut Vec<(u32, u32)>) {
    if depth > 4 || dir_off + 16 > rsrc.len() {
        return;
    }
    let named = usize::from(u16_le(rsrc, dir_off + 12).unwrap_or(0));
    let by_id = usize::from(u16_le(rsrc, dir_off + 14).unwrap_or(0));
    let n = named.saturating_add(by_id).min(2048);
    for i in 0..n {
        let e = dir_off + 16 + i * 8;
        if e + 8 > rsrc.len() {
            break;
        }
        let sub = u32_le(rsrc, e + 4).unwrap_or(0);
        if sub & 0x8000_0000 != 0 {
            walk_rsrc_leaves(rsrc, (sub & 0x7FFF_FFFF) as usize, depth + 1, count, total_bytes, leaves);
        } else {
            let loff = sub as usize;
            if let (Some(drva), Some(dsz)) = (u32_le(rsrc, loff), u32_le(rsrc, loff + 4)) {
                *count += 1;
                *total_bytes = total_bytes.saturating_add(u64::from(dsz));
                if leaves.len() < 4 {
                    leaves.push((drva, dsz));
                }
            }
        }
    }
}

fn parse_resources_and_version(bytes: &[u8], pe: &PeInfo) -> (Vec<PeResourceType>, Vec<(String, String)>) {
    let (rsrc_rva, rsrc_sz) = pe.data_dir(bytes, IMAGE_DIRECTORY_ENTRY_RESOURCE);
    if rsrc_rva == 0 || rsrc_sz < 16 {
        return (Vec::new(), Vec::new());
    }
    let Some(rsrc_off) = pe.rva_to_offset(rsrc_rva) else { return (Vec::new(), Vec::new()) };
    let rsrc = match bytes.get(rsrc_off..rsrc_off.saturating_add((rsrc_sz as usize).min(bytes.len() - rsrc_off))) {
        Some(s) if s.len() >= 16 => s,
        _ => return (Vec::new(), Vec::new()),
    };

    let named = usize::from(u16_le(rsrc, 12).unwrap_or(0));
    let by_id = usize::from(u16_le(rsrc, 14).unwrap_or(0));
    let n = named.saturating_add(by_id).min(256);

    let mut types = Vec::new();
    let mut version_info = Vec::new();
    for i in 0..n {
        let e = 16 + i * 8;
        if e + 8 > rsrc.len() {
            break;
        }
        let id = u32_le(rsrc, e).unwrap_or(0);
        let sub = u32_le(rsrc, e + 4).unwrap_or(0);
        if sub & 0x8000_0000 == 0 {
            continue;
        }
        let name = if id & 0x8000_0000 != 0 {
            read_rsrc_utf16_name(rsrc, (id & 0x7FFF_FFFF) as usize).unwrap_or_else(|| format!("0x{id:X}"))
        } else {
            let std_nm = resource_type_name(id);
            if std_nm.is_empty() { format!("#{id}") } else { std_nm.to_owned() }
        };
        let mut count = 0usize;
        let mut total_bytes = 0u64;
        let mut leaves = Vec::new();
        walk_rsrc_leaves(rsrc, (sub & 0x7FFF_FFFF) as usize, 1, &mut count, &mut total_bytes, &mut leaves);
        if id == 16
            && version_info.is_empty()
            && let Some(&(drva, dsz)) = leaves.first()
            && let Some(doff) = pe.rva_to_offset(drva)
            && let Some(vdata) = bytes.get(doff..doff.saturating_add((dsz as usize).min(65_536)))
        {
            version_info = parse_version_resource(vdata);
        }
        types.push(PeResourceType { name, count, total_bytes });
    }
    (types, version_info)
}

/// 从 `RT_VERSION` 原始块解析 `VS_FIXEDFILEINFO` 与 UTF-16LE `StringFileInfo` 键值表。
fn parse_version_resource(data: &[u8]) -> Vec<(String, String)> {
    let mut map: BTreeMap<String, String> = BTreeMap::new();

    // 1. VS_FIXEDFILEINFO（签名 `0xFEEF04BD`）
    if let Some(pos) = data.windows(4).position(|w| w == 0xFEEF_04BDu32.to_le_bytes())
        && pos + 24 <= data.len()
    {
        let fv_ms = u32_le(data, pos + 8).unwrap_or(0);
        let fv_ls = u32_le(data, pos + 12).unwrap_or(0);
        let pv_ms = u32_le(data, pos + 16).unwrap_or(0);
        let pv_ls = u32_le(data, pos + 20).unwrap_or(0);
        let fv = format!("{}.{}.{}.{}", fv_ms >> 16, fv_ms & 0xFFFF, fv_ls >> 16, fv_ls & 0xFFFF);
        let pv = format!("{}.{}.{}.{}", pv_ms >> 16, pv_ms & 0xFFFF, pv_ls >> 16, pv_ls & 0xFFFF);
        map.insert("FileVersion (Fixed)".to_owned(), fv);
        map.insert("ProductVersion (Fixed)".to_owned(), pv);
    }

    // 2. 常见 `StringFileInfo` 键（NUL 结尾 UTF-16LE 键后接 4 字节对齐的 UTF-16LE 值）
    const KEYS: &[&str] =
        &["ProductName", "FileDescription", "CompanyName", "FileVersion", "ProductVersion", "OriginalFilename", "InternalName", "LegalCopyright"];
    for &key in KEYS {
        let pat: Vec<u8> = key.encode_utf16().chain(std::iter::once(0u16)).flat_map(u16::to_le_bytes).collect();
        let Some(pos) = data.windows(pat.len()).position(|w| w == pat.as_slice()) else { continue };
        // Win32 `String` 结构布局：`wLength (u16), wValueLength (u16), wType (u16), szKey (UTF-16LE + NUL), Padding (4 字节对齐), Value (UTF-16LE)`
        if pos < 6 {
            continue;
        }
        let w_len = usize::from(u16_le(data, pos - 6).unwrap_or(0));
        let w_val_len = usize::from(u16_le(data, pos - 4).unwrap_or(0));
        let w_type = u16_le(data, pos - 2).unwrap_or(0);
        if w_type != 1 || w_val_len == 0 || w_len < 6 + pat.len() {
            continue;
        }
        let val_start = (pos + pat.len()).next_multiple_of(4);
        let entry_end = (pos - 6).saturating_add(w_len).min(data.len());
        let val_end = val_start.saturating_add(w_val_len.saturating_mul(2)).min(entry_end);
        if val_start >= val_end {
            continue;
        }
        let units: Vec<u16> = data[val_start..val_end].as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let val = String::from_utf16_lossy(&units).trim_end_matches('\0').trim().to_owned();
        if !val.is_empty() {
            map.insert(key.to_owned(), val);
        }
    }

    // 保持稳定的展示顺序
    let mut out = Vec::new();
    for &k in &[
        "ProductName",
        "FileDescription",
        "CompanyName",
        "FileVersion",
        "ProductVersion",
        "OriginalFilename",
        "InternalName",
        "LegalCopyright",
        "FileVersion (Fixed)",
        "ProductVersion (Fixed)",
    ] {
        if let Some(v) = map.remove(k) {
            // `StringFileInfo` 已提供版本串时跳过重复的 Fixed 版本项
            if (k == "FileVersion (Fixed)" && out.iter().any(|(ek, _): &(String, String)| ek == "FileVersion"))
                || (k == "ProductVersion (Fixed)" && out.iter().any(|(ek, _)| ek == "ProductVersion"))
            {
                continue;
            }
            out.push((k.to_owned(), v));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_entropy_and_timestamp_work() {
        assert_eq!(shannon_entropy(&[]), 0.0);
        assert_eq!(shannon_entropy(&[0u8; 64]), 0.0);
        let uniform: Vec<u8> = (0u8..=255).collect();
        assert!((shannon_entropy(&uniform) - 8.0).abs() < 1e-6);

        assert_eq!(format_timestamp(1_700_000_000), "2023-11-14 22:13:20 UTC");
        assert!(format_timestamp(0).starts_with('0'));

        // 构造带合法 CheckSum 与 UPX 节的最小 PE32
        let mut pe = vec![0u8; 0x600];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
        pe[0x88..0x8C].copy_from_slice(&1_700_000_000u32.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes());
        pe[0x96..0x98].copy_from_slice(&0x0102u16.to_le_bytes());
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
        pe[opt + 16..opt + 20].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 56..opt + 60].copy_from_slice(&0x3000u32.to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 68..opt + 70].copy_from_slice(&2u16.to_le_bytes()); // GUI
        pe[opt + 70..opt + 72].copy_from_slice(&0x0140u16.to_le_bytes()); // ASLR + DEP
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sh = opt + 0xE0;
        pe[sh..sh + 8].copy_from_slice(b"UPX0\0\0\0\0");
        pe[sh + 8..sh + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sh + 12..sh + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sh + 36..sh + 40].copy_from_slice(&0xE000_0080u32.to_le_bytes()); // RWX
        let sh1 = sh + 40;
        pe[sh1..sh1 + 8].copy_from_slice(b"UPX1\0\0\0\0");
        pe[sh1 + 8..sh1 + 12].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sh1 + 12..sh1 + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[sh1 + 16..sh1 + 20].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh1 + 20..sh1 + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh1 + 36..sh1 + 40].copy_from_slice(&0xE000_0040u32.to_le_bytes());
        // Overlay：ZIP 签名
        pe[0x400..0x404].copy_from_slice(b"PK\x03\x04");
        let csum = compute_pe_checksum(&pe, opt + 64);
        pe[opt + 64..opt + 68].copy_from_slice(&csum.to_le_bytes());

        let rep = inspect_bytes(&pe, None).unwrap();
        assert_eq!(rep.arch, "PE32 (x86)");
        assert_eq!(rep.subsystem_name, "Windows GUI");
        assert_eq!(rep.checksum_computed, Some(csum));
        assert_eq!(rep.checksum_header, csum);
        assert!(rep.security_flags.contains(&"ASLR".to_owned()));
        assert!(rep.security_flags.contains(&"DEP/NX".to_owned()));
        assert!(rep.findings.iter().any(|f| f.name == "UPX" && f.level == PackerLevel::DetectedUnsupported));
        assert!(rep.sections[0].is_rwx);
        assert!(rep.sections[1].has_ep);
        assert_eq!(rep.overlay.as_ref().and_then(|o| o.signature.as_deref()), Some("ZIP Archive (PK\\x03\\x04)"));
        assert!(!rep.to_inspect_report().sections.is_empty());
        assert!(!rep.to_log_records("test.exe").is_empty());
    }
}
