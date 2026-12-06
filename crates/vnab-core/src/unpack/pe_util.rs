//! 面向静态 EXE 脱壳的轻量 PE32 / PE32+ 解析与重建工具。
//!
//! 负责解析节表、Optional Header 与数据目录，以及基于重建导入目录（`.idata`）
//! 重新装配脱壳后 PE 映像，同时保持 `.rsrc` 原 RVA 与附加 overlay 不变。

use anyhow::{Result, bail, ensure};

pub const IMAGE_DIRECTORY_ENTRY_EXPORT: usize = 0;
pub const IMAGE_DIRECTORY_ENTRY_IMPORT: usize = 1;
pub const IMAGE_DIRECTORY_ENTRY_RESOURCE: usize = 2;
pub const IMAGE_DIRECTORY_ENTRY_BASERELOC: usize = 5;
pub const IMAGE_DIRECTORY_ENTRY_TLS: usize = 9;
pub const IMAGE_DIRECTORY_ENTRY_BOUND_IMPORT: usize = 11;
pub const IMAGE_DIRECTORY_ENTRY_IAT: usize = 12;

pub const SCN_CNT_CODE: u32 = 0x0000_0020;
pub const SCN_CNT_INITIALIZED_DATA: u32 = 0x0000_0040;
pub const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
pub const SCN_MEM_READ: u32 = 0x4000_0000;
pub const SCN_MEM_WRITE: u32 = 0x8000_0000;

/// COFF Characteristics: 映像为动态链接库（DLL）。
pub const IMAGE_FILE_DLL: u16 = 0x2000;

/// 计算标准 Windows PE 16 位折叠校验和（等价于 `ImageHlp::CheckSumMappedFile`）。
#[must_use]
pub fn compute_pe_checksum(bytes: &[u8], checksum_off: usize) -> u32 {
    let mut sum: u64 = 0;
    let mut idx = 0usize;
    while idx < bytes.len() {
        if idx == checksum_off || idx == checksum_off + 2 {
            idx += 2;
            continue;
        }
        let lo = u64::from(bytes[idx]);
        let hi = u64::from(bytes.get(idx + 1).copied().unwrap_or(0));
        sum += lo | (hi << 8);
        sum = (sum & 0xFFFF) + (sum >> 16);
        idx += 2;
    }
    sum = (sum & 0xFFFF) + (sum >> 16);
    ((sum & 0xFFFF) as u32).wrapping_add(bytes.len() as u32)
}

/// 从 `b[off..]` 读取可打印 ASCII NUL 结尾字符串（最长 `max_len` 字节）。
#[must_use]
pub fn read_ascii_cstr(b: &[u8], off: usize, max_len: usize) -> Option<String> {
    let slice = b.get(off..)?;
    let len = slice.iter().take(max_len).position(|&c| c == 0)?;
    if len == 0 {
        return None;
    }
    let s = std::str::from_utf8(&slice[..len]).ok()?;
    s.bytes().all(|c| (0x20..=0x7E).contains(&c)).then(|| s.to_owned())
}

#[inline]
pub fn u16_le(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off.checked_add(2)?)?.try_into().ok()?))
}

#[inline]
pub fn u32_le(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off.checked_add(4)?)?.try_into().ok()?))
}

#[inline]
pub fn i32_le(b: &[u8], off: usize) -> Option<i32> {
    Some(i32::from_le_bytes(b.get(off..off.checked_add(4)?)?.try_into().ok()?))
}

#[inline]
pub fn u64_le(b: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(off..off.checked_add(8)?)?.try_into().ok()?))
}

#[inline]
pub fn align_up(v: u32, align: u32) -> u32 {
    if align == 0 {
        return v;
    }
    let rem = v % align;
    if rem == 0 { v } else { v.saturating_add(align - rem) }
}

#[derive(Debug, Clone)]
pub struct PeSection {
    pub raw_name: [u8; 8],
    pub name: String,
    pub virtual_size: u32,
    pub virtual_address: u32,
    pub raw_size: u32,
    pub raw_offset: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone)]
