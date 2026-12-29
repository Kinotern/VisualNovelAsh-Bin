//! Plain CRI AFS2 banks and @UTF cue-sheet metadata. No codec probing in directory scans.
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::Path,
};

pub fn awb(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("awb")) && magic(path, b"AFS2")
}
pub fn acb(path: &Path) -> bool {
    path.extension().is_some_and(|e| e.eq_ignore_ascii_case("acb")) && magic(path, b"@UTF")
}
fn magic(path: &Path, expect: &[u8; 4]) -> bool {
    let mut b = [0; 4];
    File::open(path).and_then(|mut f| f.read_exact(&mut b)).is_ok() && &b == expect
}

#[derive(Debug, Clone, Copy)]
pub struct Wave {
    pub id: u64,
    pub offset: u64,
    pub size: u64,
    pub hca: bool,
}
impl Wave {
    pub fn name(self) -> String {
        format!("{:05}.{}", self.id, if self.hca { "hca" } else { "bin" })
    }
    pub fn read(self, path: &Path) -> Result<Vec<u8>> {
        ensure!(self.size <= 64 << 20, "CRI track too large");
        let mut data = vec![0; self.size as usize];
        let mut f = File::open(path)?;
        f.seek(SeekFrom::Start(self.offset))?;
        f.read_exact(&mut data)?;
        Ok(data)
    }
}
fn little(b: &[u8]) -> u64 {
    b.iter().rev().fold(0, |n, &v| (n << 8) | u64::from(v))
}
fn entries(r: &mut impl Read, base: u64, len: u64) -> Result<Vec<Wave>> {
    let mut h = [0; 16];
    r.read_exact(&mut h)?;
    ensure!(h.starts_with(b"AFS2"), "not an AFS2 bank");
    let (ow, iw) = (usize::from(h[5]), usize::from(h[6]));
    ensure!(matches!(ow, 2 | 4 | 8) && matches!(iw, 2 | 4), "AFS2 field widths");
    let count = little(&h[8..12]) as usize;
    let align = little(&h[12..14]);
    ensure!((1..=16384).contains(&count) && align > 0, "invalid AFS2 table");
    let rows = count * iw + (count + 1) * ow;
    ensure!((rows as u64) + 16 <= len, "short AFS2 table");
    let mut t = vec![0; rows];
    r.read_exact(&mut t)?;
    let first = count * iw;
    let off = |i: usize| little(&t[first + i * ow..first + (i + 1) * ow]);
    let mut ids = HashSet::new();
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let id = little(&t[i * iw..(i + 1) * iw]);
        let (start, end) = (off(i), off(i + 1));
        ensure!(start >= rows as u64 + 16 && end <= len, "AFS2 offset outside bank");
        let start = start.div_ceil(align) * align;
        ensure!(ids.insert(id) && start < end, "duplicate ID or invalid AFS2 offsets");
        out.push(Wave { id, offset: base.checked_add(start).context("CRI offset overflow")?, size: end - start, hca: false });
    }
    Ok(out)
}

pub fn bank(path: &Path) -> Result<Vec<Wave>> {
    let mut f = File::open(path)?;
    let len = f.metadata()?.len();
    let mut waves = entries(&mut f, 0, len)?;
    for w in &mut waves {
        if w.size < 4 {
            continue;
        }
        f.seek(SeekFrom::Start(w.offset))?;
        let mut hdr = [0; 4];
        f.read_exact(&mut hdr)?;
        w.hca = &hdr == b"HCA\0";
    }
    Ok(waves)
}

fn be(data: &[u8], at: usize, n: usize) -> Result<usize> {
    Ok(data.get(at..at.checked_add(n).context("UTF offset")?).context("short UTF field")?.iter().fold(0, |v, &b| v * 256 + usize::from(b)))
}

