//! Dracu-Riot / Yuzu 的 TLGqoi 单图和 TLGmux 分块立绘（只读）。
//! TLGmux 的 CMUX 条目引用各自独立的 TLGqoi 图块。

use anyhow::{Context, Result, ensure};

use crate::images::Image;
use crate::io::u32_at;

pub const MUX: &[u8; 11] = b"TLGmux\0idx\x1a";
pub const QOI: &[u8; 11] = b"TLGqoi\0raw\x1a";
const MAX_SIDE: u32 = 1 << 16;
const MAX_PIXELS: u64 = 1 << 26;

#[derive(Debug, Clone, Copy)]
pub struct Header {
    pub channels: u8,
    pub width: u32,
    pub height: u32,
    pub tiles: u32,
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
    ensure!(b.starts_with(MUX) || b.starts_with(QOI), "{}", tr!("不是 TLGmux/TLGqoi", "not TLGmux/TLGqoi"));
    let channels = *b.get(11).context(tr!("TLGqoi 头截断", "truncated TLGqoi header"))?;
    ensure!(matches!(channels, 3 | 4), "{}", tr!("TLGqoi 通道数无效", "invalid TLGqoi channel count"));
    let width = u32_at(b, 12).context(tr!("TLGqoi 宽度缺失", "missing TLGqoi width"))?;
    let height = u32_at(b, 16).context(tr!("TLGqoi 高度缺失", "missing TLGqoi height"))?;
    checked_size(width, height)?;
    if b.starts_with(MUX) {
        ensure!(b.get(20..24) == Some(b"CMUX"), "{}", tr!("TLGmux 缺少 CMUX 表", "TLGmux has no CMUX table"));
    } else {
        ensure!(b.get(20..24) != Some(b"QHDR"), "{}", tr!("QHDR 多图容器需要专用解码器", "QHDR multi-image container needs a dedicated decoder"));
    }
    let tiles = if b.starts_with(MUX) { u32_at(b, 28).unwrap_or_default() } else { 1 };
    Ok(Header { channels, width, height, tiles })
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

pub fn decode(b: &[u8]) -> Result<Image> {
    if b.starts_with(QOI) {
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
    let mut rep = InspectReport { color_summary: Some(format!("{}/8 (TLGqoi)", if h.channels == 4 { "RGBA" } else { "RGB" })), ..InspectReport::default() };
    let mut section = MetaSection::new("image_header", tr!("TLGqoi 图像头", "TLGqoi Image Header"));
    section.push(tr!("类型", "Type"), if b.starts_with(MUX) { "TLGmux / CMUX" } else { "TLGqoi" });
    section.push(tr!("尺寸", "Dimensions"), format!("{} × {}", h.width, h.height));
    section.push(tr!("通道", "Channels"), h.channels.to_string());
    if b.starts_with(MUX) {
        section.push(tr!("图块数", "Tiles"), h.tiles.to_string());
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
