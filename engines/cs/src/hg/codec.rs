//! HG 无损像素编码（HG-2 与 HG-3 的 `img####` 共用，引擎里叫 ProcessImage）。
//!
//! ```text
//! 数据流   zlib，解开是零行程之外的原样字节
//! 命令流   zlib，解开是低位在前的位流：
//!          1 位 首段是否为复制段 · gamma 输出总长 L · 其后 gamma 段长，复制段 / 清零段交替
//! 输出     L 字节分成 4 个平面（各 L/4），平面 p 的第 j 字节存第 j 组 4 个差值各自的 2 位：
//!          差值 k 的 8 位 = 平面0 第 2k..2k+1 位 · 平面1 … · 平面3（平面0 在最高两位）
//! 差值     8 位按 zigzag 存（0,-1,1,-2…→0,1,2,3…）；首行按左边同通道像素预测，其余行按上一行同位置预测
//! 像素     紧密行跨度 = 宽 × 通道数，BGR / BGRA，自下而上；仅整个平面缓冲补齐到 4
//! ```
//! gamma 是 Elias gamma：n 个 0、一个 1，再读 n 位（高位在前）接在 1 后面。
//! L 一般等于像素字节数；引擎给小图分配至少 1024 字节，所以小图的 L 是 1024，平面起点按 L/4 算。

use std::io::Write as _;

use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, Decompress, FlushDecompress, write::ZlibEncoder};

/// 一段压缩像素：两个 zlib 流和它们声明的解压长度。
pub(super) struct Streams<'a> {
    pub data: &'a [u8],
    pub data_size: u32,
    pub cmd: &'a [u8],
    pub cmd_size: u32,
}

/// 编码结果，字段顺序就是文件里 4 个长度的顺序。
pub(super) struct Encoded {
    pub data: Vec<u8>,
    pub data_size: u32,
    pub cmd: Vec<u8>,
    pub cmd_size: u32,
}

impl Encoded {
    pub fn sizes(&self) -> [u32; 4] {
        [self.data.len() as u32, self.data_size, self.cmd.len() as u32, self.cmd_size]
    }
}

/// 原生 HG 的紧密行跨度（RGB 行尾不补齐）。
pub(super) fn stride(width: usize, channels: usize) -> usize {
    width * channels
}

/// 解压 zlib 流，长度必须正好是声明值、且输入刚好用完。
pub(super) fn inflate(src: &[u8], size: u32) -> Result<Vec<u8>> {
    let size = size as usize;
    ensure!(size <= super::MAX_BYTES, "{}", trf!("解压长度 {size} 超限", "decompressed size {size} exceeds the limit"));
    let mut out = Vec::with_capacity(size);
    let mut z = Decompress::new(true);
    let status = z.decompress_vec(src, &mut out, FlushDecompress::Finish).context(tr!("zlib 数据损坏", "corrupt zlib data"))?;
    if status != flate2::Status::StreamEnd || out.len() != size || z.total_in() as usize != src.len() {
        bail!(
            "{}",
            tr!(
                format!("zlib 解压出 {} 字节，声明 {size} 字节", out.len()),
                format!("zlib produced {} {}, {size} declared", out.len(), vnab_core::log::noun(out.len(), "bytes"))
            )
        );
    }
    Ok(out)
}

fn deflate(data: &[u8]) -> Result<Vec<u8>> {
    let mut z = ZlibEncoder::new(Vec::with_capacity(data.len() / 2 + 64), Compression::default());
    z.write_all(data)?;
    Ok(z.finish()?)
}

/// 低位在前的位流。
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}

impl Bits<'_> {
    fn end_check(&self) -> Result<()> {
        ensure!(self.pos <= self.data.len() * 8, "{}", tr!("行程命令流提前结束", "run-length command stream ended early"));
        Ok(())
    }

    /// 从当前位起的 64 位窗口（越过末尾补 0），至少 57 位有效。
    fn window(&self) -> u64 {
        let i = self.pos >> 3;
        let mut b = [0u8; 8];
        if i < self.data.len() {
            let n = (self.data.len() - i).min(8);
            b[..n].copy_from_slice(&self.data[i..i + n]);
        }
        u64::from_le_bytes(b) >> (self.pos & 7)
    }

    fn bit(&mut self) -> Result<bool> {
        let v = self.window() & 1 != 0;
        self.pos += 1;
        self.end_check()?;
        Ok(v)
    }

    fn gamma(&mut self) -> Result<usize> {
        let w = self.window();
        let k = w.trailing_zeros() as usize;
        // 窗口有 57 位可用：2k+1 ≤ 57。2^28 以上的长度不会出现在合法图片里。
        ensure!(k <= 28, "{}", tr!("Elias gamma 数值过大", "Elias gamma value too large"));
        let low = if k == 0 { 0 } else { ((w >> (k + 1)) & ((1 << k) - 1)).reverse_bits() >> (64 - k) };
        self.pos += 2 * k + 1;
        self.end_check()?;
        Ok(((1u64 << k) | low) as usize)
    }
}

