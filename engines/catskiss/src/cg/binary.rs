//! Bounded readers for the exact Unity 2018.4 player layouts used by Cat’sKiss.
use anyhow::{Context, Result, ensure};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Ptr {
    pub file: i32,
    pub id: i64,
}
impl Ptr {
    pub fn local(self) -> Result<i64> {
        ensure!(self.file == 0, "unexpected external scene component");
        Ok(self.id)
    }
}
pub(super) struct Reader<'a> {
    pub bytes: &'a [u8],
    pub at: usize,
}
impl<'a> Reader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.at.checked_add(n).context("Unity offset overflow")?;
        let b = self.bytes.get(self.at..end).context("truncated Unity scene object")?;
        self.at = end;
        Ok(b)
    }
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n)?;
        Ok(())
    }
    pub fn align(&mut self) -> Result<()> {
        self.skip((4 - self.at % 4) % 4)
    }
    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn i16(&mut self) -> Result<i16> {
        Ok(i16::from_le_bytes(self.take(2)?.try_into()?))
    }
    pub fn i32(&mut self) -> Result<i32> {
        Ok(i32::from_le_bytes(self.take(4)?.try_into()?))
    }
    pub fn f32(&mut self) -> Result<f32> {
        let x = f32::from_le_bytes(self.take(4)?.try_into()?);
        ensure!(x.is_finite(), "nonfinite Unity scene value");
        Ok(x)
    }
    pub fn floats<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut v = [0.; N];
        for x in &mut v {
            *x = self.f32()?
        }
        Ok(v)
    }
    pub fn ptr(&mut self) -> Result<Ptr> {
        Ok(Ptr { file: self.i32()?, id: i64::from_le_bytes(self.take(8)?.try_into()?) })
    }
    pub fn count(&mut self, stride: usize) -> Result<usize> {
        let n = usize::try_from(self.i32()?).context("negative Unity count")?;
        ensure!(n <= 1_000_000 && n <= self.bytes.len().saturating_sub(self.at) / stride.max(1), "Unity count outside object");
        Ok(n)
    }
    pub fn ptrs(&mut self) -> Result<Vec<Ptr>> {
        let n = self.count(12)?;
        (0..n).map(|_| self.ptr()).collect()
    }
    pub fn string(&mut self) -> Result<String> {
        let n = self.count(1)?;
        let s = std::str::from_utf8(self.take(n)?)?.to_owned();
        self.align()?;
        Ok(s)
    }
    pub fn finish(&self) -> Result<()> {
        ensure!(self.at == self.bytes.len(), "Unity scene layout mismatch ({} of {})", self.at, self.bytes.len());
        Ok(())
    }
    pub fn mono(&mut self) -> Result<(Ptr, bool, Ptr)> {
        let go = self.ptr()?;
        let enabled = self.u8()? != 0;
        self.align()?;
        let script = self.ptr()?;
        self.string()?;
        Ok((go, enabled, script))
    }
    /// The ordinary Unity SerializationData envelope. Odin bytes are opaque here;
    /// Unity's own cgDatas field follows it and remains authoritative for roots.
    pub fn odin_envelope(&mut self) -> Result<Vec<u8>> {
        ensure!((0..=2).contains(&self.i32()?), "unknown Odin envelope format");
        let n = self.count(1)?;
        let payload = self.take(n)?.to_vec();
        self.align()?;
        self.ptrs()?;
        self.string()?;
        self.ptr()?;
        self.ptrs()?;
        let n = self.count(4)?;
        for _ in 0..n {
            self.string()?;
        }
        let n = self.count(12)?;
        for _ in 0..n {
            self.string()?;
            self.i32()?;
            self.string()?;
        }
        Ok(payload)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounds_and_negative_lengths() {
        assert!(Reader::new(&(-1_i32).to_le_bytes()).string().is_err());
        assert!(Reader::new(&[0; 11]).ptr().is_err());
        let mut r = Reader::new(&[1, 2]);
        assert!(r.take(usize::MAX).is_err());
        assert_eq!(r.at, 0);
    }
}
