//! CRI containers used by NekoConne. The USM packet view deliberately does not
//! claim that its nonstandard VP9 stream can be decoded in full.
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::browse::{Audio, Frame, MovieSource};

#[derive(Clone, Copy, Debug)]
pub struct Span {
    pub start: usize,
    pub end: usize,
}

impl Span {
    pub fn bytes(self, data: &[u8]) -> Result<&[u8]> {
        data.get(self.start..self.end).context("CRI entry is outside the file")
    }
}

fn le(bytes: &[u8]) -> usize {
    bytes.iter().rev().fold(0usize, |n, &b| n.saturating_mul(256).saturating_add(b as usize))
}

pub fn awb_entries(data: &[u8]) -> Result<Vec<Span>> {
    ensure!(data.starts_with(b"AFS2") && data.len() >= 16, "not an AFS2 archive");
    let off_size = data[5] as usize;
    let id_size = data[6] as usize;
    let count = u32::from_le_bytes(data[8..12].try_into()?) as usize;
    let align = usize::from(u16::from_le_bytes(data[12..14].try_into()?)).max(1);
    ensure!((1..=8).contains(&off_size) && id_size <= 8 && (1..=4096).contains(&count), "invalid AFS2 table dimensions");
    let table_end = 16usize.checked_add(count.checked_mul(off_size + id_size).context("AFS2 table overflow")?).context("AFS2 table overflow")?;
    ensure!(table_end <= data.len(), "truncated AFS2 table");
    let base = table_end.checked_add(align - 1).context("AFS2 alignment overflow")? / align * align;
    let offsets: Vec<usize> = (0..count).map(|i| le(&data[16 + i * off_size..16 + (i + 1) * off_size])).collect();
    let table_spans: Option<Vec<Span>> = offsets
        .iter()
        .enumerate()
        .map(|(i, &start)| {
            let start = base.checked_add(start)?;
            let end = if i + 1 == count { data.len() } else { base.checked_add(offsets[i + 1])? };
            (start < end && end <= data.len() && is_hca(data.get(start..end)?)).then_some(Span { start, end })
        })
        .collect();
    if let Some(entries) = table_spans {
        return Ok(entries);
    }
    let mut hits = Vec::new();
    for at in table_end..data.len().saturating_sub(6) {
        if is_hca(&data[at..]) && hits.last().is_none_or(|&prev| at - prev > 0x400) {
            hits.push(at);
        }
    }
    ensure!(!hits.is_empty(), "AFS2 contains no recognizable HCA entries");
    Ok(hits.iter().enumerate().map(|(i, &start)| Span { start, end: hits.get(i + 1).copied().unwrap_or(data.len()) }).collect())
}

pub fn awb_subkey(data: &[u8]) -> Result<u16> {
    ensure!(data.starts_with(b"AFS2") && data.len() >= 16, "not an AFS2 archive");
    Ok(u16::from_le_bytes(data[14..16].try_into()?))
}

fn is_hca(data: &[u8]) -> bool {
    data.starts_with(b"\xC8\xC3\xC1\x00\x03\x00") || data.starts_with(b"HCA\x00\x03\x00")
}

#[derive(Debug)]
pub struct Usm {
    pub chunks: Vec<(String, Span)>,
    pub video_packets: usize,
    pub audio_packets: usize,
    pub subtitles: usize,
    pub ivf_header: Option<[u8; 32]>,
}

impl Usm {
    pub fn dimensions(&self) -> Option<(u16, u16)> {
        let h = self.ivf_header?;
        Some((u16::from_le_bytes(h[12..14].try_into().ok()?), u16::from_le_bytes(h[14..16].try_into().ok()?)))
    }
    pub fn declared_frames(&self) -> Option<u32> {
        Some(u32::from_le_bytes(self.ivf_header?[24..28].try_into().ok()?))
    }
}

