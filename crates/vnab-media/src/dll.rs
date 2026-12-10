//! 动态加载独立 FFmpeg 媒体库 `lib/vnab_media.dll`（`vnab-media-dll`）。
//!
//! 如此 `vnab.exe` 与全部引擎插件均不再静态链接 FFmpeg；FFmpeg 在整套分发目录中仅存在于 `lib/vnab_media.dll` 一份。

use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use vnab_core::browse::Audio;
use vnab_core::inspect::{InspectReport, MetaSection};
use vnab_core::media::VideoProbe;

pub(crate) const MEDIA_ABI: u32 = 4;

#[repr(C)]
pub(crate) struct MediaStream {
    _private: [u8; 0],
}

pub(crate) type ReadFn = unsafe extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int;
pub(crate) type WriteFn = unsafe extern "C" fn(*mut c_void, *const u8, c_int) -> c_int;
pub(crate) type SeekFn = unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64;
pub(crate) type ProgressFn = unsafe extern "C" fn(*mut c_void, f64, f64) -> c_int;

#[repr(C)]
pub(crate) struct MediaApi {
    pub size: u32,
    pub abi: u32,
    pub open: unsafe extern "C" fn(*mut c_void, ReadFn, SeekFn, c_int, c_int, c_int, c_int, *mut c_char, c_int) -> *mut MediaStream,
    pub info: unsafe extern "C" fn(*mut MediaStream, *mut c_int, *mut c_int, *mut f64, *mut f64, *mut c_int),
    pub probe_meta: unsafe extern "C" fn(*mut MediaStream, *mut *mut c_char, *mut c_int) -> c_int,
    pub free_buf: unsafe extern "C" fn(*mut c_void),
    pub decode_audio_mem: unsafe extern "C" fn(
        *const u8,
        c_int,
        u64,
        u32,
        *mut c_int,
        *mut c_int,
        *mut *mut f32,
        *mut c_int,
        *mut *mut c_char,
        *mut c_int,
        *mut c_char,
        c_int,
    ) -> c_int,
    pub audio_error: unsafe extern "C" fn(*mut MediaStream) -> *const c_char,
    pub bad: unsafe extern "C" fn(*mut MediaStream) -> i64,
    pub next: unsafe extern "C" fn(*mut MediaStream, *mut f64) -> c_int,
    pub video_rgba: unsafe extern "C" fn(*mut MediaStream, *mut c_int, *mut c_int) -> *const u8,
    pub audio: unsafe extern "C" fn(*mut MediaStream, *mut c_int) -> *const f32,
    pub seek: unsafe extern "C" fn(*mut MediaStream, f64) -> c_int,
    pub seek_bytes: unsafe extern "C" fn(*mut MediaStream, i64) -> c_int,
    pub close: unsafe extern "C" fn(*mut MediaStream),
    pub encode_audio: unsafe extern "C" fn(
        *const f32,
        c_int,
        c_int,
        c_int,
        *const c_char,
        *mut c_void,
        WriteFn,
        SeekFn,
        *mut c_void,
        Option<ProgressFn>,
        *mut c_char,
        c_int,
    ) -> c_int,
    pub transcode_video: unsafe extern "C" fn(
        *mut c_void,
        ReadFn,
        SeekFn,
        c_int,
        f64,
        *const f32,
        c_int,
        c_int,
        c_int,
        c_int,
        *const c_char,
        *mut c_void,
        WriteFn,
        SeekFn,
        *mut c_void,
        Option<ProgressFn>,
        *mut c_char,
        c_int,
    ) -> c_int,
}

pub(crate) struct LoadedMedia {
    _lib: libloading::Library,
    pub api: &'static MediaApi,
}

// SAFETY: `MediaApi` holds only read-only static function pointers, and `LoadedMedia` stays loaded for the process lifetime.
unsafe impl Send for LoadedMedia {}
unsafe impl Sync for LoadedMedia {}

static DLL: OnceLock<Result<LoadedMedia, String>> = OnceLock::new();

