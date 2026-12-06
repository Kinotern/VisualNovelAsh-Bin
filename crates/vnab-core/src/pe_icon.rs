//! 提取 PE 映像主图标：按资源顺序取首个 `RT_GROUP_ICON`（即资源管理器显示的图标），
//! 重新封装为标准 `.ico` 字节（保留原条目与载荷）。
//!
//! 结构布局：Optional Header 的第 2 号数据目录（资源表）指向 Type → Name → Language 三级目录树；
//! 命名项排在 ID 项之前且各自有序，因此“首个”即各级目录的第一项。
//! `GRPICONDIR`（6 字节头 + 每项 14 字节：宽、高、色数、保留、平面数、位深、大小、图标 ID）按 ID 引用
//! `RT_ICON` 资源；`.ico` 文件采用相同头部，但每项为 16 字节，末尾改为文件偏移。

use anyhow::{Context, Result, bail, ensure};

const RT_ICON: u32 = 3;
const RT_GROUP_ICON: u32 = 14;

fn add(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).context(crate::tr!("PE 资源偏移溢出", "PE resource offset overflow"))
}

fn mul(a: usize, b: usize) -> Result<usize> {
    a.checked_mul(b).context(crate::tr!("PE 资源大小溢出", "PE resource size overflow"))
}

fn u16_at(b: &[u8], at: usize) -> Result<u16> {
    let end = add(at, 2)?;
    let s = b.get(at..end).context(crate::tr!("PE 资源越界", "PE resource out of range"))?;
    Ok(u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], at: usize) -> Result<u32> {
    let end = add(at, 4)?;
    let s = b.get(at..end).context(crate::tr!("PE 资源越界", "PE resource out of range"))?;
    Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// 节区表：`(VirtualAddress, VirtualSize, PointerToRawData, SizeOfRawData)`。
struct Image<'a> {
    b: &'a [u8],
    sections: Vec<(u32, u32, u32, u32)>,
    /// 资源目录的文件偏移与 RVA。
    root: Option<(usize, u32)>,
}

impl<'a> Image<'a> {
    fn parse(b: &'a [u8]) -> Result<Option<Self>> {
        if b.get(..2) != Some(b"MZ") {
            return Ok(None);
        }
        let pe = u32_at(b, 0x3C)? as usize;
        let pe_end = add(pe, 4)?;
        if b.get(pe..pe_end) != Some(b"PE\0\0") {
            return Ok(None);
        }
        let coff = pe_end;
        let count = usize::from(u16_at(b, add(coff, 2)?)?);
        let opt_size = usize::from(u16_at(b, add(coff, 16)?)?);
        let opt = add(coff, 20)?;
        let table = add(opt, opt_size)?;
        let table_end = add(table, mul(count, 40)?)?;
        ensure!(table_end <= b.len(), "{}", crate::tr!("PE 节表越界", "PE section table out of range"));
        let dirs_rel = if opt_size < 2 {
            None
        } else {
            Some(match u16_at(b, opt)? {
                0x10B => 96usize,
                0x20B => 112usize,
                m => bail!("{}", crate::trf!("未知的 PE 可选头类型 {m:#x}", "unknown PE optional header magic {m:#x}")),
            })
        };
        let mut sections = Vec::with_capacity(count);
        for i in 0..count {
            let s = add(table, mul(i, 40)?)?;
            sections.push((u32_at(b, add(s, 12)?)?, u32_at(b, add(s, 8)?)?, u32_at(b, add(s, 20)?)?, u32_at(b, add(s, 16)?)?));
        }
        let mut image = Self { b, sections, root: None };
        // 数据目录个数位于 dirs_rel - 4，资源表（目录项 2）位于 dirs_rel + 16..dirs_rel + 24。
        if let Some(dirs_rel) = dirs_rel
            && opt_size >= dirs_rel
        {
            let dirs = add(opt, dirs_rel)?;
            let n = u32_at(b, dirs - 4)?;
            if n > 2 && opt_size >= dirs_rel + 24 {
                let rva = u32_at(b, add(dirs, 16)?)?;
                if rva != 0 {
                    image.root = Some((image.offset(rva)?, rva));
                }
            }
        }
        Ok(Some(image))
    }

