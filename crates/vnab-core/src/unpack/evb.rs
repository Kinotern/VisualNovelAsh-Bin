//! Enigma Virtual Box（`EVB\0`）虚拟文件系统纯净解析器与宿主 PE 剥壳器。
//!
//! 容器布局（`.enigma1` + `.enigma2` EVB 结构）：
//! - `.enigma1` 存放 `EVB\0` 容器：
//!   - 64 字节（`0x40`）头部：`EVB\0`、`header_size: u32`、元数据、`tree_offset: u64`、
//!     `data_size: u64`、`total_size: u64`。
//!   - 深度优先节点流：`u32 size`、`u64` 保留字段、`u32 child_count`、UTF-16LE NUL 结尾名称、
//!     `u8 node_type`（`2` = 文件、`3` = 目录）：
//!     - 目录（`3`）：后接 1 字节填充 + 24 字节时间戳 + 4 字节属性标志。
//!     - 文件（`2`）：后接压缩标记、`u64 original_size`、24 字节 FILETIME、属性、相对偏移与存储长度；
//!       压缩时载荷以分块表开头（`hdr_sz: u32` 后接 `(offset: u64, comp_size: u32)` 项），
//!       每块经 aPLib 解压至最多 64 KiB。
//! - 宿主 PE 原节（`.text`、`.rdata`、`.data`、`.rsrc`）保持完好；剥离 `.enigma1` 与 `.enigma2`
//!   即可得到纯净宿主 EXE，同时通过 `parse_evb_container` 提取全部封装虚拟文件。

use anyhow::{Context as _, Result, ensure};

use super::codec::aplib_decompress;
use super::pe_util::{PeInfo, RebuiltSection, rebuild_pe, u16_le, u32_le, u64_le};
use super::{EvbFile, PackerInfo, PackerKind, SectionSummary, UnpackReport, UnpackedExe};

const EVB_MAGIC: &[u8; 4] = b"EVB\0";
const EVB_MAX_FILE_BYTES: usize = 256 << 20;
const EVB_MAX_TREE_DEPTH: usize = 64;
/// Overlay 大小阈值：超过后仅扫描紧邻 `pe.file_end` 的前导窗口以查找附加 `EVB\0`。
const EVB_OVERLAY_LARGE_THRESHOLD: usize = 64 << 20;
/// 当未知 overlay 超过 [`EVB_OVERLAY_LARGE_THRESHOLD`] 时扫描的前导窗口大小。
const EVB_OVERLAY_LARGE_PREFIX: usize = 4 << 20;
/// 已知非 EVB 封包 / 安装包 overlay 的原始魔数前缀（仅含引擎无关魔数）。
const NON_EVB_OVERLAY_MAGICS: &[&[u8]] = &[b"PK\x03\x04", b"7z\xBC\xAF\x27\x1C", b"Rar!\x1A\x07", b"MSCF", b"SdW"];

/// `EVB\0` 容器内单个虚拟文件的轻量元数据条目（仅解析索引，不解压载荷）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvbEntry {
    pub path: String,
    pub compressed: bool,
    pub original_size: u64,
    pub stored_size: u64,
    /// 原始载荷相对 `EVB\0` 容器起点的字节偏移。
    pub payload_offset: usize,
}

fn is_known_non_evb_overlay(overlay: &[u8]) -> bool {
    NON_EVB_OVERLAY_MAGICS.iter().any(|magic| overlay.starts_with(magic)) || overlay.get(8..20) == Some(b"NullsoftInst".as_slice())
}

/// 在 `.enigma1` 或 PE 节/overlay 中定位 `EVB\0` 容器起始偏移。
#[must_use]
pub fn find_evb_offset(bytes: &[u8], pe: &PeInfo) -> Option<usize> {
    // 优先检查 `.enigma1` 节（快速且精确）。
    if let Some(e1) = pe.sections.iter().find(|s| s.name == ".enigma1") {
        let start = e1.raw_offset as usize;
        let end = start.saturating_add(e1.raw_size as usize).min(bytes.len());
        if start < end
            && let Some(rel) = find_valid_evb_in(&bytes[start..], end - start)
        {
            return Some(start + rel);
        }
    }
    // 检查附加在 overlay 的 EVB 容器：跳过已知非 EVB 封包，并对超大 overlay 限制扫描窗口。
    if pe.file_end < bytes.len() {
        let overlay = &bytes[pe.file_end..];
        if !is_known_non_evb_overlay(overlay) {
            let max_scan = if overlay.len() > EVB_OVERLAY_LARGE_THRESHOLD { EVB_OVERLAY_LARGE_PREFIX } else { overlay.len() };
            if let Some(rel) = find_valid_evb_in(overlay, max_scan) {
                return Some(pe.file_end + rel);
            }
        }
    }
    None
}