#[derive(Default)]
struct BitWriter {
    data: Vec<u8>,
    buf: u64,
    bits: u32,
}

impl BitWriter {
    fn with_capacity(cap: usize) -> Self {
        Self { data: Vec::with_capacity(cap), buf: 0, bits: 0 }
    }

    #[inline]
    fn push_bits(&mut self, value: u64, count: u32) {
        self.buf |= value << self.bits;
        self.bits += count;
        while self.bits >= 8 {
            self.data.push(self.buf as u8);
            self.buf >>= 8;
            self.bits -= 8;
        }
    }

    #[inline]
    fn bit(&mut self, on: bool) {
        self.push_bits(u64::from(on), 1);
    }

    fn gamma(&mut self, v: usize) {
        let width = usize::BITS - v.leading_zeros();
        let zeros = width - 1;
        // n 个 0，再写 width 位（高位在前，最低位最晚进低位在前的位流）。
        if zeros > 0 {
            self.push_bits(0, zeros);
        }
        let rev = (v as u64).reverse_bits() >> (64 - width);
        if self.bits + width <= 64 {
            self.push_bits(rev, width);
        } else {
            let first = 64 - self.bits;
            self.push_bits(rev & ((1u64 << first) - 1), first);
            self.push_bits(rev >> first, width - first);
        }
    }

    fn finish(mut self) -> Vec<u8> {
        if self.bits > 0 {
            self.data.push(self.buf as u8);
        }
        self.data
    }
}

/// `SPREAD[p][b]`：平面 p 的字节 b 拆到一组 4 个差值上的贡献（u32 的第 k 字节 = 差值 k）。
const SPREAD: [[u32; 256]; 4] = {
    let mut t = [[0u32; 256]; 4];
    let mut p = 0;
    while p < 4 {
        let mut b = 0;
        while b < 256 {
            let mut v = 0u32;
            let mut k = 0;
            while k < 4 {
                v |= (((b >> (2 * k)) & 3) << (6 - 2 * p)) << (8 * k);
                k += 1;
            }
            t[p][b as usize] = v;
            b += 1;
        }
        p += 1;
    }
    t
};

/// 解出 `rows` 行，返回自下而上、每行紧密排列的 BGR(A)。
pub(super) fn decode(s: &Streams, width: usize, channels: usize, rows: usize) -> Result<Vec<u8>> {
    let row_bytes = width * channels;
    let stride = stride(width, channels);
    let pixel_len = stride * rows;
    let data = inflate(s.data, s.data_size)?;
    let cmd = inflate(s.cmd, s.cmd_size)?;
    let mut bits = Bits { data: &cmd, pos: 0 };
    let mut copy = bits.bit()?;
    let len = bits.gamma()?;
    ensure!(
        len >= pixel_len && len.is_multiple_of(4) && len <= super::MAX_BYTES,
        "{}",
        tr!(
            format!("行程输出长度 {len} 与图像（{pixel_len} 字节）不符"),
            format!("run-length output length {len} does not fit the image ({pixel_len} {})", vnab_core::log::noun(pixel_len, "bytes"))
        )
    );
    let mut planes = vec![0u8; len];
    let (mut i, mut o) = (0, 0);
    while o < len {
        let run = bits.gamma()?;
        ensure!(run <= len - o, "{}", tr!("行程超出输出长度", "run exceeds the output length"));
        if copy {
            let src = data.get(i..i + run).context(tr!("行程数据不够", "run-length data too short"))?;
            planes[o..o + run].copy_from_slice(src);
            i += run;
        }
        o += run;
        copy = !copy;
    }
    ensure!(i == data.len(), "{}", tr!("行程结束后数据流还有剩余", "data stream has bytes left after the runs"));

    let q = len / 4;
    let groups = pixel_len.div_ceil(4);
    let mut px = vec![0u8; groups * 4];
    let (p0, p1, p2, p3) = (&planes[..groups], &planes[q..q + groups], &planes[2 * q..2 * q + groups], &planes[3 * q..3 * q + groups]);
    for ((((out, &a), &b), &c), &d) in px.as_chunks_mut::<4>().0.iter_mut().zip(p0).zip(p1).zip(p2).zip(p3) {
        let v = SPREAD[0][a as usize] | SPREAD[1][b as usize] | SPREAD[2][c as usize] | SPREAD[3][d as usize];
        // 逐字节 zigzag 还原：(v >> 1) ^ -(v & 1)
        *out = (((v >> 1) & 0x7F7F_7F7F) ^ ((v & 0x0101_0101) * 0xFF)).to_le_bytes();
    }

    px.truncate(pixel_len);
    if rows > 0 {
        for i in channels..row_bytes {
            px[i] = px[i].wrapping_add(px[i - channels]);
        }
        for r in 1..rows {
            let (prev, cur) = px.split_at_mut(r * stride);
            for (c, p) in cur[..stride].iter_mut().zip(&prev[(r - 1) * stride..]) {
                *c = c.wrapping_add(*p);
            }
        }
    }
    Ok(px)
}

