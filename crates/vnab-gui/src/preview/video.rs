//! 视频预览视图：遵循 SAR/DAR 宽高比渲染、进度条章节刻度、逐帧步进（+1 帧）、倍速切换（0.5×/1×/1.5×/2×）、
//! 音量滑块与静音、多音轨切换、播放/暂停/停止/循环/自动连播、无声视频外挂配乐选择
//! 及右侧 Studio 检视面板（流与章节 / 属性 / 元数据）。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::time::Instant;

use gpui::{prelude::*, *};
use vnab_core::browse::{Audio, MovieScore, MovieSource};
use vnab_core::inspect::InspectReport;
use vnab_core::media::{VideoChapter, VideoProbe, VideoStreamInfo};
use vnab_studio::{DockGroup, DockTab, MarkerJumpFn, StudioTheme};

use super::{Drag, Preview, clock, small, studio, tip};
use crate::app::Browser;
use crate::settings::Settings;
use crate::theme::*;

const SPEEDS: [f64; 4] = [0.5, 1.0, 1.5, 2.0];
/// 短无声循环影片的 GPU 纹理帧缓存上限（576 MiB 足以完整容纳 1080p×60fps×1s 或 720p×60fps×2.5s）。
const LOOP_CACHE_MAX_BYTES: usize = 576 << 20;
const LOOP_CACHE_MAX_FRAMES: usize = 240;
const LOOP_CACHE_MAX_SECS: f64 = 8.0;

/// 短无声循环影片的整圈 GPU 帧缓存：第一圈播放时零拷贝记录，收齐后从第二圈起完全脱离 FFmpeg 零 CPU 解码无缝循环。
struct LoopCache {
    eligible: bool,
    recording: bool,
    ready: bool,
    aborted: bool,
    bytes: usize,
    base_pts: f64,
    duration: f64,
    pos: f64,
    idx: usize,
    playing: bool,
    wall: Instant,
    frames: Vec<(f64, Arc<RenderImage>)>,
}

impl Default for LoopCache {
    fn default() -> Self {
        Self {
            eligible: false,
            recording: false,
            ready: false,
            aborted: false,
            bytes: 0,
            base_pts: 0.0,
            duration: 0.0,
            pos: 0.0,
            idx: 0,
            playing: false,
            wall: Instant::now(),
            frames: Vec::new(),
        }
    }
}

impl LoopCache {
    fn contains(&self, img: &Arc<RenderImage>) -> bool {
        self.frames.iter().any(|(_, c)| Arc::ptr_eq(c, img))
    }

    fn frame_index_for(&self, pos: f64) -> usize {
        if self.frames.is_empty() {
            return 0;
        }
        self.frames.partition_point(|(rel, _)| *rel <= pos + 0.002).saturating_sub(1).min(self.frames.len() - 1)
    }
}

pub struct VideoState {
    source: MovieSource,
    pub player: Option<vnab_media::video::Player>,
    open_pending: Option<Receiver<Result<vnab_media::video::Player, String>>>,
    pub open_error: Option<String>,
    /// 选中的容器音轨流索引（`None` 表示使用 FFmpeg 默认最佳音轨）。
    pub audio_track: Option<usize>,
    /// 切换音轨后待恢复跳转的播放时间点。
    resume_seek: Option<f64>,
    pub volume: f32,
    pub muted: bool,
    pub speed: f64,
    /// 打开视频后由 `Player::info.detail` 生成的结构化元数据报告。
    pub probe_inspect: Option<InspectReport>,
    /// 叠加在无声视频上的外挂配乐播放器，与画面进度保持同步。
    pub music: Option<vnab_media::audio::Player>,
    /// 当前挂载的外挂配乐 PCM（保留供 MP4/MKV 导出时同步混流）。
    pub music_audio: Option<Arc<Audio>>,
    music_len: f64,
    pub music_loop: bool,
    pub image: Option<Arc<RenderImage>>,
    pub size: (u32, u32),
    pub bar: Rc<Cell<Bounds<Pixels>>>,
    pub vol_bar: Rc<Cell<Bounds<Pixels>>>,
    pub track_anchor: Rc<Cell<Bounds<Pixels>>>,
    pub score_anchor: Rc<Cell<Bounds<Pixels>>>,
    /// 候选外挂配乐列表（`MovieSource::Scored`）与当前选定项（`None` 表示静音）。
    pub scores: Vec<MovieScore>,
    pub score: Option<usize>,
    pending: Option<(usize, Receiver<anyhow::Result<Arc<Audio>>>)>,
    pub score_error: Option<String>,
    was_playing: bool,
    autoplay: bool,
    loop_cache: LoopCache,
}

impl VideoState {
    pub fn open(src: &MovieSource, settings: &Settings) -> Self {
        Self::open_with(src, settings.audio_autoplay, settings.movie_sound)
    }

    /// 独立打开视频播放器（不绑定主浏览器 `Settings`，供立绘查看器与主窗口共用）。
    pub fn open_with(src: &MovieSource, autoplay: bool, movie_sound: bool) -> Self {
        let rx = spawn_open(src.clone(), None);
        let mut v = Self {
            source: src.clone(),
            player: None,
            open_pending: Some(rx),
            open_error: None,
            audio_track: None,
            resume_seek: None,
            volume: 1.0,
            muted: false,
            speed: 1.0,
            probe_inspect: None,
            music: None,
            music_audio: None,
            music_len: 0.0,
            music_loop: false,
            image: None,
            size: (0, 0),
            bar: Rc::new(Cell::new(Bounds::default())),
            vol_bar: Rc::new(Cell::new(Bounds::default())),
            track_anchor: Rc::new(Cell::new(Bounds::default())),
            score_anchor: Rc::new(Cell::new(Bounds::default())),
            scores: Vec::new(),
            score: None,
            pending: None,
            score_error: None,
            was_playing: autoplay,
            autoplay,
            loop_cache: LoopCache::default(),
        };
        match src {
            MovieSource::WithAudio { audio, looping, .. } => v.attach(audio.clone(), *looping),
            MovieSource::Scored { scores, .. } => {
                v.scores.clone_from(scores);
                if movie_sound && !v.scores.is_empty() {
                    v.choose(Some(0));
                }
            }
            _ => {}
        }
        v
    }

