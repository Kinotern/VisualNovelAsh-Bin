//! 高位在前的位流读写器（供 LZSS 与 BMR/Huffman 编解码使用）。

use anyhow::{Result, bail};

/// 高位在前的位读取器（64 位位缓冲）。
pub struct BitReader<'a> {
    bytes: &'a [u8],
    index: usize,
    /// 有效位左对齐在最高 `remaining` 位，其余低位恒为 0。
    buf: u64,
    remaining: u32,
}

impl<'a> BitReader<'a> {
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, index: 0, buf: 0, remaining: 0 }
    }

    /// 尽量把位缓冲补足到 57～64 位（剩余不足 8 字节时逐字节补齐）。
    #[inline]
    pub(crate) fn refill(&mut self) {
        if self.remaining > 56 {
            return;
        }
        if let Some(chunk) = self.bytes.get(self.index..self.index + 8)
            && let Ok(arr) = <[u8; 8]>::try_from(chunk)
        {
            let word = u64::from_be_bytes(arr);
            let bytes_in = ((64 - self.remaining) >> 3) as usize;
            let new_remaining = self.remaining + (bytes_in as u32) * 8;
            let pad = 64 - new_remaining;
            self.buf |= (word >> self.remaining) & (!0u64 << pad);
            self.index += bytes_in;
            self.remaining = new_remaining;
            return;
        }
        while self.remaining <= 56 && self.index < self.bytes.len() {
            self.buf |= u64::from(self.bytes[self.index]) << (56 - self.remaining);
            self.index += 1;
            self.remaining += 8;
        }
    }

    #[inline(always)]
    pub(crate) fn ensure(&mut self, n: u32) {
        if self.remaining < n {
            self.refill();
        }
    }

    #[inline(always)]
    pub(crate) fn available(&self) -> u32 {
        self.remaining
    }

    /// 窥视最高 `n` 位（`1 <= n <= 32`）；超出 `remaining` 的低位保证为 0。
    #[inline(always)]
    pub(crate) fn peek(&self, n: u32) -> usize {
        (self.buf >> (64 - n)) as usize
    }

    /// 丢弃最高 `n` 位（调用方保证 `1 <= n <= self.remaining`）。
    #[inline(always)]
    pub(crate) fn consume(&mut self, n: u32) {
        self.buf <<= n;
        self.remaining -= n;
    }

    #[inline(always)]
    pub(crate) fn byte_pos(&self) -> usize {
        self.index
    }

    #[inline(always)]
    pub fn bit(&mut self) -> Result<u32> {
        if self.remaining == 0 {
            self.refill();
            if self.remaining == 0 {
                bail!("{}", trf!("位流在第 {} 字节意外结束", "bit stream ended unexpectedly at byte {}", self.index));
            }
        }
        let b = (self.buf >> 63) as u32;
        self.buf <<= 1;
        self.remaining -= 1;
        Ok(b)
    }

    #[inline(always)]
    pub fn bits(&mut self, count: u32) -> Result<u32> {
        if count == 0 {
            return Ok(0);
        }
        if count <= 32 {
            if self.remaining < count {
                self.refill();
                if self.remaining < count {
                    bail!("{}", trf!("位流在第 {} 字节意外结束", "bit stream ended unexpectedly at byte {}", self.index));
                }
            }
            let value = (self.buf >> (64 - count)) as u32;
            self.buf <<= count;
            self.remaining -= count;
            return Ok(value);
        }
        let mut value = 0;
        for _ in 0..count {
            value = (value << 1) | self.bit()?;
        }
        Ok(value)
    }
}

/// 高位在前的位写入器。
#[derive(Default)]
pub struct BitWriter {
    pub out: Vec<u8>,
    current: u8,
    used: u8,
}

impl BitWriter {
    pub fn bit(&mut self, bit: u32) {
        self.current = (self.current << 1) | (bit & 1) as u8;
        self.used += 1;
        if self.used == 8 {
            self.out.push(self.current);
            self.current = 0;
            self.used = 0;
        }
    }

    pub fn bits(&mut self, value: u32, count: u32) {
        for i in (0..count).rev() {
            self.bit(value >> i);
        }
    }

    pub fn finish(mut self) -> Vec<u8> {
        if self.used > 0 {
            self.out.push(self.current << (8 - self.used));
        }
        self.out
    }
}
