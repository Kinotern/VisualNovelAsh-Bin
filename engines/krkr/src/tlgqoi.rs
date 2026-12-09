//! Dracu-Riot / Yuzu 的 TLGqoi 单图和 TLGmux 分块立绘（只读）。
//! TLGmux 的 CMUX 条目引用各自独立的 TLGqoi 图块。

use anyhow::{Context, Result, bail, ensure};

use crate::images::Image;
use crate::io::u32_at;

pub const MUX: &[u8; 11] = b"TLGmux\0idx\x1a";
pub const QOI: &[u8; 11] = b"TLGqoi\0raw\x1a";
pub const REF: &[u8; 11] = b"TLGref\0raw\x1a";
const MAX_SIDE: u32 = 1 << 16;
const MAX_PIXELS: u64 = 1 << 26;

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub channels: u8,
    pub width: u32,
    pub height: u32,
    pub tiles: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub name: String,
    pub layer: u32,
    pub layer_count: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Copy)]
struct Tile {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
    offset: usize,
}

fn checked_size(width: u32, height: u32) -> Result<usize> {
    ensure!(width > 0 && height > 0 && width <= MAX_SIDE && height <= MAX_SIDE, "{}", tr!("TLGqoi 尺寸无效", "invalid TLGqoi dimensions"));
    let pixels = u64::from(width) * u64::from(height);
    ensure!(pixels <= MAX_PIXELS, "{}", tr!("TLGqoi 图片过大", "TLGqoi image is too large"));
    Ok(usize::try_from(pixels)? * 4)
}

pub fn header(b: &[u8]) -> Result<Header> {
    ensure!(b.starts_with(MUX) || b.starts_with(QOI) || b.starts_with(REF), "{}", tr!("不是 TLGmux/TLGqoi/TLGref", "not TLGmux/TLGqoi/TLGref"));
    let channels = *b.get(11).context(tr!("TLGqoi 头截断", "truncated TLGqoi header"))?;
    ensure!(matches!(channels, 3 | 4), "{}", tr!("TLGqoi 通道数无效", "invalid TLGqoi channel count"));
    let width = u32_at(b, 12).context(tr!("TLGqoi 宽度缺失", "missing TLGqoi width"))?;
    let height = u32_at(b, 16).context(tr!("TLGqoi 高度缺失", "missing TLGqoi height"))?;
    checked_size(width, height)?;
    if b.starts_with(MUX) {
        ensure!(b.get(20..24) == Some(b"CMUX"), "{}", tr!("TLGmux 缺少 CMUX 表", "TLGmux has no CMUX table"));
    }
    let tiles = if b.starts_with(MUX) { u32_at(b, 28).unwrap_or_default() } else { 1 };
    Ok(Header { channels, width, height, tiles })
}

/// QREF 保存目标图片名和目标的层号。文件本身不含像素。
pub fn reference(b: &[u8]) -> Result<Reference> {
    ensure!(b.starts_with(REF), "not TLGref");
    let h = header(b)?;
    ensure!(b.get(20..24) == Some(b"QREF"), "TLGref has no QREF record");
    let len = usize::try_from(u32_at(b, 24).context("QREF length")?)?;
    ensure!(len >= 18 && len <= 4096, "invalid QREF length");
    let q = b.get(28..28 + len).context("truncated QREF")?;
    let layer = u32_at(q, 4).context("QREF layer")?;
    let layer_count = u32_at(q, 8).context("QREF layer count")?;
    let name_len = usize::try_from(u32_at(q, 12).context("QREF name length")?)?;
    ensure!(name_len >= 2 && name_len % 2 == 0 && name_len <= len - 16, "invalid QREF name length");
    ensure!(layer_count > 0 && layer < layer_count, "QREF layer outside container");
    let name: Vec<u16> = q[16..16 + name_len].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    let name = String::from_utf16(&name).context("invalid QREF UTF-16 name")?;
    ensure!(!name.is_empty() && !name.contains('\0') && !name.contains(".."), "unsafe QREF target name");
    ensure!(b.get(28 + len..36 + len) == Some(&[0; 8]), "TLGref has no end marker");
    Ok(Reference { name, layer, layer_count, width: h.width, height: h.height })
}