    /// 按新的 FFmpeg 音轨索引重新打开容器，并保持原有播放位置、倍速与音量。
    pub fn switch_audio_track(&mut self, track: Option<usize>) {
        if self.audio_track == track && self.open_pending.is_none() {
            return;
        }
        let pos = self.seconds();
        self.was_playing = self.playing();
        self.audio_track = track;
        self.resume_seek = (pos > 0.05).then_some(pos);
        self.player = None;
        self.loop_cache = LoopCache::default();
        self.open_error = None;
        self.open_pending = Some(spawn_open(self.source.clone(), track));
    }

    /// 释放本播放器持有的全部 GPU 纹理（当前画面 + 短循环缓存帧），供 `Preview::release` 回收。
    pub fn into_images(self) -> Vec<Arc<RenderImage>> {
        let mut out: Vec<Arc<RenderImage>> = self.loop_cache.frames.into_iter().map(|(_, img)| img).collect();
        if let Some(cur) = self.image
            && !out.iter().any(|c| Arc::ptr_eq(c, &cur))
        {
            out.push(cur);
        }
        out
    }

    fn replace_image(&mut self, next: Arc<RenderImage>, cx: &mut App) {
        if let Some(old) = self.image.replace(next)
            && !self.loop_cache.contains(&old)
        {
            cx.drop_image(old, None);
        }
    }

    fn clear_loop_cache(&mut self, cx: &mut App) {
        let frames = std::mem::take(&mut self.loop_cache.frames);
        for (_, img) in frames {
            if self.image.as_ref().is_none_or(|cur| !Arc::ptr_eq(cur, &img)) {
                cx.drop_image(img, None);
            }
        }
        self.loop_cache.bytes = 0;
        self.loop_cache.ready = false;
    }

    pub fn playing(&self) -> bool {
        if self.loop_cache.ready { self.loop_cache.playing } else { self.player.as_ref().is_some_and(vnab_media::video::Player::playing) }
    }

    pub fn seconds(&self) -> f64 {
        if self.loop_cache.ready { self.loop_cache.pos } else { self.player.as_ref().map_or(0.0, vnab_media::video::Player::seconds) }
    }

    pub fn total(&self) -> f64 {
        if self.loop_cache.ready && self.loop_cache.duration > 0.0 { self.loop_cache.duration } else { self.player.as_ref().map_or(0.0, |p| p.info.seconds) }
    }

    pub fn probe(&self) -> Option<&VideoProbe> {
        self.player.as_ref()?.info.detail.as_ref()
    }

    /// 按非正方形像素比（SAR）校正后的显示宽高（默认回退编码分辨率 `self.size`）。
    #[must_use]
    pub fn display_size(&self) -> (u32, u32) {
        self.probe().map_or(self.size, |d| d.display_size(self.size.0, self.size.1))
    }

    pub fn audio_streams(&self) -> Vec<&VideoStreamInfo> {
        self.probe().map(|d| d.streams.iter().filter(|s| s.kind == "audio").collect()).unwrap_or_default()
    }

    pub fn chapters(&self) -> &[VideoChapter] {
        self.probe().map(|d| d.chapters.as_slice()).unwrap_or(&[])
    }

    pub fn set_volume(&mut self, vol: f32) {
        self.volume = vol.clamp(0.0, 1.0);
        self.muted = self.volume <= 0.001;
        if let Some(p) = &self.player {
            p.set_volume(if self.muted { 0.0 } else { self.volume });
        }
    }

    pub fn toggle_mute(&mut self) {
        self.muted = !self.muted;
        if !self.muted && self.volume <= 0.01 {
            self.volume = 0.8;
        }
        if let Some(p) = &self.player {
            p.set_volume(if self.muted { 0.0 } else { self.volume });
        }
    }

    pub fn set_speed(&mut self, speed: f64) {
        self.speed = speed.clamp(0.25, 4.0);
        if let Some(p) = &self.player {
            p.set_speed(self.speed);
        }
    }

    /// 暂停播放并精确前进一步解码帧。
    pub fn step_forward(&mut self, cx: &mut App) {
        if let Some(m) = &self.music {
            m.set_playing(false);
        }
        self.was_playing = false;
        if self.loop_cache.ready && !self.loop_cache.frames.is_empty() {
            self.loop_cache.playing = false;
            self.loop_cache.idx = (self.loop_cache.idx + 1) % self.loop_cache.frames.len();
            let (rel, img) = self.loop_cache.frames[self.loop_cache.idx].clone();
            self.loop_cache.pos = rel;
            self.replace_image(img, cx);
            return;
        }
        let Some(p) = &mut self.player else { return };
        if let Some(pic) = p.step_forward()
            && let Ok(img) = super::render_rgba_owned(pic.width, pic.height, pic.rgba)
        {
            self.replace_image(img, cx);
        }
    }

    /// 将视频时间戳映射为外挂配乐播放位置（循环配乐自动取模回绕）。
    fn music_at(&self, t: f64) -> f64 {
        if self.music_loop && self.music_len > 0.0 { t % self.music_len } else { t }
    }

    fn attach(&mut self, audio: Arc<Audio>, looping: bool) {
        self.music_len = audio.seconds();
        self.music_loop = looping;
        self.music_audio = Some(audio.clone());
        match vnab_media::audio::Player::new(audio) {
            Ok(m) => {
                m.set_looping(looping);
                self.music = Some(m);
            }
            Err(err) => {
                self.music = None;
                self.score_error = Some(trf!("无法打开外挂配乐音频输出：{err:#}", "Failed to open score audio output: {err:#}"));
            }
        }
        let (t, on) = (self.seconds(), self.playing());
        if let Some(m) = &self.music {
            m.seek(self.music_at(t));
            m.set_playing(on);
        }
    }

