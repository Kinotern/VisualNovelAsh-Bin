//! Native `comment=pos,x,y,...` metadata. Skips IDAT by seeking; no pixel decode.
use anyhow::{Context, Result, ensure};
use std::io::{Read, SeekFrom};
const MAX_TEXT: usize = 1 << 20;
fn nul(bytes: &[u8]) -> Result<(&[u8], &[u8])> {
    let at = bytes.iter().position(|b| *b == 0).context("PNG text separator missing")?;
    Ok((&bytes[..at], &bytes[at + 1..]))
}
fn inflate(bytes: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(bytes).take((MAX_TEXT + 1) as u64).read_to_end(&mut out)?;
    ensure!(out.len() <= MAX_TEXT, "PNG comment exceeds limit");
    Ok(out)
}
fn comment(kind: &[u8], bytes: &[u8]) -> Result<Option<Vec<u8>>> {
    let (key, rest) = nul(bytes)?;
    if !key.eq_ignore_ascii_case(b"comment") {
        return Ok(None);
    }
    let value = match kind {
        b"tEXt" => rest.to_vec(),
        b"zTXt" => {
            ensure!(rest.first() == Some(&0), "invalid PNG text compression");
            inflate(&rest[1..])?
        }
        b"iTXt" => {
            ensure!(rest.len() >= 2 && rest[1] == 0, "invalid PNG international text header");
            let (_, tail) = nul(&rest[2..])?;
            let (_, text) = nul(tail)?;
            match rest[0] {
                0 => text.to_vec(),
                1 => inflate(text)?,
                _ => anyhow::bail!("invalid PNG text compression flag"),
            }
        }
        _ => anyhow::bail!("not a PNG text chunk"),
    };
    Ok(Some(value))
}
fn coordinates(text: &[u8]) -> Result<(i32, i32)> {
    let fields: Vec<_> = text.split(|b| *b == b',').collect();
    if fields.first().map(|b| b.trim_ascii()) != Some(b"pos") {
        return Ok((0, 0));
    }
    let n = |at: usize| -> Result<i32> {
        let value = std::str::from_utf8(fields.get(at).context("incomplete PNG position")?)?.trim().parse()?;
        ensure!((-32768..=32768).contains(&value), "PNG position exceeds limit");
        Ok(value)
    };
    // A sixth field declares a vertical animation sheet. Never draw it as one face.
    ensure!(fields.len() <= 5, "animated PNG comment requires frame selection");
    Ok((n(1)?, n(2)?))
}
pub fn read(input: &mut dyn vnab_core::browse::MovieStream) -> Result<(i32, i32)> {
    let size = input.seek(SeekFrom::End(0))?;
    input.seek(SeekFrom::Start(0))?;
    let mut sig = [0; 8];
    input.read_exact(&mut sig)?;
    ensure!(&sig == b"\x89PNG\r\n\x1a\n", "sprite is not PNG");
    let mut value = None;
    let mut text_bytes = 0usize;
    for _ in 0..65536 {
        let mut h = [0; 8];
        input.read_exact(&mut h)?;
        let len = u32::from_be_bytes(h[..4].try_into()?) as u64;
        let end = input.stream_position()?.checked_add(len).and_then(|n| n.checked_add(4)).context("PNG chunk overflow")?;
        ensure!(end <= size, "truncated PNG chunk");
        if matches!(&h[4..], b"tEXt" | b"zTXt" | b"iTXt") {
            ensure!(len <= MAX_TEXT as u64, "PNG text chunk exceeds limit");
            let mut data = vec![0; len as usize];
            input.read_exact(&mut data)?;
            let mut crc = [0; 4];
            input.read_exact(&mut crc)?;
            let mut hash = crc32fast::Hasher::new();
            hash.update(&h[4..]);
            hash.update(&data);
            ensure!(hash.finalize() == u32::from_be_bytes(crc), "PNG comment CRC mismatch");
            if let Some(text) = comment(&h[4..], &data)? {
                text_bytes = text_bytes.checked_add(text.len()).context("PNG text overflow")?;
                ensure!(text_bytes <= MAX_TEXT, "PNG comments exceed limit");
                value = Some(text);
            }
        } else {
            input.seek(SeekFrom::Start(end))?;
        }
        if &h[4..] == b"IEND" {
            return value.map_or(Ok((0, 0)), |v| coordinates(&v));
        }
    }
    anyhow::bail!("too many PNG chunks")
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    fn png(kind: &[u8], text: &[u8]) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        let mut bytes = bytes.into_inner();
        let end = bytes.split_off(bytes.len() - 12);
        bytes.extend_from_slice(&(text.len() as u32).to_be_bytes());
        bytes.extend_from_slice(kind);
        bytes.extend_from_slice(text);
        let mut hash = crc32fast::Hasher::new();
        hash.update(kind);
        hash.update(text);
        bytes.extend_from_slice(&hash.finalize().to_be_bytes());
        bytes.extend(end);
        bytes
    }
    #[test]
    fn reads_text_after_pixels_and_validates_crc() {
        let mut bytes = png(b"tEXt", b"Comment\0pos,-5,12,100,200");
        assert_eq!(read(&mut Cursor::new(&bytes)).unwrap(), (-5, 12));
        let at = bytes.len() - 13;
        bytes[at] ^= 1;
        assert!(read(&mut Cursor::new(bytes)).is_err());
    }
    #[test]
    fn compressed_and_international_comments_match() {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(b"pos,10,-20").unwrap();
        let z = z.finish().unwrap();
        let mut text = b"comment\0\0".to_vec();
        text.extend(&z);
        assert_eq!(read(&mut Cursor::new(png(b"zTXt", &text))).unwrap(), (10, -20));
        let mut text = b"comment\0\x01\0\0\0".to_vec();
        text.extend(&z);
        assert_eq!(read(&mut Cursor::new(png(b"iTXt", &text))).unwrap(), (10, -20));
        assert_eq!(read(&mut Cursor::new(png(b"iTXt", b"Comment\0\0\0\0\0pos,1,2"))).unwrap(), (1, 2));
    }
    #[test]
    fn native_default_is_zero_and_invalid_positions_are_not_guessed() {
        assert_eq!(read(&mut Cursor::new(png(b"tEXt", b"Author\0someone"))).unwrap(), (0, 0));
        assert!(read(&mut Cursor::new(png(b"tEXt", b"Comment\0pos,bad,2"))).is_err());
        assert!(read(&mut Cursor::new(png(b"tEXt", b"Comment\0pos,0,0,1,1,5"))).is_err());
        let mut bytes = png(b"tEXt", b"Comment\0pos,0,0");
        bytes.truncate(bytes.len() - 5);
        assert!(read(&mut Cursor::new(bytes)).is_err());
    }
}
