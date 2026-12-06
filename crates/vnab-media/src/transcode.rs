//! 内置纯 LGPL 音视频转码与封装（通过 `lib/vnab_media.dll` ABI 3）。
//!
//! - 音频：WAV（32 位浮点，保留 `smpl` 循环点）、FLAC（24 位无损压缩）、MP3（Windows MF）、M4A（AAC-LC）、OGG（Opus）。
//! - 视频：MP4（H.264 MF / MPEG-4 + AAC）、MKV（H.264 MF / MPEG-4 + AAC），支持边读封包流边转码、多音轨选择与无声影片外挂配乐混流。
//! - 所有输出经 [`vnab_core::fsx::write_atomic_with`] 原子落盘，失败或取消时自动清理临时文件且遵守游戏目录只读守卫。

use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{Audio, MovieSource};

use crate::video::{EsIndex, Stream};

const AVSEEK_SIZE: c_int = 0x10000;

/// 支持导出的常规音频格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AudioFormat {
    /// 32 位浮点无损 WAV（直接编码，保留 `smpl` 循环点）。
    Wav,
    /// 24 位无损压缩 FLAC。
    Flac,
    /// 通用有损 MP3（Windows MediaFoundation）。
    Mp3,
    /// M4A 容器（AAC-LC）。
    M4a,
    /// OGG 容器（Opus）。
    Ogg,
}

impl AudioFormat {
    /// 全部可导出音频格式（按菜单展示顺序）。
    pub const ALL: [Self; 5] = [Self::Wav, Self::Flac, Self::Mp3, Self::M4a, Self::Ogg];

    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
        }
    }

    #[must_use]
    const fn ffmpeg_tag(self) -> &'static str {
        match self {
            Self::Wav => "wav",
            Self::Flac => "flac",
            Self::Mp3 => "mp3",
            Self::M4a => "m4a",
            Self::Ogg => "ogg",
        }
    }

    /// 菜单右侧简短规格备注。
    #[must_use]
    pub fn short_note(self) -> &'static str {
        match self {
            Self::Wav => tr!("无损浮点", "32-bit float"),
            Self::Flac => tr!("无损压缩", "lossless"),
            Self::Mp3 => "192 kbps",
            Self::M4a => "AAC",
            Self::Ogg => "Opus",
        }
    }

    /// 统一导出菜单文案（带省略号，用于单文件另存为及批量前缀）。
    #[must_use]
    pub fn export_label(self) -> &'static str {
        match self {
            Self::Wav => tr!("导出为 WAV…", "Export as WAV…"),
            Self::Flac => tr!("导出为 FLAC…", "Export as FLAC…"),
            Self::Mp3 => tr!("导出为 MP3…", "Export as MP3…"),
            Self::M4a => tr!("导出为 M4A (AAC)…", "Export as M4A (AAC)…"),
            Self::Ogg => tr!("导出为 OGG (Opus)…", "Export as OGG (Opus)…"),
        }
    }
}

/// 支持导出的常规视频封装格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum VideoFormat {
    /// MP4 容器（H.264 + AAC）。
    Mp4,
    /// Matroska MKV 容器（H.264 + AAC）。
    Mkv,
}

impl VideoFormat {
    /// 全部可导出视频格式（按菜单展示顺序）。
    pub const ALL: [Self; 2] = [Self::Mp4, Self::Mkv];

    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }

    #[must_use]
    const fn ffmpeg_tag(self) -> &'static str {
        match self {
            Self::Mp4 => "mp4",
            Self::Mkv => "mkv",
        }
    }

    /// 菜单右侧简短规格备注。
    #[must_use]
    pub const fn short_note(self) -> &'static str {
        "H.264 + AAC"
    }

    /// 统一导出菜单文案（带省略号）。
    #[must_use]
    pub fn export_label(self) -> &'static str {
        match self {
            Self::Mp4 => tr!("导出为 MP4…", "Export as MP4…"),
            Self::Mkv => tr!("导出为 MKV…", "Export as MKV…"),
        }
    }
}