fn media_dll_path() -> Result<PathBuf, String> {
    let file = format!("{}vnab_media{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
    let exe = std::env::current_exe().map_err(|e| trf!("无法定位程序自身路径：{e}", "Cannot locate running executable: {e}"))?;
    let dir = exe.parent().ok_or_else(|| trf!("{} 没有上一级目录", "{} has no parent folder", exe.display()))?;
    let primary = dir.join("lib").join(&file);
    #[cfg(test)]
    if !primary.is_file()
        && dir.file_name().is_some_and(|n| n == "deps")
        && let Some(parent) = dir.parent()
    {
        let lib = parent.join("lib").join(&file);
        if lib.is_file() {
            return Ok(lib);
        }
        let direct = parent.join(&file);
        if direct.is_file() {
            return Ok(direct);
        }
        return Ok(lib);
    }
    Ok(primary)
}

fn load_once() -> Result<LoadedMedia, String> {
    let path = media_dll_path()?;
    if !path.is_file() {
        return Err(trf!("无法加载媒体解码库：未找到 {}", "Cannot load media decoder library: {} not found", path.display()));
    }
    // SAFETY: loads the workspace-built `lib/vnab_media.dll` to access its single read-only entry table `vnab_media_api`.
    let lib = unsafe { libloading::Library::new(&path) }
        .map_err(|e| trf!("无法加载媒体解码库 {}：{e}", "Cannot load media decoder library {}: {e}", path.display()))?;
    type EntryFn = unsafe extern "C" fn() -> *const MediaApi;
    // SAFETY: `vnab_media_api` signature matches the symbol exported by `vnab-media-dll`.
    let sym: libloading::Symbol<'_, EntryFn> =
        unsafe { lib.get(b"vnab_media_api\0") }.map_err(|e| trf!("无法加载媒体解码库 {}：{e}", "Cannot load media decoder library {}: {e}", path.display()))?;
    // SAFETY: `vnab_media_api` has no preconditions and returns a pointer to a static constant table.
    let ptr = unsafe { sym() };
    if ptr.is_null() {
        return Err(trf!(
            "无法加载媒体解码库 {}：vnab_media_api 返回空指针",
            "Cannot load media decoder library {}: vnab_media_api returned null",
            path.display()
        ));
    }
    // SAFETY: `ptr` points to a static constant table inside `vnab_media.dll`, and `lib` is retained in `LoadedMedia` forever.
    let api = unsafe { &*ptr };
    if api.abi != MEDIA_ABI || (api.size as usize) != size_of::<MediaApi>() {
        return Err(trf!(
            "无法加载媒体解码库 {}：ABI 不匹配（实际 {} / {} 字节，预期 {} / {} 字节）",
            "Cannot load media decoder library {}: ABI mismatch (got {} / {} bytes, expected {} / {} bytes)",
            path.display(),
            api.abi,
            api.size,
            MEDIA_ABI,
            size_of::<MediaApi>()
        ));
    }
    Ok(LoadedMedia { _lib: lib, api })
}

pub(crate) fn api() -> Result<&'static MediaApi> {
    match DLL.get_or_init(load_once) {
        Ok(loaded) => Ok(loaded.api),
        Err(msg) => Err(anyhow!("{msg}")),
    }
}

/// 从已打开的 FFmpeg 句柄提取完整容器、流、章节与标签元数据。
pub(crate) fn probe_meta(raw: *mut MediaStream) -> Option<VideoProbe> {
    let a = api().ok()?;
    let mut ptr: *mut c_char = std::ptr::null_mut();
    let mut len: c_int = 0;
    // SAFETY: `raw` is valid and `ptr`/`len` are valid output pointers.
    let r = unsafe { (a.probe_meta)(raw, &mut ptr, &mut len) };
    if r < 0 || ptr.is_null() || len <= 0 {
        if !ptr.is_null() {
            // SAFETY: `ptr` was allocated by `vnab_media.dll` and has not been freed yet.
            unsafe { (a.free_buf)(ptr.cast()) };
        }
        return None;
    }
    // SAFETY: `ptr` is non-null and points to `len > 0` readable UTF-8 JSON bytes owned by `vnab_media.dll`.
    let slice = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len as usize) };
    let parsed = serde_json::from_slice::<VideoProbe>(slice).ok();
    // SAFETY: `ptr` was allocated by `vnab_media.dll`, `slice` is no longer used, and `ptr` is freed once.
    unsafe { (a.free_buf)(ptr.cast()) };
    parsed
}

#[derive(Deserialize)]
struct AudioMetaJson {
    #[serde(default)]
    container: String,
    #[serde(default)]
    codec: String,
    #[serde(default)]
    profile: String,
    #[serde(default)]
    sample_fmt: String,
    #[serde(default)]
    layout: String,
    #[serde(default)]
    bitrate: u64,
    #[serde(default)]
    tags: Vec<(String, String)>,
}

/// 通过 `vnab_media.dll` 的 FFmpeg 解码内存中的音频（压缩 WAV / MP3 / AAC / WMA / AC3 / Opus 等）并生成检视报告。
pub(crate) fn decode_audio_ffmpeg(bytes: &[u8]) -> Result<(Audio, String, InspectReport)> {
    decode_audio_ffmpeg_key(bytes, 0, 0)
}