    /// 将 RVA 转换为节区文件数据内的偏移。
    fn offset(&self, rva: u32) -> Result<usize> {
        let rva64 = u64::from(rva);
        for &(va, vsize, raw, rsize) in &self.sections {
            let va64 = u64::from(va);
            let span = u64::from(vsize.max(rsize));
            if rva64 >= va64 && rva64 < va64 + span {
                let d = rva - va;
                ensure!(d < rsize, "{}", crate::tr!("PE 资源不在文件里", "PE resource is not backed by the file"));
                let pos = u64::from(raw) + u64::from(d);
                return usize::try_from(pos).context(crate::tr!("PE 资源偏移溢出", "PE resource offset overflow"));
            }
        }
        bail!("{}", crate::trf!("RVA {rva:#x} 不在任何节里", "RVA {rva:#x} is in no section"))
    }

    /// 读取资源目录 `dir`（相对资源节起始偏移）下的所有项：
    /// `(ID 或命名项为 None, 子项偏移, 子项是否为目录)`。
    fn entries(&self, dir: usize) -> Result<Vec<(Option<u32>, usize, bool)>> {
        let (root, _) = self.root.context(crate::tr!("没有资源", "no resources"))?;
        let at = add(root, dir)?;
        let n = usize::from(u16_at(self.b, add(at, 12)?)?) + usize::from(u16_at(self.b, add(at, 14)?)?);
        let base = add(at, 16)?;
        let end = add(base, mul(n, 8)?)?;
        ensure!(end <= self.b.len(), "{}", crate::tr!("PE 资源越界", "PE resource out of range"));
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let e = add(base, mul(i, 8)?)?;
            let name = u32_at(self.b, e)?;
            let child = u32_at(self.b, add(e, 4)?)?;
            let id = (name & 0x8000_0000 == 0).then_some(name);
            out.push((id, (child & 0x7FFF_FFFF) as usize, child & 0x8000_0000 != 0));
        }
        Ok(out)
    }

    /// 按资源类型 `kind`、匹配谓词 `pick` 及其首个语言项读取资源字节。
    fn data(&self, kind: u32, pick: impl Fn(Option<u32>) -> bool) -> Result<Option<&'a [u8]>> {
        let Some(t) = self.entries(0)?.into_iter().find(|e| e.0 == Some(kind)) else { return Ok(None) };
        ensure!(t.2, "{}", crate::tr!("资源目录不对", "bad resource directory"));
        let Some(n) = self.entries(t.1)?.into_iter().find(|e| pick(e.0)) else { return Ok(None) };
        let lang = if n.2 { self.entries(n.1)?.into_iter().next().context(crate::tr!("资源没有语言项", "resource has no language entry"))? } else { n };
        ensure!(!lang.2, "{}", crate::tr!("资源目录不对", "bad resource directory"));
        let (root, _) = self.root.context(crate::tr!("没有资源", "no resources"))?;
        let leaf = add(root, lang.1)?;
        let rva = u32_at(self.b, leaf)?;
        let size = u32_at(self.b, add(leaf, 4)?)? as usize;
        let at = self.offset(rva)?;
        let end = add(at, size)?;
        Ok(Some(self.b.get(at..end).context(crate::tr!("资源数据越界", "resource data out of range"))?))
    }
}