fn find_valid_evb_in(slice: &[u8], max_scan_len: usize) -> Option<usize> {
    let scan_end = max_scan_len.min(slice.len());
    for off in memchr::memmem::find_iter(&slice[..scan_end], EVB_MAGIC) {
        if let Some(hdr_sz) = u32_le(slice, off + 4)
            && hdr_sz == 0x40
            && off + 0x50 <= slice.len()
            && let Some(tree_sz) = u32_le(slice, off + 0x40)
            && off.checked_add(0x44).and_then(|v| v.checked_add(tree_sz as usize)).is_some_and(|p| p <= slice.len())
        {
            return Some(off);
        }
    }
    None
}

#[must_use]
pub(crate) fn detect_with_index(pe: &PeInfo, evb_off: Option<usize>, file_count: usize, index_err: Option<&str>) -> Option<PackerInfo> {
    let has_enigma_secs = pe.sections.iter().any(|s| s.name == ".enigma1" || s.name == ".enigma2");
    if !has_enigma_secs && evb_off.is_none() {
        return None;
    }
    let arch = if pe.is_64 { "x64" } else { "x86" };
    let detail = match index_err {
        Some(err) => trf!(
            "含 EVB 虚拟文件系统与 .enigma 包装节（索引解析失败：{err}）",
            "EVB virtual filesystem with .enigma wrapper sections (index parse error: {err})"
        ),
        None => {
            trf!("含 EVB 虚拟文件系统（{} 个虚拟文件）与 .enigma 包装节", "EVB virtual filesystem ({} virtual files) with .enigma wrapper sections", file_count)
        }
    };
    Some(PackerInfo { kind: PackerKind::EnigmaEvb, name: "Enigma Virtual Box".to_owned(), version: format!("EVB ({arch})"), detail })
}

#[must_use]
pub fn detect(bytes: &[u8], pe: &PeInfo) -> Option<PackerInfo> {
    let has_enigma_secs = pe.sections.iter().any(|s| s.name == ".enigma1" || s.name == ".enigma2");
    let evb_off = find_evb_offset(bytes, pe);
    if !has_enigma_secs && evb_off.is_none() {
        return None;
    }
    let (file_count, index_err) = match evb_off.map(|o| parse_evb_index(bytes, o)) {
        Some(Ok(v)) => (v.len(), None),
        Some(Err(e)) => (0, Some(format!("{e:#}"))),
        None => (0, None),
    };
    detect_with_index(pe, evb_off, file_count, index_err.as_deref())
}

/// 从 `data[pos..]` 读取以 NUL 结尾的 UTF-16LE 字符串，返回 `(字符串, 下一偏移)`。
fn read_utf16_cstr(data: &[u8], mut pos: usize) -> Option<(String, usize)> {
    let mut units = Vec::new();
    while pos + 2 <= data.len() {
        let u = u16_le(data, pos)?;
        pos += 2;
        if u == 0 {
            return Some((String::from_utf16_lossy(&units), pos));
        }
        units.push(u);
        if units.len() > 1024 {
            return None;
        }
    }
    None
}

/// 仅解析 EVB 目录树头部为轻量 [`EvbEntry`] 元数据列表，不解压任何虚拟文件载荷。
pub fn parse_evb_index(bytes: &[u8], evb_offset: usize) -> Result<Vec<EvbEntry>> {
    let data = bytes.get(evb_offset..).context(tr!("EVB 容器偏移越界", "EVB container offset out of bounds"))?;
    parse_evb_index_slice(data)
}