    /// 选择外挂配乐（`None` 表示静音）；音频在工作线程异步解码。
    pub fn choose(&mut self, s: Option<usize>) {
        self.music = None;
        self.music_audio = None;
        self.pending = None;
        self.score_error = None;
        self.score = s.filter(|&i| i < self.scores.len());
        if let Some(i) = self.score
            && let Some(sc) = self.scores.get(i)
        {
            let (tx, rx) = channel();
            let load = sc.audio.clone();
            std::thread::spawn(move || {
                let _ = tx.send(load());
            });
            self.pending = Some((i, rx));
        }
    }

    pub fn set_playing(&mut self, on: bool) {
        if self.loop_cache.ready {
            if on && self.loop_cache.pos >= self.loop_cache.duration - 1e-4 {
                self.loop_cache.pos = 0.0;
            }
            self.loop_cache.wall = Instant::now();
            self.loop_cache.playing = on;
        } else if let Some(p) = &mut self.player {
            p.set_playing(on);
        }
        self.was_playing = on;
        let t = self.seconds();
        let mt = self.music_at(t);
        if let Some(m) = &self.music {
            if on {
                m.seek(mt);
            }
            m.set_playing(on);
        }
    }

    pub fn seek(&mut self, seconds: f64) {
        if self.loop_cache.ready && !self.loop_cache.frames.is_empty() {
            let t = seconds.clamp(0.0, self.loop_cache.duration);
            self.loop_cache.pos = t;
            self.loop_cache.wall = Instant::now();
            let idx = self.loop_cache.frame_index_for(t);
            self.loop_cache.idx = idx;
            self.image = Some(self.loop_cache.frames[idx].1.clone());
        } else {
            self.loop_cache.recording = false;
            if let Some(p) = &mut self.player {
                p.seek(seconds);
            }
        }
        let mt = self.music_at(seconds);
        if let Some(m) = &self.music {
            m.seek(mt);
        }
    }

    /// 轮询新视频帧、外挂配乐就绪及播完事件；返回 `(是否重绘, 是否刚播放结束)`。
    pub fn tick(&mut self, settings: &Settings, cx: &mut App) -> (bool, bool) {
        self.tick_with(settings.looping, cx)
    }