struct Column<'a> {
    name: &'a str,
    ty: u8,
    address: Option<(usize, bool)>,
}
struct Utf<'a> {
    d: &'a [u8],
    strings: usize,
    blob: usize,
    name: &'a str,
    row: usize,
    width: usize,
    count: usize,
    cols: Vec<Column<'a>>,
}
impl<'a> Utf<'a> {
    fn open(src: &'a [u8]) -> Result<Self> {
        ensure!(src.starts_with(b"@UTF") && src.len() >= 32, "not a CRI @UTF table");
        let end = be(src, 4, 4)? + 8;
        let d = src.get(..end).context("short CRI @UTF table")?;
        let row = be(d, 10, 2)? + 8;
        let strings = be(d, 12, 4)? + 8;
        let blob = be(d, 16, 4)? + 8;
        let width = be(d, 26, 2)?;
        let count = be(d, 28, 4)?;
        let nc = be(d, 24, 2)?;
        ensure!(nc <= 512 && count <= 65536 && 32 <= row && row + width * count <= strings && strings <= blob && blob <= d.len(), "invalid @UTF offsets");
        let read_name = |i: usize| -> Result<&'a str> {
            let rest = d.get(strings + i..blob).context("@UTF string index")?;
            Ok(std::str::from_utf8(&rest[..rest.iter().position(|&b| b == 0).context("@UTF terminator")?])?)
        };
        let mut cols = Vec::with_capacity(nc);
        let mut cursor = 32;
        let mut row_cursor = 0;
        for _ in 0..nc {
            let flags = be(d, cursor, 1)? as u8;
            let name = read_name(be(d, cursor + 1, 4)?)?;
            cursor += 5;
            let ty = flags & 15;
            let n = match ty {
                0 | 1 => 1,
                2 | 3 => 2,
                4 | 5 | 8 | 10 => 4,
                6 | 7 | 9 | 11 => 8,
                12 => 16,
                _ => anyhow::bail!("unknown @UTF column type {ty}"),
            };
            let address = match flags & 0xf0 {
                0x10 => None,
                0x30 => {
                    let start = cursor;
                    cursor += n;
                    Some((start, false))
                }
                0x50 => {
                    let start = row_cursor;
                    row_cursor += n;
                    Some((start, true))
                }
                _ => anyhow::bail!("unknown @UTF storage {flags:#x}"),
            };
            ensure!(cursor <= row && row_cursor <= width, "@UTF column boundary");
            cols.push(Column { name, ty, address });
        }
        Ok(Self { d, strings, blob, name: read_name(be(d, 20, 4)?)?, row, width, count, cols })
    }
    fn address(&self, name: &str, ty: u8, i: usize) -> Option<usize> {
        if i >= self.count {
            return None;
        }
        let (start, per_row) = self.cols.iter().find(|c| c.name == name && c.ty == ty)?.address?;
        Some(if per_row { self.row + i * self.width + start } else { start })
    }
    fn region(&self, name: &str) -> Result<Option<(usize, usize)>> {
        let Some(at) = self.address(name, 11, 0) else { return Ok(None) };
        let start = self.blob + be(self.d, at, 4)?;
        let len = be(self.d, at + 4, 4)?;
        ensure!(start + len <= self.d.len(), "@UTF blob outside table");
        Ok((len > 0).then_some((start, len)))
    }
    fn string(&self, name: &str, i: usize) -> Result<&str> {
        let at = self.address(name, 10, i).context("@UTF string column")?;
        let rest = self.d.get(self.strings + be(self.d, at, 4)?..self.blob).context("@UTF string index")?;
        Ok(std::str::from_utf8(&rest[..rest.iter().position(|&b| b == 0).context("@UTF terminator")?])?)
    }
}

pub fn embedded(data: &[u8]) -> Result<Vec<Wave>> {
    let t = Utf::open(data)?;
    let Some((start, len)) = t.region("AwbFile")? else { return Ok(vec![]) };
    let mut waves = entries(&mut io::Cursor::new(&data[start..start + len]), start as u64, len as u64)?;
    for w in &mut waves {
        w.hca = w.size >= 4 && data[w.offset as usize..].starts_with(b"HCA\0");
    }
    Ok(waves)
}

pub fn cue_lines(data: &[u8]) -> Result<Vec<String>> {
    let t = Utf::open(data)?;
    let mut out = vec![format!("CRI ACB · {} · {} rows", t.name, t.count)];
    out.extend(t.cols.iter().map(|c| format!("{} · @UTF 0x{:X}", c.name, c.ty)));
    if let Some((start, len)) = t.region("CueNameTable")? {
        let cue = Utf::open(&data[start..start + len])?;
        out.push(format!("CueNameTable · {}", cue.count));
        for i in 0..cue.count.min(2048) {
            out.push(cue.string("CueName", i)?.to_owned());
        }
        if cue.count > 2048 {
            out.push(tr!("仅显示前 2048 个 Cue 名称", "Showing the first 2048 Cue names").into());
        }
    }
    Ok(out)
}