fn layout(b: &[u8]) -> Result<(Header, usize, Vec<Tile>)> {
    let h = header(b)?;
    ensure!(b.starts_with(MUX), "{}", tr!("不是 TLGmux 立绘", "not a TLGmux sprite"));
    let size = usize::try_from(u32_at(b, 24).context("CMUX size")?)?;
    let count = usize::try_from(u32_at(b, 28).context("CMUX count")?)?;
    ensure!(count > 0 && count <= 65536 && size == 4 + count * 24, "{}", tr!("CMUX 条目表尺寸无效", "invalid CMUX entry table size"));
    let data_start = 28usize.checked_add(size).and_then(|x| x.checked_add(8)).context("CMUX offset overflow")?;
    ensure!(data_start <= b.len(), "{}", tr!("CMUX 数据截断", "truncated CMUX data"));
    let mut tiles = Vec::with_capacity(count);
    for i in 0..count {
        let p = 32 + i * 24;
        let x = u32_at(b, p).context("tile x")?;
        let y = u32_at(b, p + 4).context("tile y")?;
        let width = u32_at(b, p + 8).context("tile width")?;
        let height = u32_at(b, p + 12).context("tile height")?;
        let offset = usize::try_from(u32_at(b, p + 16).context("tile offset")?)?;
        checked_size(width, height)?;
        ensure!(
            x.checked_add(width).is_some_and(|v| v <= h.width) && y.checked_add(height).is_some_and(|v| v <= h.height),
            "{}",
            trf!("第 {} 个图块超出立绘画布", "tile {} exceeds canvas", i + 1)
        );
        ensure!(data_start.checked_add(offset).is_some_and(|v| v < b.len()), "{}", trf!("第 {} 个图块偏移超出文件", "tile {} offset outside file", i + 1));
        tiles.push(Tile { x, y, width, height, offset });
    }
    Ok((h, data_start, tiles))
}

fn hash(px: [u8; 4]) -> usize {
    (usize::from(px[0]) * 3 + usize::from(px[1]) * 5 + usize::from(px[2]) * 7 + usize::from(px[3]) * 11) % 64
}

fn decode_qoi(b: &[u8]) -> Result<Image> {
    let h = header(b)?;
    ensure!(b.starts_with(QOI), "{}", tr!("图块不是 TLGqoi", "tile is not TLGqoi"));
    ensure!(b.len() >= 28, "{}", tr!("TLGqoi 数据截断", "truncated TLGqoi data"));
    let pixels = checked_size(h.width, h.height)? / 4;
    let mut rgba = Vec::with_capacity(pixels * 4);
    let mut index = [[0u8; 4]; 64];
    let mut px = [0, 0, 0, 255];
    let mut pos = 28;
    while rgba.len() / 4 < pixels {
        let code = *b.get(pos).context(tr!("TLGqoi 像素流截断", "truncated TLGqoi pixel stream"))?;
        pos += 1;
        let run = match code {
            0xfe => {
                let rgb = b.get(pos..pos + 3).context("truncated QOI RGB")?;
                px[..3].copy_from_slice(rgb);
                pos += 3;
                1
            }
            0xff => {
                px.copy_from_slice(b.get(pos..pos + 4).context("truncated QOI RGBA")?);
                pos += 4;
                1
            }
            _ => match code >> 6 {
                0 => {
                    px = index[usize::from(code)];
                    1
                }
                1 => {
                    px[0] = px[0].wrapping_add((code >> 4 & 3).wrapping_sub(2));
                    px[1] = px[1].wrapping_add((code >> 2 & 3).wrapping_sub(2));
                    px[2] = px[2].wrapping_add((code & 3).wrapping_sub(2));
                    1
                }
                2 => {
                    let next = *b.get(pos).context("truncated QOI LUMA")?;
                    pos += 1;
                    let dg = (code & 63).wrapping_sub(32);
                    px[0] = px[0].wrapping_add(dg).wrapping_add((next >> 4).wrapping_sub(8));
                    px[1] = px[1].wrapping_add(dg);
                    px[2] = px[2].wrapping_add(dg).wrapping_add((next & 15).wrapping_sub(8));
                    1
                }
                _ => usize::from(code & 63) + 1,
            },
        };
        ensure!(run <= pixels - rgba.len() / 4, "{}", tr!("TLGqoi 连续像素超出尺寸", "TLGqoi run exceeds image dimensions"));
        index[hash(px)] = px;
        for _ in 0..run {
            rgba.extend_from_slice(&px);
        }
    }
    Ok(Image { width: h.width, height: h.height, rgba })
}

