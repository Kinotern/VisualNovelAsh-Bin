//! 影片：FFmpeg 解码（静态链接，见 build.rs 与 `shim.c`），边读边解，不整份读进内存。
//!
//! 解码器有两种用法：[`Decoder::open`] / [`Decoder::open_any`] 是严格的（解出来存文件、核对用）——坏包、有缺损的帧、
//! 解不了的音轨、跳转失败都是错误；[`Decoder::open_playback`] 是播放用的——坏包跳过并计数（[`Decoder::bad`]），
//! 音轨解不了时只放画面并留下原因（[`Decoder::audio_error`]），这些都要显示给用户。
//!
//! 播放器：一个后台线程解码，画面帧放进小队列、声音放进环形缓冲；音频输出（cpal）按自己播到哪里推进“媒体时钟”，
//! 界面每帧取出时间已到的那一帧画面。没有声音（或没有输出设备）时按墙上时钟走。

use std::collections::VecDeque;
use std::ffi::{c_char, c_int, c_void};
use std::io::{Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::dll::{MediaApi, MediaStream};

mod es;
pub use es::EsIndex;

/// 影片数据源：可读、可定位。
pub trait Stream: Read + Seek + Send {}
impl<T: Read + Seek + Send> Stream for T {}

const AVSEEK_SIZE: c_int = 0x10000;

/// 回调用的数据源和它最近一次读写出的错（FFmpeg 只拿到一个错误码，原因在这里）。
struct Source {
    stream: Box<dyn Stream>,
    error: Option<std::io::Error>,
}

unsafe extern "C" fn read_cb(user: *mut c_void, buf: *mut u8, size: c_int) -> c_int {
    if size <= 0 || buf.is_null() {
        return 0;
    }
    // SAFETY：user 是 Decoder 里 Box<Source> 的地址，解码器活着时一直有效；buf 非空、长 size。
    let (src, buf) = unsafe { (&mut *user.cast::<Source>(), std::slice::from_raw_parts_mut(buf, size as usize)) };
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

unsafe extern "C" fn seek_cb(user: *mut c_void, offset: i64, whence: c_int) -> i64 {
    // SAFETY：同 read_cb。
    let src = unsafe { &mut *user.cast::<Source>() };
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

/// 影片的基本与详细探测信息。`fps`、`seconds` 是 0：文件里没写（不用 FFmpeg 按码率估的值）。
#[derive(Clone, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub seconds: f64,
    /// 容器里有没有音轨（解不了的也算）。
    pub has_audio: bool,
    /// FFmpeg / MPEG ES 完整容器、流、章节与标签探测详情。
    pub detail: Option<vnab_core::media::VideoProbe>,
}

/// 解出来的东西。
pub enum Item {
    Video {
        pts: f64,
        width: u32,
        height: u32,
        rgba: Vec<u8>,
    },
    /// 交错的 f32 样本（声道数、采样率 = 打开时指定的）。
    Audio {
        pts: f64,
        samples: Vec<f32>,
    },
}

/// FFmpeg 解码器（通过 `lib/vnab_media.dll` 动态调用）。
pub struct Decoder {
    api: &'static MediaApi,
    raw: *mut MediaStream,
    // 回调用的数据源；地址要稳定，所以放在 Box 里。
    src: Box<Source>,
    pub info: Info,
    channels: usize,
    /// 视频基本流：索引和下一帧是第几帧（时间按帧号算，不用 FFmpeg 估的）。
    index: Option<(Arc<EsIndex>, u64)>,
}

// SAFETY：解码器只在一个线程里用（移进解码线程后不再共享）。
unsafe impl Send for Decoder {}

impl Decoder {
    /// 严格地打开影片（必须有画面）；声音重采样成 `rate` Hz、`channels` 声道。
    pub fn open(src: Box<dyn Stream>, rate: u32, channels: u16) -> Result<Self> {
        let d = Self::open_any(src, rate, channels)?;
        ensure!(d.info.width > 0, "{}", tr!("FFmpeg 无法打开这个影片：没有画面", "FFmpeg cannot open this video: no video stream"));
        Ok(d)
    }

    /// 同上，只有声音的也行（画面大小是 0）。
    pub fn open_any(src: Box<dyn Stream>, rate: u32, channels: u16) -> Result<Self> {
        Self::open_with(src, rate, channels, None, true)
    }

    /// 播放用：坏包跳过（[`Self::bad`]），音轨解不了时只放画面（[`Self::audio_error`]）。
    pub fn open_playback(src: Box<dyn Stream>, rate: u32, channels: u16) -> Result<Self> {
        Self::open_playback_track(src, rate, channels, None)
    }

    /// 播放用（可指定 FFmpeg 音轨索引；`None` = 自动选最佳音轨）。
    pub fn open_playback_track(src: Box<dyn Stream>, rate: u32, channels: u16, audio_stream: Option<usize>) -> Result<Self> {
        let d = Self::open_with(src, rate, channels, audio_stream, false)?;
        ensure!(d.info.width > 0, "{}", tr!("FFmpeg 无法打开这个影片：没有画面", "FFmpeg cannot open this video: no video stream"));
        Ok(d)
    }

    fn open_with(mut stream: Box<dyn Stream>, rate: u32, channels: u16, audio_stream: Option<usize>, strict: bool) -> Result<Self> {
        ensure!(rate > 0 && channels > 0, "{}", trf!("输出格式无效：{rate} Hz、{channels} 声道", "Invalid output format: {rate} Hz, {channels} channels"));
        let api = crate::dll::api()?;
        // 视频基本流（开头是序列头）：先扫出索引（见 [`EsIndex`]），再回到开头交给 FFmpeg。
        let mut head = [0u8; 4];
        let es = match stream.read_exact(&mut head) {
            Ok(()) => EsIndex::applies(&head),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => false,
            Err(e) => return Err(anyhow::Error::new(e).context(tr!("无法读取视频", "Cannot read the video"))),
        };
        stream.seek(SeekFrom::Start(0))?;
        let index = if es { Some(Arc::new(EsIndex::scan_seekable_cached(&mut stream)?)) } else { None };
        stream.seek(SeekFrom::Start(0))?;
        let mut src = Box::new(Source { stream, error: None });
        let mut err = [0 as c_char; 256];
        let user = (&raw mut *src).cast::<c_void>();
        let (r, c) = (c_int::try_from(rate)?, c_int::from(channels));
        let aidx = audio_stream.and_then(|i| c_int::try_from(i).ok()).unwrap_or(-1);
        // SAFETY：回调与 user 指针在 Decoder 存活期间有效；err 缓冲区长度如实传入。
        let raw = unsafe { (api.open)(user, read_cb, seek_cb, r, c, aidx, c_int::from(strict), err.as_mut_ptr(), err.len() as c_int) };
        if raw.is_null() {
            // SAFETY：C 侧写入的是以 NUL 结尾的字符串（缓冲区清零过）。
            let mut msg = unsafe { std::ffi::CStr::from_ptr(err.as_ptr()) }.to_string_lossy().into_owned();
            if let Some(e) = &src.error {
                msg = format!("{msg}（{e}）");
            }
            bail!("{}", trf!("FFmpeg 无法打开这个影片：{msg}", "FFmpeg cannot open this video: {msg}"));
        }
        let (mut w, mut h, mut fps, mut dur, mut audio) = (0, 0, 0.0, 0.0, 0);
        // SAFETY：raw 刚打开成功。
        unsafe { (api.info)(raw, &mut w, &mut h, &mut fps, &mut dur, &mut audio) };
        let mut detail = crate::dll::probe_meta(raw);
        let mut info = Info { width: w.max(0) as u32, height: h.max(0) as u32, fps, seconds: dur, has_audio: audio != 0, detail: None };
        if let Some(i) = &index {
            info.fps = i.fps;
            info.seconds = i.seconds();
            let extra = i.extra_fields();
            if let Some(d) = &mut detail {
                if d.nb_frames == 0 {
                    d.nb_frames = i.frames;
                }
                d.extra.extend(extra);
            }
        }
        info.detail = detail;
        Ok(Self { api, raw, src, info, channels: usize::from(channels), index: index.map(|i| (i, 0)) })
    }

    /// 播放用法里音轨解不了的原因（解码器不支持、参数读不出来……）；None = 没有这回事。
    #[must_use]
    pub fn audio_error(&self) -> Option<String> {
        // SAFETY：raw 有效；返回的是解码器里以 NUL 结尾的缓冲区。
        let s = unsafe { std::ffi::CStr::from_ptr((self.api.audio_error)(self.raw)) }.to_string_lossy().into_owned();
        (!s.is_empty()).then_some(s)
    }

    /// 播放用法里到现在跳过的坏包、有缺损的帧。
    #[must_use]
    pub fn bad(&self) -> u64 {
        // SAFETY：raw 有效。
        u64::try_from(unsafe { (self.api.bad)(self.raw) }).unwrap_or(0)
    }

    /// FFmpeg 的错误码 → 错误（读写出错时带上原因）。
    fn failed(&mut self, what: &str, code: c_int) -> anyhow::Error {
        let io = self.src.error.take().map(|e| format!("：{e}")).unwrap_or_default();
        anyhow::anyhow!("{}", trf!("{what}出错（FFmpeg {code}）{io}", "{what} failed (FFmpeg {code}){io}"))
    }

    /// 下一个画面帧或声音段；结束返回 None。
    pub fn next_item(&mut self) -> Result<Option<Item>> {
        let mut pts = 0.0;
        // SAFETY：raw 有效。
        let r = unsafe { (self.api.next)(self.raw, &mut pts) };
        match r {
            0 => Ok(None),
            1 => {
                let (mut w, mut h) = (0, 0);
                // SAFETY：raw 有效；返回的指针在下一次调用 vm_next 之前有效，这里立即复制出来。
                let p = unsafe { (self.api.video_rgba)(self.raw, &mut w, &mut h) };
                let (w, h) = (u32::try_from(w)?, u32::try_from(h)?);
                let n = usize::try_from(w)
                    .ok()
                    .and_then(|w| usize::try_from(h).ok().and_then(|h| w.checked_mul(h)))
                    .and_then(|px| px.checked_mul(4))
                    .with_context(|| trf!("画面尺寸溢出：{w}×{h}", "Video frame size overflows: {w}×{h}"))?;
                match &mut self.index {
                    Some((i, frame)) => {
                        pts = *frame as f64 / i.fps;
                        *frame += 1;
                    }
                    None => ensure!(
                        pts.is_finite(),
                        "{}",
                        tr!("这一帧画面没有时间戳，容器也没写帧率", "This picture has no timestamp and the container gives no frame rate")
                    ),
                }
                ensure!(n == 0 || !p.is_null(), "{}", tr!("FFmpeg 返回了空的画面缓冲", "FFmpeg returned a null video buffer"));
                // SAFETY：n > 0 时 p 非空且指向 w×h×4 字节；n == 0 时不调用 from_raw_parts。
                let rgba = if n == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() };
                Ok(Some(Item::Video { pts, width: w, height: h, rgba }))
            }
            2 => {
                let mut frames = 0;
                // SAFETY：同上。
                let p = unsafe { (self.api.audio)(self.raw, &mut frames) };
                let n = usize::try_from(frames)?
                    .checked_mul(self.channels)
                    .with_context(|| trf!("音频样本数溢出：{frames}×{}", "Audio sample count overflows: {frames}×{}", self.channels))?;
                ensure!(pts.is_finite(), "{}", tr!("这一段声音没有时间戳", "This audio has no timestamp"));
                ensure!(n == 0 || !p.is_null(), "{}", tr!("FFmpeg 返回了空的音频缓冲", "FFmpeg returned a null audio buffer"));
                // SAFETY：n > 0 时 p 非空且指向 frames×声道数 个样本（n 是 0 时不读）。
                let samples = if n == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(p, n) }.to_vec() };
                Ok(Some(Item::Audio { pts, samples }))
            }
            e => Err(self.failed(tr!("影片解码", "Video decoding"), e)),
        }
    }

    /// 跳到 `seconds` 秒之前最近的关键帧（基本流：之前最近的序列头 / 图组头）。
    pub fn seek(&mut self, seconds: f64) -> Result<()> {
        let r = match &self.index {
            Some((i, _)) => {
                let (pos, _) = i.point(seconds);
                // SAFETY：raw 有效。
                unsafe { (self.api.seek_bytes)(self.raw, i64::try_from(pos)?) }
            }
            // SAFETY：raw 有效。
            None => unsafe { (self.api.seek)(self.raw, seconds.max(0.0)) },
        };
        if r < 0 {
            return Err(self.failed(&trf!("跳到 {seconds:.2} 秒", "Seeking to {seconds:.2} s"), r));
        }
        if let Some((i, frame)) = &mut self.index {
            *frame = i.point(seconds).1;
        }
        Ok(())
    }

    /// 视频基本流的索引（不是基本流时是 None）。
    #[must_use]
    pub fn es_index(&self) -> Option<&EsIndex> {
        self.index.as_ref().map(|(i, _)| i.as_ref())
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY：raw 由 open 得到，只释放一次。
        unsafe { (self.api.close)(self.raw) };
    }
}

