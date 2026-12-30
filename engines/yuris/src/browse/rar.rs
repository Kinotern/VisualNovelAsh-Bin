//! Bounded RAR4 directory preview. Reads headers only; never extracts or runs members.
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use anyhow::{Context, Result, ensure};
use vnab_core::encoding::{self, Codepage};

pub const MAGIC: &[u8] = b"Rar!\x1a\x07\x00";

fn word(b: &[u8], n: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(b.get(n..n + 2).context("truncated RAR word")?.try_into()?))
}

fn long(b: &[u8], n: usize) -> Result<u64> {
    Ok(u64::from(crate::io::u32_at(b, n).context("truncated RAR dword")?))
}

fn name(b: &[u8], unicode: bool, cp: Codepage) -> Result<String> {
    let fallback = |raw: &[u8]| std::str::from_utf8(raw).map(str::to_owned).unwrap_or_else(|_| encoding::decode(raw, cp));
    let Some(split) = b.iter().position(|&v| v == 0).filter(|_| unicode) else { return Ok(fallback(b)) };
    let (ansi, rest) = (&b[..split], &b[split + 1..]);
    let (&high, tail) = rest.split_first().context("missing RAR Unicode name")?;
    let mut bytes = tail.iter().copied();
    let mut wide = Vec::new();
    let mut get = || bytes.next().context("truncated RAR Unicode name");
    let mut available = tail.len();
    while available != 0 {
        let flags = get()?;
        available -= 1;
        for shift in [6, 4, 2, 0] {
            if available == 0 {
                break;
            }
            let code = flags >> shift & 3;
            let lo = get()?;
            available -= 1;
            match code {
                0 => wide.push(u16::from(lo)),
                1 => wide.push(u16::from_le_bytes([lo, high])),
                2 => {
                    wide.push(u16::from_le_bytes([lo, get()?]));
                    available -= 1;
                }
                _ => {
                    let n = usize::from(lo & 0x7F) + 2;
                    let delta = if lo & 0x80 != 0 {
                        let d = get()?;
                        available -= 1;
                        d
                    } else {
                        0
                    };
                    let slice = ansi.get(wide.len()..wide.len() + n).context("invalid RAR Unicode name run")?;
                    for &ch in slice {
                        wide.push(if lo & 0x80 == 0 { u16::from(ch) } else { u16::from_le_bytes([ch.wrapping_add(delta), high]) });
                    }
                }
            }
        }
    }
    Ok(String::from_utf16(&wide)?)
}

pub(crate) fn list(path: &Path, cp: Codepage) -> Result<Vec<(String, u64, u64)>> {
    let mut file = std::fs::File::open(path)?;
    let end = file.metadata()?.len();
    let mut sig = [0; 7];
    file.read_exact(&mut sig)?;
    ensure!(sig == MAGIC, "not a RAR4 archive");
    let mut entries = Vec::new();
    for _ in 0..8192 {
        let mut base = [0; 7];
        file.read_exact(&mut base)?;
        let flags = word(&base, 3)?;
        let size = usize::from(word(&base, 5)?);
        ensure!(size >= 7, "invalid RAR4 header length");
        let mut h = base.to_vec();
        h.resize(size, 0);
        file.read_exact(&mut h[7..])?;
        ensure!(crate::io::crc32(&h[2..]) as u16 == word(&base, 0)?, "RAR4 header checksum mismatch");
        let mut packed = if flags & 0x8000 != 0 { long(&h, 7)? } else { 0 };
        match base[2] {
            0x73 => ensure!(flags & 0x80 == 0, "RAR4 header listing is unavailable"),
            0x74 => {
                let mut raw = long(&h, 11)?;
                let name_at = if flags & 0x100 != 0 {
                    packed |= long(&h, 32)? << 32;
                    raw |= long(&h, 36)? << 32;
                    40
                } else {
                    32
                };
                let n = usize::from(word(&h, 26)?);
                let name = name(h.get(name_at..name_at + n).context("truncated RAR4 filename")?, flags & 0x200 != 0, cp)?;
                entries.push((name, raw, packed));
            }
            0x7B => return Ok(entries),
            _ => {}
        }
        let next = file.stream_position()?.checked_add(packed).context("RAR4 offset overflow")?;
        ensure!(next <= end, "RAR4 data exceeds archive length");
        file.seek(SeekFrom::Start(next))?;
    }
    anyhow::bail!("too many RAR4 headers")
}