struct QoiStream<'a> {
    data: &'a [u8],
    pos: usize,
    index: [[u8; 4]; 64],
    pixel: [u8; 4],
}

impl<'a> QoiStream<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, index: [[0; 4]; 64], pixel: [0, 0, 0, 255] }
    }

    fn next(&mut self) -> Result<([u8; 4], usize)> {
        let code = *self.data.get(self.pos).context("truncated QHDR QOI stream")?;
        self.pos += 1;
        let run = match code {
            0xfe => {
                self.pixel[..3].copy_from_slice(self.data.get(self.pos..self.pos + 3).context("truncated QHDR RGB")?);
                self.pos += 3;
                1
            }
            0xff => {
                self.pixel.copy_from_slice(self.data.get(self.pos..self.pos + 4).context("truncated QHDR RGBA")?);
                self.pos += 4;
                1
            }
            _ => match code >> 6 {
                0 => {
                    self.pixel = self.index[usize::from(code)];
                    1
                }
                1 => {
                    self.pixel[0] = self.pixel[0].wrapping_add((code >> 4 & 3).wrapping_sub(2));
                    self.pixel[1] = self.pixel[1].wrapping_add((code >> 2 & 3).wrapping_sub(2));
                    self.pixel[2] = self.pixel[2].wrapping_add((code & 3).wrapping_sub(2));
                    1
                }
                2 => {
                    let next = *self.data.get(self.pos).context("truncated QHDR LUMA")?;
                    self.pos += 1;
                    let dg = (code & 63).wrapping_sub(32);
                    self.pixel[0] = self.pixel[0].wrapping_add(dg).wrapping_add((next >> 4).wrapping_sub(8));
                    self.pixel[1] = self.pixel[1].wrapping_add(dg);
                    self.pixel[2] = self.pixel[2].wrapping_add(dg).wrapping_add((next & 15).wrapping_sub(8));
                    1
                }
                _ => usize::from(code & 63) + 1,
            },
        };
        self.index[hash(self.pixel)] = self.pixel;
        Ok((self.pixel, run))
    }
}

fn varint(data: &[u8], pos: &mut usize) -> Result<usize> {
    let mut value = 0usize;
    for shift in (0..64).step_by(7) {
        let byte = *data.get(*pos).context("truncated QHDR varint")?;
        *pos += 1;
        let part = usize::from(byte & 127).checked_shl(shift).context("QHDR varint overflow")?;
        value = value.checked_add(part).context("QHDR varint overflow")?;
        if byte & 128 == 0 {
            return Ok(value);
        }
    }
    bail!("QHDR varint is too long")
}

fn table(b: &[u8], at: usize, tag: &[u8; 4], count: usize) -> Result<(Vec<usize>, usize)> {
    ensure!(b.get(at..at + 4) == Some(tag), "missing QHDR {}", String::from_utf8_lossy(tag));
    let len = usize::try_from(u32_at(b, at + 4).context("QHDR table size")?)?;
    let end = at.checked_add(8).and_then(|v| v.checked_add(len)).context("QHDR table offset overflow")?;
    let data = b.get(at + 8..end).context("truncated QHDR table")?;
    let mut pos = 0;
    ensure!(varint(data, &mut pos)? == count, "wrong QHDR table element count");
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        out.push(varint(data, &mut pos)?);
    }
    ensure!(pos == data.len(), "extra QHDR table data");
    Ok((out, end))
}

