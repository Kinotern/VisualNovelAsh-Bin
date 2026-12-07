//! `lib/vnab_media.dll`：独立封装 FFmpeg 静态解码、探测与纯 LGPL 音视频转码函数表，
//! 使 `vnab.exe` 与全部引擎插件共享同一份动态库。

use std::ffi::{c_char, c_int, c_void};

#[repr(C)]
pub struct MediaStream {
    _private: [u8; 0],
}

pub type ReadFn = unsafe extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int;
pub type WriteFn = unsafe extern "C" fn(*mut c_void, *const u8, c_int) -> c_int;
pub type SeekFn = unsafe extern "C" fn(*mut c_void, i64, c_int) -> i64;
/// 进度与取消回调：返回非 0 立即中止转码。
pub type ProgressFn = unsafe extern "C" fn(*mut c_void, f64, f64) -> c_int;

/// 媒体 DLL 接口版本号；导出表变动时递增。
pub const MEDIA_ABI: u32 = 4;

unsafe extern "C" {
    fn vm_open(
        user: *mut c_void, read: ReadFn, seek: SeekFn, out_rate: c_int, out_channels: c_int, audio_stream: c_int, strict: c_int, err: *mut c_char,
        err_len: c_int,
    ) -> *mut MediaStream;
    fn vm_info(v: *mut MediaStream, w: *mut c_int, h: *mut c_int, fps: *mut f64, duration: *mut f64, has_audio: *mut c_int);
    fn vm_probe_meta(v: *mut MediaStream, out_json: *mut *mut c_char, out_len: *mut c_int) -> c_int;
    fn vm_free_buf(p: *mut c_void);
    fn vm_decode_audio_mem(
        data: *const u8, len: c_int, key: u64, subkey: u32, out_rate: *mut c_int, out_channels: *mut c_int, out_pcm: *mut *mut f32, out_frames: *mut c_int,
        out_meta_json: *mut *mut c_char, out_meta_len: *mut c_int, err: *mut c_char, err_len: c_int,
    ) -> c_int;
    fn vm_audio_error(v: *mut MediaStream) -> *const c_char;
    fn vm_bad(v: *mut MediaStream) -> i64;
    fn vm_next(v: *mut MediaStream, pts: *mut f64) -> c_int;
    fn vm_video_rgba(v: *mut MediaStream, w: *mut c_int, h: *mut c_int) -> *const u8;
    fn vm_audio(v: *mut MediaStream, frames: *mut c_int) -> *const f32;
    fn vm_seek(v: *mut MediaStream, seconds: f64) -> c_int;
    fn vm_seek_bytes(v: *mut MediaStream, pos: i64) -> c_int;
    fn vm_close(v: *mut MediaStream);
    fn vm_encode_audio(
        pcm: *const f32, frames: c_int, sample_rate: c_int, channels: c_int, format: *const c_char, out_user: *mut c_void, out_write: WriteFn,
        out_seek: SeekFn, prog_user: *mut c_void, progress: Option<ProgressFn>, err: *mut c_char, err_len: c_int,
    ) -> c_int;
    fn vm_transcode_video(
        in_user: *mut c_void, in_read: ReadFn, in_seek: SeekFn, audio_stream: c_int, fps_hint: f64, ext_pcm: *const f32, ext_frames: c_int, ext_rate: c_int,
        ext_channels: c_int, ext_loop: c_int, format: *const c_char, out_user: *mut c_void, out_write: WriteFn, out_seek: SeekFn, prog_user: *mut c_void,
        progress: Option<ProgressFn>, err: *mut c_char, err_len: c_int,
    ) -> c_int;
}

/// 导出给 `vnab-media` 动态加载的 C 函数表。
#[repr(C)]
pub struct MediaApi {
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

static API: MediaApi = MediaApi {
    size: size_of::<MediaApi>() as u32,
    abi: MEDIA_ABI,
    open: vm_open,
    info: vm_info,
    probe_meta: vm_probe_meta,
    free_buf: vm_free_buf,
    decode_audio_mem: vm_decode_audio_mem,
    audio_error: vm_audio_error,
    bad: vm_bad,
    next: vm_next,
    video_rgba: vm_video_rgba,
    audio: vm_audio,
    seek: vm_seek,
    seek_bytes: vm_seek_bytes,
    close: vm_close,
    encode_audio: vm_encode_audio,
    transcode_video: vm_transcode_video,
};

/// DLL 入口点：返回只读 C 函数表指针。
#[unsafe(no_mangle)]
pub extern "C" fn vnab_media_api() -> *const MediaApi {
    &API
}
