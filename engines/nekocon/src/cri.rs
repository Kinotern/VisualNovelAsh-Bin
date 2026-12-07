//! CRI containers used by NekoConne. The USM packet view deliberately does not
//! claim that its nonstandard VP9 stream can be decoded in full.
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::browse::Frame;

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

pub fn ffmpeg_exe() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("VNAB_FFMPEG") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let path = dir.join("ffmpeg.exe");
            if path.is_file() {
                return Some(path);
            }
        }
    }
    // The user's installed toolchain; no executable is copied into the repository.
    let local = PathBuf::from(r"D:\Program\ffmpeg-9.0.2-essentials_build\bin\ffmpeg.exe");
    local.is_file().then_some(local)
}

pub fn decode_hca(data: &[u8]) -> Result<Vec<u8>> {
    let exe = ffmpeg_exe().context("HCA preview requires FFmpeg 9 (set VNAB_FFMPEG)")?;
    let mut child = Command::new(exe)
        .args(["-hide_banner", "-loglevel", "quiet", "-f", "hca", "-i", "pipe:0", "-f", "wav", "-c:a", "pcm_s16le", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    use std::io::Write;
    let mut input = child.stdin.take().context("FFmpeg stdin unavailable")?;
    let source = data.to_vec();
    let writer = std::thread::spawn(move || input.write_all(&source));
    let mut output = child.wait_with_output()?;
    writer.join().map_err(|_| anyhow::anyhow!("FFmpeg input writer panicked"))??;
    ensure!(output.status.success() && output.stdout.starts_with(b"RIFF"), "FFmpeg could not decode this HCA stream");
    // WAV sent through a pipe has unknown (0xFFFFFFFF) RIFF/data lengths.
    // Fill them from the completed output so VNAB's strict WAV parser accepts it.
    let total = u32::try_from(output.stdout.len().saturating_sub(8)).context("decoded WAV exceeds 4 GiB")?;
    output.stdout[4..8].copy_from_slice(&total.to_le_bytes());
    let mut at = 12usize;
    while at + 8 <= output.stdout.len() {
        if &output.stdout[at..at + 4] == b"data" {
            let size = u32::try_from(output.stdout.len() - at - 8).context("decoded audio exceeds 4 GiB")?;
            output.stdout[at + 4..at + 8].copy_from_slice(&size.to_le_bytes());
            return Ok(output.stdout);
        }
        let size = u32::from_le_bytes(output.stdout[at + 4..at + 8].try_into()?) as usize;
        at = at.checked_add(8 + size + (size & 1)).context("WAV chunk length overflow")?;
    }
    bail!("FFmpeg output has no WAV data chunk")
}

pub fn first_usm_frame(fragment: &[u8]) -> Result<Frame> {
    let exe = ffmpeg_exe().context("USM thumbnail requires FFmpeg 9 (set VNAB_FFMPEG)")?;
    let mut child = Command::new(exe)
        .args(["-hide_banner", "-loglevel", "quiet", "-f", "ivf", "-i", "pipe:0"])
        .args(["-map", "0:v:0", "-frames:v", "1", "-f", "image2pipe", "-vcodec", "png", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    use std::io::Write;
    let mut input = child.stdin.take().context("FFmpeg stdin unavailable")?;
    let data = fragment.to_vec();
    let writer = std::thread::spawn(move || input.write_all(&data));
    let output = child.wait_with_output()?;
    let _ = writer.join(); // -frames:v 1 may close stdin before the source is exhausted.
    ensure!(output.status.success() && output.stdout.starts_with(b"\x89PNG"), "FFmpeg could not decode a USM video frame");
    let mut reader = png::Decoder::new(Cursor::new(output.stdout)).read_info()?;
    let mut pixels = vec![0; reader.output_buffer_size().context("PNG has no output buffer")?];
    let info = reader.next_frame(&mut pixels)?;
    pixels.truncate(info.buffer_size());
    let channels = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => bail!("unexpected PNG pixel format"),
    };
    Ok(Frame { width: info.width, height: info.height, channels, pixels, delay_ms: 0 })
}

/// Creates a seekable clip for the viewer. Output may contain corrupt frames;
/// callers must label it as an experimental fragment, never a full film.
pub fn fragment_mp4(path: &Path, fragment: &[u8]) -> Result<PathBuf> {
    let exe = ffmpeg_exe().context("USM clip requires FFmpeg 9 (set VNAB_FFMPEG)")?;
    let meta = std::fs::metadata(path)?;
    let stamp = meta.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    let key = crate::nekocore::hash_name(&format!("{}:{}:{stamp}", path.display(), meta.len()), "usm-preview");
    let dir = std::env::temp_dir().join("vnab-nekocon-usm");
    std::fs::create_dir_all(&dir)?;
    let input = dir.join(format!("{key}.ivf"));
    let output = dir.join(format!("{key}.mp4"));
    if output.metadata().is_ok_and(|m| m.len() > 1024) {
        return Ok(output);
    }
    std::fs::write(&input, fragment)?;
    let status = Command::new(exe)
        .args(["-hide_banner", "-loglevel", "quiet", "-y", "-f", "ivf", "-i"])
        .arg(&input)
        .args(["-an", "-c:v", "mpeg4", "-q:v", "4", "-max_error_rate", "1"])
        .arg(&output)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    let _ = std::fs::remove_file(input);
    ensure!(status.success() && output.metadata().is_ok_and(|m| m.len() > 1024), "FFmpeg could not create a playable USM fragment");
    Ok(output)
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