/// 一帧画面。
pub struct Picture {
    pub pts: f64,
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// 本帧是否为无缝循环回绕到片头后的第一帧。
    pub wrap: bool,
}

/// 声音缓冲：(这段第一个样本的时间, 样本) 的队列 + 队首那段已经播掉的样本数。
type AudioQueue = (VecDeque<(f64, Vec<f32>)>, usize);

/// 解码线程和播放端共享的状态。
#[derive(Default)]
struct Shared {
    pictures: Mutex<VecDeque<Picture>>,
    audio: Mutex<AudioQueue>,
    /// 媒体时钟（秒，f64 位模式）。
    clock: AtomicU64,
    playing: AtomicBool,
    /// 无声影片无缝循环开关（解码线程到尾时提前回绕，消除播完停顿）。
    looping: AtomicBool,
    /// 解码到头了。
    eof: AtomicBool,
    stop: AtomicBool,
    /// 跳转代数：每次 `seek()` 递增，解码线程丢弃旧代数的帧 / 音频 / EOF。
    seek_gen: AtomicU64,
    /// Generation whose startup audio/video buffers are ready.
    buffered_gen: AtomicU64,
    /// Samples before this wall-clock recovery point were replaced by silence.
    audio_floor: AtomicU64,
    /// 跳转请求（秒，f64 位模式；NaN = 没有）。
    seek: AtomicU64,
    error: Mutex<Option<String>>,
    /// 音频输出流回调上报的首个错误（供界面展示，不写 stderr）。
    audio_error: Mutex<Option<String>>,
    /// 解码线程跳过的坏包、有缺损的帧。
    bad: AtomicU64,
    /// 音量（0.0..=1.0，f32 位模式）。
    volume: AtomicU32,
    /// 播放倍速（f64 位模式；默认 1.0）。
    speed: AtomicU64,
}