fn parse_evb_index_slice(data: &[u8]) -> Result<Vec<EvbEntry>> {
    ensure!(data.get(..4) == Some(EVB_MAGIC), "{}", tr!("不是有效的 EVB 容器", "not a valid EVB container"));
    let hdr_sz = u32_le(data, 4).unwrap_or(0) as usize;
    ensure!(hdr_sz >= 0x40 && hdr_sz < data.len(), "{}", tr!("EVB 容器头不完整", "truncated EVB container header"));

    // 位于 `hdr_sz`（`0x40`）的主目录节点：
    //   +40: 0f 01 00 00  （从 +0x44 起的目录树总长 = 0x10F -> 载荷始于 0x44 + 0x10F = 0x153）
    //   +44: 00 00 00 00 00 00 00 00
    //   +4c: 01 00 00 00  （根节点数 = 1：`%DEFAULT FOLDER%`）
    //   +50: 00 00 00     （3 字节填充/类型）
    //   +53: 顺序深度优先子节点流（目录 = 类型 3，文件 = 类型 2）
    let tree_size = u32_le(data, hdr_sz).unwrap_or(0) as usize;
    let payload_base = hdr_sz.checked_add(4).and_then(|v| v.checked_add(tree_size)).context(tr!("EVB 目录树大小越界", "EVB tree size out of bounds"))?;
    ensure!(payload_base <= data.len(), "{}", tr!("EVB 数据区起点越界", "EVB payload base past end of file"));

    let root_count = u32_le(data, hdr_sz + 12).unwrap_or(0) as usize;
    let mut pos = hdr_sz + 19; // +0x40 + 0x13 = +0x53
    let mut out = Vec::new();

    #[allow(clippy::too_many_arguments)]
    fn walk(data: &[u8], payload_base: usize, tree_end: usize, pos: &mut usize, count: usize, prefix: &str, depth: usize, out: &mut Vec<EvbEntry>) {
        if depth > EVB_MAX_TREE_DEPTH {
            return;
        }
        for _ in 0..count {
            if *pos + 12 > tree_end {
                break;
            }
            let _id = u32_le(data, *pos).unwrap_or(0);
            let _parent_or_flags = u32_le(data, *pos + 4).unwrap_or(0);
            let children = u32_le(data, *pos + 8).unwrap_or(0) as usize;
            *pos += 12;
            let Some((name, after_name)) = read_utf16_cstr(data, *pos) else {
                break;
            };
            *pos = after_name;
            let Some(&node_type) = data.get(*pos) else { break };
            *pos += 1;

            match node_type {
                3 => {
                    // 目录：1 字节填充 + 24 字节 FILETIME + 4 字节标志 = 29 字节
                    *pos = (*pos).saturating_add(29);
                    let next_prefix = if name.starts_with('%') && name.ends_with('%') {
                        prefix.to_owned()
                    } else if prefix.is_empty() {
                        name
                    } else {
                        format!("{prefix}/{name}")
                    };
                    walk(data, payload_base, tree_end, pos, children, &next_prefix, depth + 1, out);
                }
                2 => {
                    // 文件（`node_type` 后固定 57 字节）：
                    //   +0..+2: 1B 填充 + 1B 压缩标志
                    //   +2..+10: orig_size (u64)
                    //   +10..+34: 3×FILETIME (24B)
                    //   +34..+41: attrs (u32) + 3B 填充
                    //   +41..+49: rel_off (u64)
                    //   +49..+57: stored_size (u64)
                    if *pos + 57 > tree_end {
                        break;
                    }
                    let compressed = data.get(*pos + 1).copied().unwrap_or(0) != 0;
                    let original_size = u64_le(data, *pos + 2).unwrap_or(0);
                    let rel_off = u64_le(data, *pos + 41).unwrap_or(0);
                    let stored_size = u64_le(data, *pos + 49).unwrap_or(0);
                    *pos += 57;

                    let full_path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
                    let payload_offset = payload_base.saturating_add(usize::try_from(rel_off).unwrap_or(usize::MAX));
                    out.push(EvbEntry { path: full_path, compressed, original_size, stored_size, payload_offset });
                }
                _ => {
                    // 遇到未知节点类型时安全终止，避免流错位。
                    break;
                }
            }
        }
    }

    walk(data, payload_base, payload_base, &mut pos, root_count, "", 0, &mut out);
    Ok(out)
}