fn runs(data: &[u8], limit: usize) -> Result<Vec<u8>> {
    let mut pos = 0;
    let mut out = Vec::new();
    let mut previous = Vec::new();
    while pos < data.len() {
        let word = u32_at(data, pos).context("truncated QHDR LZ4 chunk")?;
        pos += 4;
        let input_len = (word >> 16) as usize;
        let output_len = if word & 0x7fff == 0 { 32768 } else { (word & 0x7fff) as usize };
        ensure!(input_len > 0 && output_len <= limit.saturating_sub(out.len()), "QHDR run data exceeds limit");
        let input = data.get(pos..pos + input_len).context("truncated QHDR LZ4 data")?;
        pos += input_len;
        let mut block = vec![0; output_len];
        let decoded = if word & 0x8000 != 0 {
            ensure!(!previous.is_empty(), "QHDR LZ4 dictionary missing");
            lz4_flex::block::decompress_into_with_dict(input, &mut block, &previous)?
        } else {
            lz4_flex::block::decompress_into(input, &mut block)?
        };
        ensure!(decoded == output_len, "QHDR LZ4 output length mismatch");
        out.extend_from_slice(&block);
        previous = block;
    }
    Ok(out)
}

/// QHDR 容器的图层按像素交错存放；只解出引用指定的那一层。
pub fn decode_layer(b: &[u8], layer: u32) -> Result<Image> {
    let h = header(b)?;
    ensure!(b.starts_with(QOI) && b.get(20..24) == Some(b"QHDR"), "not a TLGqoi QHDR container");
    ensure!(u32_at(b, 24) == Some(48), "invalid QHDR size");
    let q = b.get(28..76).context("truncated QHDR")?;
    let layers = usize::try_from(u32_at(q, 4).context("QHDR layers")?)?;
    let band_height = usize::try_from(u32_at(q, 8).context("QHDR band height")?)?;
    let bands = usize::try_from(u32_at(q, 12).context("QHDR band count")?)?;
    ensure!(layers > 0 && layers <= 256 && (layer as usize) < layers, "QHDR layer out of range");
    ensure!(band_height > 0 && bands > 0 && bands <= 65536 && band_height.saturating_mul(bands) >= h.height as usize, "invalid QHDR bands");
    ensure!(b.get(76..84) == Some(&[0; 8]), "QHDR has no end marker");
    let data_start = 84usize;
    let offset = |at: usize| -> Result<usize> { Ok(usize::try_from(u64::from_le_bytes(q.get(at..at + 8).context("QHDR offset")?.try_into()?))?) };
    let dtbl_at = data_start.checked_add(offset(24)?).context("QHDR DTBL offset overflow")?;
    let rtbl_at = data_start.checked_add(offset(32)?).context("QHDR RTBL offset overflow")?;
    ensure!(data_start < dtbl_at && dtbl_at < rtbl_at && rtbl_at < b.len(), "invalid QHDR table offsets");
    let (dtbl, dtbl_end) = table(b, dtbl_at, b"DTBL", bands * 2)?;
    let (rtbl, rtbl_end) = table(b, rtbl_at, b"RTBL", bands)?;
    ensure!(dtbl_end <= rtbl_at, "overlapping QHDR tables");
    let mut qoi_at = data_start;
    let mut run_at = rtbl_end;
    let mut rgba = vec![0; checked_size(h.width, h.height)?];
    for band in 0..bands {
        let first_row = band * band_height;
        if first_row >= h.height as usize {
            break;
        }
        let rows = band_height.min(h.height as usize - first_row);
        let pixel_count = rows.checked_mul(h.width as usize).and_then(|v| v.checked_mul(layers)).context("QHDR pixel count overflow")?;
        let qoi_end = qoi_at.checked_add(dtbl[band * 2]).context("QHDR QOI size overflow")?;
        let run_end = run_at.checked_add(rtbl[band]).context("QHDR run size overflow")?;
        ensure!(qoi_end <= dtbl_at && run_end <= b.len(), "QHDR band data outside file");
        let mut qoi = QoiStream::new(&b[qoi_at..qoi_end]);
        let run_data = runs(&b[run_at..run_end], pixel_count.saturating_mul(10).saturating_add(1024))?;
        let mut run_pos = 0;
        ensure!(qoi.next()?.0 == [0; 4] && qoi.next()?.0 == [0, 0, 0, 255] && varint(&run_data, &mut run_pos)? == 0, "invalid QHDR band prefix");
        let mut current = 0usize;
        for _ in 0..dtbl[band * 2 + 1] {
            let (pixel, qoi_run) = qoi.next()?;
            let count = qoi_run.checked_add(varint(&run_data, &mut run_pos)?).context("QHDR run overflow")?;
            ensure!(count > 0 && count <= pixel_count - current, "QHDR run exceeds band");
            for interleaved in current..current + count {
                if interleaved % layers == layer as usize {
                    let pixel_index = first_row * h.width as usize + interleaved / layers;
                    rgba[pixel_index * 4..pixel_index * 4 + 4].copy_from_slice(&pixel);
                }
            }
            current += count;
        }
        ensure!(current == pixel_count, "QHDR band pixel count mismatch");
        qoi_at = qoi_end;
        run_at = run_end;
    }
    Ok(Image { width: h.width, height: h.height, rgba })
}