impl Shared {
    fn clock(&self) -> f64 {
        f64::from_bits(self.clock.load(Ordering::Acquire))
    }

    fn set_clock(&self, t: f64) {
        self.clock.store(t.to_bits(), Ordering::Release);
    }

    /// 正常播放的时钟不能被容器中重叠/晚到的音频时间戳拉回；seek 单独使用 set_clock。
    fn advance_clock(&self, t: f64) {
        if t.is_finite() && t >= 0.0 {
            self.clock.fetch_max(t.to_bits(), Ordering::AcqRel);
        }
    }
}

/// 画面队列、声音缓冲的上限：够平滑播放，又不会占太多内存（1280×720 一帧 3.5 MB）。
/// 文件里声音和画面交错存放，声音可能落后画面好几帧：声音还不够时画面队列可以多放一些（到 HARD 为止），
/// 否则画面队列满了解码线程停下、声音又没有新的，时钟就停住了。
const MAX_PICTURES: usize = 16;
const MAX_PICTURE_BYTES: u64 = 384 << 20;
const MAX_PICTURE_COUNT: usize = 112;
const MIN_AUDIO_SECONDS: f64 = 0.3;
const START_AUDIO_SECONDS: f64 = 0.15;
const MIN_AUDIO_AHEAD_SECONDS: f64 = 0.5;
const MAX_AUDIO_SECONDS: f64 = 1.5;
const HARD_MAX_AUDIO_SECONDS: f64 = 10.0;

/// 播放器：解码线程 + 声音输出 + 媒体时钟。
pub struct Player {
    pub info: Info,
    shared: Arc<Shared>,
    _audio: Option<cpal::Stream>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// 没有声音时按墙上时钟推进：上次推进的时刻。
    wall: Instant,
    /// 当前显示的画面（换帧时返回新的）。
    shown_pts: f64,
    /// 当前播放周期内因追赶时钟而跳过的中间帧数。
    cycle_dropped: u64,
    /// 上一个无缝循环周期完成时的跳帧计数（供上层判断是否已无损收齐整圈帧）。
    last_cycle_dropped: u64,
    /// 声音放不出来的原因（音轨解不了、没有输出设备……）：给界面显示。
    audio_notes: Vec<String>,
}

impl Player {
    pub fn open(src: Box<dyn Stream>) -> Result<Self> {
        Self::open_track(src, None)
    }

    pub fn open_track(src: Box<dyn Stream>, audio_stream: Option<usize>) -> Result<Self> {
        // 先找声音输出设备（决定重采样成什么格式）；没有设备就静音播放，并说明原因。
        let mut audio_notes = Vec::new();
        let device = cpal::default_host().default_output_device();
        let config = match &device {
            Some(d) => {
                d.default_output_config().map_err(|e| audio_notes.push(trf!("读取音频输出设置失败：{e}", "Cannot read the audio output config: {e}"))).ok()
            }
            None => None,
        };
        // 没有设备时声音不放，解码成什么格式都一样。
        let (rate, channels) = config.as_ref().map_or((48_000, 2), |c| (c.sample_rate(), c.channels()));
        let decoder = Decoder::open_playback_track(src, rate, channels, audio_stream)?;
        let info = decoder.info.clone();
        let audio_error = decoder.audio_error();
        if let Some(e) = &audio_error {
            audio_notes.push(trf!("音轨无法解码，仅播放画面：{e}", "The audio track cannot be decoded; playing the picture only: {e}"));
        }
        let shared = Arc::new(Shared {
            seek: AtomicU64::new(f64::NAN.to_bits()),
            buffered_gen: AtomicU64::new(u64::MAX),
            volume: AtomicU32::new(1.0f32.to_bits()),
            speed: AtomicU64::new(1.0f64.to_bits()),
            ..Default::default()
        });
        let audio = match (info.has_audio && audio_error.is_none(), device, config) {
            (true, Some(d), Some(c)) => {
                open_output(&d, &c, shared.clone(), rate).map_err(|e| audio_notes.push(trf!("无法打开音频输出：{e:#}", "Cannot open audio output: {e:#}"))).ok()
            }
            (true, None, _) => {
                audio_notes.push(tr!("没有音频输出设备，静音播放", "No audio output device; playing silently").to_owned());
                None
            }
            _ => None,
        };
        let worker = shared.clone();
        let has_out = audio.is_some();
        let thread = std::thread::Builder::new()
            .name("video".into())
            .spawn(move || decode_loop(decoder, &worker, has_out, rate, usize::from(channels)))
            .context(tr!("启动解码线程失败", "Failed to start the decoder thread"))?;
        Ok(Self {
            info,
            shared,
            _audio: audio,
            thread: Some(thread),
            wall: Instant::now(),
            shown_pts: f64::NAN,
            cycle_dropped: 0,
            last_cycle_dropped: 0,
            audio_notes,
        })
    }