/// 从 `EVB\0` 容器切片（`data[0..4] == b"EVB\0"`）解析并提取全部虚拟文件。
///
/// 容器布局：
/// - 头部（`0x40` 字节）：
///   - `+0x00`: `b"EVB\0"`
///   - `+0x04`: `header_size`（`0x40`）
///   - `+0x18`: `u64` 目录树偏移（`0x40`）
///   - `+0x20`: `u64` 载荷大小
///   - `+0x30`: `u64` 容器总大小
/// - 主节点（`+0x40`）：`u32 tree_size`、`u64`、`u32 root_count`、3 字节填充，后接深度优先子节点。
pub fn parse_evb_container(data: &[u8]) -> Result<Vec<EvbFile>> {
    let entries = parse_evb_index_slice(data)?;
    let mut out = Vec::with_capacity(entries.len());
    for entry in entries {
        let orig_size = usize::try_from(entry.original_size).unwrap_or(usize::MAX);
        ensure!(orig_size <= EVB_MAX_FILE_BYTES, "{}", tr!("EVB 虚拟文件超过 256 MiB 上限", "EVB virtual file exceeds 256 MiB limit"));
        let stored_size = usize::try_from(entry.stored_size).unwrap_or(usize::MAX);
        let start = entry.payload_offset;
        let end = start.checked_add(stored_size).context("EVB payload size overflow")?;
        let raw = data.get(start..end).context("truncated EVB payload")?;
        // Standalone EVB produced by the 2+ patch leaves the per-file bit zero,
        // while storing the same chunk table used by compressed EVB files.
        // A shorter payload cannot be a verbatim file: require valid chunks and
        // the declared decompressed length, rather than returning compressed text.
        let compressed = entry.compressed || stored_size < orig_size;
        let file_data = if compressed {
            decompress_evb_file(raw, orig_size)?
        } else {
            ensure!(stored_size == orig_size, "EVB uncompressed size mismatch");
            raw.to_vec()
        };
        ensure!(file_data.len() == orig_size, "EVB decompressed size mismatch");
        out.push(EvbFile { path: entry.path, data: file_data, compressed, original_size: entry.original_size });
    }
    Ok(out)
}

/// 解压分块 EVB 文件载荷（`u32 chunk_table_size` 后接 `(u64 offset, u32 comp_size)` 项，
/// 每块经 aPLib 解压至最多 64 KiB）。
fn decompress_evb_file(raw: &[u8], orig_size: usize) -> Result<Vec<u8>> {
    if raw.is_empty() || orig_size == 0 {
        return Ok(Vec::new());
    }
    ensure!(orig_size <= EVB_MAX_FILE_BYTES, "{}", tr!("EVB 虚拟文件超过 256 MiB 上限", "EVB virtual file exceeds 256 MiB limit"));
    let table_sz = u32_le(raw, 0).context(tr!("EVB 分块头截断", "truncated EVB chunk table"))? as usize;
    ensure!(
        table_sz >= 12 && table_sz <= raw.len() && table_sz.is_multiple_of(12),
        "{}",
        trf!("EVB 分块表大小异常（0x{table_sz:X}）", "invalid EVB chunk table size (0x{table_sz:X})")
    );
    let nchunks = table_sz / 12;
    let mut out = Vec::with_capacity(orig_size);
    for i in 0..nchunks {
        let entry = i * 12;
        // 第 0 项始于 `table_sz`（`entry[0..4]` 为 `table_sz`，`entry[4..8]` 为高 32 位 0，
        // `entry[8..12]` 为块 0 的 `comp_size`）；后续各项存储 `(u64 offset, u32 comp_size)`。
        let (off, csz) = if i == 0 {
            (table_sz, u32_le(raw, 8).unwrap_or(0) as usize)
        } else {
            (u64_le(raw, entry).unwrap_or(0) as usize, u32_le(raw, entry + 8).unwrap_or(0) as usize)
        };
        let chunk = raw.get(off..off.saturating_add(csz)).context(tr!("EVB 压缩分块越界", "EVB compressed chunk out of bounds"))?;
        let remain = orig_size.saturating_sub(out.len()).min(0x10000);
        if csz == remain && i + 1 == nchunks && aplib_decompress(chunk, 0x10000).is_err() {
            out.extend_from_slice(chunk);
        } else {
            let dec = aplib_decompress(chunk, 0x10000).context(tr!("EVB 分块 aPLib 解压失败", "EVB chunk aPLib decompression failed"))?;
            out.extend_from_slice(&dec);
        }
    }
    if out.len() > orig_size {
        out.truncate(orig_size);
    }
    Ok(out)
}