/// 视频转码时的音轨来源选择。
#[derive(Clone)]
pub enum VideoAudioChoice {
    /// 使用视频容器内置音轨（`None` = 自动选最佳音轨，`Some(idx)` = 指定 FFmpeg 流索引）。
    Container(Option<usize>),
    /// 混入外部已解码音频（用于无声游戏影片叠加配乐导出）。
    External { audio: Arc<Audio>, looping: bool },
    /// 显式导出无声视频（丢弃容器音轨）。
    Silent,
}

struct InSrc {
    stream: Box<dyn Stream>,
    error: Option<std::io::Error>,
}

unsafe extern "C" fn in_read_cb(user: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    if size <= 0 || buf.is_null() {
        return 0;
    }
    // SAFETY: `user` points to a live `InSrc` for the duration of the FFI call; `buf` has length `size`.
    let (src, buf) = unsafe { (&mut *user.cast::<InSrc>(), std::slice::from_raw_parts_mut(buf, size as usize)) };
    loop {
        match src.stream.read(buf) {
            Ok(n) => return c_int::try_from(n).unwrap_or(c_int::MAX),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => {
                src.error = Some(e);
                return -1;
            }
        }
    }
}

unsafe extern "C" fn in_seek_cb(user: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: same lifetime guarantee as `in_read_cb`.
    let src = unsafe { &mut *user.cast::<InSrc>() };
    let s = &mut src.stream;
    let r = match whence {
        AVSEEK_SIZE => s.stream_position().and_then(|here| {
            let end = s.seek(SeekFrom::End(0))?;
            s.seek(SeekFrom::Start(here))?;
            Ok(end)
        }),
        0 => match u64::try_from(offset) {
            Ok(o) => s.seek(SeekFrom::Start(o)),
            Err(_) => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("seek to {offset}"))),
        },
        1 => s.seek(SeekFrom::Current(offset)),
        2 => s.seek(SeekFrom::End(offset)),
        w => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("seek whence {w}"))),
    };
    match r.and_then(|p| i64::try_from(p).map_err(std::io::Error::other)) {
        Ok(p) => p,
        Err(e) => {
            src.error = Some(e);
            -1
        }
    }
}

struct OutSink<'a> {
    file: &'a mut std::fs::File,
    error: Option<std::io::Error>,
}

unsafe extern "C" fn out_write_cb(user: *mut c_void, buf: *const u8, size: c_int) -> c_int {
    if size <= 0 || buf.is_null() {
        return 0;
    }
    // SAFETY: `user` points to a live `OutSink` during the FFI call; `buf` is valid for `size` bytes.
    let (sink, slice) = unsafe { (&mut *user.cast::<OutSink<'_>>(), std::slice::from_raw_parts(buf, size as usize)) };
    match sink.file.write_all(slice) {
        Ok(()) => size,
        Err(e) => {
            sink.error = Some(e);
            -1
        }
    }
}

unsafe extern "C" fn out_seek_cb(user: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY: same lifetime guarantee as `out_write_cb`.
    let sink = unsafe { &mut *user.cast::<OutSink<'_>>() };
    let r = match whence {
        AVSEEK_SIZE => sink.file.metadata().map(|m| m.len()),
        0 => match u64::try_from(offset) {
            Ok(o) => sink.file.seek(SeekFrom::Start(o)),
            Err(_) => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("seek to {offset}"))),
        },
        1 => sink.file.seek(SeekFrom::Current(offset)),
        2 => sink.file.seek(SeekFrom::End(offset)),
        w => Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, format!("seek whence {w}"))),
    };
    match r.and_then(|p| i64::try_from(p).map_err(std::io::Error::other)) {
        Ok(p) => p,
        Err(e) => {
            sink.error = Some(e);
            -1
        }
    }
}

struct ProgressCtx<'a> {
    task: &'a Task,
    total_ms: u64,
    done_ms: u64,
}