    /// 播放有缺损的地方：音频输出错误、音轨解码错误、跳过的坏包数（界面要显示，不能当成正常）。
    #[must_use]
    pub fn notes(&self) -> Vec<String> {
        let mut out = self.audio_notes.clone();
        if let Some(e) = self.shared.audio_error.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            out.push(e);
        }
        let bad = self.shared.bad.load(Ordering::Relaxed);
        if bad > 0 {
            out.push(trf!("跳过了 {bad} 个坏包 / 有缺损的帧", "Skipped {bad} damaged packets / frames"));
        }
        out
    }

    pub fn playing(&self) -> bool {
        self.shared.playing.load(Ordering::Acquire)
    }

    /// 开启或关闭解码线程侧无缝循环（无声影片到尾前自动预回绕，避免循环接缝卡顿）。
    pub fn set_looping(&self, on: bool) {
        self.shared.looping.store(on, Ordering::Release);
    }

    /// 上一个无缝循环周期完成时的跳帧数（0 表示上一圈每一帧都完整交付）。
    #[must_use]
    pub fn last_cycle_dropped(&self) -> u64 {
        self.last_cycle_dropped
    }

    pub fn set_playing(&mut self, on: bool) {
        if on && self.finished() {
            self.seek(0.0);
        }
        self.wall = Instant::now();
        self.shared.playing.store(on, Ordering::Release);
    }

    /// 当前播放位置（秒）。
    pub fn seconds(&self) -> f64 {
        self.shared.clock()
    }

    pub fn seek(&mut self, seconds: f64) {
        if !seconds.is_finite() {
            return;
        }
        let t = if self.info.seconds > 0.0 { seconds.clamp(0.0, self.info.seconds) } else { seconds.max(0.0) };
        self.shared.seek.store(t.to_bits(), Ordering::Release);
        self.shared.seek_gen.fetch_add(1, Ordering::AcqRel);
        {
            let mut pics = self.shared.pictures.lock().unwrap_or_else(PoisonError::into_inner);
            pics.clear();
            self.shared.eof.store(false, Ordering::Release);
        }
        {
            let mut audio = self.shared.audio.lock().unwrap_or_else(PoisonError::into_inner);
            *audio = (VecDeque::new(), 0);
            self.shared.set_clock(t);
            self.shared.audio_floor.store(t.to_bits(), Ordering::Release);
        }
        self.shown_pts = f64::NAN;
        self.cycle_dropped = 0;
        self.last_cycle_dropped = 0;
        self.wall = Instant::now();
    }

    pub fn set_volume(&self, v: f32) {
        self.shared.volume.store(v.clamp(0.0, 1.0).to_bits(), Ordering::Release);
    }

    #[must_use]
    pub fn volume(&self) -> f32 {
        f32::from_bits(self.shared.volume.load(Ordering::Acquire))
    }

    pub fn set_speed(&self, s: f64) {
        self.shared.speed.store(s.clamp(0.25, 4.0).to_bits(), Ordering::Release);
    }

    #[must_use]
    pub fn speed(&self) -> f64 {
        let s = f64::from_bits(self.shared.speed.load(Ordering::Acquire));
        if s.is_finite() && s > 0.0 { s } else { 1.0 }
    }

    /// 暂停态前进一帧（直接从已解码画面队列取出下一帧并更新时钟）。
    pub fn step_forward(&mut self) -> Option<Picture> {
        self.set_playing(false);
        let pic = self.shared.pictures.lock().unwrap_or_else(PoisonError::into_inner).pop_front()?;
        self.shown_pts = pic.pts;
        self.shared.set_clock(pic.pts);
        Some(pic)
    }

    pub fn error(&self) -> Option<String> {
        self.shared.error.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn finished(&self) -> bool {
        self.shared.eof.load(Ordering::Acquire) && self.shared.pictures.lock().unwrap_or_else(PoisonError::into_inner).is_empty()
    }

    /// 每帧调用：推进时钟（没有声音时），返回该换上的新画面（没有新画面返回 None）。
    pub fn tick(&mut self) -> Option<Picture> {
        let mut all = self.tick_all();
        if all.len() > 1 {
            self.cycle_dropped += (all.len() - 1) as u64;
        }
        all.pop()
    }

    /// 推进时钟并按时间顺序返回本轮全部到期帧（供短循环影片缓存完整收齐整圈帧，不因偶发抖动漏帧）。
    pub fn tick_all(&mut self) -> Vec<Picture> {
        let now = Instant::now();
        // ASF/WMV 的音频包可能晚于画面包；短暂断供时也按墙上时钟推进，避免画面周期性停住。
        let audio_empty = self.shared.audio.lock().unwrap_or_else(PoisonError::into_inner).0.is_empty();
        let ready = self.shared.buffered_gen.load(Ordering::Acquire) == self.shared.seek_gen.load(Ordering::Acquire);
        if self.playing() && ready && (self._audio.is_none() || audio_empty || (self.speed() - 1.0).abs() > 1e-3) {
            let dt = now.duration_since(self.wall).as_secs_f64();
            self.shared.advance_clock(self.shared.clock() + dt * self.speed());
            if self._audio.is_some() && audio_empty && (self.speed() - 1.0).abs() <= 1e-3 {
                self.shared.audio_floor.fetch_max(self.shared.clock().to_bits(), Ordering::AcqRel);
            }
        }
        self.wall = now;

        let mut clock = self.shared.clock();
        let mut q = self.shared.pictures.lock().unwrap_or_else(PoisonError::into_inner);
        let mut out: Vec<Picture> = Vec::new();
        let frame_dur = if self.info.fps.is_finite() && self.info.fps > 0.0 { (1.0 / self.info.fps).clamp(1e-3, 0.25) } else { 1.0 / 30.0 };
        while let Some(p) = q.front() {
            if p.wrap {
                let last_pts = out.last().map_or(self.shown_pts, |f| f.pts);
                let wrap_at = if last_pts.is_finite() { last_pts + frame_dur } else { 0.0 };
                if clock + 0.002 >= wrap_at || (out.is_empty() && self.shown_pts.is_nan()) {
                    let over = (clock - wrap_at).max(0.0);
                    if let Some(wf) = q.pop_front() {
                        clock = wf.pts + over;
                        self.shared.set_clock(clock);
                        self.last_cycle_dropped = self.cycle_dropped;
                        self.cycle_dropped = 0;
                        out.push(wf);
                    }
                    break;
                }
                break;
            }
            if p.pts <= clock + 0.005 || (out.is_empty() && self.shown_pts.is_nan()) {
                if let Some(f) = q.pop_front() {
                    out.push(f);
                }
                if self.shown_pts.is_nan() {
                    break;
                }
            } else {
                break;
            }
        }
        drop(q);
        if let Some(p) = out.last() {
            self.shown_pts = p.pts;
        }
        // 放完了：停在最后一帧。
        if self.playing() && self.finished() {
            let audio_empty = self.shared.audio.lock().unwrap_or_else(PoisonError::into_inner).0.is_empty();
            if audio_empty {
                self.shared.playing.store(false, Ordering::Release);
            }
        }
        out
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.shared.playing.store(false, Ordering::Release);
        self.shared.stop.store(true, Ordering::Release);
        drop(self._audio.take());
        // 分离解码线程，避免切换影片时因等待 FFmpeg/IO 阻塞 UI 线程。
        drop(self.thread.take());
    }
}