pub(crate) fn decode_audio_ffmpeg_key(bytes: &[u8], key: u64, subkey: u16) -> Result<(Audio, String, InspectReport)> {
    let a = api()?;
    let len = c_int::try_from(bytes.len()).context(tr!("音频文件过大", "Audio file is too large"))?;
    let (mut rate, mut ch, mut frames) = (0 as c_int, 0 as c_int, 0 as c_int);
    let mut pcm: *mut f32 = std::ptr::null_mut();
    let mut meta_ptr: *mut c_char = std::ptr::null_mut();
    let mut meta_len: c_int = 0;
    let mut err = [0 as c_char; 256];
    // SAFETY: input slice and output pointers are valid; returned buffers are freed via `a.free_buf`.
    let r = unsafe {
        (a.decode_audio_mem)(
            bytes.as_ptr(),
            len,
            key,
            u32::from(subkey),
            &mut rate,
            &mut ch,
            &mut pcm,
            &mut frames,
            &mut meta_ptr,
            &mut meta_len,
            err.as_mut_ptr(),
            err.len() as c_int,
        )
    };
    let meta = if !meta_ptr.is_null() && meta_len > 0 {
        // SAFETY: `meta_ptr` is non-null and points to `meta_len > 0` bytes allocated by `vnab_media.dll`.
        let s = unsafe { std::slice::from_raw_parts(meta_ptr.cast::<u8>(), meta_len as usize) };
        let m = serde_json::from_slice::<AudioMetaJson>(s).ok();
        // SAFETY: `meta_ptr` was allocated by `vnab_media.dll` and `s` is no longer live.
        unsafe { (a.free_buf)(meta_ptr.cast()) };
        m
    } else {
        if !meta_ptr.is_null() {
            // SAFETY: `meta_ptr` was allocated by `vnab_media.dll` and is freed once.
            unsafe { (a.free_buf)(meta_ptr.cast()) };
        }
        None
    };
    if r < 0 || rate <= 0 || ch <= 0 {
        if !pcm.is_null() {
            // SAFETY: `pcm` was allocated by `vnab_media.dll` and is freed once.
            unsafe { (a.free_buf)(pcm.cast()) };
        }
        // SAFETY: `err` was zero-initialized and NUL-terminated by `decode_audio_mem`.
        let msg = unsafe { CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
        if key != 0 || subkey != 0 {
            bail!("{}", trf!("HCA 无法解码：{msg}", "Cannot decode HCA: {msg}"));
        }
        bail!("{}", trf!("FFmpeg 无法解码音频：{msg}", "FFmpeg cannot decode audio: {msg}"));
    }
    let ch_u = ch as usize;
    let frames_u = frames.max(0) as usize;
    let total = frames_u.checked_mul(ch_u).context(tr!("音频样本数溢出", "Audio sample count overflows"))?;
    let mut channels = vec![Vec::with_capacity(frames_u); ch_u];
    if total > 0 && !pcm.is_null() {
        // SAFETY: `decode_audio_mem` succeeded and allocated `frames * ch` contiguous `f32` samples at `pcm`.
        let interleaved = unsafe { std::slice::from_raw_parts(pcm, total) };
        for frame in interleaved.chunks_exact(ch_u) {
            for (c, &s) in frame.iter().enumerate() {
                channels[c].push(s);
            }
        }
    }
    if !pcm.is_null() {
        // SAFETY: `pcm` was allocated by `vnab_media.dll`, `interleaved` is dropped, and `pcm` is freed once.
        unsafe { (a.free_buf)(pcm.cast()) };
    }

    let mut report = InspectReport::default();
    let mut label = String::from("FFmpeg");
    if let Some(m) = meta {
        if !m.codec.is_empty() {
            label = if m.profile.is_empty() { m.codec.to_ascii_uppercase() } else { format!("{} ({})", m.codec.to_ascii_uppercase(), m.profile) };
        }
        let mut sec = MetaSection::new("audio_header", tr!("音频编码", "Audio codec"));
        if !m.container.is_empty() {
            sec.push(tr!("封装格式", "Container"), &m.container);
        }
        if !m.codec.is_empty() {
            sec.push(tr!("编码器", "Codec"), &m.codec);
        }
        if !m.profile.is_empty() {
            sec.push("Profile", &m.profile);
        }
        sec.push(tr!("采样率", "Sample rate"), format!("{rate} Hz"));
        sec.push(tr!("声道", "Channels"), if m.layout.is_empty() { format!("{ch}") } else { format!("{ch}（{}）", m.layout) });
        if !m.sample_fmt.is_empty() {
            sec.push(tr!("采样格式", "Sample format"), &m.sample_fmt);
        }
        if m.bitrate > 0 {
            sec.push(tr!("码率", "Bitrate"), format!("{} kbps", m.bitrate / 1000));
        }
        sec.push(tr!("总帧数", "Total frames"), frames_u.to_string());
        report.push_section(sec);

        if !m.tags.is_empty() {
            let mut tsec = MetaSection::new("tags", tr!("音频标签", "Audio tags"));
            for (k, v) in m.tags {
                tsec.push(k, v);
            }
            report.push_section(tsec);
        }
    }
    Ok((Audio { rate: rate as u32, channels, loop_range: None }, label, report))
}