/// 剥离 Enigma Virtual Box PE：提取全部虚拟文件并移除 `.enigma1` / `.enigma2` 节。
pub fn unpack(bytes: &[u8], pe: &PeInfo, task: &crate::Task) -> Result<UnpackedExe> {
    use crate::log::{Cat, Line};

    task.stage(tr!("EVB：解析虚拟文件系统容器", "EVB: parsing virtual filesystem container"), 0);
    task.check()?;
    let evb_off = find_evb_offset(bytes, pe);
    let evb_files = match evb_off {
        Some(o) => {
            let list = parse_evb_container(&bytes[o..])?;
            task.put(Line::info(Cat::Unpack, trf!("解析 EVB 容器完成（偏移 0x{o:X}）", "Parsed EVB container (offset 0x{o:X})")).value(crate::log::items(
                list.len(),
                "个虚拟文件",
                "virtual files",
            )));
            list
        }
        None => Vec::new(),
    };

    task.stage(tr!("EVB：剥离 .enigma1/.enigma2 并重建宿主 PE", "EVB: stripping .enigma1/.enigma2 & rebuilding host PE"), 0);
    task.check()?;

    let mut kept = Vec::new();
    let mut stripped_rows = Vec::new();
    for s in &pe.sections {
        if s.name == ".enigma1" || s.name == ".enigma2" {
            stripped_rows.push(SectionSummary {
                name: s.name.clone(),
                rva: s.virtual_address,
                packed_size: u64::from(s.raw_size),
                unpacked_size: 0,
                note: tr!("已剥离 EVB 节", "stripped EVB section").to_owned(),
            });
            continue;
        }
        let data = if s.raw_size > 0 {
            bytes.get(s.raw_offset as usize..(s.raw_offset as usize).saturating_add(s.raw_size as usize)).unwrap_or_default().to_vec()
        } else {
            Vec::new()
        };
        kept.push(RebuiltSection {
            raw_name: s.raw_name,
            virtual_address: s.virtual_address,
            virtual_size: s.virtual_size,
            data,
            characteristics: s.characteristics,
        });
    }
    ensure!(!kept.is_empty(), "{}", tr!("剥离 .enigma 节后无剩余节", "no sections left after stripping .enigma sections"));

    let out_bytes = rebuild_pe(bytes, pe, kept, pe.entry_point, None, false, true)?;
    let out_pe = PeInfo::parse(&out_bytes)?;
    let (dlls, funcs) = out_pe.count_imports(&out_bytes);

    let mut sec_rows = Vec::new();
    for s in &out_pe.sections {
        sec_rows.push(SectionSummary {
            name: s.name.clone(),
            rva: s.virtual_address,
            packed_size: u64::from(s.raw_size),
            unpacked_size: u64::from(s.virtual_size.max(s.raw_size)),
            note: tr!("宿主原节", "host section").to_owned(),
        });
    }
    sec_rows.extend(stripped_rows);

    let mut extra = Vec::new();
    if let Some(o) = evb_off {
        extra.push((tr!("EVB 容器偏移", "EVB container offset").to_owned(), format!("0x{o:X}")));
    }
    if !evb_files.is_empty() {
        let names: Vec<&str> = evb_files.iter().take(8).map(|f| f.path.as_str()).collect();
        let more = if evb_files.len() > 8 { format!(" … (+{})", evb_files.len() - 8) } else { String::new() };
        extra.push((tr!("内嵌虚拟文件", "Virtual files").to_owned(), format!("{}{more}", names.join(", "))));
    }

    let report = UnpackReport {
        packer: PackerKind::EnigmaEvb,
        packer_name: "Enigma Virtual Box".to_owned(),
        packer_version: format!("EVB ({})", if pe.is_64 { "x64" } else { "x86" }),
        compression: if evb_files.iter().any(|f| f.compressed) { "aPLib (64 KiB chunks)".to_owned() } else { tr!("无压缩", "Uncompressed").to_owned() },
        key_summary: tr!("无（EVB 虚拟文件系统容器）", "None (EVB virtual filesystem container)").to_owned(),
        key_source: evb_off.map_or_else(|| ".enigma1/.enigma2".to_owned(), |o| format!("EVB\\0 @ 0x{o:X}")),
        oep: out_pe.entry_point,
        packed_ep: pe.entry_point,
        iat_summary: trf!("宿主 PE 导入表完好（{dlls} 个 DLL，{funcs} 个函数）", "host PE IAT intact ({dlls} DLLs, {funcs} functions)"),
        sections: sec_rows,
        extra,
        input_size: bytes.len() as u64,
        output_size: out_bytes.len() as u64,
        output_path: None,
        evb_count: evb_files.len(),
    };

    Ok(UnpackedExe { bytes: out_bytes, report, evb_files })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    fn make_pe_with_overlay(overlay: &[u8]) -> Vec<u8> {
        let mut pe = vec![0u8; 0x400];
        pe[0..2].copy_from_slice(b"MZ");
        pe[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        pe[0x80..0x84].copy_from_slice(b"PE\0\0");
        pe[0x84..0x86].copy_from_slice(&0x014Cu16.to_le_bytes());
        pe[0x86..0x88].copy_from_slice(&1u16.to_le_bytes());
        pe[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes());
        pe[0x96..0x98].copy_from_slice(&0x0102u16.to_le_bytes());
        let opt = 0x98;
        pe[opt..opt + 2].copy_from_slice(&0x010Bu16.to_le_bytes());
        pe[opt + 16..opt + 20].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        pe[opt + 32..opt + 36].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[opt + 36..opt + 40].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 56..opt + 60].copy_from_slice(&0x2000u32.to_le_bytes());
        pe[opt + 60..opt + 64].copy_from_slice(&0x200u32.to_le_bytes());
        pe[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sh = opt + 0xE0;
        pe[sh..sh + 8].copy_from_slice(b".text\0\0\0");
        pe[sh + 8..sh + 12].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 12..sh + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        pe[sh + 16..sh + 20].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 20..sh + 24].copy_from_slice(&0x200u32.to_le_bytes());
        pe[sh + 36..sh + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        pe.extend_from_slice(overlay);
        pe
    }

    fn make_synthetic_evb(file_name: &str, compressed: bool, orig_size: u64, payload: &[u8]) -> Vec<u8> {
        let mut tree = Vec::new();
        // +44..+4C：8 字节全零；+4C..+50：`root_count = 1`；+50..+53：3 字节填充
        tree.extend_from_slice(&[0u8; 8]);
        tree.extend_from_slice(&1u32.to_le_bytes());
        tree.extend_from_slice(&[0u8; 3]);
        // 目录 "%DEFAULT FOLDER%"（含 1 个子节点）
        tree.extend_from_slice(&1u32.to_le_bytes());
        tree.extend_from_slice(&1u32.to_le_bytes());
        tree.extend_from_slice(&1u32.to_le_bytes());
        for u in "%DEFAULT FOLDER%\0".encode_utf16() {
            tree.extend_from_slice(&u.to_le_bytes());
        }
        tree.push(3); // 目录
        tree.extend_from_slice(&[0u8; 29]);
        // 文件子节点
        tree.extend_from_slice(&2u32.to_le_bytes());
        tree.extend_from_slice(&1u32.to_le_bytes());
        tree.extend_from_slice(&0u32.to_le_bytes());
        for u in file_name.encode_utf16().chain(std::iter::once(0)) {
            tree.extend_from_slice(&u.to_le_bytes());
        }
        tree.push(2); // 文件
        let mut meta = [0u8; 57];
        meta[1] = u8::from(compressed);
        meta[2..10].copy_from_slice(&orig_size.to_le_bytes());
        meta[41..49].copy_from_slice(&0u64.to_le_bytes()); // rel_off
        meta[49..57].copy_from_slice(&(payload.len() as u64).to_le_bytes()); // stored_size
        tree.extend_from_slice(&meta);

        let mut evb = vec![0u8; 0x40];
        evb[0..4].copy_from_slice(EVB_MAGIC);
        evb[4..8].copy_from_slice(&0x40u32.to_le_bytes());
        evb.extend_from_slice(&(tree.len() as u32).to_le_bytes());
        evb.extend_from_slice(&tree);
        evb.extend_from_slice(payload);
        evb
    }

    #[test]
    fn parse_evb_index_and_detect_skip_decompression() {
        // 故意构造非法压缩载荷：`parse_evb_container` 必须报错，
        // 而 `parse_evb_index` 与 `detect` 因零解压仍应成功。
        let evb = make_synthetic_evb("packed.dat", true, 4096, &[0xFF; 8]);
        let bytes = make_pe_with_overlay(&evb);
        let pe = PeInfo::parse(&bytes).unwrap();
        let off = find_evb_offset(&bytes, &pe).expect("EVB overlay must be located");
        assert_eq!(off, 0x400);

        let entries = parse_evb_index(&bytes, off).expect("index parse must not decompress");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "packed.dat");
        assert!(entries[0].compressed);
        assert_eq!(entries[0].original_size, 4096);
        assert_eq!(entries[0].stored_size, 8);

        let info = detect(&bytes, &pe).expect("detect must succeed via index");
        assert_eq!(info.kind, PackerKind::EnigmaEvb);
        assert!(info.detail.contains('1'));
        assert!(parse_evb_container(&bytes[off..]).is_err());
    }

    #[test]
    fn known_non_evb_overlay_and_scan_cap_skip_false_scans() {
        let evb = make_synthetic_evb("hello.txt", false, 5, b"hello");
        let mut zip_overlay = b"PK\x03\x04\0\0\0\0".to_vec();
        zip_overlay.extend_from_slice(&evb);
        let bytes = make_pe_with_overlay(&zip_overlay);
        let pe = PeInfo::parse(&bytes).unwrap();
        assert_eq!(find_evb_offset(&bytes, &pe), None);

        // 扫描窗口上限应阻断位于 `max_scan_len` 之后的 EVB 签名命中。
        let mut padded = vec![0u8; 64];
        padded.extend_from_slice(&evb);
        assert_eq!(find_valid_evb_in(&padded, 32), None);
        assert_eq!(find_valid_evb_in(&padded, padded.len()), Some(64));
    }

    #[test]
    fn standalone_compressed_payload_with_clear_flag_and_truncation() {
        // A literal A, forty distance-1/length-3 matches, then an aPLib end token.
        let compressed = [
            0x41, 0xdb, 3, 3, 0x6d, 3, 3, 3, 0xb6, 3, 3, 3, 0xdb, 3, 3, 0x6d, 3, 3, 3, 0xb6, 3, 3, 3, 0xdb, 3, 3, 0x6d, 3, 3, 3, 0xb6, 3, 3, 3, 0xdb, 3, 3,
            0x6d, 3, 3, 3, 0xb6, 3, 3, 3, 0xdb, 3, 3, 0x6d, 3, 3, 3, 0xb6, 3, 3, 3, 0xc0, 0,
        ];
        let mut payload = Vec::new();
        payload.extend(12u64.to_le_bytes());
        payload.extend((compressed.len() as u32).to_le_bytes());
        payload.extend(compressed);
        let mut evb = make_synthetic_evb("config.txt", false, 121, &payload);
        let files = super::super::read_evb_container(&evb).unwrap();
        assert_eq!(files[0].data, vec![b'A'; 121]);
        assert!(files[0].compressed);
        evb.pop();
        assert!(super::super::read_evb_container(&evb).is_err());
    }
    #[test]
    fn oversize_members_are_rejected_before_payload_access() {
        // Only the declared length is oversized. No large test allocation is needed.
        for compressed in [false, true] {
            let evb = make_synthetic_evb("huge.bin", compressed, (EVB_MAX_FILE_BYTES + 1) as u64, b"x");
            let err = parse_evb_container(&evb).unwrap_err().to_string();
            assert!(err.contains("256 MiB"), "{err}");
        }
    }
}