    /// 轮询视频帧、外挂配乐与短循环缓存（显式传入循环开关，供立绘查看器复用）。
    pub fn tick_with(&mut self, looping: bool, cx: &mut App) -> (bool, bool) {
        let mut redraw = false;
        if let Some(rx) = &self.open_pending {
            match rx.try_recv() {
                Ok(Ok(mut p)) => {
                    self.open_pending = None;
                    self.size = (p.info.width, p.info.height);
                    if let Some(ref det) = p.info.detail {
                        let rep = det.to_inspect(p.info.width, p.info.height, p.info.fps, p.info.seconds);
                        self.probe_inspect = (!rep.is_empty()).then_some(rep);
                    }
                    p.set_volume(if self.muted { 0.0 } else { self.volume });
                    p.set_speed(self.speed);
                    p.set_looping(looping);
                    let resumed = self.resume_seek.take();
                    if let Some(t) = resumed {
                        p.seek(t);
                    }
                    let frame_bytes = (p.info.width as usize).saturating_mul(p.info.height as usize).saturating_mul(4);
                    let fps_est = if p.info.fps.is_finite() && p.info.fps > 0.0 { p.info.fps } else { 30.0 };
                    let est_frames = if p.info.seconds > 0.0 { (p.info.seconds * fps_est).ceil() as usize } else { 0 };
                    let eligible = !p.info.has_audio
                        && frame_bytes > 0
                        && (p.info.seconds <= 0.0 || p.info.seconds <= LOOP_CACHE_MAX_SECS)
                        && est_frames <= LOOP_CACHE_MAX_FRAMES
                        && est_frames.saturating_mul(frame_bytes) <= LOOP_CACHE_MAX_BYTES;
                    self.loop_cache = LoopCache { eligible, recording: eligible && resumed.is_none(), ..LoopCache::default() };
                    let on = self.was_playing && self.autoplay;
                    p.set_playing(on);
                    self.player = Some(p);
                    if let Some(m) = &self.music {
                        m.seek(self.music_at(self.seconds()));
                        m.set_playing(on);
                    }
                    redraw = true;
                }
                Ok(Err(e)) => {
                    self.open_pending = None;
                    self.open_error = Some(e);
                    redraw = true;
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    redraw = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.open_pending = None;
                }
            }
        }
        if let Some((i, rx)) = &self.pending
            && let Ok(r) = rx.try_recv()
        {
            let i = *i;
            self.pending = None;
            match r {
                Ok(a) => {
                    let looping = self.scores.get(i).is_some_and(|s| s.looping);
                    self.attach(a, looping);
                }
                Err(e) => self.score_error = Some(format!("{e:#}")),
            }
            redraw = true;
        }
        if self.loop_cache.ready && !self.loop_cache.frames.is_empty() {
            let mut ended = false;
            if self.loop_cache.playing {
                let now = Instant::now();
                let dt = now.duration_since(self.loop_cache.wall).as_secs_f64().min(0.1);
                self.loop_cache.wall = now;
                let next = self.loop_cache.pos + dt * self.speed;
                if next >= self.loop_cache.duration {
                    if looping {
                        self.loop_cache.pos = next % self.loop_cache.duration;
                        if !self.music_loop
                            && let Some(m) = &self.music
                        {
                            m.seek(self.music_at(self.loop_cache.pos));
                        }
                    } else {
                        self.loop_cache.pos = self.loop_cache.duration;
                        self.loop_cache.playing = false;
                        ended = true;
                        if let Some(m) = &self.music {
                            m.set_playing(false);
                        }
                    }
                } else {
                    self.loop_cache.pos = next;
                }
                let idx = self.loop_cache.frame_index_for(self.loop_cache.pos);
                if idx != self.loop_cache.idx || self.image.is_none() {
                    self.loop_cache.idx = idx;
                    let img = self.loop_cache.frames[idx].1.clone();
                    self.replace_image(img, cx);
                    redraw = true;
                }
            }
            self.was_playing = self.loop_cache.playing;
            return (redraw || self.loop_cache.playing, ended);
        }

        let want_all = self.loop_cache.eligible && !self.loop_cache.aborted && looping;
        let (pics, playing, cur_t, total_t, fps, last_dropped) = {
            let Some(player) = &mut self.player else { return (redraw, false) };
            player.set_looping(looping);
            let pics = if want_all { player.tick_all() } else { player.tick().into_iter().collect() };
            (pics, player.playing(), player.seconds(), player.info.seconds, player.info.fps, player.last_cycle_dropped())
        };
        for pic in pics {
            let wrap = pic.wrap;
            let pts = pic.pts;
            let frame_bytes = (pic.width as usize).saturating_mul(pic.height as usize).saturating_mul(4);
            if let Ok(img) = super::render_rgba_owned(pic.width, pic.height, pic.rgba) {
                if self.loop_cache.eligible && !self.loop_cache.aborted && looping {
                    if wrap {
                        if self.loop_cache.recording && self.loop_cache.frames.len() >= 2 && last_dropped == 0 {
                            let frame_dur = if fps.is_finite() && fps > 0.0 { 1.0 / fps } else { 1.0 / 30.0 };
                            let last_rel = self.loop_cache.frames.last().map_or(0.0, |(t, _)| *t);
                            self.loop_cache.duration = (last_rel + frame_dur).max(frame_dur);
                            self.loop_cache.ready = true;
                            self.loop_cache.recording = false;
                            self.loop_cache.playing = true;
                            self.loop_cache.pos = cur_t.clamp(0.0, self.loop_cache.duration);
                            self.loop_cache.wall = Instant::now();
                            let idx = self.loop_cache.frame_index_for(self.loop_cache.pos);
                            self.loop_cache.idx = idx;
                            if let Some(p) = &mut self.player {
                                p.set_playing(false);
                            }
                            let first = self.loop_cache.frames[idx].1.clone();
                            self.replace_image(first, cx);
                            cx.drop_image(img, None);
                            if !self.music_loop
                                && let Some(m) = &self.music
                            {
                                m.seek(self.music_at(self.loop_cache.pos));
                            }
                            self.was_playing = true;
                            return (true, false);
                        }
                        self.clear_loop_cache(cx);
                        if frame_bytes <= LOOP_CACHE_MAX_BYTES {
                            self.loop_cache.recording = true;
                            self.loop_cache.base_pts = pts;
                            self.loop_cache.bytes = frame_bytes;
                            self.loop_cache.frames.push((0.0, img.clone()));
                        } else {
                            self.loop_cache.aborted = true;
                            self.loop_cache.recording = false;
                        }
                        if !self.music_loop
                            && let Some(m) = &self.music
                        {
                            m.seek(self.music_at(cur_t));
                        }
                        self.replace_image(img, cx);
                    } else if self.loop_cache.recording {
                        if self.loop_cache.frames.is_empty() {
                            self.loop_cache.base_pts = pts;
                        }
                        if self.loop_cache.bytes.saturating_add(frame_bytes) <= LOOP_CACHE_MAX_BYTES && self.loop_cache.frames.len() < LOOP_CACHE_MAX_FRAMES {
                            self.loop_cache.bytes += frame_bytes;
                            let rel = (pts - self.loop_cache.base_pts).max(0.0);
                            self.loop_cache.frames.push((rel, img.clone()));
                        } else {
                            self.loop_cache.aborted = true;
                            self.loop_cache.recording = false;
                            self.clear_loop_cache(cx);
                        }
                        self.replace_image(img, cx);
                    } else {
                        self.replace_image(img, cx);
                    }
                } else {
                    if !looping && !self.loop_cache.frames.is_empty() {
                        self.loop_cache.recording = false;
                        self.clear_loop_cache(cx);
                    }
                    self.replace_image(img, cx);
                }
            }
            redraw = true;
        }
        let mut ended = false;
        if self.was_playing && !playing && (total_t <= 0.0 || cur_t >= total_t - 0.3) {
            if looping {
                if let Some(player) = &mut self.player {
                    player.seek(0.0);
                    player.set_playing(true);
                }
                let mt = self.music_at(0.0);
                if let Some(m) = &self.music {
                    m.seek(mt);
                    m.set_playing(true);
                }
            } else {
                ended = true;
                if let Some(m) = &self.music {
                    m.set_playing(false);
                }
            }
            redraw = true;
        }
        self.was_playing = self.playing();
        redraw |= self.was_playing;
        (redraw, ended)
    }
}

fn spawn_open(src: MovieSource, track: Option<usize>) -> Receiver<Result<vnab_media::video::Player, String>> {
    let (tx, rx) = channel();
    std::thread::spawn(move || {
        let res = vnab_media::video::open_source(&src).and_then(|s| vnab_media::video::Player::open_track(s, track)).map_err(|e| format!("{e:#}"));
        let _ = tx.send(res);
    });
    rx
}

/// 根据指针在视频进度条上的水平位置跳转播放进度。
pub fn seek_at(p: &mut Preview, pos: Point<Pixels>) {
    let Some(v) = &mut p.video else { return };
    let b = v.bar.get();
    let w = f32::from(b.size.width);
    if w > 0.0 {
        let f = f64::from(((f32::from(pos.x - b.left())) / w).clamp(0.0, 1.0));
        let t = f * v.total();
        v.seek(t);
    }
}

/// 根据指针在音量条上的水平位置调节视频音量。
pub fn volume_at(p: &mut Preview, pos: Point<Pixels>) {
    let Some(v) = &mut p.video else { return };
    let b = v.vol_bar.get();
    let w = f32::from(b.size.width);
    if w > 0.0 {
        let f = ((f32::from(pos.x - b.left())) / w).clamp(0.0, 1.0);
        v.set_volume(f);
    }
}

/// 格式化配乐显示名：“描述 〔出现场景〕”。
#[must_use]
pub fn score_label(s: &MovieScore) -> String {
    let label = vnab_core::text::truncate(&s.label, 60);
    if s.places.is_empty() { label } else { format!("{label} 〔{}〕", vnab_core::text::truncate(&s.places.join("、"), 60)) }
}

fn merged_video_inspect(p: &Preview, v: &VideoState) -> Option<InspectReport> {
    let mut out = p.content.inspect.as_deref().cloned().unwrap_or_default();
    if let Some(ref pi) = v.probe_inspect {
        out.merge(pi.clone());
    }
    (!out.is_empty()).then_some(out)
}

