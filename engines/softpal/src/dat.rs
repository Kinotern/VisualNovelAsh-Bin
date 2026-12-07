//! Distinct koikake DAT tables. Binary `$...LIST...` bodies use the same
//! 32-bit transform documented by GARbro-Mod ArcFormats/Softpal/ArcPAC.cs.

use anyhow::{Context, Result, bail, ensure};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Archive,
    File,
    Text,
    Numeric,
    Font,
}

pub fn kind(name: &str) -> Option<Kind> {
    match name.to_ascii_uppercase().as_str() {
        "ARCHIVE.DAT" | "ARCHIVE_CN.DAT" | "ARCHIVE_TC.DAT" => Some(Kind::Archive),
        "FILE.DAT" => Some(Kind::File),
        "TEXT.DAT" | "TEXT2.DAT" => Some(Kind::Text),
        "GRAPHIC.DAT" | "MEM.DAT" | "POINT.DAT" => Some(Kind::Numeric),
        "DEFAULT_FONT.DAT" => Some(Kind::Font),
        _ => None,
    }
}

fn transform(raw: &[u8], decrypt: bool) -> Vec<u8> {
    let mut out = raw.to_vec();
    if raw.len() <= 16 || raw[0] != b'$' {
        return out;
    }
    for (index, word) in out[16..].as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let shift = ((index + 4) & 7) as u32;
        if decrypt {
            word[0] = word[0].rotate_left(shift)
        }
        let value = u32::from_le_bytes([word[0], word[1], word[2], word[3]]) ^ 0xf7d5_859d;
        word.copy_from_slice(&value.to_le_bytes());
        if !decrypt {
            word[0] = word[0].rotate_right(shift)
        }
    }
    out
}

pub fn decoded(raw: &[u8]) -> Vec<u8> {
    transform(raw, true)
}
fn encoded(plain: &[u8]) -> Vec<u8> {
    transform(plain, false)
}

fn header<'a>(plain: &'a [u8], magic: &[u8]) -> Result<&'a [u8]> {
    ensure!(plain.len() >= 16 && plain.starts_with(magic), "DAT header does not match its type");
    Ok(&plain[16..])
}

fn json_line(id: usize, value: &str) -> Result<String> {
    Ok(format!("{id:05}\t{}", serde_json::to_string(value)?))
}

fn read_json_lines(text: &str, expected: usize) -> Result<Vec<String>> {
    let mut values = Vec::with_capacity(expected);
    for line in text.lines() {
        if line.trim().is_empty() || line.starts_with('#') {
            continue;
        }
        let (id, quoted) = line.split_once('\t').context("DAT row needs an index and quoted string")?;
        ensure!(id.parse::<usize>()? == values.len(), "DAT row index mismatch at {}", values.len());
        let value: String = serde_json::from_str(quoted)?;
        ensure!(!value.contains('\0'), "DAT text contains a NUL character");
        values.push(value);
    }
    ensure!(values.len() == expected, "DAT needs {expected} rows, found {}", values.len());
    Ok(values)
}

fn text_records(plain: &[u8]) -> Result<Vec<String>> {
    header(plain, b"$TEXT_LIST__")?;
    let count = u32::from_le_bytes(plain[12..16].try_into()?) as usize;
    ensure!(count <= 1_000_000, "TEXT.DAT row count is too large");
    let mut pos = 16;
    let mut records = Vec::with_capacity(count);
    for id in 0..count {
        ensure!(pos + 4 <= plain.len(), "truncated TEXT.DAT row {id}");
        ensure!(u32::from_le_bytes(plain[pos..pos + 4].try_into()?) as usize == id, "TEXT.DAT row ID mismatch");
        pos += 4;
        let mut chars = Vec::new();
        loop {
            ensure!(pos + 2 <= plain.len(), "unterminated TEXT.DAT row {id}");
            let c = u16::from_le_bytes(plain[pos..pos + 2].try_into()?);
            pos += 2;
            if c == 0 {
                break;
            }
            chars.push(c);
        }
        records.push(String::from_utf16(&chars).with_context(|| format!("invalid UTF-16 in TEXT.DAT row {id}"))?);
    }
    ensure!(pos == plain.len(), "TEXT.DAT has unparsed trailing bytes");
    Ok(records)
}

fn file_records(plain: &[u8]) -> Result<Vec<String>> {
    let body = header(plain, b"$FILE_LIST__")?;
    ensure!(body.len().is_multiple_of(64), "FILE.DAT record size mismatch");
    let mut records = Vec::new();
    for slot in body.as_chunks::<64>().0 {
        let mut units = Vec::new();
        let mut ended = false;
        for pair in slot.as_chunks::<2>().0 {
            let c = u16::from_le_bytes(*pair);
            if c == 0 {
                ended = true;
                continue;
            }
            ensure!(!ended, "FILE.DAT has nonzero padding");
            units.push(c);
        }
        records.push(String::from_utf16(&units).context("invalid FILE.DAT UTF-16 name")?);
    }
    Ok(records)
}

fn numeric_magic(name: &str) -> Option<&'static [u8; 16]> {
    match name.to_ascii_uppercase().as_str() {
        "GRAPHIC.DAT" => Some(b"$GRAPH_LIST_****"),
        "MEM.DAT" => Some(b"$MEM_LIST___****"),
        "POINT.DAT" => Some(b"$POINT_LIST_****"),
        _ => None,
    }
}

