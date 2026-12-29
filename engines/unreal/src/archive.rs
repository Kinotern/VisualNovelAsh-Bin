//! PAK v12 / IoStore v8. One block at a time; no extraction directory.
use crate::read::{Reader, bytes, number, safe, u};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, HashSet},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
};
use vnab_core::{Task, browse::MovieSource};

const LIMIT: usize = 256 << 20;
const NONE: usize = u32::MAX as usize;
pub(crate) const MAGIC: &[u8] = b"-==--==--==--==-";
#[derive(Clone, Copy)]
pub(crate) struct Entry {
    pub size: usize,
    offset: usize,
    blocks: usize,
}
struct Block {
    start: usize,
    stored: usize,
    size: usize,
    method: u8,
}
pub(crate) struct Archive {
    pub path: PathBuf,
    pub entries: BTreeMap<String, Entry>,
    data: Mutex<File>,
    blocks: Vec<Block>,
    step: usize,
}

fn read(f: &mut File, start: usize, n: usize) -> Result<Vec<u8>> {
    ensure!(n <= LIMIT && start.checked_add(n).is_some_and(|end| end as u64 <= f.metadata().map_or(0, |m| m.len())), "invalid Unreal range");
    f.seek(SeekFrom::Start(start as u64))?;
    let mut x = vec![0; n];
    f.read_exact(&mut x)?;
    Ok(x)
}
fn expand(data: &[u8], dst: &mut [u8]) -> Result<()> {
    ensure!(!dst.is_empty() && dst.len() <= 1 << 20);
    let n = oozextract::Extractor::new().read_from_slice(data, dst)?;
    ensure!(n == dst.len(), "short Oodle block");
    Ok(())
}
fn chunk(t: &[u8], i: usize, n: usize) -> Result<Entry> {
    ensure!(i < n);
    let raw = bytes(t, 144 + n * 12 + i * 10, 10)?;
    let big = |s: &[u8]| s.iter().fold(0usize, |v, &b| v << 8 | b as usize);
    Ok(Entry { offset: big(&raw[..5]), size: big(&raw[5..]), blocks: 0 })
}
fn directory(t: &[u8], n: usize, mut r: Reader) -> Result<BTreeMap<String, Entry>> {
    let _mount = r.string()?;
    let nd = r.count(200_000)?;
    let dirs = r.take(nd * 16)?;
    let nf = r.count(n)?;
    let files = r.take(nf * 12)?;
    let names = (0..r.count(500_000)?).map(|_| r.string()).collect::<Result<Vec<_>>>()?;
    let name = |i: usize| -> Result<&str> {
        let s: &String = names.get(i).context("bad name")?;
        ensure!(!s.contains('/'));
        safe(s)?;
        Ok(s)
    };
    let mut pending = vec![(0, String::new())];
    let mut seen = HashSet::new();
    let mut members = HashSet::new();
    let mut out = BTreeMap::new();
    while let Some((i, parent)) = pending.pop() {
        ensure!(i < nd && seen.insert(i), "bad IoStore directory");
        let mut it = Reader(&dirs[i * 16..]);
        let (id, child, next, mut f) = (it.next()?, it.next()?, it.next()?, it.next()?);
        let path = if id == NONE {
            ensure!(i == 0);
            String::new()
        } else {
            format!("{parent}{}/", name(id)?)
        };
        ensure!(path.len() <= 2048);
        if next != NONE {
            pending.push((next, parent))
        }
        if child != NONE {
            pending.push((child, path.clone()))
        }
        while f != NONE {
            ensure!(f < nf && members.insert(f), "bad IoStore file");
            let mut row = Reader(&files[f * 12..]);
            let key = format!("{path}{}", name(row.next()?)?);
            f = row.next()?;
            let e = chunk(t, row.next()?, n)?;
            ensure!(out.insert(key, e).is_none(), "duplicate IoStore path");
        }
    }
    ensure!(out.len() == nf);
    Ok(out)
}
impl Archive {
    pub fn toc(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len() as usize;
        let t = read(&mut f, 0, len)?;
        ensure!(bytes(&t, 0, 16)? == MAGIC && t.get(16) == Some(&8) && u(&t, 20)? == 144, "expected UTOC v8");
        let n = u(&t, 24)?;
        let count = u(&t, 28)?;
        let methods = u(&t, 36)?;
        let step = u(&t, 44)?;
        ensure!(
            n <= 1_000_000 && count <= 2_000_000 && u(&t, 32)? == 12 && u(&t, 52)? == 1 && step.is_power_of_two() && step <= 1 << 20,
            "unsupported IoStore geometry"
        );
        ensure!(u(&t, 80)? & 6 == 0, "encrypted or signed IoStore is unsupported");
        let base = 144 + n * 22 + 4 * (u(&t, 84)? + u(&t, 96)?);
        let m = base + count * 12;
        ensure!(methods == 0 || (methods == 1 && u(&t, 40)? == 32 && bytes(&t, m, 6)? == b"Oodle\0"), "unsupported IoStore codec");
        let d = bytes(&t, m + methods * 32, u(&t, 48)?)?;
        let data = File::open(path.with_extension("ucas")).context("missing .ucas")?;
        let length = data.metadata()?.len() as usize;
        let mut blocks = Vec::with_capacity(count);
        for raw in bytes(&t, base, count * 12)?.as_chunks::<12>().0 {
            let b = Block { start: number(raw, 0, 5)?, stored: number(raw, 5, 3)?, size: number(raw, 8, 3)?, method: raw[11] };
            ensure!(b.size <= step && b.stored <= step * 2 && b.start + b.stored <= length && b.method as usize <= methods);
            blocks.push(b);
        }
        let entries = if d.is_empty() {
            ensure!(n == 1 && t[155] == 5, "no directory index");
            BTreeMap::from([("ScriptObjects".into(), chunk(&t, 0, n)?)])
        } else {
            directory(&t, n, Reader(d))?
        };
        Ok(Self { path: path.into(), data: Mutex::new(data), entries, blocks, step })
    }
    pub fn pak(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len() as usize;
        ensure!(len >= 221);
        let footer = read(&mut f, len - 221, 221)?;
        ensure!(footer[16] == 0 && u(&footer, 17)? == 0x5a6f12e1 && u(&footer, 21)? == 12, "expected plain PAK v12");
        let off = number(&footer, 25, 8)?;
        let index = read(&mut f, off, number(&footer, 33, 8)?)?;
        let mut r = Reader(&index);
        let _mount = r.string()?;
        let count = r.count(1_000_000)?;
        r.take(8)?;
        if r.next()? != 0 {
            r.take(36)?;
        }
        ensure!(r.next()? == 1, "no PAK directory");
        let fd = read(&mut f, r.int(8)?, r.int(8)?)?;
        r.take(20)?;
        let length = r.next()?;
        let encoded = r.take(length)?;
        let mut r = Reader(&fd);
        let mut entries = BTreeMap::new();
        for _ in 0..r.count(200_000)? {
            let prefix = r.string_inner(false)?;
            for _ in 0..r.count(count)? {
                let key = format!("{}{}", prefix.trim_start_matches('/'), r.string_inner(false)?);
                safe(&key)?;
                let mut it = Reader(encoded.get(r.next()?..).context("PAK entry index")?);
                let flags = it.next()?;
                if flags & 63 == 63 {
                    it.take(4)?;
                }
                let codec = (flags >> 23) & 63;
                let blocks = (flags >> 6) & 65535;
                ensure!(
                    flags & (1 << 22) == 0 && ((codec == 0 && blocks == 0) || (codec == 1 && blocks > 0 && &footer[61..67] == b"Oodle\0")),
                    "unsupported PAK entry"
                );
                let field = |bit: u32| if flags & (1usize << bit) != 0usize { 4 } else { 8 };
                let offset = it.int(field(31))?;
                let size = it.int(field(30))?;
                let stored = if blocks == 0 { size } else { it.int(field(29))? };
                ensure!(offset.checked_add(header(blocks)).and_then(|a| a.checked_add(stored)).is_some_and(|e| e <= off));
                ensure!(entries.insert(key, Entry { size, offset, blocks }).is_none());
            }
        }
        ensure!(entries.len() == count);
        Ok(Self { path: path.into(), entries, data: Mutex::new(f), blocks: vec![], step: 0 })
    }
    pub fn movie(&self, e: Entry) -> Result<MovieSource> {
        ensure!(self.step == 0 && e.blocks == 0, "not a contiguous movie");
        Ok(MovieSource::Range { path: self.path.clone(), offset: (e.offset + header(0)) as u64, len: e.size as u64 })
    }
    pub fn get(&self, e: Entry, cap: usize) -> Result<Vec<u8>> {
        let len = e.size.min(cap);
        ensure!(len <= LIMIT, "resource too large");
        let mut f = self.data.lock().map_err(|_| anyhow::anyhow!("archive lock"))?;
        if self.step == 0 {
            let a = e.offset;
            let h = header(e.blocks);
            if e.blocks == 0 {
                return read(&mut f, a + h, len);
            }
            let head = read(&mut f, a, h)?;
            ensure!(u(&head, 48)? == e.blocks);
            let step = u(&head, h - 4)?;
            ensure!(step > 0 && step <= 1 << 20 && e.size.div_ceil(step) == e.blocks);
            let mut out = Vec::with_capacity(len);
            for i in 0..len.div_ceil(step) {
                let l = number(&head, 52 + i * 16, 8)?;
                let r = number(&head, 60 + i * 16, 8)?;
                ensure!(l >= h && l < r && r - l <= step * 2 && r <= h + number(&head, 8, 8)?.min(LIMIT * 8));
                let raw = read(&mut f, a + l, r - l)?;
                let mut tmp = vec![0; step.min(e.size - i * step)];
                expand(&raw, &mut tmp)?;
                out.extend_from_slice(&tmp[..tmp.len().min(len - out.len())]);
            }
            return Ok(out);
        }
        let mut out = Vec::with_capacity(len);
        while out.len() < len {
            let at = e.offset + out.len();
            let b = self.blocks.get(at / self.step).context("missing IoStore block")?;
            let raw = read(&mut f, b.start, b.stored)?;
            let x = match b.method {
                0 if b.size == b.stored => raw,
                1 => {
                    let mut buf = vec![0; b.size];
                    expand(&raw, &mut buf)?;
                    buf
                }
                _ => bail!("invalid block"),
            };
            let skip = at % self.step;
            ensure!(skip < x.len(), "IoStore range outside block");
            out.extend_from_slice(&x[skip..x.len().min(skip + len - out.len())]);
        }
        Ok(out)
    }
    pub fn verify(&self, task: &Task) -> Result<()> {
        for e in self.entries.values() {
            task.check()?;
            self.get(*e, usize::MAX).with_context(|| format!("block {}", e.offset))?;
        }
        Ok(())
    }
}
fn header(n: usize) -> usize {
    if n == 0 { 53 } else { 57 + 16 * n }
}
