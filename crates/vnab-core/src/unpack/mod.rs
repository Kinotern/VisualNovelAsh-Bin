//! 引擎无关的静态 PE 脱壳器（MPRESS / SdWrap / Enigma Virtual Box / Enigma Protector / SteamStub 3.1）。
//!
//! 严格采用静态分析与脱壳：绝不执行原始或脱壳后的可执行文件，绝不注入，绝不附加调试器。
//! 识别完全依赖真实 PE 节表、头部与加载桩特征（无启发式猜测与兜底回退）。

pub mod codec;
pub mod enigma;
pub mod evb;
pub mod mpress;
mod output;
pub mod pe_inspect;
pub mod pe_util;
pub mod sdwrap;
pub mod steamstub;

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use crate::Task;
use crate::log::{Cat, Group, Line, Pairs, Record, Table, size};
use pe_util::PeInfo;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackerKind {
    Mpress,
    SdWrap,
    EnigmaEvb,
    EnigmaProtector,
    SteamStub,
}

/// 加壳 PE 的识别结果。
#[derive(Debug, Clone)]
pub struct PackerInfo {
    pub kind: PackerKind,
    /// 简短具体壳名称（用于菜单展示，如 `"MPRESS"`、`"SdWrap"`、`"Enigma Protector"`）。
    pub name: String,
    pub version: String,
    pub detail: String,
}

#[derive(Debug, Clone)]
pub struct SectionSummary {
    pub name: String,
    pub rva: u32,
    pub packed_size: u64,
    pub unpacked_size: u64,
    pub note: String,
}

/// 从 Enigma Virtual Box（`EVB\0`）容器提取的单个虚拟文件。
#[derive(Debug, Clone)]
pub struct EvbFile {
    pub path: String,
    pub data: Vec<u8>,
    pub compressed: bool,
    pub original_size: u64,
}

/// 结构化脱壳报告（`Group` / `Pairs` / `Table`）。
#[derive(Debug, Clone)]
pub struct UnpackReport {
    pub packer: PackerKind,
    pub packer_name: String,
    pub packer_version: String,
    pub compression: String,
    pub key_summary: String,
    pub key_source: String,
    pub oep: u32,
    pub packed_ep: u32,
    pub iat_summary: String,
    pub sections: Vec<SectionSummary>,
    pub extra: Vec<(String, String)>,
    pub input_size: u64,
    pub output_size: u64,
    pub output_path: Option<PathBuf>,
    pub evb_count: usize,
}

impl UnpackReport {
    /// 输出结构化控制台记录（`Group` + `Pairs` + `Table`）。
    #[must_use]
    pub fn to_log_records(&self, source_name: &str) -> Vec<Record> {
        let head = Line::ok(Cat::Unpack, trf!("已解开 {} 壳：{source_name}", "Unpacked {} shell: {source_name}", self.packer_name)).value(format!(
            "{} → {}",
            size(self.input_size),
            size(self.output_size)
        ));

        let mut pairs = Pairs::new(tr!("解壳详情", "Unpack details"));
        pairs.add(tr!("壳名称 / 版本", "Packer / version"), format!("{} {}", self.packer_name, self.packer_version));
        pairs.add(tr!("压缩 / 加密算法", "Compression / cipher"), &self.compression);
        pairs.add(tr!("密钥 / 参数", "Key / parameters"), &self.key_summary);
        pairs.add(tr!("密钥来源", "Key source"), &self.key_source);
        pairs.add(tr!("壳入口 → 原入口 (OEP)", "Packed EP -> OEP"), format!("0x{:X} → 0x{:X}", self.packed_ep, self.oep));
        pairs.add(tr!("导入表恢复", "IAT recovery"), &self.iat_summary);
        pairs.add(tr!("大小变化", "Size"), format!("{} → {}", size(self.input_size), size(self.output_size)));
        if let Some(out) = &self.output_path {
            pairs.add(tr!("输出文件", "Output file"), out.display().to_string());
        }
        if self.evb_count > 0 {
            pairs.add(tr!("EVB 虚拟文件", "EVB virtual files"), self.evb_count.to_string());
        }
        for (k, v) in &self.extra {
            pairs.add(k, v);
        }

        let mut group = Group::new(head).open().all().with(pairs);
        if !self.sections.is_empty() {
            let mut tbl = Table::new(&[tr!("节 / 块", "Section / block"), "RVA", tr!("解前大小", "Packed"), tr!("解后大小", "Unpacked"), tr!("说明", "Note")]);
            for s in &self.sections {
                tbl.row([s.name.clone(), format!("0x{:X}", s.rva), size(s.packed_size), size(s.unpacked_size), s.note.clone()]);
            }
            group = group.with(tbl);
        }
        vec![group.into()]
    }
}