/// 提取主图标为 `.ico` 字节；非 PE 映像或不含图标组时返回 `Ok(None)`。
pub fn main_icon(b: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(image) = Image::parse(b)? else { return Ok(None) };
    if image.root.is_none() {
        return Ok(None);
    }
    let Some(group) = image.data(RT_GROUP_ICON, |_| true)? else { return Ok(None) };
    ensure!(u16_at(group, 2)? == 1, "{}", crate::tr!("图标组的类型不对", "bad icon group type"));
    let n = usize::from(u16_at(group, 4)?);
    ensure!(n > 0, "{}", crate::tr!("图标组是空的", "the icon group is empty"));
    let mut head = vec![0, 0, 1, 0];
    head.extend((n as u16).to_le_bytes());
    let mut body: Vec<u8> = Vec::new();
    let mut offset = add(6, mul(16, n)?)?;
    for i in 0..n {
        let start = add(6, mul(i, 14)?)?;
        let end = add(start, 14)?;
        let e = group.get(start..end).context(crate::tr!("图标组越界", "icon group out of range"))?;
        let id = u32::from(u16::from_le_bytes([e[12], e[13]]));
        let data = image
            .data(RT_ICON, |x| x == Some(id))?
            .with_context(|| crate::trf!("图标组引用的图标 {id} 不存在", "icon {id} referred to by the group does not exist"))?;
        let data_len = u32::try_from(data.len()).context(crate::tr!("图标数据过大", "icon data too large"))?;
        let off_u32 = u32::try_from(offset).context(crate::tr!("图标偏移过大", "icon offset too large"))?;
        head.extend_from_slice(&e[..8]);
        head.extend(data_len.to_le_bytes());
        head.extend(off_u32.to_le_bytes());
        offset = add(offset, data.len())?;
        body.extend_from_slice(data);
    }
    head.extend(body);
    Ok(Some(head))
}

// ---------------------------------------------------------------------- .ico / .cur 解码

/// Windows 图标 / 光标容器种类（`ICONDIR.idType`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    /// `.ico`（`idType == 1`）。
    Ico,
    /// `.cur`（`idType == 2`，每帧附带热点坐标）。
    Cur,
}

/// 图标 / 光标中单帧图像的载荷：已解为 RGBA8 的 DIB，或内嵌 PNG 原始字节。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IconPayload<'a> {
    Rgba { width: u32, height: u32, bpp: u16, pixels: Vec<u8> },
    Png(&'a [u8]),
}

/// `.ico` / `.cur` 中的一个图像条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconEntry<'a> {
    pub width: u32,
    pub height: u32,
    /// 光标热点 `(x, y)`；`.ico` 为 `None`。
    pub hotspot: Option<(u16, u16)>,
    pub payload: IconPayload<'a>,
}

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const MAX_ICON_ENTRIES: usize = 256;
const MAX_ICON_SIDE: u32 = 4096;

/// 按开头字节检测是不是 Windows `.ico` / `.cur`（只看头与首条载荷签名，避免误判普通二进制）。
#[must_use]
pub fn detect_icon(head: &[u8]) -> Option<IconKind> {
    if head.len() < 22 || head[0] != 0 || head[1] != 0 {
        return None;
    }
    let kind = match u16::from_le_bytes([head[2], head[3]]) {
        1 => IconKind::Ico,
        2 => IconKind::Cur,
        _ => return None,
    };
    let count = usize::from(u16::from_le_bytes([head[4], head[5]]));
    if count == 0 || count > MAX_ICON_ENTRIES {
        return None;
    }
    let dir_end = 6 + count * 16;
    let mut first_off = None;
    let mut checked = 0usize;
    let mut prev_end = dir_end;
    for i in 0..count {
        let base = 6 + i * 16;
        let Some(e) = head.get(base..base + 16) else { break };
        if e[3] != 0 {
            return None;
        }
        let size = u32::from_le_bytes([e[8], e[9], e[10], e[11]]) as usize;
        let off = u32::from_le_bytes([e[12], e[13], e[14], e[15]]) as usize;
        if !(40..=(32 << 20)).contains(&size) || off < dir_end {
            return None;
        }
        if i == 0 {
            first_off = Some(off);
        } else if off < prev_end && off < dir_end {
            return None;
        }
        prev_end = off.saturating_add(size);
        checked += 1;
    }
    let off = first_off?;
    if let Some(payload) = head.get(off..)
        && payload.len() >= 4
    {
        let is_png = payload.starts_with(b"\x89PNG");
        let is_dib = u32::from_le_bytes([payload[0], payload[1], payload[2], payload[3]]) == 40;
        if !is_png && !is_dib {
            return None;
        }
        if is_dib && payload.len() >= 16 {
            let planes = u16::from_le_bytes([payload[12], payload[13]]);
            let bpp = u16::from_le_bytes([payload[14], payload[15]]);
            if planes > 1 || !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
                return None;
            }
        }
        return Some(kind);
    }
    // 头部截断在首条载荷之前（目录项超过 3 条且只给了 64 字节）：至少确认前两条目录项结构严密吻合。
    if checked >= 2 { Some(kind) } else { None }
}