pub fn decode(b: &[u8]) -> Result<Image> {
    if b.starts_with(QOI) {
        if b.get(20..24) == Some(b"QHDR") {
            return decode_layer(b, 0);
        }
        return decode_qoi(b);
    }
    let (h, data_start, tiles) = layout(b)?;
    let mut rgba = vec![0; checked_size(h.width, h.height)?];
    for (i, tile) in tiles.iter().enumerate() {
        let start = data_start + tile.offset;
        let end = tiles.iter().filter(|other| other.offset > tile.offset).map(|other| data_start + other.offset).min().unwrap_or(b.len());
        let image = decode_qoi(b.get(start..end).context("tile range")?)
            .with_context(|| trf!("第 {} 个 TLGmux 图块解码失败", "TLGmux tile {} failed to decode", i + 1))?;
        ensure!(
            image.width == tile.width && image.height == tile.height && b[start + 11] == h.channels,
            "{}",
            trf!("第 {} 个图块尺寸或通道与索引不一致", "tile {} dimensions or channels differ from index", i + 1)
        );
        for row in 0..tile.height as usize {
            let src = row * tile.width as usize * 4;
            let dst = ((tile.y as usize + row) * h.width as usize + tile.x as usize) * 4;
            rgba[dst..dst + tile.width as usize * 4].copy_from_slice(&image.rgba[src..src + tile.width as usize * 4]);
        }
    }
    Ok(Image { width: h.width, height: h.height, rgba })
}