/// 在 `bounds` 内按 SAR/DAR 显示宽高比计算居中适配矩形。
#[must_use]
fn fit_dar_rect(bounds: Bounds<Pixels>, disp: (u32, u32)) -> Bounds<Pixels> {
    let bw = f32::from(bounds.size.width);
    let bh = f32::from(bounds.size.height);
    if bw <= 0.0 || bh <= 0.0 || disp.0 == 0 || disp.1 == 0 {
        return bounds;
    }
    let dar = disp.0 as f32 / disp.1 as f32;
    let box_ar = bw / bh;
    let (w, h) = if dar >= box_ar { (bw, bw / dar) } else { (bh * dar, bh) };
    let ox = f32::from(bounds.origin.x) + (bw - w) * 0.5;
    let oy = f32::from(bounds.origin.y) + (bh - h) * 0.5;
    Bounds::new(point(px(ox), px(oy)), size(px(w), px(h)))
}

fn video_props_tab(this: &Browser, v: &VideoState) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let mut list = crate::scrollbar::area_with("video-props-scroll", &p.studio.bot_scroll)
        .flex_1()
        .min_h_0()
        .w_full()
        .pr(px(crate::scrollbar::GUTTER))
        .p(px(8.))
        .flex()
        .flex_col()
        .gap(px(5.));

    let kv = |k: &'static str, val: String| {
        div()
            .flex()
            .items_start()
            .gap(px(8.))
            .child(div().flex_none().w(px(82.)).overflow_hidden().whitespace_nowrap().text_ellipsis().text_size(px(11.)).text_color(rgb(tertiary())).child(k))
            .child(div().flex_1().min_w_0().overflow_hidden().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(text())).child(val))
    };

    let (cw, ch) = v.size;
    let (dw, dh) = v.display_size();
    let dim_s = if (dw, dh) != (cw, ch) && dw > 0 { format!("{cw}×{ch} → DAR {dw}×{dh}") } else { format!("{cw}×{ch}") };
    list = list.child(kv(tr!("画面尺寸", "Dimensions"), dim_s));
    if let Some(pl) = &v.player {
        if pl.info.fps > 0.0 {
            list = list.child(kv(tr!("帧率", "Frame rate"), format!("{:.3} fps", pl.info.fps)));
        }
        if pl.info.seconds > 0.0 {
            list = list.child(kv(tr!("时长", "Duration"), format!("{} ({:.2} s)", clock(pl.info.seconds, true), pl.info.seconds)));
        }
    }
    if let Some(det) = v.probe() {
        if !det.container.is_empty() {
            list = list.child(kv(tr!("封装格式", "Container"), det.container.clone()));
        }
        if !det.video_codec.is_empty() {
            let vc = if det.video_profile.is_empty() { det.video_codec.clone() } else { format!("{} ({})", det.video_codec, det.video_profile) };
            list = list.child(kv(tr!("视频编码", "Video codec"), vc));
        }
        if !det.pix_fmt.is_empty() {
            list = list.child(kv(tr!("像素格式", "Pixel format"), det.pix_fmt.clone()));
        }
        if !det.audio_codec.is_empty() {
            list = list.child(kv(tr!("音频流", "Audio stream"), format!("{} · {} Hz · {} ch", det.audio_codec, det.audio_rate, det.audio_channels)));
        }
        if det.bitrate > 0 {
            list = list.child(kv(tr!("总码率", "Bitrate"), format!("{} kbps", det.bitrate / 1000)));
        }
    }
    if !p.content.notes.is_empty() {
        list = list.child(div().my(px(4.)).h(px(1.)).bg(rgb(border())));
        for n in &p.content.notes {
            let (label, value, _) = vnab_core::browse::split_prop(n);
            list = list.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .child(div().flex_none().w(px(82.)).text_size(px(11.)).text_color(rgb(tertiary())).child(label.unwrap_or(tr!("说明", "Note")).to_owned()))
                    .child(div().flex_1().min_w_0().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(secondary())).child(value.to_owned())),
            );
        }
    }
    list.into_any_element()
}