pub fn parse_usm(data: &[u8]) -> Result<Usm> {
    ensure!(data.starts_with(b"CRID") && data.len() >= 16, "not a CRID USM file");
    let header = u32::from_be_bytes(data[4..8].try_into()?) as usize;
    let mut at = (header..data.len().saturating_sub(8))
        .find(|&i| data[i] == b'@' && matches!(data.get(i..i + 4), Some(b"@SFV" | b"@SFA" | b"@SBT")))
        .context("USM has no media chunks")?;
    let mut usm = Usm { chunks: Vec::new(), video_packets: 0, audio_packets: 0, subtitles: 0, ivf_header: None };
    while at + 8 <= data.len() {
        let tag = data.get(at..at + 4).context("truncated USM chunk tag")?;
        if !matches!(tag, b"@SFV" | b"@SFA" | b"@SBT") {
            break;
        }
        let size = u32::from_be_bytes(data[at + 4..at + 8].try_into()?) as usize;
        let start = at + 8;
        let end = start.checked_add(size).context("USM chunk size overflow")?;
        ensure!(end <= data.len(), "truncated USM chunk at {at:#x}");
        let body = &data[start..end];
        if tag == b"@SFV" {
            usm.video_packets += 1;
            if usm.ivf_header.is_none() && body.len() >= 56 && &body[24..28] == b"DKIF" {
                usm.ivf_header = Some(body[24..56].try_into()?);
            }
        } else if tag == b"@SFA" {
            usm.audio_packets += 1;
        } else {
            usm.subtitles += 1;
        }
        usm.chunks.push((String::from_utf8_lossy(tag).into_owned(), Span { start, end }));
        at = end.checked_add(7).context("USM alignment overflow")? & !7;
    }
    ensure!(!usm.chunks.is_empty(), "USM chunk table is empty");
    Ok(usm)
}

/// Extracts only the first IVF frame record in each video packet. The game's
/// VP9 stream has additional nonstandard packet framing, so this is a fragment.
pub fn ivf_fragment(data: &[u8], usm: &Usm) -> Result<Vec<u8>> {
    let mut header = usm.ivf_header.context("USM has no IVF/VP9 header")?;
    let mut frames = Vec::new();
    let mut count = 0u32;
    for (tag, span) in &usm.chunks {
        if tag != "@SFV" {
            continue;
        }
        let body = span.bytes(data)?;
        if body.len() <= 36 {
            continue;
        }
        let mut media = &body[24..];
        if media.starts_with(b"DKIF") {
            media = media.get(32..).context("truncated IVF header")?;
        }
        if media.len() < 12 {
            continue;
        }
        let len = u32::from_le_bytes(media[..4].try_into()?) as usize;
        if len == 0 || len > media.len() - 12 {
            continue;
        }
        frames.extend_from_slice(&(len as u32).to_le_bytes());
        frames.extend_from_slice(&u64::from(count).to_le_bytes());
        frames.extend_from_slice(&media[12..12 + len]);
        count += 1;
    }
    ensure!(count > 0, "USM contains no extractable VP9 packets");
    header[24..28].copy_from_slice(&count.to_le_bytes());
    let mut out = Vec::with_capacity(32 + frames.len());
    out.extend_from_slice(&header);
    out.extend_from_slice(&frames);
    Ok(out)
}

/// Decimal decrypter key serialized in resources.assets, CriWareInitializer (PathID 13422).
/// The game's native decrypter applies a separate XOR before invoking CRI;
/// The bundled clHCA decoder derives its cipher key from this seed and the AWB subkey.
pub const HCA_KEY: u64 = 1_624_839_752_127_897_451;

pub fn decode_hca(data: &[u8], subkey: u16) -> Result<Audio> {
    let (audio, _) = vnab_core::media::decode_hca(data, HCA_KEY, subkey)?;
    Ok(audio)
}

pub fn first_usm_frame(fragment: &[u8]) -> Result<Frame> {
    vnab_core::media::video_frame(&MovieSource::Bytes(Arc::new(fragment.to_vec())), 0)
}
pub fn acb_lines(data: &[u8]) -> Result<Vec<String>> {
    ensure!(data.starts_with(b"@UTF") && data.len() >= 32, "not a CRI @UTF cue sheet");
    let size = u32::from_be_bytes(data[4..8].try_into()?) as usize;
    let rows = u32::from_be_bytes(data[28..32].try_into()?);
    let mut out = vec![format!("CRI @UTF cue sheet · {} bytes · {} rows", size, rows)];
    let mut found = 0;
    for text in data.split(|&b| b == 0) {
        if text.len() >= 4 && text.len() <= 120 && text.iter().all(|&b| b.is_ascii_graphic() || b == b' ') {
            let s = String::from_utf8_lossy(text);
            if s.chars().any(char::is_alphabetic) {
                out.push(s.into_owned());
                found += 1;
                if found >= 100 {
                    break;
                }
            }
        }
    }
    Ok(out)
}