/// 内存中的脱壳产物可执行文件与报告。
#[derive(Debug, Clone)]
pub struct UnpackedExe {
    pub bytes: Vec<u8>,
    pub report: UnpackReport,
    pub evb_files: Vec<EvbFile>,
}

/// 默认同级脱壳输出路径：与 `src` 同目录的 `<stem>.crack.exe`。
#[must_use]
pub fn default_output_path(src: &Path) -> PathBuf {
    let name = crate::pe_audit::default_crack_name(src);
    match src.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.join(name),
        _ => PathBuf::from(name),
    }
}

/// 查找 `src` 同级已存在的 `<stem>.crack.<ext>`（绝不返回 `src` 自身）。
#[must_use]
pub fn sibling_crack_path(src: &Path) -> Option<PathBuf> {
    let name = src.file_name()?.to_string_lossy();
    if name.to_ascii_lowercase().ends_with(".crack.exe") || name.to_ascii_lowercase().ends_with(".crack.dll") {
        return None;
    }
    let cand = default_output_path(src);
    (cand != src && cand.is_file()).then_some(cand)
}

/// 若 `path` 是本工具按 `<stem>.crack.<ext>` 约定生成的静态脱壳产物，返回对应的原始路径 `<stem>.<ext>`。
#[must_use]
pub fn original_for_crack(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?.to_string_lossy();
    let lower = name.to_ascii_lowercase();
    for ext in ["exe", "dll"] {
        let suffix = format!(".crack.{ext}");
        if lower.ends_with(&suffix) {
            let stem_len = name.len() - suffix.len();
            return Some(path.with_file_name(format!("{}.{ext}", &name[..stem_len])));
        }
    }
    None
}

/// 基于已解析的 [`PeInfo`] 严格检测支持的非 EVB 壳。
#[must_use]
pub(crate) fn detect_non_evb(bytes: &[u8], pe: &PeInfo) -> Option<PackerInfo> {
    mpress::detect(bytes, pe).or_else(|| sdwrap::detect(bytes, pe)).or_else(|| steamstub::detect(bytes, pe)).or_else(|| enigma::detect(bytes, pe))
}

/// 对内存中的 PE 字节执行严格壳检测（未识别为支持壳时返回 `None`）。
#[must_use]
pub fn detect(bytes: &[u8]) -> Option<PackerInfo> {
    let pe = PeInfo::parse(bytes).ok()?;
    detect_non_evb(bytes, &pe).or_else(|| evb::detect(bytes, &pe))
}

/// 通过只读内存映射检测磁盘上的加壳 PE 文件（显式上抛 I/O 与映射错误；非普通文件或不足 PE 最小头长返回 `Ok(None)`）。
pub fn detect_file(path: &Path) -> Result<Option<PackerInfo>> {
    let file = std::fs::File::open(path).with_context(|| trf!("无法打开文件 {}", "Cannot open file {}", path.display()))?;
    let meta = file.metadata().with_context(|| trf!("无法读取文件元数据 {}", "Cannot read metadata for {}", path.display()))?;
    if !meta.is_file() || meta.len() < 0x40 {
        return Ok(None);
    }
    // SAFETY: read-only memory map for static PE packer detection; the underlying file is never mutated.
    let map = unsafe { memmap2::Mmap::map(&file) }.with_context(|| trf!("无法内存映射文件 {}", "Cannot memory-map file {}", path.display()))?;
    Ok(detect(&map))
}

