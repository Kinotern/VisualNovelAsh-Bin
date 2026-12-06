//! 边界校验字节切片读写与游标（源自 enigma-rs，Apache-2.0）。

use anyhow::{Context, Result};

pub fn take(data: &[u8], offset: usize, size: usize) -> Result<&[u8]> {
    let end = offset.checked_add(size).context("offset overflow")?;
    data.get(offset..end).with_context(|| format!("out of bounds: offset={offset:#x}, size={size:#x}, total={:#x}", data.len()))
}

pub fn u16_at(data: &[u8], offset: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(take(data, offset, 2)?.try_into()?))
}

pub fn u32_at(data: &[u8], offset: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(take(data, offset, 4)?.try_into()?))
}

pub fn u64_at(data: &[u8], offset: usize) -> Result<u64> {
    Ok(u64::from_le_bytes(take(data, offset, 8)?.try_into()?))
}

pub fn put_u32_at(data: &mut [u8], offset: usize, value: u32) -> Result<()> {
    let end = offset.checked_add(4).context("offset overflow")?;
    data.get_mut(offset..end).context("write outside buffer")?.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

pub fn put_u64_at(data: &mut [u8], offset: usize, value: u64) -> Result<()> {
    let end = offset.checked_add(8).context("offset overflow")?;
    data.get_mut(offset..end).context("write outside buffer")?.copy_from_slice(&value.to_le_bytes());
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Cursor<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, at: 0 }
    }

    #[must_use]
    pub const fn position(&self) -> usize {
        self.at
    }

    pub fn read(&mut self, n: usize) -> Result<&'a [u8]> {
        let bytes = take(self.data, self.at, n)?;
        self.at += n;
        Ok(bytes)
    }

    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.read(1)?[0])
    }

    pub fn word(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.read(2)?.try_into()?))
    }

    pub fn dword(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.read(4)?.try_into()?))
    }

    pub fn qword(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.read(8)?.try_into()?))
    }

    pub fn utf16z(&mut self) -> Result<String> {
        let mut words = Vec::new();
        loop {
            let word = self.word()?;
            if word == 0 {
                return Ok(String::from_utf16(&words)?);
            }
            words.push(word);
        }
    }
}