pub struct PeInfo {
    pub pe_offset: usize,
    pub machine: u16,
    pub characteristics: u16,
    pub is_64: bool,
    pub optional_size: usize,
    pub sections_offset: usize,
    pub entry_point: u32,
    pub image_base: u64,
    pub section_alignment: u32,
    pub file_alignment: u32,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub data_dirs_offset: usize,
    pub data_dir_count: usize,
    pub sections: Vec<PeSection>,
    pub file_end: usize,
}

impl PeInfo {
    /// 返回 COFF `Machine` 对应的架构标签（`x86` / `x64` / `arm64` / 十六进制码）。
    #[must_use]
    pub fn arch_label(&self) -> String {
        match self.machine {
            0x014C => "x86".to_owned(),
            0x8664 => "x64".to_owned(),
            0xAA64 => "arm64".to_owned(),
            other => format!("0x{other:04X}"),
        }
    }

    pub fn parse(b: &[u8]) -> Result<Self> {
        ensure!(b.get(..2) == Some(b"MZ"), "{}", tr!("不是有效的 PE 文件（缺少 MZ 头）", "not a valid PE file (missing MZ header)"));
        let pe_offset = u32_le(b, 0x3C).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 头 e_lfanew 截断", "truncated PE e_lfanew")))? as usize;
        ensure!(
            b.get(pe_offset..pe_offset.saturating_add(4)) == Some(b"PE\0\0"),
            "{}",
            tr!("不是有效的 PE 文件（缺少 PE 标记）", "not a valid PE file (missing PE signature)")
        );
        let coff = pe_offset + 4;
        let machine = u16_le(b, coff).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 头 COFF 机器类型字段截断", "truncated PE COFF machine field")))?;
        let nsec = usize::from(u16_le(b, coff + 2).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 头 COFF 节数字段截断", "truncated PE COFF section count")))?);
        let optional_size =
            usize::from(u16_le(b, coff + 16).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 头可选头长度字段截断", "truncated PE optional header size")))?);
        let characteristics =
            u16_le(b, coff + 18).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 头 COFF 特性标志字段截断", "truncated PE COFF characteristics")))?;
        let opt = coff + 20;
        let magic = u16_le(b, opt).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 可选头魔数字段截断", "truncated PE optional header magic")))?;
        let is_64 = match magic {
            0x010B => false,
            0x020B => true,
            _ => bail!("{}", trf!("不支持的 PE OptionalHeader 魔数 0x{magic:04X}", "unsupported PE optional magic 0x{magic:04X}")),
        };
        let entry_point = u32_le(b, opt + 16).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 入口点字段截断", "truncated PE entry_point field")))?;
        let image_base = if is_64 {
            u64_le(b, opt + 24).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE ImageBase 字段截断", "truncated PE image_base field")))?
        } else {
            u64::from(u32_le(b, opt + 28).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE ImageBase 字段截断", "truncated PE image_base field")))?)
        };
        let section_alignment = u32_le(b, opt + 32).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 节对齐字段截断", "truncated PE section_alignment field")))?;
        let file_alignment = u32_le(b, opt + 36).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE 文件对齐字段截断", "truncated PE file_alignment field")))?;
        let size_of_image = u32_le(b, opt + 56).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE SizeOfImage 字段截断", "truncated PE size_of_image field")))?;
        let size_of_headers =
            u32_le(b, opt + 60).ok_or_else(|| anyhow::anyhow!("{}", tr!("PE SizeOfHeaders 字段截断", "truncated PE size_of_headers field")))?;
        let dd_rel = if is_64 { 112 } else { 96 };
        let data_dirs_offset = opt + dd_rel;
        let data_dir_count = u32_le(b, data_dirs_offset - 4).unwrap_or(0).min(16) as usize;
        let sections_offset = opt + optional_size;
        let mut sections = Vec::with_capacity(nsec);
        let mut file_end = sections_offset.saturating_add(nsec.saturating_mul(40));
        for i in 0..nsec {
            let o = sections_offset + i * 40;
            let raw = b.get(o..o + 40).ok_or_else(|| anyhow::anyhow!("{}", trf!("节表第 {i} 项越界", "section header {i} out of bounds")))?;
            let mut raw_name = [0u8; 8];
            raw_name.copy_from_slice(&raw[..8]);
            let name = String::from_utf8_lossy(&raw_name).trim_end_matches('\0').to_owned();
            let virtual_size = u32_le(raw, 8).unwrap_or(0);
            let virtual_address = u32_le(raw, 12).unwrap_or(0);
            let raw_size = u32_le(raw, 16).unwrap_or(0);
            let raw_offset = u32_le(raw, 20).unwrap_or(0);
            let characteristics = u32_le(raw, 36).unwrap_or(0);
            if raw_size > 0 {
                file_end = file_end.max((raw_offset as usize).saturating_add(raw_size as usize));
            }
            sections.push(PeSection { raw_name, name, virtual_size, virtual_address, raw_size, raw_offset, characteristics });
        }
        Ok(Self {
            pe_offset,
            machine,
            characteristics,
            is_64,
            optional_size,
            sections_offset,
            entry_point,
            image_base,
            section_alignment,
            file_alignment,
            size_of_image,
            size_of_headers,
            data_dirs_offset,
            data_dir_count,
            sections,
            file_end: file_end.min(b.len()),
        })
    }

    #[must_use]
    pub fn data_dir(&self, b: &[u8], idx: usize) -> (u32, u32) {
        if idx >= self.data_dir_count {
            return (0, 0);
        }
        let o = self.data_dirs_offset + idx * 8;
        (u32_le(b, o).unwrap_or(0), u32_le(b, o + 4).unwrap_or(0))
    }

    /// 返回非零数据目录项 `(rva_or_off, size)`；不存在或全零时返回 `None`。
    #[must_use]
    pub fn data_dir_nonzero(&self, b: &[u8], idx: usize) -> Option<(u32, u32)> {
        let (rva, sz) = self.data_dir(b, idx);
        (rva != 0 || sz != 0).then_some((rva, sz))
    }

    #[must_use]
    pub fn rva_to_offset(&self, rva: u32) -> Option<usize> {
        if rva < self.size_of_headers {
            return Some(rva as usize);
        }
        for s in &self.sections {
            let span = if s.virtual_size > 0 { s.virtual_size } else { s.raw_size };
            if rva >= s.virtual_address && rva < s.virtual_address.saturating_add(span) {
                let delta = rva - s.virtual_address;
                if delta < s.raw_size {
                    return Some((s.raw_offset as usize).saturating_add(delta as usize));
                }
            }
        }
        None
    }

    #[must_use]
    pub fn section_containing_rva(&self, rva: u32) -> Option<(usize, &PeSection)> {
        self.sections.iter().enumerate().find(|(_, s)| {
            let span = if s.virtual_size > 0 { s.virtual_size } else { s.raw_size };
            rva >= s.virtual_address && rva < s.virtual_address.saturating_add(span)
        })
    }

    /// 统计 PE 导入目录中的 DLL 数与函数总数（供控制台报告使用）。
    #[must_use]
    pub fn count_imports(&self, b: &[u8]) -> (usize, usize) {
        let (imp_rva, _) = self.data_dir(b, IMAGE_DIRECTORY_ENTRY_IMPORT);
        if imp_rva == 0 {
            return (0, 0);
        }
        let Some(mut pos) = self.rva_to_offset(imp_rva) else { return (0, 0) };
        let mut dlls = 0usize;
        let mut funcs = 0usize;
        let step = if self.is_64 { 8usize } else { 4usize };
        while pos + 20 <= b.len() {
            let oft = u32_le(b, pos).unwrap_or(0);
            let name_rva = u32_le(b, pos + 12).unwrap_or(0);
            let ft = u32_le(b, pos + 16).unwrap_or(0);
            pos += 20;
            if name_rva == 0 {
                break;
            }
            dlls += 1;
            let thunk_rva = if oft != 0 { oft } else { ft };
            if let Some(mut tpos) = self.rva_to_offset(thunk_rva) {
                while tpos + step <= b.len() {
                    let v = if self.is_64 { u64_le(b, tpos).unwrap_or(0) } else { u64::from(u32_le(b, tpos).unwrap_or(0)) };
                    tpos += step;
                    if v == 0 {
                        break;
                    }
                    funcs += 1;
                }
            }
        }
        (dlls, funcs)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImportFunc {
    Name(String),
    Ordinal(u16),
}

#[derive(Debug, Clone)]
pub struct ImportDll {
    pub dll_name: String,
    /// 脱壳映像中 FirstThunk（IAT）槽位数组的 RVA。
    pub first_thunk_rva: u32,
    pub funcs: Vec<ImportFunc>,
}

/// 重建 PE 映像所用的单个节数据。
#[derive(Debug, Clone)]
pub struct RebuiltSection {
    pub raw_name: [u8; 8],
    pub virtual_address: u32,
    pub virtual_size: u32,
    pub data: Vec<u8>,
    pub characteristics: u32,
}

impl RebuiltSection {
    #[must_use]
    pub fn named(name: &str, va: u32, vsz: u32, data: Vec<u8>, ch: u32) -> Self {
        let mut raw_name = [0u8; 8];
        let nb = name.as_bytes();
        let n = nb.len().min(8);
        raw_name[..n].copy_from_slice(&nb[..n]);
        Self { raw_name, virtual_address: va, virtual_size: vsz, data, characteristics: ch }
    }
}

/// [`build_idata`] 返回值：`.idata` 节字节、导入目录大小及需就地回写的 IAT FirstThunk 项。
pub struct BuiltIdata {
    pub bytes: Vec<u8>,
    pub import_dir_size: u32,
    pub iat_writes: Vec<(u32, Vec<u8>)>,
}

/// 构造包含标准 PE 导入目录、OriginalFirstThunk、Hint/Name 表与 DLL 名的 `.idata` 节。
/// `iat_writes` 返回 `(rva, thunk 字节)` 以就地填充 FirstThunk 槽位，
/// 使静态分析工具（`vnab-kit::exe::names`、IDA 等）准确识别所有导入函数。
#[must_use]
pub fn build_idata(idata_rva: u32, is_64: bool, imports: &[ImportDll]) -> BuiltIdata {
    if imports.is_empty() {
        return BuiltIdata { bytes: Vec::new(), import_dir_size: 0, iat_writes: Vec::new() };
    }
    let ptr_size = if is_64 { 8usize } else { 4usize };
    let desc_table_size = (imports.len() + 1) * 20;
    let mut buf = vec![0u8; desc_table_size];

    let mut oft_rvas = Vec::with_capacity(imports.len());
    let mut name_rvas = Vec::with_capacity(imports.len());
    let mut iat_writes: Vec<(u32, Vec<u8>)> = Vec::new();

    // 1. 追加各 DLL 名称字符串
    for dll in imports {
        let rva = idata_rva + buf.len() as u32;
        name_rvas.push(rva);
        buf.extend_from_slice(dll.dll_name.as_bytes());
        buf.push(0);
        if !buf.len().is_multiple_of(2) {
            buf.push(0);
        }
    }

    // 2. 追加所有具名函数的 Hint/Name 项并记录对应 thunk 值
    let mut all_thunks: Vec<Vec<u64>> = Vec::with_capacity(imports.len());
    let ord_flag: u64 = if is_64 { 1u64 << 63 } else { 1u64 << 31 };
    for dll in imports {
        let mut thunks = Vec::with_capacity(dll.funcs.len());
        for f in &dll.funcs {
            match f {
                ImportFunc::Ordinal(ord) => thunks.push(ord_flag | u64::from(*ord)),
                ImportFunc::Name(name) => {
                    if !buf.len().is_multiple_of(2) {
                        buf.push(0);
                    }
                    let rva = idata_rva + buf.len() as u32;
                    buf.extend_from_slice(&0u16.to_le_bytes()); // Hint = 0
                    buf.extend_from_slice(name.as_bytes());
                    buf.push(0);
                    thunks.push(u64::from(rva));
                }
            }
        }
        all_thunks.push(thunks);
    }

    // 写入 OriginalFirstThunk 数组前按 `ptr_size` 对齐
    while !buf.len().is_multiple_of(ptr_size) {
        buf.push(0);
    }

    // 3. 追加 OriginalFirstThunk 数组并准备就地回写的 FirstThunk 数据
    for (dll, thunks) in imports.iter().zip(&all_thunks) {
        let oft_rva = idata_rva + buf.len() as u32;
        oft_rvas.push(oft_rva);
        let mut ft_bytes = Vec::with_capacity((thunks.len() + 1) * ptr_size);
        for &val in thunks {
            if is_64 {
                buf.extend_from_slice(&val.to_le_bytes());
                ft_bytes.extend_from_slice(&val.to_le_bytes());
            } else {
                buf.extend_from_slice(&(val as u32).to_le_bytes());
                ft_bytes.extend_from_slice(&(val as u32).to_le_bytes());
            }
        }
        // 空 thunk 终止符
        buf.extend(std::iter::repeat_n(0u8, ptr_size));
        ft_bytes.extend(std::iter::repeat_n(0u8, ptr_size));
        if dll.first_thunk_rva != 0 {
            iat_writes.push((dll.first_thunk_rva, ft_bytes));
        }
    }

    // 4. 在 `buf[0..desc_table_size]` 填充 `IMAGE_IMPORT_DESCRIPTOR` 表
    for (idx, dll) in imports.iter().enumerate() {
        let o = idx * 20;
        let oft = oft_rvas[idx];
        let ft = if dll.first_thunk_rva != 0 { dll.first_thunk_rva } else { oft };
        buf[o..o + 4].copy_from_slice(&oft.to_le_bytes());
        // `TimeDateStamp` (4..8) = 0，`ForwarderChain` (8..12) = 0
        buf[o + 12..o + 16].copy_from_slice(&name_rvas[idx].to_le_bytes());
        buf[o + 16..o + 20].copy_from_slice(&ft.to_le_bytes());
    }

    BuiltIdata { bytes: buf, import_dir_size: desc_table_size as u32, iat_writes }
}

/// 基于原 PE 头模板、新节列表、新 OEP、可选重建导入表与原始 overlay 重建 PE 文件。
pub fn rebuild_pe(
    orig: &[u8], info: &PeInfo, mut sections: Vec<RebuiltSection>, new_oep: u32, imports: Option<&[ImportDll]>, clear_reloc: bool, preserve_overlay: bool,
) -> Result<Vec<u8>> {
    let sec_align = info.section_alignment.max(0x1000);
    let file_align = info.file_alignment.max(0x200);

    let mut import_dir: Option<(u32, u32)> = None;
    if let Some(imps) = imports
        && !imps.is_empty()
    {
        let next_va =
            sections.iter().map(|s| align_up(s.virtual_address.saturating_add(s.virtual_size.max(s.data.len() as u32)), sec_align)).max().unwrap_or(sec_align);
        let BuiltIdata { bytes: idata, import_dir_size: imp_sz, iat_writes } = build_idata(next_va, info.is_64, imps);
        // 将 FirstThunk 条目就地回写至对应目标节
        for (rva, bytes) in iat_writes {
            for s in &mut sections {
                if rva >= s.virtual_address {
                    let delta = (rva - s.virtual_address) as usize;
                    if delta + bytes.len() <= s.data.len() {
                        s.data[delta..delta + bytes.len()].copy_from_slice(&bytes);
                        break;
                    }
                }
            }
        }
        let idata_vsz = idata.len() as u32;
        sections.push(RebuiltSection::named(".idata", next_va, idata_vsz, idata, SCN_CNT_INITIALIZED_DATA | SCN_MEM_READ | SCN_MEM_WRITE));
        import_dir = Some((next_va, imp_sz));
    }

    // 计算容纳全部节表项所需的对齐头部大小
    let headers_need = info.sections_offset + sections.len() * 40;
    let headers_size = align_up(headers_need as u32, file_align).max(info.size_of_headers) as usize;
    let mut out = vec![0u8; headers_size];
    let copy_hdr = info.sections_offset.min(orig.len()).min(out.len());
    out[..copy_hdr].copy_from_slice(&orig[..copy_hdr]);

    // 更新 COFF `NumberOfSections`
    let nsec_u16 = u16::try_from(sections.len()).map_err(|_| anyhow::anyhow!("too many PE sections"))?;
    out[info.pe_offset + 6..info.pe_offset + 8].copy_from_slice(&nsec_u16.to_le_bytes());

    // 按 `file_alignment` 顺序写出各节
    let mut cur_raw = headers_size as u32;
    let mut max_va_end = align_up(headers_size as u32, sec_align);
    for (idx, s) in sections.iter().enumerate() {
        let raw_len = if s.data.is_empty() { 0 } else { align_up(s.data.len() as u32, file_align) };
        let raw_off = if raw_len == 0 { 0 } else { cur_raw };
        let vsz = s.virtual_size.max(s.data.len() as u32);
        let sh_off = info.sections_offset + idx * 40;
        out[sh_off..sh_off + 8].copy_from_slice(&s.raw_name);
        out[sh_off + 8..sh_off + 12].copy_from_slice(&vsz.to_le_bytes());
        out[sh_off + 12..sh_off + 16].copy_from_slice(&s.virtual_address.to_le_bytes());
        out[sh_off + 16..sh_off + 20].copy_from_slice(&raw_len.to_le_bytes());
        out[sh_off + 20..sh_off + 24].copy_from_slice(&raw_off.to_le_bytes());
        out[sh_off + 24..sh_off + 36].fill(0);
        out[sh_off + 36..sh_off + 40].copy_from_slice(&s.characteristics.to_le_bytes());

        if raw_len > 0 {
            out.extend_from_slice(&s.data);
            let pad = (raw_len as usize) - s.data.len();
            if pad > 0 {
                out.resize(out.len() + pad, 0);
            }
            cur_raw = cur_raw.saturating_add(raw_len);
        }
        max_va_end = max_va_end.max(align_up(s.virtual_address.saturating_add(vsz), sec_align));
    }

    // 回填 OptionalHeader：OEP、SizeOfImage、SizeOfHeaders、CheckSum=0 与数据目录
    let opt = info.pe_offset + 24;
    out[opt + 16..opt + 20].copy_from_slice(&new_oep.to_le_bytes());
    out[opt + 56..opt + 60].copy_from_slice(&max_va_end.to_le_bytes());
    out[opt + 60..opt + 64].copy_from_slice(&(headers_size as u32).to_le_bytes());
    out[opt + 64..opt + 68].copy_from_slice(&0u32.to_le_bytes()); // CheckSum = 0

    let set_dd = |buf: &mut [u8], idx: usize, rva: u32, sz: u32| {
        if idx < info.data_dir_count {
            let o = info.data_dirs_offset + idx * 8;
            if o + 8 <= buf.len() {
                buf[o..o + 4].copy_from_slice(&rva.to_le_bytes());
                buf[o + 4..o + 8].copy_from_slice(&sz.to_le_bytes());
            }
        }
    };
    if let Some((rva, sz)) = import_dir {
        set_dd(&mut out, IMAGE_DIRECTORY_ENTRY_IMPORT, rva, sz);
        set_dd(&mut out, IMAGE_DIRECTORY_ENTRY_BOUND_IMPORT, 0, 0);
        set_dd(&mut out, IMAGE_DIRECTORY_ENTRY_IAT, 0, 0);
    }
    if clear_reloc {
        set_dd(&mut out, IMAGE_DIRECTORY_ENTRY_BASERELOC, 0, 0);
    }
    // 若原 TLS 目录 RVA 不再落于任何保留节内，则清零 TLS 数据目录
    let (tls_rva, _) = info.data_dir(orig, IMAGE_DIRECTORY_ENTRY_TLS);
    if tls_rva != 0 && !sections.iter().any(|s| tls_rva >= s.virtual_address && tls_rva < s.virtual_address + s.virtual_size.max(s.data.len() as u32)) {
        set_dd(&mut out, IMAGE_DIRECTORY_ENTRY_TLS, 0, 0);
    }

    if preserve_overlay && info.file_end < orig.len() {
        out.extend_from_slice(&orig[info.file_end..]);
    }
    Ok(out)
}