unsafe extern "C" fn progress_cb(user: *mut c_void, done_sec: f64, total_sec: f64) -> c_int {
    // SAFETY: `user` points to a live `ProgressCtx` for the duration of the FFI call.
    let p = unsafe { &mut *user.cast::<ProgressCtx<'_>>() };
    if p.task.is_cancelled() {
        return 1;
    }
    if total_sec.is_finite() && total_sec > 0.0 && p.total_ms == 0 {
        let tot = (total_sec * 1000.0).round().max(1.0) as u64;
        p.total_ms = tot;
        p.task.set_total(tot);
    }
    if done_sec.is_finite() && done_sec >= 0.0 {
        let cur = (done_sec * 1000.0).round() as u64;
        if cur > p.done_ms {
            let delta = cur - p.done_ms;
            p.done_ms = cur;
            if p.total_ms > 0 {
                p.task.advance(delta);
            } else {
                p.task.detail(vnab_core::log::secs(done_sec));
            }
        }
    }
    0
}

fn interleave_audio(audio: &Audio) -> Result<(Vec<f32>, c_int, c_int, c_int)> {
    ensure!(audio.rate > 0, "{}", tr!("音频采样率为 0", "Audio sample rate is zero"));
    let ch = audio.channels.len();
    ensure!(ch > 0, "{}", tr!("音频声道数为 0", "Audio has zero channels"));
    let frames = audio.frames();
    ensure!(audio.channels.iter().all(|c| c.len() == frames), "{}", tr!("音频各声道长度不一致", "Audio channels do not have the same length"));
    let total = frames.checked_mul(ch).context(tr!("音频样本数溢出", "Audio sample count overflows"))?;
    let mut pcm = Vec::with_capacity(total);
    for i in 0..frames {
        for c in &audio.channels {
            pcm.push(c[i]);
        }
    }
    let frames_i = c_int::try_from(frames).context(tr!("音频帧数超出上限", "Audio frame count exceeds limit"))?;
    let rate_i = c_int::try_from(audio.rate).context(tr!("音频采样率超出上限", "Audio sample rate exceeds limit"))?;
    let ch_i = c_int::try_from(ch).context(tr!("音频声道数超出上限", "Audio channel count exceeds limit"))?;
    Ok((pcm, frames_i, rate_i, ch_i))
}

/// 将已解码音频编码并原子写入目标路径（支持 WAV / FLAC / MP3 / M4A / OGG）。
///
/// 返回供日志展示的简短摘要（时长与文件大小）。
pub fn encode_audio_to_path(audio: &Audio, format: AudioFormat, dst: &Path, task: &Task) -> Result<String> {
    task.check()?;
    if format == AudioFormat::Wav {
        let bytes = crate::audio::encode_wav_f32(audio)?;
        vnab_core::fsx::write(dst, &bytes)?;
        return Ok(format!("{} · {}", vnab_core::log::secs(audio.seconds()), vnab_core::log::size(bytes.len() as u64)));
    }
    let api = crate::dll::api()?;
    let (pcm, frames, rate, ch) = interleave_audio(audio)?;
    let fmt_c = CString::new(format.ffmpeg_tag()).context("invalid format tag")?;
    let stage_title = trf!("编码 {}", "Encoding {}", format.extension().to_ascii_uppercase());
    let init_total = (audio.seconds() * 1000.0).round().max(0.0) as u64;
    task.stage(&stage_title, init_total);
    let res = vnab_core::fsx::write_atomic_with(dst, |file| {
        let mut sink = OutSink { file, error: None };
        let mut prog = ProgressCtx { task, total_ms: init_total, done_ms: 0 };
        let mut err = [0 as c_char; 256];
        // SAFETY: all pointers remain valid for the synchronous FFI call; `pcm` has `frames * ch` floats.
        let r = unsafe {
            (api.encode_audio)(
                if frames > 0 { pcm.as_ptr() } else { std::ptr::null() },
                frames,
                rate,
                ch,
                fmt_c.as_ptr(),
                (&raw mut sink).cast::<c_void>(),
                out_write_cb,
                out_seek_cb,
                (&raw mut prog).cast::<c_void>(),
                Some(progress_cb),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r < 0 {
            if task.is_cancelled() {
                return Err(vnab_core::task::Cancelled.into());
            }
            // SAFETY: C side writes a NUL-terminated string into zeroed `err`.
            let mut msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            if let Some(io) = sink.error {
                msg = format!("{msg}（{io}）");
            }
            bail!("{}", trf!("编码 {} 失败：{msg}", "Failed to encode {}: {msg}", format.extension().to_ascii_uppercase()));
        }
        let written = sink.file.seek(SeekFrom::End(0)).unwrap_or(0);
        Ok(written)
    });
    task.end_quiet();
    let written = res?;
    Ok(format!("{} · {}", vnab_core::log::secs(audio.seconds()), vnab_core::log::size(written)))
}

/// 将影片源流式转码并原子写入目标路径（MP4 / MKV），支持封包直读、多音轨选择、MPEG ES 帧率保真与无声影片外挂配乐混流。
///
/// 返回供日志展示的简短摘要（输出大小）。
pub fn transcode_video_to_path(src: &MovieSource, format: VideoFormat, audio: VideoAudioChoice, dst: &Path, task: &Task) -> Result<String> {
    task.check()?;
    let api = crate::dll::api()?;
    let mut stream = crate::video::open_source(src)?;

    // 原始 MPEG 视频基本流缺少容器时间戳，先扫描序列头拿到精确帧率。
    let mut head = [0u8; 4];
    let is_es = match stream.read_exact(&mut head) {
        Ok(()) => EsIndex::applies(&head),
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => false,
        Err(e) => return Err(anyhow::Error::new(e).context(tr!("无法读取视频", "Cannot read the video"))),
    };
    stream.seek(SeekFrom::Start(0))?;
    let fps_hint = if is_es {
        let idx = EsIndex::scan_seekable_cached(&mut stream)?;
        stream.seek(SeekFrom::Start(0))?;
        idx.fps
    } else {
        0.0
    };

    // 若调用方未显式覆盖且源自带固定配乐（MovieSource::WithAudio），自动混入该配乐。
    let resolved_audio = match (audio, src) {
        (VideoAudioChoice::Container(None), MovieSource::WithAudio { audio: a, looping, .. }) => {
            VideoAudioChoice::External { audio: a.clone(), looping: *looping }
        }
        (other, _) => other,
    };

    let (audio_stream, ext_pcm, ext_frames, ext_rate, ext_ch, ext_loop): (c_int, Vec<f32>, c_int, c_int, c_int, c_int) = match resolved_audio {
        VideoAudioChoice::Container(None) => (-1, Vec::new(), 0, 0, 0, 0),
        VideoAudioChoice::Container(Some(i)) => {
            let idx = c_int::try_from(i).context(tr!("音轨序号超出范围", "Audio track index out of range"))?;
            (idx, Vec::new(), 0, 0, 0, 0)
        }
        VideoAudioChoice::Silent => (-2, Vec::new(), 0, 0, 0, 0),
        VideoAudioChoice::External { audio: a, looping } => {
            let (pcm, frames, rate, ch) = interleave_audio(&a)?;
            (-2, pcm, frames, rate, ch, c_int::from(looping))
        }
    };

    let fmt_c = CString::new(format.ffmpeg_tag()).context("invalid format tag")?;
    let stage_title = trf!("转码为 {}", "Transcoding to {}", format.extension().to_ascii_uppercase());
    task.stage(&stage_title, 0);
    let res = vnab_core::fsx::write_atomic_with(dst, |file| {
        let mut in_src = InSrc { stream, error: None };
        let mut out_sink = OutSink { file, error: None };
        let mut prog = ProgressCtx { task, total_ms: 0, done_ms: 0 };
        let mut err = [0 as c_char; 256];
        // SAFETY: `in_src`, `out_sink`, `prog`, and `ext_pcm` live for the entire synchronous FFI call.
        let r = unsafe {
            (api.transcode_video)(
                (&raw mut in_src).cast::<c_void>(),
                in_read_cb,
                in_seek_cb,
                audio_stream,
                fps_hint,
                if ext_frames > 0 { ext_pcm.as_ptr() } else { std::ptr::null() },
                ext_frames,
                ext_rate,
                ext_ch,
                ext_loop,
                fmt_c.as_ptr(),
                (&raw mut out_sink).cast::<c_void>(),
                out_write_cb,
                out_seek_cb,
                (&raw mut prog).cast::<c_void>(),
                Some(progress_cb),
                err.as_mut_ptr(),
                err.len() as c_int,
            )
        };
        if r < 0 {
            if task.is_cancelled() {
                return Err(vnab_core::task::Cancelled.into());
            }
            // SAFETY: C side writes a NUL-terminated string into zeroed `err`.
            let mut msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            if let Some(io) = in_src.error {
                msg = format!("{msg}（读：{io}）");
            }
            if let Some(io) = out_sink.error {
                msg = format!("{msg}（写：{io}）");
            }
            bail!("{}", trf!("转码为 {} 失败：{msg}", "Failed to transcode to {}: {msg}", format.extension().to_ascii_uppercase()));
        }
        let written = out_sink.file.seek(SeekFrom::End(0)).unwrap_or(0);
        Ok(written)
    });
    task.end_quiet();
    let written = res?;
    let codec_desc = if audio_stream == -2 && ext_frames == 0 { "H.264 (h264_mf)" } else { "H.264 (h264_mf) + AAC" };
    Ok(format!("{} · {codec_desc} · {}", format.extension().to_ascii_uppercase(), vnab_core::log::size(written)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_audio(rate: u32, secs: f64, channels: usize) -> Audio {
        let frames = (f64::from(rate) * secs).round() as usize;
        let mut chs = Vec::with_capacity(channels);
        for c in 0..channels {
            let freq = if c == 0 { 440.0 } else { 660.0 };
            let v: Vec<f32> = (0..frames).map(|i| 0.5 * (2.0 * std::f64::consts::PI * freq * (i as f64) / f64::from(rate)).sin() as f32).collect();
            chs.push(v);
        }
        Audio { rate, channels: chs, loop_range: None }
    }

    fn rms(samples: &[f32]) -> f32 {
        if samples.is_empty() {
            return 0.0;
        }
        let s: f64 = samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum();
        (s / samples.len() as f64).sqrt() as f32
    }

    #[test]
    fn encode_audio_all_formats_roundtrip() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vnab_transcode_audio_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;

        let src = sine_audio(44_100, 0.5, 2);
        let task = Task::silent();
        for fmt in AudioFormat::ALL {
            let out = dir.join(format!("tone.{}", fmt.extension()));
            let summary = encode_audio_to_path(&src, fmt, &out, &task)?;
            assert!(!summary.is_empty(), "{fmt:?}: empty summary");
            let bytes = std::fs::read(&out)?;
            assert!(bytes.len() > 256, "{fmt:?}: suspiciously small output ({} B)", bytes.len());
            match fmt {
                AudioFormat::Wav => assert!(bytes.starts_with(b"RIFF")),
                AudioFormat::Flac => assert!(bytes.starts_with(b"fLaC")),
                AudioFormat::Mp3 => assert!(bytes.starts_with(b"ID3") || (bytes[0] == 0xFF && (bytes[1] & 0xE0) == 0xE0)),
                AudioFormat::M4a => assert_eq!(bytes.get(4..8), Some(&b"ftyp"[..])),
                AudioFormat::Ogg => assert!(bytes.starts_with(b"OggS")),
            }
            let (back, label) = crate::audio::decode_any(&bytes).with_context(|| format!("decode back {fmt:?}"))?;
            assert_eq!(back.channels.len(), 2, "{fmt:?} ({label}) channels");
            assert!(back.frames() > 10_000, "{fmt:?} ({label}) frames={}", back.frames());
            let energy = rms(&back.channels[0]);
            assert!(energy > 0.25 && energy < 0.45, "{fmt:?} ({label}) unexpected RMS={energy}");
        }

        // 取消时立刻中止且不留下残缺目标文件。
        let cancelled = Task::silent();
        cancelled.cancel();
        let skipped = dir.join("cancelled.flac");
        let err = encode_audio_to_path(&src, AudioFormat::Flac, &skipped, &cancelled).unwrap_err();
        assert!(vnab_core::task::is_cancelled(&err));
        assert!(!skipped.exists());

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn transcode_video_mp4_mkv_es_and_score_roundtrip() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vnab_transcode_video_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;

        let mpg_ps = Arc::new(include_bytes!("../tests/fixtures/tiny_128.mpg").to_vec());
        let mpg_es = Arc::new(include_bytes!("../tests/fixtures/tiny_es.m1v").to_vec());
        let task = Task::silent();

        // 1) MPEG-1 PS（含 MP2 音轨）→ MP4 & MKV（H.264/MPEG-4 + AAC），回读验证画面尺寸、帧数与音轨。
        for fmt in VideoFormat::ALL {
            let out = dir.join(format!("clip.{}", fmt.extension()));
            let summary = transcode_video_to_path(&MovieSource::Bytes(mpg_ps.clone()), fmt, VideoAudioChoice::Container(None), &out, &task)?;
            assert!(!summary.is_empty());
            let bytes = std::fs::read(&out)?;
            assert!(bytes.len() > 512, "{fmt:?}: output too small ({} B)", bytes.len());
            match fmt {
                VideoFormat::Mp4 => assert_eq!(bytes.get(4..8), Some(&b"ftyp"[..])),
                VideoFormat::Mkv => assert!(bytes.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])),
            }
            let mut dec = crate::video::Decoder::open(Box::new(std::io::Cursor::new(bytes)), 48_000, 2)?;
            assert_eq!((dec.info.width, dec.info.height), (128, 96));
            assert!(dec.info.has_audio, "{fmt:?}: expected audio track");
            let det = dec.info.detail.as_ref().expect("probe detail");
            assert!(matches!(det.video_codec.as_str(), "h264" | "mpeg4"), "{fmt:?}: unexpected video codec {}", det.video_codec);
            assert_eq!(det.audio_codec, "aac", "{fmt:?}: expected aac audio codec");
            let (mut vframes, mut aframes) = (0usize, 0usize);
            while let Some(item) = dec.next_item()? {
                match item {
                    crate::video::Item::Video { width, height, .. } => {
                        assert_eq!((width, height), (128, 96));
                        vframes += 1;
                    }
                    crate::video::Item::Audio { samples, .. } => aframes += samples.len() / 2,
                }
            }
            assert!(vframes >= 4, "{fmt:?}: expected >=4 video frames, got {vframes}");
            assert!(aframes > 1_000, "{fmt:?}: expected decoded audio samples, got {aframes}");
        }

        // 2) 原始 MPEG-1 视频基本流（无时间戳，经 EsIndex 补帧率）+ 外挂配乐 → MP4，回读验证同时有画面与外挂声音。
        let score = Arc::new(sine_audio(44_100, 0.3, 2));
        let scored_mp4 = dir.join("es_scored.mp4");
        transcode_video_to_path(&MovieSource::Bytes(mpg_es), VideoFormat::Mp4, VideoAudioChoice::External { audio: score, looping: true }, &scored_mp4, &task)?;
        let mut dec = crate::video::Decoder::open(Box::new(std::fs::File::open(&scored_mp4)?), 48_000, 2)?;
        assert_eq!((dec.info.width, dec.info.height), (128, 96));
        assert!(dec.info.has_audio, "scored ES video must have muxed audio");
        let (mut vframes, mut aframes) = (0usize, 0usize);
        while let Some(item) = dec.next_item()? {
            match item {
                crate::video::Item::Video { .. } => vframes += 1,
                crate::video::Item::Audio { samples, .. } => aframes += samples.len() / 2,
            }
        }
        assert!(vframes >= 4, "ES scored video frames={vframes}");
        assert!(aframes > 1_000, "ES scored audio samples={aframes}");

        // 3) 取消时立即中止且不留下残缺文件。
        let cancelled = Task::silent();
        cancelled.cancel();
        let aborted = dir.join("aborted.mp4");
        let err = transcode_video_to_path(&MovieSource::Bytes(mpg_ps), VideoFormat::Mp4, VideoAudioChoice::Silent, &aborted, &cancelled).unwrap_err();
        assert!(vnab_core::task::is_cancelled(&err));
        assert!(!aborted.exists());

        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }
}