fn numeric_records(name: &str, plain: &[u8]) -> Result<Vec<u32>> {
    ensure!(plain.len() >= 16 && plain[..16] == *numeric_magic(name).context("unknown numeric DAT")?, "numeric DAT header mismatch");
    let body = &plain[16..];
    ensure!(body.len().is_multiple_of(4), "numeric DAT size mismatch");
    Ok(body.as_chunks::<4>().0.iter().map(|bytes| u32::from_le_bytes(*bytes)).collect())
}

pub fn preview(name: &str, raw: &[u8]) -> Result<(String, bool)> {
    let plain = decoded(raw);
    let result = match kind(name).context("unsupported DAT name")? {
        Kind::Archive => {
            let value = std::str::from_utf8(&plain)?.trim_end_matches(['\r', '\n']);
            ensure!(!value.is_empty(), "empty archive list");
            (format!("# PAC 加载名单 / PAC mount order\n{}", value.split('|').collect::<Vec<_>>().join("\n")), true)
        }
        Kind::File => {
            let rows = file_records(&plain)?;
            let mut lines = Vec::with_capacity(rows.len() + 1);
            lines.push(format!("# FILE.DAT 文件名表 / file names: {} records", rows.len()));
            for (id, value) in rows.iter().enumerate() {
                lines.push(json_line(id, value)?);
            }
            (lines.join("\n"), true)
        }
        Kind::Text => {
            let rows = text_records(&plain)?;
            let mut lines = Vec::with_capacity(rows.len() + 1);
            lines.push(format!("# TEXT.DAT 文本表 / UTF-16 text pool: {} records; JSON quotes preserve line breaks", rows.len()));
            for (id, value) in rows.iter().enumerate() {
                lines.push(json_line(id, value)?);
            }
            (lines.join("\n"), true)
        }
        Kind::Numeric => {
            let rows = numeric_records(name, &plain)?;
            let mut lines = Vec::with_capacity(rows.len() + 1);
            lines.push(format!("# {} 数值表 / decoded u32 table: {} records", name, rows.len()));
            for (id, value) in rows.iter().enumerate() {
                lines.push(format!("{id:05}\t0x{value:08X}"));
            }
            (lines.join("\n"), true)
        }
        Kind::Font => (
            format!(
                "默认字体资源 / default font binary resource\n大小 / Size: {} bytes\n用途 / Role: glyph bitmap and index data; not a script\n此类型尚未还原字形结构，暂不允许文本回编。",
                raw.len()
            ),
            false,
        ),
    };
    Ok(result)
}

pub fn rebuild(name: &str, text: &str, original: &[u8]) -> Result<Vec<u8>> {
    let plain = decoded(original);
    let out = match kind(name).context("unsupported DAT name")? {
        Kind::Archive => {
            let original_text = std::str::from_utf8(&plain)?;
            let rows: Vec<_> = text.lines().filter(|s| !s.starts_with('#') && !s.trim().is_empty()).collect();
            ensure!(
                !rows.is_empty() && rows.iter().all(|s| s.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')),
                "invalid PAC name in ARCHIVE.DAT"
            );
            let ending = if original_text.ends_with("\r\n") {
                "\r\n"
            } else if original_text.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            format!("{}{}", rows.join("|"), ending).into_bytes()
        }
        Kind::File => {
            let count = file_records(&plain)?.len();
            let rows = read_json_lines(text, count)?;
            let mut out = plain[..16].to_vec();
            for value in rows {
                let units: Vec<_> = value.encode_utf16().collect();
                ensure!(units.len() <= 32, "FILE.DAT name exceeds 32 UTF-16 code units");
                let mut slot = [0u8; 64];
                for (i, unit) in units.iter().enumerate() {
                    slot[i * 2..i * 2 + 2].copy_from_slice(&unit.to_le_bytes());
                }
                out.extend_from_slice(&slot);
            }
            out
        }
        Kind::Text => {
            let count = text_records(&plain)?.len();
            let rows = read_json_lines(text, count)?;
            let mut out = plain[..16].to_vec();
            for (id, value) in rows.iter().enumerate() {
                out.extend_from_slice(&u32::try_from(id)?.to_le_bytes());
                for unit in value.encode_utf16() {
                    out.extend_from_slice(&unit.to_le_bytes());
                }
                out.extend_from_slice(&0u16.to_le_bytes());
            }
            out
        }
        Kind::Numeric => {
            let count = numeric_records(name, &plain)?.len();
            let mut out = plain[..16].to_vec();
            let mut values = Vec::with_capacity(count);
            for line in text.lines().filter(|s| !s.starts_with('#') && !s.trim().is_empty()) {
                let (id, value) = line.split_once('\t').context("DAT numeric row needs index and value")?;
                ensure!(id.parse::<usize>()? == values.len(), "DAT numeric row index mismatch");
                let value = value.trim();
                let parsed = if let Some(hex) = value.strip_prefix("0x") { u32::from_str_radix(hex, 16)? } else { value.parse::<u32>()? };
                values.push(parsed);
            }
            ensure!(values.len() == count, "DAT numeric row count changed");
            for value in values {
                out.extend_from_slice(&value.to_le_bytes());
            }
            out
        }
        Kind::Font => bail!("DEFAULT_FONT.DAT is a binary font resource, not an editable text table"),
    };
    let rebuilt = encoded(&out);
    ensure!(decoded(&rebuilt) == out, "DAT cipher round trip failed");
    Ok(rebuilt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cipher_round_trip() {
        let mut data = b"$TEXT_LIST__".to_vec();
        data.extend_from_slice(&1u32.to_le_bytes());
        data.extend_from_slice(&0u32.to_le_bytes());
        data.extend_from_slice(&('中' as u16).to_le_bytes());
        data.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(decoded(&encoded(&data)), data);
    }
}