/// 若 PE 内含 Enigma Virtual Box（明文 `EVB\0` 或 Enigma Protector 加密 EVB）容器，则提取全部虚拟文件；
/// PE 无效或容器损坏时显式报错，未包含 EVB 容器时返回空表。
pub fn read_evb(bytes: &[u8]) -> Result<Vec<EvbFile>> {
    let pe = PeInfo::parse(bytes)?;
    if let Some(off) = evb::find_evb_offset(bytes, &pe) {
        return evb::parse_evb_container(&bytes[off..]);
    }
    if enigma::detect(bytes, &pe).is_some() {
        return enigma::read_encrypted_evb(bytes);
    }
    Ok(Vec::new())
}

/// Read a standalone `EVB\0` virtual filesystem, without a host PE image.
pub fn read_evb_container(bytes: &[u8]) -> Result<Vec<EvbFile>> {
    evb::parse_evb_container(bytes)
}

/// 在内存中静态脱壳支持的壳；未识别时显式报错。
pub fn unpack(bytes: &[u8]) -> Result<UnpackedExe> {
    unpack_with_task(bytes, &Task::silent())
}

/// 在内存中静态脱壳支持的壳，并向 `task` 实时上报进度与关键里程碑。
pub fn unpack_with_task(bytes: &[u8], task: &Task) -> Result<UnpackedExe> {
    task.check()?;
    let pe = PeInfo::parse(bytes)?;
    let info = detect(bytes).with_context(|| {
        if let Some(res) = steamstub::inspect_residual(bytes, &pe) {
            trf!(
                "该程序含残留的 SteamStub 3.1 .bind 节（AppID {}），但入口点 0x{:X} 已在代码段，无需再次解壳",
                "this executable has a residual SteamStub 3.1 .bind section (AppID {}), but entry point 0x{:X} is already restored",
                res.steam_app_id,
                pe.entry_point
            )
        } else {
            tr!(
                "未识别到受支持的加壳格式（支持 MPRESS / SdWrap / Enigma / SteamStub 3.1）",
                "no supported packer detected (supports MPRESS / SdWrap / Enigma / SteamStub 3.1)"
            )
            .to_owned()
        }
    })?;
    let ver = if info.version.is_empty() { info.name.clone() } else { format!("{} {}", info.name, info.version) };
    task.put(
        Line::info(
            Cat::Unpack,
            trf!(
                "识别壳特征：{ver} · EP=0x{:X} · {}",
                "Detected packer: {ver} · EP=0x{:X} · {}",
                pe.entry_point,
                crate::log::items(pe.sections.len(), "个节", "sections")
            ),
        )
        .value(size(bytes.len() as u64)),
    );
    match info.kind {
        PackerKind::Mpress => mpress::unpack(bytes, &pe, task),
        PackerKind::SdWrap => sdwrap::unpack(bytes, &pe, task),
        PackerKind::SteamStub => steamstub::unpack(bytes, &pe, task),
        PackerKind::EnigmaProtector => enigma::unpack(bytes, &pe, task),
        PackerKind::EnigmaEvb => evb::unpack(bytes, &pe, task),
    }
}

