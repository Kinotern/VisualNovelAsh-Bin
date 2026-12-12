use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::browse::{Body, Frame, Media, MovieSource};

fn extension(name: &str) -> String {
    Path::new(name).extension().and_then(|s| s.to_str()).unwrap_or_default().to_ascii_lowercase()
}

pub fn media(name: &str) -> Media {
    match extension(name).as_str() {
        "png" | "bmp" | "fil" => Media::Image,
        "ogg" | "wav" => Media::Audio,
        "wmv" => Media::Video,
        "lngt" | "txt" => Media::Text,
        "bin" => Media::Script,
        "dat" | "spm" => Media::Data,
        _ => Media::Binary,
    }
}

// VER-1.00 contains fixed-width instruction pairs followed by a counted pool
// of NUL-terminated UTF-8 strings. Preserve pool order and game control tags.
fn script_strings(data: &[u8]) -> Option<Vec<String>> {
    if !data.starts_with(b"VER-1.00\0") {
        return None;
    }
    let instructions = u32::from_le_bytes(data.get(21..25)?.try_into().ok()?) as usize;
    let pos = 25usize.checked_add(instructions.checked_mul(8)?)?;
    let mut tail = data.get(pos..)?;
    let count = u32::from_le_bytes(tail.get(..4)?.try_into().ok()?) as usize;
    tail = &tail[4..];
    if count > tail.len() || count > 250_000 {
        return None;
    }
    let mut lines = Vec::new();
    for _ in 0..count {
        let end = tail.iter().position(|b| *b == 0)?;
        let text = std::str::from_utf8(&tail[..end]).ok()?;
        if !text.is_empty() {
            lines.push(text.to_owned());
        }
        tail = &tail[end + 1..];
    }
    Some(lines)
}

pub fn decode(name: &str, bytes: &Arc<Vec<u8>>) -> Result<(String, Body)> {
    if extension(name) == "dat" {
        if matches!(name.to_ascii_lowercase().as_str(), "category.dat" | "items.dat") && bytes.starts_with(b"\"") {
            let text = encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes).context("invalid CP932 sound catalog")?;
            return Ok(("CP932 CSV".into(), Body::text(text.lines().map(str::to_owned).collect(), None)));
        }
        return Ok(match crate::data::Data::parse(bytes) {
            Ok(table) => (trf!("DAT · {} 行 · {} 列", "DAT · {} rows · {} columns", table.rows.len(), table.types.len()), table.body(name)),
            Err(_) => (tr!("DAT 字符串", "DAT strings").into(), crate::data::strings(bytes)),
        });
    }
    if name.eq_ignore_ascii_case("__global.bin") {
        return Ok((tr!("全局变量字符串", "Global variable strings").into(), crate::data::strings(bytes)));
    }
    match media(name) {
        Media::Image => {
            let frame = image_frame(name, bytes)?;
            let (width, height) = (frame.width, frame.height);
            Ok((format!("{} · {width}×{height}", extension(name).to_ascii_uppercase()), Body::Image(vec![frame])))
        }
        Media::Audio => {
            let (audio, format) = vnab_core::media::decode_audio(bytes)?;
            Ok((format, Body::Audio(Arc::new(audio))))
        }
        Media::Video => Ok(("WMV".into(), Body::Video(MovieSource::Bytes(bytes.clone())))),
        Media::Text => {
            if let Ok(text) = std::str::from_utf8(bytes) {
                return Ok(("UTF-8".into(), Body::text(text.trim_start_matches('\u{feff}').lines().map(str::to_owned).collect(), None)));
            }
            Ok((extension(name), Body::Info(Vec::new())))
        }
        Media::Script if bytes.starts_with(b"VER-1.00\0") => {
            let lines = script_strings(bytes).context(tr!("NeXAS 脚本字符串表损坏", "Invalid NeXAS script string pool"))?;
            Ok((tr!("NeXAS 脚本字符串表", "NeXAS script string pool").into(), Body::text(lines, None)))
        }
        _ => Ok((extension(name).to_ascii_uppercase(), Body::Info(Vec::new()))),
    }
}

pub fn image_frame(name: &str, bytes: &[u8]) -> Result<Frame> {
    if extension(name) == "fil" {
        let width = u32::from_le_bytes(bytes.get(..4).context("truncated FIL width")?.try_into()?);
        let height = u32::from_le_bytes(bytes.get(4..8).context("truncated FIL height")?.try_into()?);
        ensure!(width > 0 && height > 0 && width <= 8192 && height <= 8192, "invalid FIL size");
        ensure!(bytes.len() == 8 + width as usize * height as usize, "FIL pixel count mismatch");
        let pixels = bytes[8..].iter().flat_map(|a| [255, 255, 255, *a]).collect();
        return Ok(Frame { width, height, channels: 4, pixels, delay_ms: 0 });
    }
    let rgba = image::load_from_memory(bytes)?.into_rgba8();
    Ok(Frame { width: rgba.width(), height: rgba.height(), channels: 4, pixels: rgba.into_raw(), delay_ms: 0 })
}