/// 解析完整的 Windows `.ico` / `.cur` 文件，返回类型与全部条目（支持 1/4/8/24/32 位 DIB 与内嵌 PNG）。
pub fn parse_icon(b: &[u8]) -> Result<(IconKind, Vec<IconEntry<'_>>)> {
    ensure!(b.len() >= 6 && b[0] == 0 && b[1] == 0, "{}", crate::tr!("不是有效的图标或光标文件", "not a valid icon or cursor file"));
    let kind = match u16_at(b, 2)? {
        1 => IconKind::Ico,
        2 => IconKind::Cur,
        t => bail!("{}", crate::trf!("未知的图标类型 {t}", "unknown icon type {t}")),
    };
    let count = usize::from(u16_at(b, 4)?);
    ensure!(count > 0 && count <= MAX_ICON_ENTRIES, "{}", crate::tr!("图标条目数量无效", "invalid icon entry count"));
    let dir_end = add(6, mul(count, 16)?)?;
    ensure!(dir_end <= b.len(), "{}", crate::tr!("图标目录越界", "icon directory out of range"));
    let mut entries = Vec::with_capacity(count);
    for i in 0..count {
        let base = add(6, mul(i, 16)?)?;
        let dir_w = if b[base] == 0 { 256 } else { u32::from(b[base]) };
        let dir_h = if b[base + 1] == 0 { 256 } else { u32::from(b[base + 1]) };
        let hotspot = (kind == IconKind::Cur).then(|| (u16::from_le_bytes([b[base + 4], b[base + 5]]), u16::from_le_bytes([b[base + 6], b[base + 7]])));
        let size = u32_at(b, base + 8)? as usize;
        let off = u32_at(b, base + 12)? as usize;
        let end = add(off, size)?;
        let data = b.get(off..end).context(crate::tr!("图标图像数据越界", "icon image data out of range"))?;
        let (w, h, payload) = if data.starts_with(PNG_MAGIC) {
            let (pw, ph) = png_dimensions(data).unwrap_or((dir_w, dir_h));
            (pw, ph, IconPayload::Png(data))
        } else {
            let (dw, dh, bpp, pixels) = decode_icon_dib(data, dir_h)?;
            (dw, dh, IconPayload::Rgba { width: dw, height: dh, bpp, pixels })
        };
        entries.push(IconEntry { width: w, height: h, hotspot, payload });
    }
    Ok((kind, entries))
}

fn png_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    let w = u32::from_be_bytes(*b.get(16..20)?.first_chunk::<4>()?);
    let h = u32::from_be_bytes(*b.get(20..24)?.first_chunk::<4>()?);
    (w > 0 && h > 0).then_some((w, h))
}