fn decode_loop(mut dec: Decoder, s: &Shared, has_out: bool, rate: u32, channels: usize) {
    let lock = |m: &Mutex<VecDeque<Picture>>| m.lock().unwrap_or_else(PoisonError::into_inner).len();
    let frame_bytes = u64::from(dec.info.width.max(1)).saturating_mul(u64::from(dec.info.height.max(1))).saturating_mul(4);
    let hard_pictures = (MAX_PICTURE_BYTES / frame_bytes).clamp(MAX_PICTURES as u64, MAX_PICTURE_COUNT as u64) as usize;
    // 跳转后丢掉目标时间之前的画面 / 声音（关键帧到目标之间的那段）。
    let mut skip_before = 0.0f64;
    let mut handled_gen = 0u64;
    let mut frames_in_cycle = 0u64;
    let mut next_is_wrap = false;
    loop {
        if s.stop.load(Ordering::Acquire) {
            return;
        }
        let latest_gen = s.seek_gen.load(Ordering::Acquire);
        if latest_gen != handled_gen {
            let want = f64::from_bits(s.seek.load(Ordering::Acquire));
            handled_gen = latest_gen;
            if !want.is_nan() {
                if let Err(e) = dec.seek(want) {
                    *s.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("{e:#}"));
                    let _pics = s.pictures.lock().unwrap_or_else(PoisonError::into_inner);
                    if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                        s.eof.store(true, Ordering::Release);
                    }
                    continue;
                }
                {
                    let mut pics = s.pictures.lock().unwrap_or_else(PoisonError::into_inner);
                    if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                        pics.clear();
                        s.eof.store(false, Ordering::Release);
                    }
                }
                {
                    let mut audio = s.audio.lock().unwrap_or_else(PoisonError::into_inner);
                    if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                        *audio = (VecDeque::new(), 0);
                    }
                }
                *s.error.lock().unwrap_or_else(PoisonError::into_inner) = None;
                skip_before = want;
                frames_in_cycle = 0;
                next_is_wrap = false;
            }
            continue;
        }
        let (audio_secs, audio_end) = {
            let a = s.audio.lock().unwrap_or_else(PoisonError::into_inner);
            let samples: usize = a.0.iter().map(|(_, v)| v.len()).sum();
            let used = a.1.min(samples);
            let secs = (samples - used) as f64 / (f64::from(rate) * channels.max(1) as f64);
            let end = a.0.back().map(|(pts, v)| pts + v.len() as f64 / (f64::from(rate) * channels.max(1) as f64));
            (secs, end)
        };
        let pictures = lock(&s.pictures);
        let eof = s.eof.load(Ordering::Acquire);
        if (pictures >= 2 || eof) && (!has_out || audio_secs >= START_AUDIO_SECONDS || eof) {
            s.buffered_gen.store(handled_gen, Ordering::Release);
        }
        // 队列里“有 0.3 秒声音”不代表这段声音还在播放时钟之后；WMV 的画面包可领先音频数秒。
        let audio_ahead = audio_end.map_or(0.0, |end| end - s.clock());
        let audio_ok = !has_out || (audio_secs >= MIN_AUDIO_SECONDS && audio_ahead >= MIN_AUDIO_AHEAD_SECONDS) || eof;
        let audio_full =
            has_out && ((pictures > 0 && audio_secs >= MAX_AUDIO_SECONDS && audio_ahead >= MIN_AUDIO_AHEAD_SECONDS) || audio_secs >= HARD_MAX_AUDIO_SECONDS);
        let full = (pictures >= MAX_PICTURES && audio_ok) || pictures >= hard_pictures || audio_full;
        if full || eof {
            std::thread::sleep(Duration::from_millis(2));
            continue;
        }
        let item = dec.next_item();
        if s.stop.load(Ordering::Acquire) {
            return;
        }
        s.bad.store(dec.bad(), Ordering::Relaxed);
        if s.seek_gen.load(Ordering::Acquire) != handled_gen {
            continue;
        }
        match item {
            Ok(Some(Item::Video { pts, width, height, rgba })) => {
                if pts + 0.02 >= skip_before {
                    let mut pics = s.pictures.lock().unwrap_or_else(PoisonError::into_inner);
                    if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                        pics.push_back(Picture { pts, width, height, rgba, wrap: next_is_wrap });
                        next_is_wrap = false;
                        frames_in_cycle += 1;
                    }
                }
            }
            Ok(Some(Item::Audio { pts, mut samples })) => {
                if has_out && !samples.is_empty() {
                    let mut pts = pts;
                    // 跳转点之前的样本剪掉，声音从目标时间开始。
                    if pts < skip_before {
                        let cut = (((skip_before - pts) * f64::from(rate)) as usize * channels).min(samples.len());
                        samples.drain(..cut);
                        pts = skip_before;
                    }
                    if !samples.is_empty() {
                        let mut audio = s.audio.lock().unwrap_or_else(PoisonError::into_inner);
                        if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                            audio.0.push_back((pts, samples));
                        }
                    }
                }
            }
            Ok(None) => {
                if !has_out
                    && s.looping.load(Ordering::Acquire)
                    && frames_in_cycle > 0
                    && s.seek_gen.load(Ordering::Acquire) == handled_gen
                    && dec.seek(0.0).is_ok()
                {
                    skip_before = 0.0;
                    frames_in_cycle = 0;
                    next_is_wrap = true;
                    continue;
                }
                let _pics = s.pictures.lock().unwrap_or_else(PoisonError::into_inner);
                if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                    s.eof.store(true, Ordering::Release);
                }
            }
            Err(e) => {
                *s.error.lock().unwrap_or_else(PoisonError::into_inner) = Some(format!("{e:#}"));
                let _pics = s.pictures.lock().unwrap_or_else(PoisonError::into_inner);
                if s.seek_gen.load(Ordering::Acquire) == handled_gen {
                    s.eof.store(true, Ordering::Release);
                }
            }
        }
    }
}