/// 将 `src` 静态脱壳输出到 `dst`（默认与 `src` 同目录的 `<stem>.crack.exe`）。
/// 拒绝覆盖已存在文件且绝不修改 `src`；实时向 `task` 上报步骤进度并输出结构化控制台记录。
pub fn unpack_file(src: &Path, dst: Option<&Path>, task: &Task) -> Result<UnpackReport> {
    ensure!(src.is_file(), "{}", trf!("找不到输入文件：{}", "input file not found: {}", src.display()));
    let out_path = dst.map_or_else(|| default_output_path(src), Path::to_path_buf);
    ensure!(out_path != src, "{}", tr!("输出文件不能与原文件相同", "output path must differ from input file"));
    ensure!(!out_path.exists(), "{}", trf!("目标文件已存在，拒绝覆盖：{}", "output file already exists, refusing to overwrite: {}", out_path.display()));

    let file_name = src.file_name().map_or_else(|| src.display().to_string(), |n| n.to_string_lossy().into_owned());
    let stage_label = trf!("解壳 {file_name}", "Unpacking {file_name}");
    task.stage(&stage_label, 0);
    task.check()?;
    task.put(Line::info(Cat::Unpack, trf!("开始静态解壳：{file_name}", "Starting static unpack: {file_name}")).value(out_path.display().to_string()));
    let bytes = std::fs::read(src).with_context(|| trf!("无法读取 {}", "cannot read {}", src.display()))?;
    let mut unpacked = unpack_with_task(&bytes, task)?;
    task.check()?;

    task.stage(tr!("审查脱壳 PE 并写入输出文件", "Auditing unpacked PE & writing output"), 0);
    let stripped_sig = crate::pe_audit::strip_stale_authenticode(&mut unpacked.bytes);
    let csum_updated = crate::pe_audit::recompute_checksum_if_nonzero(&mut unpacked.bytes);
    unpacked.report.output_size = unpacked.bytes.len() as u64;
    let audit = crate::pe_audit::audit_pe(
        None,
        &unpacked.bytes,
        &out_path,
        &trf!("静态解壳（{}）", "Static unpack ({})", unpacked.report.packer_name),
        false,
        stripped_sig,
        csum_updated,
    );
    if audit.has_errors() {
        for rec in audit.to_log_records(&trf!("脱壳输出审查：{file_name}", "Unpack PE audit: {file_name}"), &[]) {
            task.put(rec);
        }
        anyhow::bail!("{}", audit.first_error().unwrap_or_else(|| tr!("脱壳后 PE 自动审查未通过", "unpacked PE auto-audit failed")));
    }
    let source_name = src.file_name().context(tr!("输入路径缺少文件名", "input path has no filename"))?;
    if let Some(directory) = output::publish(&out_path, &unpacked, source_name, task)? {
        unpacked.report.extra.push((tr!("内嵌文件目录", "Embedded files directory").to_owned(), directory.display().to_string()));
        unpacked.report.extra.push((tr!("完整解包程序", "Executable with embedded files").to_owned(), directory.join(source_name).display().to_string()));
        task.put(
            Line::ok(Cat::Unpack, trf!("已保存 {} 个内嵌文件", "Saved {} embedded files", unpacked.evb_files.len())).value(directory.display().to_string()),
        );
    }

    unpacked.report.output_path = Some(out_path.clone());
    for rec in unpacked.report.to_log_records(&file_name) {
        task.put(rec);
    }
    for rec in audit.to_log_records(&trf!("解壳 PE 审查：{file_name}", "Unpacked PE audit: {file_name}"), &[]) {
        task.put(rec);
    }
    task.end_quiet();
    Ok(unpacked.report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codec::{Aes256, crc32_sdwrap, sdw_prng_xor};

    /// 构造仅含单个 `.text` 节的最小合法 PE32 映像。
    fn make_minimal_pe32(text_bytes: &[u8], ep: u32) -> Vec<u8> {
        let mut pe = vec![0u8; 0x200];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes()); // i386
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes()); // 1 个节
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes()); // Optional Header 大小
        pe[0x96..0x98].copy_from_slice(&0x0102u16.to_le_bytes());
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes()); // PE32
        pe[opt + 16..opt + 20].copy_from_slice(&ep.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        let raw_len = ((text_bytes.len() + 0x1FF) & !0x1FF).max(0x200) as u32;
        let img_sz = 0x1000 + ((raw_len + 0xFFF) & !0xFFF);
        pe[opt + 56..opt + 60].copy_from_slice(&img_sz.to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sh = opt + 0xE0;
        pe[sh..sh + 8].copy_from_slice(b".text\0\0\0");
        pe[sh + 8..sh + 12].copy_from_slice(&(text_bytes.len() as u32).to_le_bytes());
        pe[sh + 12..sh + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sh + 16..sh + 20].copy_from_slice(&raw_len.to_le_bytes());
        pe[sh + 20..sh + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 36..sh + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        pe.extend_from_slice(text_bytes);
        pe.resize(0x200 + raw_len as usize, 0);
        pe
    }

    #[test]
    fn sdwrap_synthetic_roundtrip_and_crc_verification() {
        let outer = make_minimal_pe32(&[0xC3; 16], 0x1000);
        let inner = make_minimal_pe32(b"Hello Inner PE Payload!\0", 0x1004);
        let mut sdw = vec![0u8; 0x10000];
        sdw[..4].copy_from_slice(b"SdW7");
        let seed = 0x1234_5678u32;
        sdw[8..12].copy_from_slice(&seed.to_le_bytes());
        let mut payload = vec![0x5Au8; 0x9540];
        let crc = crc32_sdwrap(&payload);
        sdw[4..8].copy_from_slice(&crc.to_le_bytes());
        sdw_prng_xor(&mut payload, seed);
        sdw[0x10..0x9550].copy_from_slice(&payload);

        let mut packed = outer;
        packed.extend_from_slice(&sdw);
        packed.extend_from_slice(&inner);

        let info = detect(&packed).expect("SdWrap must be detected");
        assert_eq!(info.kind, PackerKind::SdWrap);
        assert_eq!(info.version, "SdW7");
        let out = unpack(&packed).expect("SdWrap unpack must succeed");
        assert_eq!(out.bytes, inner);
        assert_eq!(out.report.oep, 0x1004);
    }

    #[test]
    fn steamstub31_synthetic_aes256_cbc_unpack() {
        let code_plain = vec![0x90u8; 0x200];
        let mut pe = make_minimal_pe32(&code_plain, 0x1000);
        // 按 SteamStub 3.1 精确布局使用 AES-256-CBC-PKCS7 加密 `.text`
        let key = [0x11u8; 32];
        let iv = [0x22u8; 16];
        let aes = Aes256::new(&key);
        let iv_enc = aes.encrypt_block(&iv);
        let ct_all = aes.encrypt_cbc_pkcs7(&iv, &code_plain); // 0x210 字节：16 字节前置块 + 0x200 字节加密 .text
        assert_eq!(ct_all.len(), 0x210);
        pe[0x200..0x400].copy_from_slice(&ct_all[16..]);

        // 构造 `.bind` 节：偏移 0x00 为 0xF0 字节滚动 XOR 头，偏移 0xF0 为桩入口
        let bind_va = 0x2000u32;
        let bind_ep_rva = bind_va + 0xF0;
        let mut hdr = [0u8; 0xF0];
        let xor_key = 0xDEAD_BEEFu32;
        hdr[0..4].copy_from_slice(&xor_key.to_le_bytes());
        hdr[4..8].copy_from_slice(&steamstub::STEAMSTUB31_MAGIC.to_le_bytes());
        hdr[0x08..0x10].copy_from_slice(&0x0040_0000u64.to_le_bytes());
        hdr[0x10..0x18].copy_from_slice(&u64::from(bind_ep_rva).to_le_bytes());
        hdr[0x20..0x28].copy_from_slice(&0x1000u64.to_le_bytes()); // OEP
        hdr[0x38..0x3C].copy_from_slice(&480u32.to_le_bytes()); // AppID
        hdr[0x48..0x50].copy_from_slice(&0x1000u64.to_le_bytes()); // code_rva
        hdr[0x50..0x58].copy_from_slice(&0x200u64.to_le_bytes()); // code_size
        hdr[0x58..0x78].copy_from_slice(&key);
        hdr[0x78..0x88].copy_from_slice(&iv_enc);
        hdr[0x88..0x98].copy_from_slice(&ct_all[..16]);

        // 滚动 XOR 编码头部
        let mut enc_hdr = [0u8; 0xF0];
        enc_hdr[0..4].copy_from_slice(&xor_key.to_le_bytes());
        let mut k = xor_key;
        for off in (4..0xF0).step_by(4) {
            let p = u32::from_le_bytes(hdr[off..off + 4].try_into().unwrap());
            let c = p ^ k;
            enc_hdr[off..off + 4].copy_from_slice(&c.to_le_bytes());
            k = c;
        }
        let mut bind = vec![0u8; 0x200];
        bind[..0xF0].copy_from_slice(&enc_hdr);
        bind[0xF0..0xF5].copy_from_slice(&[0xE8, 0x00, 0x00, 0x00, 0x00]);

        // 追加 `.bind` 节表项并更新 PE 头
        pe[0x86..0x88].copy_from_slice(&2u16.to_le_bytes()); // 2 个节
        pe[0x98 + 16..0x98 + 20].copy_from_slice(&bind_ep_rva.to_le_bytes());
        pe[0x98 + 56..0x98 + 60].copy_from_slice(&0x3000u32.to_le_bytes());
        let sh2 = 0x98 + 0xE0 + 40;
        pe[sh2..sh2 + 8].copy_from_slice(b".bind\0\0\0");
        pe[sh2 + 8..sh2 + 12].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh2 + 12..sh2 + 16].copy_from_slice(&bind_va.to_le_bytes());
        pe[sh2 + 16..sh2 + 20].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh2 + 20..sh2 + 24].copy_from_slice(&0x400u32.to_le_bytes());
        pe[sh2 + 36..sh2 + 40].copy_from_slice(&0xE000_0060u32.to_le_bytes());
        pe.extend_from_slice(&bind);

        let info = detect(&pe).expect("SteamStub 3.1 must be detected");
        assert_eq!(info.kind, PackerKind::SteamStub);
        let out = unpack(&pe).expect("SteamStub 3.1 unpack must succeed");
        assert_eq!(out.report.oep, 0x1000);
        let out_pe = PeInfo::parse(&out.bytes).unwrap();
        assert_eq!(out_pe.sections.len(), 1);
        assert_eq!(&out.bytes[0x200..0x400], &code_plain[..]);
    }

    #[test]
    fn enigma_detect_requires_strict_stub_and_taggant() {
        let mut pe = vec![0u8; 0x400];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&4u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes());
        pe[0x96..0x98].copy_from_slice(&0x0102u16.to_le_bytes());
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
        pe[opt + 16..opt + 20].copy_from_slice(&0x4020u32.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 56..opt + 60].copy_from_slice(&0x5000u32.to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&0x400u32.to_le_bytes());
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sh = opt + 0xE0;
        let write_sh = |buf: &mut [u8], idx: usize, name: &[u8; 8], vs: u32, va: u32, rs: u32, ro: u32, ch: u32| {
            let o = sh + idx * 40;
            buf[o..o + 8].copy_from_slice(name);
            buf[o + 8..o + 12].copy_from_slice(&vs.to_le_bytes());
            buf[o + 12..o + 16].copy_from_slice(&va.to_le_bytes());
            buf[o + 16..o + 20].copy_from_slice(&rs.to_le_bytes());
            buf[o + 20..o + 24].copy_from_slice(&ro.to_le_bytes());
            buf[o + 36..o + 40].copy_from_slice(&ch.to_le_bytes());
        };
        write_sh(&mut pe, 0, b".text\0\0\0", 0x1000, 0x1000, 0x200, 0x400, 0x6000_0020);
        write_sh(&mut pe, 1, b".rdata\0\0", 0x1000, 0x2000, 0x200, 0x600, 0x4000_0040);
        write_sh(&mut pe, 2, b"\0\0\0\0\0\0\0\0", 0x1000, 0x3000, 0x200, 0x800, 0xE000_0040);
        write_sh(&mut pe, 3, b".data\0\0\0", 0x1000, 0x4000, 0x200, 0xA00, 0xE000_0040);
        pe.extend_from_slice(&vec![0u8; 0x600]);
        let mut s3 = vec![0u8; 0x200];
        s3[0..16].copy_from_slice(b"TAGG\x00\x30\x00\x00Enigma\0\0");
        s3[0x20..0x22].copy_from_slice(&[0xEB, 0x08]);
        s3[0x22..0x26].copy_from_slice(&0xA00u32.to_le_bytes());
        s3[0x2A..0x31].copy_from_slice(&[0x60, 0xE8, 0x00, 0x00, 0x00, 0x00, 0x5D]);
        pe.extend_from_slice(&s3);

        let info = detect(&pe).expect("strict Enigma Protector signature must be detected");
        assert_eq!(info.kind, PackerKind::EnigmaProtector);
        assert_eq!(info.version, "x86");
        // 缺少真实 Loader 与元数据块时必须显式报错，绝不静默返回无效 PE
        assert!(unpack(&pe).is_err());
    }

    #[test]
    fn unpack_with_task_streams_live_console_milestones() {
        use crate::task::Sink;
        use std::sync::{Arc, Mutex};

        struct RecordingSink(Arc<Mutex<Vec<Record>>>);
        impl Sink for RecordingSink {
            fn record(&self, r: &Record) {
                self.0.lock().unwrap().push(r.clone());
            }
        }

        let outer = make_minimal_pe32(&[0xC3; 16], 0x1000);
        let inner = make_minimal_pe32(b"LiveLogPayload\0", 0x1008);
        let mut sdw = vec![0u8; 0x10000];
        sdw[..4].copy_from_slice(b"SdW7");
        let seed = 0xCAFE_BABEu32;
        sdw[8..12].copy_from_slice(&seed.to_le_bytes());
        let mut payload = vec![0x3Cu8; 0x9540];
        let crc = crc32_sdwrap(&payload);
        sdw[4..8].copy_from_slice(&crc.to_le_bytes());
        sdw_prng_xor(&mut payload, seed);
        sdw[0x10..0x9550].copy_from_slice(&payload);

        let mut packed = outer;
        packed.extend_from_slice(&sdw);
        packed.extend_from_slice(&inner);

        let buf = Arc::new(Mutex::new(Vec::new()));
        let task = Task::new(RecordingSink(buf.clone()));
        let out = unpack_with_task(&packed, &task).expect("SdWrap unpack_with_task must succeed");
        assert_eq!(out.report.oep, 0x1008);

        let records = buf.lock().unwrap();
        assert!(records.len() >= 3, "expected at least 3 live progress records, got {}", records.len());
    }

    #[test]
    fn detect_file_uses_mmap_and_skips_tiny_files() {
        let dir = std::env::temp_dir().join(format!("vnab-unpack-detect-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let tiny = dir.join("tiny.exe");
        std::fs::write(&tiny, b"MZ").unwrap();
        assert!(detect_file(&tiny).unwrap().is_none());
        assert!(detect_file(&dir.join("missing.exe")).is_err());

        let outer = make_minimal_pe32(&[0xC3; 16], 0x1000);
        let inner = make_minimal_pe32(b"MmapDetectPayload\0", 0x1004);
        let mut sdw = vec![0u8; 0x10000];
        sdw[..4].copy_from_slice(b"SdW7");
        let mut packed = outer;
        packed.extend_from_slice(&sdw);
        packed.extend_from_slice(&inner);
        let exe = dir.join("packed.exe");
        std::fs::write(&exe, &packed).unwrap();
        let info = detect_file(&exe).unwrap().expect("mmap detect_file must recognize SdWrap");
        assert_eq!(info.kind, PackerKind::SdWrap);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "需要环境变量 VNAB_UNPACK_SAMPLES（分号分隔的加壳可执行文件路径，只读）"]
    fn real_samples_unpack_in_memory() {
        let raw = std::env::var("VNAB_UNPACK_SAMPLES").expect("样本测试需要环境变量 VNAB_UNPACK_SAMPLES 指向加壳样本路径（分号分隔）");
        let paths: Vec<PathBuf> = std::env::split_paths(&raw).filter(|p| !p.as_os_str().is_empty()).collect();
        assert!(!paths.is_empty(), "VNAB_UNPACK_SAMPLES 未提供任何样本路径");
        let mut failed = Vec::new();
        for p in &paths {
            assert!(p.is_file(), "样本文件不存在：{}", p.display());
            let bytes = std::fs::read(p).unwrap();
            let info = detect(&bytes).unwrap_or_else(|| panic!("failed to detect {}", p.display()));
            match unpack(&bytes) {
                Ok(res) => {
                    assert_eq!(res.report.packer, info.kind, "{}", p.display());
                    let out_pe = PeInfo::parse(&res.bytes).unwrap_or_else(|e| panic!("invalid output PE for {}: {e:#}", p.display()));
                    println!(
                        "OK {} -> {} {} | OEP=0x{:X} | secs={} | {} | evb={}",
                        p.display(),
                        res.report.packer_name,
                        res.report.packer_version,
                        out_pe.entry_point,
                        out_pe.sections.len(),
                        res.report.iat_summary,
                        res.evb_files.len()
                    );
                }
                Err(e) => {
                    println!("ERR {}: {e:#}", p.display());
                    failed.push(format!("{}: {e:#}", p.display()));
                }
            }
        }
        assert!(failed.is_empty(), "failures:\n{}", failed.join("\n"));
    }
}
