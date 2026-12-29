//! Streamed UEBA v1. Only the 28-byte format record is inline; compressed
//! packets start after the per-chunk SEEK table in the matching bulk file.
use crate::{
    read::{Reader, bytes, number, u},
    zen::Package,
};
use anyhow::{Context, Result, ensure};
use vnab_core::{Task, browse::Audio};

mod transform;
const STEP: usize = 1920;
pub struct Track<'a> {
    pub rate: u32,
    pub channels: usize,
    pub samples: usize,
    packets: Vec<&'a [u8]>,
}
impl<'a> Track<'a> {
    pub fn parse(pkg: &Package, export: &[u8], raw: &'a [u8]) -> Result<Self> {
        // The serialized bulk index just before the inline header belongs to
        // this export. Several SoundWaves can share one .ubulk.
        let pos = export.windows(5).position(|s| s == b"ABEU\x01").context("UEBA v1 header")?;
        ensure!(pos >= 20);
        let id = u(export, pos - 4)?;
        let count = u(export, pos - 20)?;
        ensure!((2..=4096).contains(&count) && pkg.bulk_entry(id)? == (pos, 28, 64), "invalid inline SoundWave record");
        let h = bytes(export, pos, 28)?;
        let channels = h[5] as usize;
        let rate = u(h, 8)? as u32;
        let samples = u(h, 12)?;
        ensure!(matches!(rate, 44100 | 48000) && matches!(channels, 1 | 2) && number(h, 18, 2)? == 1 && number(h, 24, 2)? == 0, "unsupported UEBA layout");
        ensure!(samples > 0 && samples <= 32_000_000 / channels, "invalid UEBA duration");
        let mut desc = Reader(&export[pos + 28..]);
        ensure!(desc.next()? == 28 && desc.next()? == 28);
        let expected = samples.div_ceil(STEP);
        let mut packets = Vec::with_capacity(expected);
        let mut total = 28;
        for part in 1..count {
            ensure!(desc.next()? == 3);
            let index = desc.next()?;
            let (offset, len, flags) = pkg.bulk_entry(index)?;
            ensure!(flags == 66817 && index == id + part && desc.next()? == len && desc.next()? == len, "external SoundWave chunk");
            let start = packets.len() * STEP;
            ensure!(desc.next()? == start, "SoundWave sample offset");
            let mut r = Reader(bytes(raw, offset, len)?);
            ensure!(r.take(4)? == b"SEEK" && r.int(1)? == 0 && r.int(2)? == STEP && r.next()? == start, "invalid SEEK header");
            let n = r.count(expected - packets.len())?;
            ensure!(n > 0);
            let deltas = r.take(n * 2)?.as_chunks::<2>().0;
            // UEBA length counts two bytes per seek entry, not SEEK wrappers.
            total += len - 15;
            let mut previous = 0;
            for delta in deltas {
                ensure!(u16::from_le_bytes(*delta) as usize == previous, "invalid SEEK delta");
                ensure!(r.int(2)? == 0x9999, "invalid BINKA block");
                let size = r.int(2)?;
                let (len, valid, head) = if size == 65535 { (r.int(2)?, r.int(2)?, 8) } else { (size, STEP, 4) };
                ensure!(len > 0 && len.is_multiple_of(4) && valid == (samples - packets.len() * STEP).min(STEP), "invalid BINKA frame size {len}/{valid}");
                packets.push(r.take(len)?);
                previous = head + len;
            }
            ensure!(r.0.is_empty(), "trailing bytes in SEEK chunk");
        }
        ensure!(packets.len() == expected && total == u(h, 20)?, "incomplete UEBA stream");
        Ok(Self { rate, channels, samples, packets })
    }
    pub fn decode(&self, task: &Task) -> Result<Audio> {
        let mut decoder = transform::Decoder::new(self.rate, self.channels);
        let mut channels: Vec<_> = (0..self.channels).map(|_| Vec::with_capacity(self.samples)).collect();
        for (i, p) in self.packets.iter().enumerate() {
            task.check()?;
            let n = STEP.min(self.samples - i * STEP);
            decoder.block(p, &mut channels, n).with_context(|| format!("BINKA block {i}"))?;
        }
        Ok(Audio { rate: self.rate, channels, loop_range: None })
    }
}
pub fn preview(pkg: &Package, data: &[u8], raw: &[u8], task: &Task) -> Result<Audio> {
    let mut waves = pkg.exports.iter().filter(|e| e.class == "SoundWave");
    let first = Track::parse(pkg, waves.next().context("missing SoundWave")?.data(data)?, raw)?;
    for wave in waves {
        let other = Track::parse(pkg, wave.data(data)?, raw)?;
        ensure!(
            first.rate == other.rate && first.channels == other.channels && first.samples == other.samples && first.packets == other.packets,
            "multiple distinct SoundWave exports"
        );
    }
    first.decode(task)
}