/// 打开声音输出：回调从共享缓冲里取样本，按取到的位置推进媒体时钟。
fn open_output(device: &cpal::Device, config: &cpal::SupportedStreamConfig, shared: Arc<Shared>, rate: u32) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels());
    let err_shared = shared.clone();
    let err = move |e| {
        let mut g = err_shared.audio_error.lock().unwrap_or_else(PoisonError::into_inner);
        if g.is_none() {
            *g = Some(trf!("音频输出出错：{e}", "Audio output error: {e}"));
        }
    };
    let stream = match config.sample_format() {
        cpal::SampleFormat::F32 => device.build_output_stream::<f32, _, _>(config.config(), move |out, _| pull(out, &shared, rate, channels, |x| x), err, None),
        cpal::SampleFormat::I16 => device.build_output_stream::<i16, _, _>(
            config.config(),
            move |out, _| pull(out, &shared, rate, channels, |x| (x.clamp(-1.0, 1.0) * 32767.0) as i16),
            err,
            None,
        ),
        other => bail!(trf!("不支持的输出采样格式 {other:?}", "Unsupported output sample format {other:?}")),
    }
    .context(tr!("打开音频输出失败", "Failed to open the audio output"))?;
    stream.play().context(tr!("启动音频输出失败", "Failed to start the audio output"))?;
    Ok(stream)
}

fn pull<T: Copy + Default>(out: &mut [T], s: &Shared, rate: u32, channels: usize, conv: impl Fn(f32) -> T) {
    let speed = f64::from_bits(s.speed.load(Ordering::Acquire));
    if !s.playing.load(Ordering::Acquire) || (speed - 1.0).abs() > 1e-3 || s.buffered_gen.load(Ordering::Acquire) != s.seek_gen.load(Ordering::Acquire) {
        out.fill(T::default());
        return;
    }
    let vol = f32::from_bits(s.volume.load(Ordering::Acquire)).clamp(0.0, 1.0);
    let mut a = s.audio.lock().unwrap_or_else(PoisonError::into_inner);
    if s.buffered_gen.load(Ordering::Acquire) != s.seek_gen.load(Ordering::Acquire) {
        out.fill(T::default());
        return;
    }
    let mut written = 0;
    while written < out.len() {
        let mut used = a.1;
        let Some((pts, chunk)) = a.0.front() else { break };
        // After a decoder underrun the wall clock may have moved ahead. Resume
        // from current audio rather than replaying a growing backlog of old PCM.
        let floor = f64::from_bits(s.audio_floor.load(Ordering::Acquire));
        let stale_frames = ((floor - *pts) * f64::from(rate)).floor().max(0.0) as usize;
        used = used.max(stale_frames.saturating_mul(channels.max(1)).min(chunk.len()));
        if used == chunk.len() {
            a.0.pop_front();
            a.1 = 0;
            continue;
        }
        let n = (chunk.len() - used).min(out.len() - written);
        for (o, &x) in out[written..written + n].iter_mut().zip(&chunk[used..used + n]) {
            *o = conv(x * vol);
        }
        written += n;
        let pos = used + n;
        // 时钟 = 这段的起点 + 已播样本。
        s.advance_clock(pts + (pos / channels.max(1)) as f64 / f64::from(rate));
        if pos >= chunk.len() {
            a.0.pop_front();
            a.1 = 0;
        } else {
            a.1 = pos;
        }
    }
    drop(a);
    out[written..].fill(T::default());
}

/// 文件中的一段字节区间，封装为独立可寻址流。
struct Range {
    file: std::fs::File,
    start: u64,
    len: u64,
    pos: u64,
    file_pos: Option<u64>,
}

impl Read for Range {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let n = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        if n == 0 {
            return Ok(0);
        }
        let want = self.start.checked_add(self.pos).ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "range offset overflow"))?;
        if self.file_pos != Some(want) {
            self.file.seek(SeekFrom::Start(want))?;
        }
        self.file_pos = None;
        let got = self.file.read(&mut buf[..n])?;
        self.pos += got as u64;
        self.file_pos = want.checked_add(got as u64);
        Ok(got)
    }
}

impl Seek for Range {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let target = match to {
            SeekFrom::Start(p) => Some(p),
            SeekFrom::End(d) => self.len.checked_add_signed(d),
            SeekFrom::Current(d) => self.pos.checked_add_signed(d),
        };
        self.pos = target.ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start"))?;
        Ok(self.pos)
    }
}