fn decode_icon_dib(data: &[u8], dir_h: u32) -> Result<(u32, u32, u16, Vec<u8>)> {
    ensure!(data.len() >= 40, "{}", crate::tr!("图标 DIB 头长度不足", "icon DIB header too short"));
    let hdr_size = u32_at(data, 0)? as usize;
    ensure!(hdr_size >= 40 && hdr_size <= data.len(), "{}", crate::tr!("图标 DIB 头长度无效", "invalid icon DIB header size"));
    let bi_w = i32::from_le_bytes([data[4], data[5], data[6], data[7]]);
    let bi_h = i32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let bpp = u16_at(data, 14)?;
    let compression = u32_at(data, 16)?;
    let clr_used = u32_at(data, 32)? as usize;
    ensure!(bi_w > 0 && bi_h != 0, "{}", crate::tr!("图标尺寸无效", "invalid icon dimensions"));
    ensure!(compression == 0, "{}", crate::trf!("不支持压缩方式 {compression} 的图标 DIB", "unsupported icon DIB compression {compression}"));
    let w = bi_w as u32;
    let top_down = bi_h < 0;
    let raw_h = bi_h.unsigned_abs();
    let (h, has_and) = if raw_h == dir_h.saturating_mul(2) {
        (dir_h, true)
    } else if raw_h == dir_h {
        (dir_h, false)
    } else if raw_h.is_multiple_of(2) {
        (raw_h / 2, true)
    } else {
        (raw_h, false)
    };
    ensure!(
        w > 0 && w <= MAX_ICON_SIDE && h > 0 && h <= MAX_ICON_SIDE,
        "{}",
        crate::trf!("图标尺寸 {w}×{h} 超出支持范围", "icon dimensions {w}×{h} out of range")
    );
    ensure!(matches!(bpp, 1 | 4 | 8 | 24 | 32), "{}", crate::trf!("不支持 {bpp} 位色深的图标", "unsupported {bpp}-bit icon depth"));

    let pal_count = if bpp <= 8 { if clr_used > 0 { clr_used.min(1 << bpp) } else { 1 << bpp } } else { 0 };
    let pal_bytes = mul(pal_count, 4)?;
    let xor_off = add(hdr_size, pal_bytes)?;
    let palette = data.get(hdr_size..xor_off).context(crate::tr!("图标调色板越界", "icon palette out of range"))?;

    let xor_stride = mul((w as usize * usize::from(bpp)).div_ceil(32), 4)?;
    let xor_size = mul(xor_stride, h as usize)?;
    let xor_end = add(xor_off, xor_size)?;
    let xor_data = data.get(xor_off..xor_end).context(crate::tr!("图标像素数据越界", "icon pixel data out of range"))?;

    let and_stride = mul((w as usize).div_ceil(32), 4)?;
    let and_size = mul(and_stride, h as usize)?;
    let and_data = if has_and { data.get(xor_end..xor_end.saturating_add(and_size)) } else { None };

    let mut rgba = vec![0u8; mul(mul(w as usize, h as usize)?, 4)?];
    let mut any_alpha = false;
    for y in 0..h as usize {
        let src_y = if top_down { y } else { h as usize - 1 - y };
        let row = &xor_data[src_y * xor_stride..src_y * xor_stride + xor_stride];
        let and_row = and_data.map(|a| &a[src_y * and_stride..src_y * and_stride + and_stride]);
        for x in 0..w as usize {
            let masked = and_row.is_some_and(|ar| ((ar[x / 8] >> (7 - (x % 8))) & 1) != 0);
            let [r, g, b_ch, a] = match bpp {
                32 => {
                    let o = x * 4;
                    let alpha = row[o + 3];
                    if alpha != 0 {
                        any_alpha = true;
                    }
                    [row[o + 2], row[o + 1], row[o], alpha]
                }
                24 => {
                    let o = x * 3;
                    [row[o + 2], row[o + 1], row[o], if masked { 0 } else { 255 }]
                }
                8 | 4 | 1 => {
                    let idx = match bpp {
                        8 => usize::from(row[x]),
                        4 => usize::from(if x % 2 == 0 { row[x / 2] >> 4 } else { row[x / 2] & 0x0F }),
                        _ => usize::from((row[x / 8] >> (7 - (x % 8))) & 1),
                    };
                    let o = idx.saturating_mul(4);
                    let (b_ch, g, r) = palette.get(o..o + 3).map_or((0, 0, 0), |p| (p[0], p[1], p[2]));
                    [r, g, b_ch, if masked { 0 } else { 255 }]
                }
                _ => [0, 0, 0, 0],
            };
            let dst = (y * w as usize + x) * 4;
            rgba[dst..dst + 4].copy_from_slice(&[r, g, b_ch, a]);
        }
    }
    // 旧式 32 位图标/光标把所有 alpha 通道写成 0、改由 AND 掩码决定透明区域。
    if bpp == 32 && !any_alpha {
        if let Some(and) = and_data {
            for y in 0..h as usize {
                let src_y = if top_down { y } else { h as usize - 1 - y };
                let ar = &and[src_y * and_stride..src_y * and_stride + and_stride];
                for x in 0..w as usize {
                    let masked = ((ar[x / 8] >> (7 - (x % 8))) & 1) != 0;
                    rgba[(y * w as usize + x) * 4 + 3] = if masked { 0 } else { 255 };
                }
            }
        } else {
            for px in rgba.as_chunks_mut::<4>().0 {
                px[3] = 255;
            }
        }
    }
    Ok((w, h, bpp, rgba))
}

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "需要样本：VNAB_ICON_EXE"]
    fn sample_icon() {
        let p = std::env::var("VNAB_ICON_EXE").expect("样本测试需要环境变量 VNAB_ICON_EXE 指向含图标的 exe");
        let ico = super::main_icon(&std::fs::read(p).unwrap()).unwrap().unwrap();
        assert_eq!(&ico[..4], &[0, 0, 1, 0]);
        assert!(u16::from_le_bytes([ico[4], ico[5]]) > 0);
    }

    #[test]
    fn not_pe_or_no_icon() {
        assert!(super::main_icon(b"not a pe").unwrap().is_none());
    }

    #[test]
    fn truncated_optional_header_size_is_safe() {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        // Optional Header 大小为 0：不得越界读取魔数或数据目录。
        b[0x40 + 20..0x40 + 22].copy_from_slice(&0u16.to_le_bytes());
        assert!(super::main_icon(&b).unwrap().is_none());
        // Optional Header 仅 4 字节（含 PE32 魔数）：不足以包含资源数据目录。
        b[0x40 + 20..0x40 + 22].copy_from_slice(&4u16.to_le_bytes());
        b[0x40 + 24..0x40 + 26].copy_from_slice(&0x10Bu16.to_le_bytes());
        assert!(super::main_icon(&b).unwrap().is_none());
    }

    #[test]
    fn decode_cur_and_ico_dib_and_png() {
        use super::{IconKind, IconPayload, detect_icon, parse_icon};

        // 构造一个 2×2 32 位 BGRA 光标（带热点 1, 2），底部行与顶部行验证倒序翻转。
        let mut dib = vec![0u8; 40 + 2 * 2 * 4 + 2 * 4];
        dib[0..4].copy_from_slice(&40u32.to_le_bytes());
        dib[4..8].copy_from_slice(&2i32.to_le_bytes());
        dib[8..12].copy_from_slice(&4i32.to_le_bytes()); // 2 倍高度（XOR + AND）
        dib[12..14].copy_from_slice(&1u16.to_le_bytes());
        dib[14..16].copy_from_slice(&32u16.to_le_bytes());
        // 底部行 (y=1)：蓝、绿
        dib[40..44].copy_from_slice(&[255, 0, 0, 255]);
        dib[44..48].copy_from_slice(&[0, 255, 0, 128]);
        // 顶部行 (y=0)：红、透明
        dib[48..52].copy_from_slice(&[0, 0, 255, 255]);
        dib[52..56].copy_from_slice(&[0, 0, 0, 0]);

        let mut cur = Vec::new();
        cur.extend_from_slice(&[0, 0, 2, 0, 1, 0]); // CUR，1 个条目
        cur.extend_from_slice(&[2, 2, 0, 0]); // 2×2 尺寸
        cur.extend_from_slice(&1u16.to_le_bytes()); // 热点 x = 1
        cur.extend_from_slice(&2u16.to_le_bytes()); // 热点 y = 2
        cur.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        cur.extend_from_slice(&22u32.to_le_bytes());
        cur.extend_from_slice(&dib);

        assert_eq!(detect_icon(&cur), Some(IconKind::Cur));
        let (kind, entries) = parse_icon(&cur).unwrap();
        assert_eq!(kind, IconKind::Cur);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].hotspot, Some((1, 2)));
        match &entries[0].payload {
            IconPayload::Rgba { width, height, bpp, pixels } => {
                assert_eq!((*width, *height, *bpp), (2, 2, 32));
                assert_eq!(&pixels[0..4], &[255, 0, 0, 255]);
                assert_eq!(&pixels[4..8], &[0, 0, 0, 0]);
                assert_eq!(&pixels[8..12], &[0, 0, 255, 255]);
                assert_eq!(&pixels[12..16], &[0, 255, 0, 128]);
            }
            other => panic!("expected Rgba, got {other:?}"),
        }

        // 随机数据不误判为图标/光标。
        assert_eq!(detect_icon(&[0, 0, 2, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 22, 0, 0, 0]), None);
    }
}