/// 编码自下而上、每行 `stride` 字节的 BGR(A)（`px` 会被改成差值）。
pub(super) fn encode(mut px: Vec<u8>, width: usize, channels: usize, rows: usize) -> Result<Encoded> {
    let row_bytes = width * channels;
    let stride = stride(width, channels);
    debug_assert_eq!(px.len(), stride * rows);
    for r in (1..rows).rev() {
        let (prev, cur) = px.split_at_mut(r * stride);
        for (c, p) in cur[..stride].iter_mut().zip(&prev[(r - 1) * stride..]) {
            *c = c.wrapping_sub(*p);
        }
    }
    if rows > 0 {
        for i in (channels..row_bytes).rev() {
            px[i] = px[i].wrapping_sub(px[i - channels]);
        }
    }

    // Plane groups span row boundaries; only the entire byte buffer is padded.
    px.resize(px.len().next_multiple_of(4), 0);
    let len = px.len().max(1024);
    let q = len / 4;
    let mut planes = vec![0u8; len];
    for (j, g) in px.as_chunks::<4>().0.iter().enumerate() {
        let v = u32::from_le_bytes(*g);
        let z = ((v << 1) & 0xFEFE_FEFE) ^ (((v >> 7) & 0x0101_0101) * 0xFF);
        let b = z.to_le_bytes();
        for p in 0..4 {
            let s = 6 - 2 * p;
            planes[p * q + j] = ((b[0] >> s) & 3) | ((b[1] >> s) & 3) << 2 | ((b[2] >> s) & 3) << 4 | ((b[3] >> s) & 3) << 6;
        }
    }

    let mut cmd = BitWriter::with_capacity(len / 16 + 16);
    cmd.bit(planes[0] != 0);
    cmd.gamma(len);
    let mut data = Vec::with_capacity(len / 2);
    let mut o = 0;
    while o < len {
        let rest = &planes[o..];
        let copy = rest[0] != 0;
        let run = rest.iter().position(|&v| (v != 0) != copy).unwrap_or(rest.len());
        cmd.gamma(run);
        if copy {
            data.extend_from_slice(&rest[..run]);
        }
        o += run;
    }
    let cmd = cmd.finish();
    Ok(Encoded { data_size: data.len() as u32, data: deflate(&data)?, cmd_size: cmd.len() as u32, cmd: deflate(&cmd)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        for (w, ch, rows) in [(7usize, 4usize, 5usize), (3, 3, 4), (100, 4, 30), (1, 3, 1), (5, 3, 1), (533, 3, 900)] {
            let st = stride(w, ch);
            let mut px: Vec<u8> = (0..st * rows).map(|i| (i * 37 % 251) as u8).collect();
            for r in 0..rows {
                px[r * st + w * ch..(r + 1) * st].fill(0);
            }
            let e = encode(px.clone(), w, ch, rows).unwrap();
            let s = Streams { data: &e.data, data_size: e.data_size, cmd: &e.cmd, cmd_size: e.cmd_size };
            let back = decode(&s, w, ch, rows).unwrap();
            // Tight RGB rows and partial final plane groups must round-trip too.
            assert_eq!(back, px);
        }
    }

    #[test]
    fn native_tight_rgb_rows_cross_plane_groups_without_row_padding() {
        // Native/GARbro layout: width=3, RGB, two rows; 18 bytes, not 24.
        let data = [
            120, 156, 99, 96, 24, 217, 32, 32, 244, 239, 127, 254, 129, 118, 196, 0, 2, 94, 134, 144, 80, 214, 129, 118, 196, 0, 130, 69, 171, 86, 173, 226,
            26, 104, 71, 12, 32, 0, 0, 41, 77, 6, 22,
        ];
        let cmd = [120, 156, 99, 228, 96, 96, 96, 100, 0, 0, 0, 54, 0, 11];
        let streams = Streams { data: &data, data_size: 1024, cmd: &cmd, cmd_size: 6 };
        assert_eq!(decode(&streams, 3, 3, 2).unwrap(), [3, 6, 9, 12, 15, 18, 21, 24, 27, 30, 33, 36, 39, 42, 45, 48, 51, 54]);
    }

    #[test]
    fn gamma_bits() {
        let mut w = BitWriter::default();
        for v in [1usize, 2, 3, 7, 8, 1000, 1 << 20, 123_456_789] {
            w.gamma(v);
        }
        let data = w.finish();
        let mut r = Bits { data: &data, pos: 0 };
        for v in [1usize, 2, 3, 7, 8, 1000, 1 << 20, 123_456_789] {
            assert_eq!(r.gamma().unwrap(), v);
        }
    }
}