/// 将浏览模型中的影片来源打开为解码器输入流。
/// 解码视频（或单帧 AVIF/HEIF 图像）的首个可用视频帧，并按需将长边等比缩放到 `max_px` 以内。
pub fn decode_first_frame(source: &vnab_core::browse::MovieSource, max_px: u32) -> Result<vnab_core::browse::Frame> {
    let stream = open_source(source)?;
    let mut dec = Decoder::open_playback(stream, 48_000, 2)?;
    let mut got: Option<(u32, u32, Vec<u8>)> = None;
    for _ in 0..256 {
        match dec.next_item()? {
            Some(Item::Video { width, height, rgba, .. }) if width > 0 && height > 0 => {
                got = Some((width, height, rgba));
                break;
            }
            Some(Item::Video { .. } | Item::Audio { .. }) => {}
            None => break,
        }
    }
    let (w, h, rgba) = got.context(tr!("影片未解出可用画面帧", "Video decoded no picture frame"))?;
    if max_px == 0 || w.max(h) <= max_px {
        return Ok(vnab_core::browse::Frame { width: w, height: h, channels: 4, pixels: rgba, delay_ms: 0 });
    }
    let scale = f64::from(max_px) / f64::from(w.max(h));
    let nw = ((f64::from(w) * scale).round() as u32).max(1);
    let nh = ((f64::from(h) * scale).round() as u32).max(1);
    let mut dst = vec![0u8; (nw as usize) * (nh as usize) * 4];
    for y in 0..nh {
        let sy0 = (u64::from(y) * u64::from(h) / u64::from(nh)) as u32;
        let sy1 = ((u64::from(y + 1) * u64::from(h)).div_ceil(u64::from(nh)) as u32).clamp(sy0 + 1, h);
        for x in 0..nw {
            let sx0 = (u64::from(x) * u64::from(w) / u64::from(nw)) as u32;
            let sx1 = ((u64::from(x + 1) * u64::from(w)).div_ceil(u64::from(nw)) as u32).clamp(sx0 + 1, w);
            let (mut r, mut g, mut b, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in sy0..sy1 {
                let row = (sy as usize) * (w as usize);
                for sx in sx0..sx1 {
                    let o = (row + sx as usize) * 4;
                    r += u64::from(rgba[o]);
                    g += u64::from(rgba[o + 1]);
                    b += u64::from(rgba[o + 2]);
                    a += u64::from(rgba[o + 3]);
                    n += 1;
                }
            }
            let n = n.max(1);
            let o = ((y as usize) * (nw as usize) + (x as usize)) * 4;
            dst[o] = (r / n) as u8;
            dst[o + 1] = (g / n) as u8;
            dst[o + 2] = (b / n) as u8;
            dst[o + 3] = (a / n) as u8;
        }
    }
    Ok(vnab_core::browse::Frame { width: nw, height: nh, channels: 4, pixels: dst, delay_ms: 0 })
}

pub fn open_source(src: &vnab_core::browse::MovieSource) -> Result<Box<dyn Stream>> {
    use vnab_core::browse::MovieSource;
    Ok(match src {
        MovieSource::File(p) => Box::new(std::fs::File::open(p).with_context(|| p.display().to_string())?),
        MovieSource::Range { path, offset, len } => {
            Box::new(Range { file: std::fs::File::open(path).with_context(|| path.display().to_string())?, start: *offset, len: *len, pos: 0, file_pos: None })
        }
        MovieSource::Bytes(b) => Box::new(SharedMemory { bytes: b.clone(), position: 0 }),
        MovieSource::Open(f) => Box::new(f()?),
        MovieSource::WithAudio { video, .. } | MovieSource::Scored { video, .. } => open_source(video)?,
    })
}

/// Each reader owns its position while sharing the immutable movie buffer.
struct SharedMemory {
    bytes: Arc<Vec<u8>>,
    position: u64,
}
impl Read for SharedMemory {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let available = usize::try_from(self.position).ok().and_then(|p| self.bytes.get(p..)).unwrap_or(&[]);
        let len = out.len().min(available.len());
        out[..len].copy_from_slice(&available[..len]);
        self.position += len as u64;
        Ok(len)
    }
}
impl Seek for SharedMemory {
    fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
        let pos = match to {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => (self.bytes.len() as u64).checked_add_signed(delta),
        }
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "seek before start or offset overflow"))?;
        self.position = pos;
        Ok(pos)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movie_memory_readers_share_storage_and_seek_independently() -> Result<()> {
        use vnab_core::browse::MovieSource;
        let bytes = Arc::new(vec![10, 20, 30, 40]);
        let source = MovieSource::Bytes(bytes.clone());
        let mut first = open_source(&source)?;
        let mut second = open_source(&source)?;
        assert_eq!(Arc::strong_count(&bytes), 4);
        let mut pair = [0; 2];
        first.read_exact(&mut pair)?;
        assert_eq!(pair, [10, 20]);
        second.read_exact(&mut pair)?;
        assert_eq!(pair, [10, 20]);
        first.seek(SeekFrom::End(-2))?;
        first.read_exact(&mut pair)?;
        assert_eq!(pair, [30, 40]);
        assert!(first.seek(SeekFrom::Start(20)).is_ok());
        assert_eq!(first.read(&mut pair)?, 0);
        assert!(second.seek(SeekFrom::Current(-3)).is_err());
        assert_eq!(second.stream_position()?, 2);
        Ok(())
    }

    /// 读到一半出错的数据源。
    struct Failing(u64);
    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            if self.0 > 4096 {
                return Err(std::io::Error::other("disk gone"));
            }
            let n = buf.len().min(64);
            buf[..n].fill(0x47);
            self.0 += n as u64;
            Ok(n)
        }
    }
    impl Seek for Failing {
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            match to {
                SeekFrom::Start(p) => self.0 = p,
                _ => return Err(std::io::Error::other("no seek")),
            }
            Ok(self.0)
        }
    }

    #[test]
    fn open_errors() {
        let junk = || Box::new(Cursor::new(vec![0x5Au8; 4096])) as Box<dyn Stream>;
        assert!(Decoder::open(junk(), 48_000, 2).is_err());
        assert!(Decoder::open_playback(junk(), 48_000, 2).is_err());
        assert!(format!("{:#}", Decoder::open_any(junk(), 0, 2).err().map_or(String::new(), |e| e.to_string())).contains('0'));
        // 基本流的索引扫不出来是错误，不退回 FFmpeg 的估计。
        let es = Box::new(Cursor::new(vec![0u8, 0, 1, 0xB3, 0x14, 0x00, 0xF0, 0x10])) as Box<dyn Stream>;
        assert!(Decoder::open(es, 48_000, 2).is_err());
        assert!(Decoder::open(Box::new(Failing(0)), 48_000, 2).is_err());
    }

    #[test]
    fn range_reads_sequentially_and_after_seek() -> Result<()> {
        let dir = std::env::temp_dir().join(format!("vnab_range_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("blob.bin");
        let payload: Vec<u8> = (0..64u8).collect();
        std::fs::write(&path, &payload)?;
        let mut r = Range { file: std::fs::File::open(&path)?, start: 10, len: 20, pos: 0, file_pos: None };
        let mut a = [0u8; 5];
        assert_eq!(r.read(&mut a)?, 5);
        assert_eq!(a, [10, 11, 12, 13, 14]);
        let mut b = [0u8; 5];
        assert_eq!(r.read(&mut b)?, 5);
        assert_eq!(b, [15, 16, 17, 18, 19]);
        assert_eq!(r.seek(SeekFrom::Start(2))?, 2);
        let mut c = [0u8; 4];
        assert_eq!(r.read(&mut c)?, 4);
        assert_eq!(c, [12, 13, 14, 15]);
        assert_eq!(r.seek(SeekFrom::End(-3))?, 17);
        let mut d = [0u8; 10];
        assert_eq!(r.read(&mut d)?, 3);
        assert_eq!(&d[..3], &[27, 28, 29]);
        let _ = std::fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn seek_state_invariants() {
        let shared = Arc::new(Shared { seek: AtomicU64::new(f64::NAN.to_bits()), ..Default::default() });
        shared.eof.store(true, Ordering::Release);
        shared.pictures.lock().unwrap_or_else(PoisonError::into_inner).push_back(Picture { pts: 5.0, width: 1, height: 1, rgba: vec![0; 4], wrap: false });
        shared.audio.lock().unwrap_or_else(PoisonError::into_inner).0.push_back((5.0, vec![0.25; 8]));
        let mut player = Player {
            info: Info { width: 1, height: 1, fps: 30.0, seconds: 0.0, has_audio: true, detail: None },
            shared: shared.clone(),
            _audio: None,
            thread: None,
            wall: Instant::now(),
            shown_pts: 5.0,
            cycle_dropped: 0,
            last_cycle_dropped: 0,
            audio_notes: Vec::new(),
        };
        // info.seconds == 0.0 时 seek 不钳死为 0，且非有限值被忽略。
        player.seek(f64::NAN);
        assert_eq!(player.seconds(), 0.0);
        player.seek(3.5);
        assert!((player.seconds() - 3.5).abs() < 1e-9);
        assert!(!shared.eof.load(Ordering::Acquire));
        assert!(shared.pictures.lock().unwrap_or_else(PoisonError::into_inner).is_empty());
        assert!(shared.audio.lock().unwrap_or_else(PoisonError::into_inner).0.is_empty());
        assert_eq!(shared.seek_gen.load(Ordering::Acquire), 1);
    }

    #[test]
    fn overlapping_audio_timestamps_do_not_rewind_playback_clock() {
        let shared = Shared { speed: AtomicU64::new(1.0f64.to_bits()), volume: AtomicU32::new(1.0f32.to_bits()), ..Default::default() };
        shared.playing.store(true, Ordering::Release);
        shared.set_clock(0.4);
        {
            let mut audio = shared.audio.lock().unwrap_or_else(PoisonError::into_inner);
            audio.0.push_back((0.3, vec![0.1; 4]));
            audio.0.push_back((0.25, vec![0.2; 4]));
        }
        let mut out = [0.0f32; 4];
        pull(&mut out, &shared, 10, 2, |x| x);
        assert_eq!(out, [0.1; 4]);
        assert!((shared.clock() - 0.5).abs() < 1e-9);
        pull(&mut out, &shared, 10, 2, |x| x);
        assert_eq!(out, [0.2; 4]);
        assert!((shared.clock() - 0.5).abs() < 1e-9);
    }

    #[test]
    fn startup_buffering_waits_for_the_current_seek_generation() {
        let s = Shared { speed: AtomicU64::new(1.0f64.to_bits()), volume: AtomicU32::new(1.0f32.to_bits()), ..Default::default() };
        s.playing.store(true, Ordering::Release);
        s.seek_gen.store(8, Ordering::Release);
        s.buffered_gen.store(7, Ordering::Release);
        s.audio.lock().unwrap().0.push_back((0.0, vec![0.5; 4]));
        let mut out = [1.0f32; 4];
        pull(&mut out, &s, 10, 2, |x| x);
        assert_eq!(out, [0.0; 4]);
        assert_eq!(s.clock(), 0.0);
        assert_eq!(s.audio.lock().unwrap().0.len(), 1);
        s.buffered_gen.store(8, Ordering::Release);
        pull(&mut out, &s, 10, 2, |x| x);
        assert_eq!(out, [0.5; 4]);
        assert!((s.clock() - 0.2).abs() < 1e-9);
    }

    #[test]
    fn resumed_audio_discards_samples_older_than_the_media_clock() {
        let s = Shared { speed: AtomicU64::new(1.0f64.to_bits()), volume: AtomicU32::new(1.0f32.to_bits()), ..Default::default() };
        s.playing.store(true, Ordering::Release);
        s.set_clock(1.0);
        s.audio_floor.store(1.0f64.to_bits(), Ordering::Release);
        {
            let mut audio = s.audio.lock().unwrap();
            audio.0.push_back((0.0, vec![0.1; 4]));
            audio.0.push_back((1.0, vec![0.7; 4]));
        }
        let mut out = [0.0f32; 4];
        pull(&mut out, &s, 10, 2, |x| x);
        assert_eq!(out, [0.7; 4]);
        assert!((s.clock() - 1.2).abs() < 1e-9);
    }

    #[test]
    fn seamless_wrap_preserves_phase_and_tracks_drops() {
        let shared = Arc::new(Shared { seek: AtomicU64::new(f64::NAN.to_bits()), speed: AtomicU64::new(1.0f64.to_bits()), ..Default::default() });
        shared.playing.store(true, Ordering::Release);
        shared.set_clock(0.98);
        {
            let mut q = shared.pictures.lock().unwrap_or_else(PoisonError::into_inner);
            q.push_back(Picture { pts: 0.98, width: 1, height: 1, rgba: vec![1; 4], wrap: false });
            q.push_back(Picture { pts: 0.0, width: 1, height: 1, rgba: vec![2; 4], wrap: true });
        }
        let mut player = Player {
            info: Info { width: 1, height: 1, fps: 50.0, seconds: 1.0, has_audio: false, detail: None },
            shared: shared.clone(),
            _audio: None,
            thread: None,
            wall: Instant::now(),
            shown_pts: 0.96,
            cycle_dropped: 0,
            last_cycle_dropped: 0,
            audio_notes: Vec::new(),
        };
        // 0.98s 帧立即取出，但不提前弹出 wrap 帧（需等满 1 帧 0.02s）。
        let p0 = player.tick().expect("last frame of cycle");
        assert!(!p0.wrap && p0.rgba[0] == 1);
        assert!(player.tick().is_none());
        // 时钟跨过 0.98 + 0.02 = 1.00s 后无缝弹出 wrap 帧并保留超出的相位。
        shared.set_clock(1.005);
        player.wall = Instant::now();
        let p1 = player.tick().expect("wrapped first frame");
        assert!(p1.wrap && p1.rgba[0] == 2);
        assert!((player.seconds() - 0.005).abs() < 1e-3);
        assert_eq!(player.last_cycle_dropped(), 0);
    }

    use std::io::Cursor;
}
