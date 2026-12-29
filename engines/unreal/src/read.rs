//! Bounded UE primitives. All offsets refer to a slice within the calling container.
use anyhow::{Context, Result, ensure};

pub(crate) fn bytes(x: &[u8], p: usize, n: usize) -> Result<&[u8]> {
    x.get(p..p.checked_add(n).context("offset overflow")?).context("truncated Unreal data")
}
pub(crate) fn number(x: &[u8], p: usize, n: usize) -> Result<usize> {
    ensure!(n <= 8);
    Ok(bytes(x, p, n)?.iter().rev().fold(0, |v, &b| v << 8 | usize::from(b)))
}
pub(crate) fn u(x: &[u8], p: usize) -> Result<usize> {
    number(x, p, 4)
}
pub(crate) fn wide(x: &[u8]) -> Result<String> {
    ensure!(x.len().is_multiple_of(2));
    Ok(String::from_utf16(&x.as_chunks::<2>().0.iter().map(|b| u16::from_le_bytes(*b)).collect::<Vec<_>>())?)
}
pub(crate) struct Reader<'a>(pub &'a [u8]);
impl<'a> Reader<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).context("short Unreal record")?;
        self.0 = b;
        Ok(a)
    }
    pub fn int(&mut self, n: usize) -> Result<usize> {
        number(self.take(n)?, 0, n)
    }
    pub fn next(&mut self) -> Result<usize> {
        self.int(4)
    }
    pub fn count(&mut self, max: usize) -> Result<usize> {
        let n = self.next()?;
        ensure!(n <= max, "invalid count {n}");
        Ok(n)
    }
    pub fn string(&mut self) -> Result<String> {
        self.string_inner(true)
    }
    pub fn string_inner(&mut self, terminated: bool) -> Result<String> {
        let n = self.next()? as i32;
        let l = n.unsigned_abs() as usize;
        ensure!(l <= 1 << 20);
        if l == 0 {
            return Ok(String::new());
        }
        if n < 0 {
            let x = self.take(l * 2)?;
            wide(if terminated { x.strip_suffix(&[0, 0]).context("UTF16 terminator")? } else { x.strip_suffix(&[0, 0]).unwrap_or(x) })
        } else {
            let x = self.take(l)?;
            Ok(std::str::from_utf8(if terminated { x.strip_suffix(&[0]).context("FString terminator")? } else { x.strip_suffix(&[0]).unwrap_or(x) })?
                .to_owned())
        }
    }
    pub fn names(&mut self) -> Result<Vec<String>> {
        let n = self.count(250_000)?;
        if n == 0 {
            return Ok(vec![]);
        }
        let len = self.next()?;
        self.take(8 + 8 * n)?;
        let sizes = self.take(2 * n)?;
        let mut data = Reader(self.take(len)?);
        let mut ns = Vec::with_capacity(n);
        for s in sizes.as_chunks::<2>().0 {
            let sz = u16::from_be_bytes(*s);
            let l = (sz & 32767) as usize;
            ns.push(if sz >> 15 == 1 { wide(data.take(l * 2)?)? } else { std::str::from_utf8(data.take(l)?)?.to_owned() });
        }
        ensure!(data.0.is_empty());
        Ok(ns)
    }
}
pub(crate) fn safe(path: &str) -> Result<()> {
    ensure!(path.len() <= 2048 && !path.contains(['\\', ':', '\0']) && path.split('/').all(|s| !matches!(s, "" | "." | "..")), "invalid Unreal path");
    Ok(())
}