fn video_streams_chapters_tab(this: &Browser, v: &VideoState, report: Option<&InspectReport>, jump_fn: MarkerJumpFn, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let st = crate::theme::studio();
    let mut box_el =
        crate::scrollbar::area_with("video-sc-scroll", &p.studio.bot_scroll).flex_1().min_h_0().w_full().pr(px(crate::scrollbar::GUTTER)).flex().flex_col();

    let streams = v.probe().map(|d| d.streams.as_slice()).unwrap_or(&[]);
    let audio_cnt = v.audio_streams().len();
    if !streams.is_empty() {
        let mut s_list = div().p(px(8.)).border_b_1().border_color(rgb(border())).flex().flex_col().gap(px(4.));
        s_list = s_list.child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(secondary())).child(trf!(
            "媒体轨道（{}）",
            "Streams ({})",
            streams.len()
        )));
        for (si, s) in streams.iter().enumerate() {
            let is_audio = s.kind == "audio";
            let is_active_audio = is_audio && v.audio_track == Some(s.index);
            let s_idx = s.index;
            let tag_col = match s.kind.as_str() {
                "video" => st.accent,
                "audio" => st.success,
                "subtitle" => st.warn,
                _ => st.muted,
            };
            let mut meta_parts = vec![s.codec.clone()];
            if !s.profile.is_empty() {
                meta_parts.push(s.profile.clone());
            }
            if !s.detail.is_empty() {
                meta_parts.push(s.detail.clone());
            }
            if s.bitrate > 0 {
                meta_parts.push(format!("{} kbps", s.bitrate / 1000));
            }
            if !s.language.is_empty() {
                meta_parts.push(s.language.clone());
            }
            if !s.title.is_empty() {
                meta_parts.push(s.title.clone());
            }
            let mut row = div()
                .id(("vs-row", si))
                .px(px(6.))
                .py(px(4.))
                .rounded(px(4.))
                .bg(rgb(if is_active_audio { selected_dim() } else { st.panel_alt }))
                .border_1()
                .border_color(rgb(if is_active_audio { accent() } else { border() }))
                .flex()
                .flex_col()
                .gap(px(2.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .child(
                            div()
                                .px(px(4.))
                                .rounded(px(3.))
                                .bg(rgba(StudioTheme::with_alpha(tag_col, 0x2a)))
                                .font_family(MONO_FONT)
                                .text_size(px(9.5))
                                .text_color(rgb(tag_col))
                                .child(format!("#{} {}", s.index, s.kind)),
                        )
                        .child(div().flex_1().min_w_0().font_family(MONO_FONT).text_size(px(10.5)).text_color(rgb(text())).child(s.codec.clone())),
                )
                .child(
                    div()
                        .font_family(MONO_FONT)
                        .text_size(px(10.))
                        .text_color(rgb(secondary()))
                        .child(meta_parts.into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ")),
                );
            if is_audio && audio_cnt >= 2 {
                row = row.cursor_pointer().tooltip(tip(tr!("点击切换到此音轨", "Click to switch to this audio track"))).on_click(cx.listener(
                    move |this, _, _, cx| {
                        if let Some(v) = this.preview.as_mut().and_then(|p| p.video.as_mut()) {
                            v.switch_audio_track(Some(s_idx));
                        }
                        cx.notify();
                    },
                ));
            }
            s_list = s_list.child(row);
        }
        box_el = box_el.child(s_list);
    }

    let markers = report.map(|r| r.markers.as_slice()).unwrap_or(&[]);
    if !markers.is_empty() {
        box_el = box_el
            .child(div().px(px(8.)).pt(px(8.)).text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(secondary())).child(trf!(
                "章节与标记（{}）",
                "Chapters & Markers ({})",
                markers.len()
            )))
            .child(vnab_studio::render_markers_list(markers, st, Some(jump_fn)));
    } else if streams.is_empty() {
        box_el = box_el.child(div().p(px(10.)).text_size(px(11.5)).text_color(rgb(tertiary())).child(if v.open_pending.is_some() {
            tr!("正在探测轨道与章节…", "Probing streams and chapters…")
        } else {
            tr!("暂无轨道或章节信息", "No stream or chapter metadata")
        }));
    }
    box_el.into_any_element()
}

fn video_studio_dock(this: &Browser, v: &VideoState, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    if !this.settings.studio_dock {
        return studio::dock_collapsed_rail(tr!("影片", "Video"), cx);
    }
    let st = crate::theme::studio();
    let width = this.settings.studio_dock_w;
    let merged = merged_video_inspect(p, v);
    let rep = merged.as_ref();
    let sc_cnt = v.probe().map_or(0, |d| d.streams.len() + d.chapters.len());
    let meta_cnt: usize = rep.map_or(0, |r| r.sections.iter().map(|s| s.rows.len()).sum());
    let mut sc_tab = DockTab::new("vid-sc", tr!("流与章节", "Streams"));
    if sc_cnt > 0 {
        sc_tab = sc_tab.with_badge(sc_cnt.to_string());
    }
    let mut meta_tab = DockTab::new("vid-meta", tr!("元数据", "Metadata"));
    if meta_cnt > 0 {
        meta_tab = meta_tab.with_badge(meta_cnt.to_string());
    }
    let tabs = vec![sc_tab, DockTab::new("vid-props", tr!("属性", "Properties")), meta_tab];
    let active = p.studio.video_tab.min(2);
    let group = DockGroup::new("video-dock", tabs, active, false);
    let weak_tab = cx.entity().downgrade();
    let header = vnab_studio::render_dock_group_header(
        &group,
        st,
        Some(studio::dock_hide_button(cx)),
        move |idx, _, cx| {
            let _ = weak_tab.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview {
                    p.studio.video_tab = idx;
                }
                cx.notify();
            });
        },
        None,
    );

    let weak_jump = cx.entity().downgrade();
    let jump_fn: MarkerJumpFn = Rc::new(move |sec, _, cx| {
        let _ = weak_jump.update(cx, |this, cx| {
            if let Some(v) = this.preview.as_mut().and_then(|p| p.video.as_mut()) {
                v.seek(sec);
            }
            cx.notify();
        });
    });

    let body: AnyElement = match active {
        0 => video_streams_chapters_tab(this, v, rep, jump_fn, cx),
        1 => video_props_tab(this, v),
        _ => studio::render_meta_panel(this, rep, &p.content.notes, &p.studio.bot_scroll, "video-meta-scroll", Some(jump_fn), cx),
    };

    vnab_studio::render_dock_shell("video-studio-dock", width, st)
        .relative()
        .child(header)
        .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
        .child(studio::dock_resize_handle(width, cx))
        .into_any_element()
}

