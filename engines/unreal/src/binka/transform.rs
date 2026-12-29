//! Bink Audio 2 DCT packets, 44.1/48 kHz. Each channel has its own
//! overlap history, retained across UE streaming chunk boundaries.
use super::STEP;
use anyhow::{Result, ensure};
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::sync::Arc;
const N: usize = 2048;
const TAIL: usize = N - STEP;
const EDGES: [usize; 24] =
    [100, 200, 300, 400, 510, 630, 770, 920, 1080, 1270, 1480, 1720, 2000, 2320, 2700, 3150, 3700, 4400, 5300, 6400, 7700, 9500, 12000, 15500];
const RUNS: [usize; 16] = [2, 3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16, 32, 64];

struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
}
impl Bits<'_> {
    fn read(&mut self, n: usize) -> Result<usize> {
        let at = self.pos / 8;
        let shift = self.pos % 8;
        self.pos += n;
        ensure!(self.pos <= self.data.len() * 8, "short Bink packet");
        let tail = &self.data[at..];
        let mut word = [0; 4];
        let len = tail.len().min(4);
        word[..len].copy_from_slice(&tail[..len]);
        Ok(((u32::from_le_bytes(word) >> shift) & ((1 << n) - 1)) as usize)
    }
    fn low(&mut self) -> Result<f32> {
        let e = self.read(5)? as i32;
        let magnitude = self.read(23)? as f32 * 2.0f32.powi(e - 23);
        Ok(if self.read(1)? == 0 { magnitude } else { -magnitude })
    }
}

pub struct Decoder {
    fft: Arc<dyn Fft<f32>>,
    phase: Vec<Complex32>,
    bins: Vec<Complex32>,
    scratch: Vec<Complex32>,
    band: [usize; N],
    scale: [f32; 96],
    tail: Vec<[f32; TAIL]>,
    initial: bool,
}
impl Decoder {
    pub fn new(rate: u32, channels: usize) -> Self {
        let fft = FftPlanner::new().plan_fft_inverse(N);
        let phase = (0..N).map(|k| Complex32::from_polar(2. / ((N as f32).sqrt() * 32768.), std::f32::consts::FRAC_PI_2 * k as f32 / N as f32)).collect();
        let edges = EDGES.map(|hz| (hz * N / (rate as usize / 2)) & !1);
        let band = std::array::from_fn(|i| edges.partition_point(|&edge| edge <= i));
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        Self {
            fft,
            phase,
            bins: vec![Complex32::default(); N],
            scratch,
            band,
            scale: std::array::from_fn(|i| (i as f32 * 0.15289165).exp()),
            tail: vec![[0.; TAIL]; channels],
            initial: true,
        }
    }
    fn spectrum(&mut self, b: &mut Bits) -> Result<()> {
        for i in 0..2 {
            self.bins[i] = self.phase[i] * b.low()?;
        }
        let mut scales = [0.; 25];
        for s in &mut scales {
            *s = self.scale[b.read(7)?.min(95)];
        }
        let mut i = 2;
        while i < N {
            let run = if b.read(1)? == 0 { 1 } else { RUNS[b.read(4)?] };
            let end = N.min(i + 8 * run);
            let width = b.read(4)?;
            if width == 0 {
                self.bins[i..end].fill(Complex32::default());
            } else {
                // Revision 2 packs all magnitudes first, then one sign per nonzero.
                let mut signs = Bits { data: b.data, pos: b.pos + (end - i) * width };
                ensure!(signs.pos <= b.data.len() * 8);
                for k in i..end {
                    let mut magnitude = b.read(width)? as f32;
                    if magnitude != 0. && signs.read(1)? != 0 {
                        magnitude = -magnitude;
                    }
                    self.bins[k] = self.phase[k] * (magnitude * scales[self.band[k]]);
                }
                b.pos = signs.pos;
            }
            i = end;
        }
        Ok(())
    }
    pub fn block(&mut self, packet: &[u8], out: &mut [Vec<f32>], valid: usize) -> Result<()> {
        let mut bits = Bits { data: packet, pos: 2 };
        let channels = out.len();
        for (ch, pcm) in out.iter_mut().enumerate() {
            self.spectrum(&mut bits)?;
            self.fft.process_with_scratch(&mut self.bins, &mut self.scratch);
            // Half-bin phase rotation makes Re(IFFT) the even DCT-III samples,
            // followed by the reversed odd samples.
            let sample = |i: usize| self.bins[if i & 1 == 0 { i / 2 } else { N - 1 - i / 2 }].re;
            for i in 0..valid {
                let mut y = sample(i);
                if !self.initial && i < TAIL {
                    let t = (i * channels + ch) as f32 / (TAIL * channels) as f32;
                    y = self.tail[ch][i] * (1. - t) + y * t;
                }
                pcm.push(y);
            }
            self.tail[ch] = std::array::from_fn(|i| sample(i + STEP));
        }
        ensure!(bits.pos.div_ceil(32) * 4 == packet.len(), "unexpected packet padding");
        self.initial = false;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Hand-constructed revision 2 packet. Two signed AC coefficients test
    // phase, quantization, and the placement of signs after magnitudes.
    fn packet(active: bool) -> Vec<u8> {
        let mut data = Vec::<u8>::new();
        let mut bits = 0;
        let mut put = |value: usize, n: usize| {
            for i in 0..n {
                if bits % 8 == 0 {
                    data.push(0);
                }
                data[bits / 8] |= (((value >> i) & 1) as u8) << (bits % 8);
                bits += 1;
            }
        };
        put(0, 2);
        for _ in 0..2 {
            put(0, 29);
        }
        for _ in 0..25 {
            put(0, 7);
        }
        if active {
            put(0, 1);
            put(2, 4);
            put(1, 2);
            put(2, 2);
            put(0, 12);
            put(1, 1);
            put(0, 1);
        }
        // Four 512-coefficient runs, zero magnitude.
        for _ in 0..4 {
            put(31, 5);
            put(0, 4);
        }
        data.resize(data.len().next_multiple_of(4), 0);
        data
    }
    #[test]
    fn coefficient_and_overlap() -> Result<()> {
        let mut dec = Decoder::new(48000, 1);
        let mut out = [Vec::new()];
        let active = packet(true);
        dec.block(&active, &mut out, STEP)?;
        dec.block(&packet(false), &mut out, TAIL + 1)?;
        for (i, &y) in out[0].iter().enumerate() {
            let phi = std::f64::consts::PI * (i as f64 + 0.5) / N as f64;
            let fade = 1. - i.saturating_sub(STEP).min(TAIL) as f64 / TAIL as f64;
            let reference = fade * (2. * (3. * phi).cos() - (2. * phi).cos()) * 2. / (N as f64).sqrt() / 32768.;
            assert!((y as f64 - reference).abs() < 1e-10, "sample {i}");
        }
        for n in 0..active.len() {
            assert!(dec.block(&active[..n], &mut out, STEP).is_err());
        }
        Ok(())
    }
}