#[must_use]
pub fn inspect(b: &[u8]) -> Option<vnab_core::inspect::InspectReport> {
    use vnab_core::inspect::{InspectReport, MetaSection};
    let h = header(b).ok()?;
    let kind = if b.starts_with(REF) {
        "TLGref / QREF"
    } else if b.starts_with(MUX) {
        "TLGmux / CMUX"
    } else if b.get(20..24) == Some(b"QHDR") {
        "TLGqoi / QHDR"
    } else {
        "TLGqoi"
    };
    let mut rep = InspectReport { color_summary: Some(format!("{}/8 ({kind})", if h.channels == 4 { "RGBA" } else { "RGB" })), ..InspectReport::default() };
    let mut section = MetaSection::new("image_header", tr!("TLG 图像头", "TLG Image Header"));
    section.push(tr!("类型", "Type"), kind);
    section.push(tr!("尺寸", "Dimensions"), format!("{} × {}", h.width, h.height));
    section.push(tr!("通道", "Channels"), h.channels.to_string());
    if b.starts_with(MUX) {
        section.push(tr!("图块数", "Tiles"), h.tiles.to_string());
    } else if b.starts_with(REF) {
        let reference = reference(b).ok()?;
        section.push(tr!("目标", "Target"), reference.name);
        section.push(tr!("图层", "Layer"), format!("{} / {}", reference.layer, reference.layer_count));
    } else if b.get(20..24) == Some(b"QHDR") {
        section.push(tr!("图层数", "Layers"), u32_at(b, 32)?.to_string());
    }
    rep.push_section(section);
    if b.starts_with(MUX) {
        let (_, _, tiles) = layout(b).ok()?;
        let mut rows = MetaSection::new("tiles", tr!("立绘图块", "Sprite Tiles"));
        for (i, tile) in tiles.iter().enumerate() {
            rows.push(format!("#{i}"), format!("({}, {}) · {} × {}", tile.x, tile.y, tile.width, tile.height));
        }
        rep.push_section(rows);
    }
    Some(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn qref_fields_and_bounds() {
        let name: Vec<u8> = "base.tlg".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let mut b = REF.to_vec();
        b.push(3);
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        b.extend_from_slice(b"QREF");
        b.extend_from_slice(&((16 + name.len()) as u32).to_le_bytes());
        for value in [0, 1, 3, name.len() as u32] {
            b.extend_from_slice(&value.to_le_bytes());
        }
        b.extend_from_slice(&name);
        b.extend_from_slice(&[0; 8]);
        let parsed = reference(&b).unwrap();
        assert_eq!((&parsed.name, parsed.layer, parsed.layer_count, parsed.width, parsed.height), (&"base.tlg".to_owned(), 1, 3, 2, 1));
        b.pop();
        assert!(reference(&b).is_err());
    }

    #[test]
    fn dracu_riot_extracted_qhdr() {
        let Some(root) = std::env::var_os("VNAB_DRACU_QHDR_SAMPLE") else { return };
        let root = std::path::PathBuf::from(root);
        let raw = std::fs::read(root.join("ev101aa.tlg")).unwrap();
        let reference = reference(&raw).unwrap();
        let hash = crate::io::hex(&crate::hxv4::file_hash_with(&reference.name, crate::hxv4::DOMAIN));
        let target = std::fs::read(root.join(hash)).unwrap();
        let first = decode_layer(&target, reference.layer).unwrap();
        let second = decode_layer(&target, reference.layer + 1).unwrap();
        assert_eq!((first.width, first.height), (reference.width, reference.height));
        assert!(first.rgba.chunks_exact(4).any(|px| px[..3] != [0, 0, 0]));
        assert_ne!(first, second);
    }

    #[test]
    fn dracu_riot_qref_gallery() {
        let Some(root) = std::env::var_os("VNAB_DRACU_GAME") else { return };
        let work = crate::samples::TempDir::new("dracu-qref");
        let game = crate::game::Game::open_with(Some(root.into()), Some(work.0.clone()), false).unwrap();
        let cache = crate::compose::Cache::default();
        let mut images = Vec::new();
        for name in ["ev101aa.tlg", "ev101ab.tlg", "ev101ac.tlg", "ev101ad.tlg", "ev101af.tlg", "ev101ag.tlg", "ev301aa.tlg", "sd101a.tlg"] {
            let hash = crate::hxv4::file_hash_with(name, game.names.domain());
            let (a, i) = game
                .archives
                .iter()
                .enumerate()
                .find_map(|(a, arc)| arc.entries.iter().position(|entry| entry.bindings.iter().any(|binding| binding.file == hash)).map(|i| (a, i)))
                .unwrap();
            let raw = game.archive(a).unwrap().read(i).unwrap();
            let reference = reference(&raw).unwrap();
            assert!(reference.width > 0 && reference.height > 0 && reference.layer_count > 0);
            let png = game.picture(a, i).unwrap();
            let image = crate::images::decode(&png).unwrap();
            assert_eq!((image.width, image.height), (reference.width, reference.height));
            assert!(image.rgba.chunks_exact(4).any(|p| p[0] != 0 || p[1] != 0 || p[2] != 0));
            let plan = crate::compose::plan(&game, &cache, a, i).unwrap().unwrap();
            assert_eq!(crate::compose::render(&game, &cache, &plan).unwrap(), image);
            images.push(image);
        }
        assert_ne!(images[0], images[1]);
    }

    #[test]
    fn single_and_mux() {
        let mut tile = QOI.to_vec();
        tile.push(4);
        tile.extend_from_slice(&2u32.to_le_bytes());
        tile.extend_from_slice(&1u32.to_le_bytes());
        tile.extend_from_slice(&[0; 8]);
        tile.extend_from_slice(&[0xff, 5, 10, 20, 128, 0xc0]);
        let image = decode(&tile).unwrap();
        assert_eq!(image.rgba, [5, 10, 20, 128, 5, 10, 20, 128]);
        let mut mux = MUX.to_vec();
        mux.push(4);
        mux.extend_from_slice(&3u32.to_le_bytes());
        mux.extend_from_slice(&2u32.to_le_bytes());
        mux.extend_from_slice(b"CMUX");
        mux.extend_from_slice(&28u32.to_le_bytes());
        mux.extend_from_slice(&1u32.to_le_bytes());
        for value in [1u32, 1, 2, 1, 0, 0] {
            mux.extend_from_slice(&value.to_le_bytes());
        }
        mux.extend_from_slice(&[0; 8]);
        mux.extend_from_slice(&tile);
        let merged = decode(&mux).unwrap();
        assert_eq!(&merged.rgba[(3 + 1) * 4..(3 + 3) * 4], &image.rgba);
        assert!(merged.rgba[..(3 + 1) * 4].iter().all(|v| *v == 0));
        mux.pop();
        assert!(decode(&mux).is_err());
    }

    #[test]
    fn dracu_riot_fgimage() {
        let Some(root) = std::env::var_os("VNAB_DRACU_FGIMAGE") else { return };
        let mut standard = 0;
        let mut mux = 0;
        let mut failed = Vec::new();
        for entry in std::fs::read_dir(root).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|ext| !ext.eq_ignore_ascii_case("tlg")) {
                continue;
            }
            let bytes = std::fs::read(&path).unwrap();
            if bytes.starts_with(MUX) {
                mux += 1;
            } else if bytes.starts_with(b"TLG5.0\0raw\x1a") {
                standard += 1;
            }
            match crate::images::decode(&bytes) {
                Ok(image) if crate::images::size(&bytes) == Some((image.width, image.height)) => {}
                Ok(_) => failed.push(format!("{}: dimensions disagree", path.display())),
                Err(err) => failed.push(format!("{}: {err:#}", path.display())),
            }
        }
        assert_eq!((standard, mux), (1128, 202));
        assert!(failed.is_empty(), "{} failures: {}", failed.len(), failed.join("\n"));
    }

    #[test]
    fn dracu_riot_visual_sample() {
        let Some(out) = std::env::var_os("VNAB_DRACU_PREVIEW_OUT") else { return };
        let root = std::env::var_os("VNAB_DRACU_FGIMAGE").unwrap();
        let source = std::path::Path::new(&root).join("兵馬a_0_685.tlg");
        let b = std::fs::read(source).unwrap();
        let image = decode(&b).unwrap();
        assert_eq!((image.width, image.height), (689, 2892));
        assert!(image.rgba.as_chunks::<4>().0.iter().any(|px| px[3] == 0));
        assert!(image.rgba.as_chunks::<4>().0.iter().any(|px| px[3] != 0));
        std::fs::write(out, crate::images::to_png(&image).unwrap()).unwrap();
    }
}