pub fn view(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(v) = this.preview.as_ref().and_then(|p| p.video.as_ref()) else { return div().into_any_element() };
    let total = v.total();
    let pos = v.seconds();
    let playing = v.playing();
    let s = &this.settings;
    let disp = v.display_size();
    let audio_streams = v.audio_streams();
    let chapters = v.chapters();
    let eff_vol = if v.muted { 0.0 } else { v.volume };

    let mut controls = div()
        .flex()
        .items_center()
        .gap_2()
        .px(px(10.))
        .py(px(6.))
        .flex_wrap()
        .child(chip("v-play", if playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, playing).on_click(cx.listener(|this, _, _, cx| {
            if let Some(p) = &mut this.preview {
                super::toggle_play(p);
            }
            cx.notify();
        })))
        .child(chip("v-stop", tr!("停止", "Stop"), false).on_click(cx.listener(|this, _, _, cx| {
            if let Some(v) = this.preview.as_mut().and_then(|p| p.video.as_mut()) {
                v.set_playing(false);
                v.seek(0.0);
            }
            cx.notify();
        })))
        .child(chip("v-step", tr!("+1帧", "+1f"), false).tooltip(tip(tr!("暂停并单步前进一帧", "Pause and step forward one frame"))).on_click(cx.listener(
            |this, _, _, cx| {
                if let Some(v) = this.preview.as_mut().and_then(|p| p.video.as_mut()) {
                    v.step_forward(cx);
                }
                cx.notify();
            },
        )));

    if total > 0.0 {
        let frac = (pos / total).clamp(0.0, 1.0) as f32;
        let cell = v.bar.clone();
        let mut bar_track =
            div().relative().w_full().h(px(6.)).rounded(px(3.)).bg(rgb(control())).child(div().h_full().rounded(px(3.)).bg(rgb(accent())).w(relative(frac)));
        // 在进度条上叠加 `VideoProbe::chapters` 章节刻度。
        for (ci, ch) in chapters.iter().enumerate() {
            if ch.start_sec > 0.0 && ch.start_sec < total {
                let cx_rel = (ch.start_sec / total).clamp(0.0, 1.0) as f32;
                bar_track =
                    bar_track.child(div().id(("v-ch-tick", ci)).absolute().top(px(-2.)).bottom(px(-2.)).left(relative(cx_rel)).w(px(2.)).bg(rgb(warning())));
            }
        }
        let dim_label =
            if disp != v.size && disp.0 > 0 { format!("{}×{} ({}×{})", v.size.0, v.size.1, disp.0, disp.1) } else { format!("{}×{}", v.size.0, v.size.1) };
        controls = controls
            .child(
                div()
                    .id("v-bar")
                    .relative()
                    .h(px(20.))
                    .flex_1()
                    .min_w(px(80.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .child(bar_track)
                    .child(
                        canvas(
                            move |b, window, _| {
                                cell.set(b);
                                crate::touch::no_pan(window, b);
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            if let Some(p) = &mut this.preview {
                                seek_at(p, ev.position);
                                p.drag = Some(Drag::SeekVideo);
                            }
                            cx.notify();
                        }),
                    ),
            )
            .child(small(format!("{} / {} · {dim_label}", clock(pos, false), clock(total, false))));
    } else if v.open_pending.is_some() {
        controls = controls.child(div().flex_1()).child(small(tr!("正在打开影片…", "Opening the movie…")));
    } else {
        controls = controls.child(div().flex_1()).child(small(format!(
            "{} · {}×{} · {}",
            clock(pos, false),
            v.size.0,
            v.size.1,
            tr!("没有时长信息", "duration unknown")
        )));
    }

    // 倍速切换器（0.5× / 1× / 1.5× / 2×）。
    let mut speed_row = div().flex().items_center().gap(px(2.));
    for (si, sp) in SPEEDS.into_iter().enumerate() {
        let active = (v.speed - sp).abs() < 0.01;
        let lbl = if (sp - sp.round()).abs() < 0.01 { format!("{}×", sp.round() as u32) } else { format!("{sp:.1}×") };
        speed_row = speed_row.child(chip(("v-spd", si), lbl, active).h(px(22.)).px(px(5.)).text_size(px(11.)).on_click(cx.listener(move |this, _, _, cx| {
            if let Some(v) = this.preview.as_mut().and_then(|p| p.video.as_mut()) {
                v.set_speed(sp);
            }
            cx.notify();
        })));
    }
    controls = controls.child(speed_row);

    // 静音开关与水平音量滑块。
    let vol_cell = v.vol_bar.clone();
    let vol_label = if v.muted || eff_vol <= 0.001 { tr!("静音", "Mute").to_owned() } else { format!("{:.0}%", eff_vol * 100.0) };
    controls = controls.child(
        div()
            .flex()
            .items_center()
            .gap(px(4.))
            .child(chip("v-mute", vol_label, !v.muted && eff_vol > 0.001).h(px(22.)).px(px(6.)).text_size(px(11.)).on_click(cx.listener(|this, _, _, cx| {
                if let Some(v) = this.preview.as_mut().and_then(|p| p.video.as_mut()) {
                    v.toggle_mute();
                }
                cx.notify();
            })))
            .child(
                div()
                    .id("v-vol-bar")
                    .relative()
                    .w(px(54.))
                    .h(px(18.))
                    .flex()
                    .items_center()
                    .cursor_pointer()
                    .tooltip(tip(tr!("拖动调节音量", "Drag to adjust volume")))
                    .child(
                        div()
                            .w_full()
                            .h(px(5.))
                            .rounded(px(3.))
                            .bg(rgb(control()))
                            .child(div().h_full().rounded(px(3.)).bg(rgb(accent())).w(relative(eff_vol))),
                    )
                    .child(
                        canvas(
                            move |b, window, _| {
                                vol_cell.set(b);
                                crate::touch::no_pan(window, b);
                            },
                            |_, (), _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if let Some(p) = &mut this.preview {
                                volume_at(p, ev.position);
                                p.drag = Some(Drag::VideoVolume);
                            }
                            cx.notify();
                        }),
                    ),
            ),
    );

    // 多音轨切换器（当容器包含至少 2 条音频流时显示）。
    if audio_streams.len() >= 2 {
        let cur_lbl = v.audio_track.map_or_else(|| tr!("音轨 ▾", "Track ▾").to_owned(), |idx| trf!("音轨 #{idx} ▾", "Track #{idx} ▾"));
        let track_cell = v.track_anchor.clone();
        let track_click = v.track_anchor.clone();
        controls = controls.child(
            chip("v-track", cur_lbl, v.audio_track.is_some())
                .relative()
                .child(canvas(move |b, _, _| track_cell.set(b), |_, (), _, _| {}).absolute().inset_0())
                .tooltip(tip(tr!("切换影片内嵌音轨", "Switch embedded audio stream")))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let Some(v) = this.preview.as_ref().and_then(|p| p.video.as_ref()) else { return };
                        let model = crate::menu::registry::build_video_tracks_menu(&video_menu_ctx(v));
                        let anchor = crate::menu::MenuAnchor::below_or_cursor(track_click.get(), ev.position);
                        this.open_context_menu("video-track-menu", anchor, model, cx);
                    }),
                ),
        );
    }

    controls = controls
        .child(chip("v-auto", tr!("选中即播放", "Play on select"), s.audio_autoplay).on_click(cx.listener(|this, _, _, cx| {
            this.settings.audio_autoplay = !this.settings.audio_autoplay;
            this.save_settings();
            cx.notify();
        })))
        .child(chip("v-loop", tr!("循环", "Loop"), s.looping).on_click(cx.listener(|this, _, _, cx| {
            this.settings.looping = !this.settings.looping;
            this.save_settings();
            cx.notify();
        })))
        .child(
            chip("v-next", tr!("自动下一个", "Auto next"), s.auto_next)
                .tooltip(tip(tr!("放完换到这一栏后面第一个影片（循环开着时不换）", "When done, go on to the next movie in this column (not while looping)")))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.auto_next = !this.settings.auto_next;
                    this.save_settings();
                    cx.notify();
                })),
        );
    if !v.scores.is_empty() {
        let label = if v.score.is_some() { tr!("有声 ▾", "Scored ▾") } else { tr!("无声 ▾", "Silent ▾") };
        let current = v.score.and_then(|i| v.scores.get(i)).map_or_else(|| tr!("不配音", "No score").to_owned(), score_label);
        let score_cell = v.score_anchor.clone();
        let score_click = v.score_anchor.clone();
        controls = controls.child(
            chip("v-score", label, v.score.is_some())
                .relative()
                .child(canvas(move |b, _, _| score_cell.set(b), |_, (), _, _| {}).absolute().inset_0())
                .tooltip(tip(trf!("配乐：{current}", "Score: {current}")))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        cx.stop_propagation();
                        let Some(v) = this.preview.as_ref().and_then(|p| p.video.as_ref()) else { return };
                        let model = crate::menu::registry::build_video_scores_menu(&video_menu_ctx(v));
                        let anchor = crate::menu::MenuAnchor::below_or_cursor(score_click.get(), ev.position);
                        this.open_context_menu("video-score-menu", anchor, model, cx);
                    }),
                ),
        );
        if v.pending.is_some() {
            controls = controls.child(small(tr!("正在载入配乐…", "Loading the score…")));
        }
        if let Some(e) = &v.score_error {
            controls = controls.child(div().flex_1().min_w_0().text_size(px(12.)).text_color(rgb(danger())).child(e.clone()));
        }
    }

    // 按精确 SAR/DAR 宽高比绘制视频帧。
    let frame_img = v.image.clone();
    let frame_canvas = canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            if let Some(img) = frame_img {
                let rect = fit_dar_rect(bounds, disp);
                window.with_content_mask(Some(ContentMask { bounds }), |window| {
                    let _ = window.paint_image(rect, Corners::default(), img, 0, false);
                });
            }
        },
    )
    .size_full();

    let mut screen = div()
        .id("v-screen")
        .relative()
        .flex_1()
        .min_h_0()
        .m(px(8.))
        .rounded(px(6.))
        .overflow_hidden()
        .bg(rgb(0x000000))
        .cursor_pointer()
        .child(frame_canvas)
        .on_click(cx.listener(|this, _, _, cx| {
            if let Some(p) = &mut this.preview {
                super::toggle_play(p);
            }
            cx.notify();
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                let Some(p) = &this.preview else { return };
                let Some(v) = &p.video else { return };
                let model = crate::menu::registry::build_preview_video_menu(&super::menu_ctx(p), &video_menu_ctx(v));
                this.open_context_menu("video-screen-menu", crate::menu::MenuAnchor::Cursor(ev.position), model, cx);
            }),
        );

    let err = v.player.as_ref().and_then(vnab_media::video::Player::error).or_else(|| v.open_error.clone());
    let notes = v.player.as_ref().map(vnab_media::video::Player::notes).unwrap_or_default();
    if err.is_some() || !notes.is_empty() {
        let mut bar = div()
            .absolute()
            .left(px(8.))
            .right(px(8.))
            .bottom(px(8.))
            .px(px(10.))
            .py(px(6.))
            .rounded(px(6.))
            .bg(rgba(0x000000cc))
            .flex()
            .flex_col()
            .gap(px(2.))
            .text_size(px(12.));
        if let Some(e) = err {
            bar = bar.child(div().text_color(rgb(danger())).child(e));
        }
        for n in notes {
            bar = bar.child(div().text_color(rgb(warning())).child(n));
        }
        screen = screen.child(bar);
    }

    let main_col = div().flex_1().min_w_0().h_full().flex().flex_col().child(controls).child(screen);
    div().size_full().flex().flex_row().child(main_col).child(video_studio_dock(this, v, cx)).into_any_element()
}

