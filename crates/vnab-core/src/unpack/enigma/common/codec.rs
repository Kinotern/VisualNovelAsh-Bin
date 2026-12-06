//! Translation of the Enigma LZ stream and E8/E9/FF25 inverse filter.

use anyhow::{Context, Result};

use super::io::{put_u32_at, u32_at};

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    bits: u8,
    remaining: u8,
}

impl<'a> Bits<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, bits: 0, remaining: 0 }
    }
    fn byte(&mut self) -> Result<u8> {
        let value = *self.data.get(self.pos).ok_or_else(|| anyhow::anyhow!("truncated LZ input"))?;
        self.pos += 1;
        Ok(value)
    }
    fn bit(&mut self) -> Result<u32> {
        if self.remaining == 0 {
            self.bits = self.byte()?;
            self.remaining = 8;
        }
        let result = (self.bits >> 7) as u32;
        self.bits <<= 1;
        self.remaining -= 1;
        Ok(result)
    }
    fn gamma(&mut self) -> Result<usize> {
        let mut value = 1u32;
        loop {
            let bit = self.bit()?;
            value = value.checked_mul(2).and_then(|v| v.checked_add(bit)).context("LZ gamma code exceeds 32 bits")?;
            if self.bit()? == 0 {
                return Ok(value as usize);
            }
        }
    }
}

/// Loader streams may contain block padding; configuration/section streams are strict.
pub fn decompress(data: &[u8], expected: usize, strict: bool) -> Result<Vec<u8>> {
    crate::unpack::codec::aplib_decompress_exact(data, expected, strict)
}

pub fn fix_branches(data: &mut [u8]) {
    let mut pos = 0usize;
    let mut counter = 0u32;
    // Preserve the original loop's remaining > 1 after subtracting five.
    while pos + 6 < data.len() {
        if (data[pos] == 0xe8 || data[pos] == 0xe9)
            && let Ok(old) = u32_at(data, pos + 1)
        {
            let _ = put_u32_at(data, pos + 1, old.wrapping_sub(pos as u32));
            pos += 5;
        } else if data[pos..pos + 2] == [0xff, 0x25]
            && let Ok(old) = u32_at(data, pos + 2)
        {
            let _ = put_u32_at(data, pos + 2, old.wrapping_sub(counter));
            counter = counter.wrapping_sub(4);
            pos += 6;
        } else {
            pos += 1;
        }
    }
}

/// Reject structurally impossible LZ prefixes without expanding data. Exhausting
/// a prefix is inconclusive, never a rejection. Used only as a salt prefilter.
#[must_use]
pub fn plausible_prefix(data: &[u8], packed_size: usize, expected: usize) -> bool {
    fn check(data: &[u8], packed_size: usize, expected: usize) -> Option<bool> {
        let mut input = Bits::new(data);
        input.byte().ok()?;
        let (mut size, mut lwm, mut previous) = (1usize, 2usize, 0usize);
        loop {
            let (distance, length);
            if input.bit().ok()? == 0 {
                input.byte().ok()?;
                size += 1;
                lwm = 2;
                if size > expected {
                    return Some(false);
                }
                continue;
            } else if input.bit().ok()? == 0 {
                let code = input.gamma().ok()?;
                if code < lwm {
                    return Some(false);
                }
                let d = code - lwm;
                lwm = 1;
                if d == 0 {
                    distance = previous;
                    length = input.gamma().ok()?;
                } else {
                    let low = input.byte().ok()? as usize;
                    distance = (d - 1).checked_mul(256)?.checked_add(low)?;
                    let extra = usize::from(distance >= 0x7d00) + usize::from(distance >= 0x500) + 2 * usize::from(distance < 0x80);
                    length = input.gamma().ok()?.checked_add(extra)?;
                    previous = distance;
                }
            } else if input.bit().ok()? == 0 {
                let value = input.byte().ok()? as usize;
                distance = value >> 1;
                length = 2 + (value & 1);
                if distance == 0 {
                    return Some(size == expected && input.pos == packed_size);
                }
                previous = distance;
                lwm = 1;
            } else {
                let mut d = 0;
                for _ in 0..4 {
                    d = (d << 1) | input.bit().ok()? as usize;
                }
                if d == 0 {
                    size += 1;
                    lwm = 2;
                    if size > expected {
                        return Some(false);
                    }
                    continue;
                }
                distance = d;
                length = 1;
                lwm = 2;
            }
            if distance == 0 || distance > size || length > expected.saturating_sub(size) {
                return Some(false);
            }
            size += length;
        }
    }
    check(data, packed_size, expected).unwrap_or(true)
}