/// 构造视频音轨与配乐菜单上下文（音轨按钮、配乐按钮与视频画面右键共享，零重复逻辑）。
fn video_menu_ctx(v: &VideoState) -> crate::menu::VideoMenuCtx {
    let tracks = v
        .audio_streams()
        .into_iter()
        .map(|st| {
            let lang = if st.language.is_empty() { String::new() } else { format!(" [{}]", st.language) };
            let title = if st.title.is_empty() { String::new() } else { format!(" · {}", st.title) };
            (st.index, format!("#{} {} {}{lang}{title}", st.index, st.codec, st.detail), v.audio_track == Some(st.index))
        })
        .collect();
    let scores = v
        .scores
        .iter()
        .enumerate()
        .map(|(i, s)| {
            let lp = if s.looping { tr!("（循环）", " (looping)") } else { "" };
            (i, format!("{}{lp}", score_label(s)), v.score == Some(i))
        })
        .collect();
    crate::menu::VideoMenuCtx { tracks, track_auto: v.audio_track.is_none(), scores, score_silent: v.score.is_none() }
}

#[cfg(test)]
mod tests {
    use gpui::{Bounds, point, px, size};

    use super::fit_dar_rect;

    #[test]
    fn dar_fit_respects_anamorphic_ratio() {
        let b = Bounds::new(point(px(0.), px(0.)), size(px(800.), px(600.)));
        // 16:9 显示尺寸（如 720×480 配合 SAR 32:27 → 853×480）适配到 800×450 并垂直居中。
        let r = fit_dar_rect(b, (1600, 900));
        assert!((f32::from(r.size.width) - 800.0).abs() < 0.5);
        assert!((f32::from(r.size.height) - 450.0).abs() < 0.5);
        assert!((f32::from(r.origin.y) - 75.0).abs() < 0.5);
    }
}
