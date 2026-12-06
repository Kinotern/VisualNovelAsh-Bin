//! 音频预览视图：频谱图 / 波形图双视图（含左右声道泳道、循环区间与 Cue/Label 标记叠加）、
//! 频率与时间标尺、Log / Mel / Linear 频率轴、电平表、精确设备报错、播放/循环/自动连播控制
//! 及右侧 Studio 检视面板（属性 / 元数据 / 音轨与标记）。

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};

use gpui::{prelude::*, *};
use vnab_core::browse::{Audio, Frame};
use vnab_core::inspect::{InspectReport, MarkerKind, TimelineMarker};
use vnab_media::audio::Scale;
use vnab_studio::{DockGroup, DockTab, MarkerJumpFn, StudioTheme};

use super::{Drag, Preview, img_el, small, studio, tip};
use crate::app::Browser;
use crate::settings::Settings;
use crate::theme::*;

/// 频谱图与波形图的水平采样列数。
const SPEC_W: usize = 1024;
/// 单声道频谱泳道高度与泳道间距（与 `vnab_media::audio::spectrogram` 输出一致）。
const LANE_H: f32 = 300.0;
const LANE_GAP: f32 = 8.0;

/// 音频可视化视图模式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AudioViewMode {
    #[default]
    Spectrogram,
    Waveform,
}

/// 预计算的各声道波形峰值包络，跨 `SPEC_W` 列记录 `(min, max)`。
pub type WaveformPeaks = Vec<Vec<(f32, f32)>>;

pub fn spectrogram_image(a: &Audio, scale: Scale) -> anyhow::Result<Arc<RenderImage>> {
    let s = vnab_media::audio::spectrogram(a, SPEC_W, scale);
    let f = Frame { width: u32::try_from(s.width)?, height: u32::try_from(s.height)?, channels: 4, pixels: s.pixels, delay_ms: 0 };
    super::render_image(&f)
}

/// 在后台解码线程预计算各声道波形峰值包络。
#[must_use]
pub fn waveform_peaks(a: &Audio) -> Arc<WaveformPeaks> {
    Arc::new(vnab_media::audio::waveform_peaks(a, SPEC_W))
}

/// 格式化时长为 `m:ss`（或 `h:mm:ss`）；`tenths` 为真时保留 0.1 秒精度。
#[must_use]
pub fn clock(secs: f64, tenths: bool) -> String {
    let s = secs.max(0.0);
    let whole = s.floor() as u64;
    let (h, m, sec) = (whole / 3600, (whole / 60) % 60, whole % 60);
    let base = if h > 0 { format!("{h}:{m:02}:{sec:02}") } else { format!("{m}:{sec:02}") };
    if tenths { format!("{base}.{}", ((s - s.floor()) * 10.0).floor() as u64 % 10) } else { base }
}

/// 生成声道泳道名称：单声道 `M`，立体声 `L / R`，多声道按序号命名。
#[must_use]
pub fn lane_names(channels: usize) -> Vec<String> {
    match channels {
        1 => vec!["M".to_owned()],
        2 => vec!["L".to_owned(), "R".to_owned()],
        n => (1..=n).map(|i| i.to_string()).collect(),
    }
}

/// 为总时长生成时间刻度（秒），数量控制在约 10 个以内。
#[must_use]
pub fn time_ticks(total: f64) -> Vec<f64> {
    const STEPS: [f64; 14] = [0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 60.0, 120.0, 300.0, 600.0, 1800.0];
    if total <= 0.0 {
        return Vec::new();
    }
    let step = STEPS.iter().copied().find(|s| total / s <= 10.0).unwrap_or(3600.0);
    (0..).map(|i| f64::from(i) * step).take_while(|t| *t <= total + 1e-9).collect()
}

/// 生成低于 Nyquist 频率的频率刻度 `(Hz, 标签)`。
#[must_use]
pub fn freq_ticks(nyquist: f32) -> Vec<(f32, &'static str)> {
    [(50.0, "50"), (100.0, "100"), (200.0, "200"), (500.0, "500"), (1000.0, "1k"), (2000.0, "2k"), (5000.0, "5k"), (10000.0, "10k"), (20000.0, "20k")]
        .into_iter()
        .filter(|(f, _)| *f < nyquist * 0.98)
        .collect()
}

pub struct AudioState {
    pub audio: Arc<Audio>,
    pub player: Option<vnab_media::audio::Player>,
    /// 打开音频输出设备失败时的精确错误信息。
    pub player_error: Option<String>,
    pub spectrogram: Option<Arc<RenderImage>>,
    /// 预计算的各声道波形峰值包络（跨 `SPEC_W` 列的 `(min, max)`）。
    pub peaks: Arc<WaveformPeaks>,
    pub view_mode: AudioViewMode,
    /// 当前频谱图所使用的频率轴模式。
    pub scale: Scale,
    pending: Option<(Scale, Receiver<anyhow::Result<Arc<RenderImage>>>)>,
    pub position: f64,
    pub ended: bool,
    /// 延迟打开音频输出设备时应用的循环开关状态。
    looping: bool,
    /// 最近一次绘制的频谱/波形区域边界（用于点击跳转进度）。
    pub area: Rc<Cell<Bounds<Pixels>>>,
}

impl AudioState {
    pub fn new(audio: Arc<Audio>, spectrogram: Option<Arc<RenderImage>>, waveform: Option<Arc<WaveformPeaks>>, settings: &Settings) -> Self {
        let peaks = waveform.unwrap_or_else(|| waveform_peaks(&audio));
        let scale = settings.spectrum_scale;
        let mut s = Self {
            audio,
            player: None,
            player_error: None,
            spectrogram,
            peaks,
            view_mode: AudioViewMode::Spectrogram,
            scale,
            pending: None,
            position: 0.0,
            ended: false,
            looping: settings.looping,
            area: Rc::new(Cell::new(Bounds::default())),
        };
        // 仅在启用自动播放时立即打开音频输出设备，否则延迟到点击播放时再打开。
        if settings.audio_autoplay {
            s.set_playing(true);
        }
        if s.spectrogram.is_none() {
            s.rebuild(scale);
        }
        s
    }

    /// 首次播放时延迟打开音频输出设备，并应用当前循环状态与跳转位置。
    pub fn ensure_player(&mut self) -> Option<&vnab_media::audio::Player> {
        if self.player.is_none() {
            match vnab_media::audio::Player::new(self.audio.clone()) {
                Ok(p) => {
                    p.set_looping(self.looping);
                    if self.position > 0.0 {
                        p.seek(self.position);
                    }
                    self.player = Some(p);
                    self.player_error = None;
                }
                Err(e) => {
                    self.player_error = Some(format!("{e:#}"));
                }
            }
        }
        self.player.as_ref()
    }

    pub fn set_playing(&mut self, on: bool) {
        if on {
            if let Some(pl) = self.ensure_player() {
                pl.set_playing(true);
            }
            if self.player.is_some() {
                self.ended = false;
            }
        } else if let Some(pl) = &self.player {
            pl.set_playing(false);
        }
    }

    pub fn toggle_play(&mut self) {
        let playing = self.player.as_ref().is_some_and(vnab_media::audio::Player::playing);
        self.set_playing(!playing);
    }

    /// 取出待释放的频谱纹理。
    pub fn into_images(self) -> Option<Arc<RenderImage>> {
        self.spectrogram
    }

    /// 在后台线程按新频率轴重新生成频谱图。
    pub fn rebuild(&mut self, scale: Scale) {
        let (tx, rx) = channel();
        let a = self.audio.clone();
        std::thread::spawn(move || {
            let _ = tx.send(spectrogram_image(&a, scale));
        });
        self.pending = Some((scale, rx));
    }

    /// 更新播放进度、结束状态与异步频谱图；返回 `(是否重绘, 是否刚播放结束)`。
    pub fn tick(&mut self, settings: &Settings, cx: &mut App) -> (bool, bool) {
        let mut redraw = false;
        let mut ended = false;
        self.looping = settings.looping;
        if let Some((scale, rx)) = &self.pending
            && let Ok(r) = rx.try_recv()
        {
            let scale = *scale;
            self.pending = None;
            if let Ok(img) = r {
                if let Some(old) = self.spectrogram.replace(img) {
                    cx.drop_image(old, None);
                }
                self.scale = scale;
            }
            redraw = true;
        }
        if self.pending.is_none() && self.scale != settings.spectrum_scale {
            self.rebuild(settings.spectrum_scale);
        }
        if let Some(pl) = &self.player {
            pl.set_looping(settings.looping);
            let pos = pl.seconds();
            if (pos - self.position).abs() > 0.01 || pl.playing() {
                self.position = pos;
                redraw = true;
            }
            if pl.take_ended() {
                self.ended = true;
                ended = true;
                redraw = true;
            }
        }
        (redraw, ended)
    }

    pub fn seek(&mut self, seconds: f64) {
        if let Some(pl) = &self.player {
            pl.seek(seconds);
            self.position = pl.seconds();
            self.ended = false;
        } else {
            self.position = seconds.clamp(0.0, self.audio.seconds());
            self.ended = false;
        }
    }
}

/// 根据指针在频谱/波形区域的水平位置跳转播放进度。
pub fn seek_at(p: &mut Preview, pos: Point<Pixels>) {
    let Some(a) = &mut p.audio else { return };
    let b = a.area.get();
    let w = f32::from(b.size.width);
    if w <= 0.0 {
        return;
    }
    let f = f64::from(((f32::from(pos.x - b.left())) / w).clamp(0.0, 1.0));
    let total = a.audio.seconds();
    a.seek(f * total);
}

/// 汇总统一的时间轴标记（来自 `InspectReport::markers`，缺失时补充 `Audio::loop_range`）。
fn collect_audio_markers(a: &Audio, report: Option<&InspectReport>) -> Vec<TimelineMarker> {
    let mut out = report.map(|r| r.markers.clone()).unwrap_or_default();
    if let Some((s0, s1)) = a.loop_range
        && !out.iter().any(|m| m.kind == MarkerKind::Loop)
    {
        let rate = f64::from(a.rate.max(1));
        out.insert(
            0,
            TimelineMarker {
                label: tr!("循环区间", "Loop range").to_owned(),
                start_sec: s0 as f64 / rate,
                end_sec: Some(s1 as f64 / rate),
                start_sample: Some(s0),
                end_sample: Some(s1),
                kind: MarkerKind::Loop,
            },
        );
    }
    out
}

fn meter_width(channels: usize) -> f32 {
    (channels as f32 * 22. + 20.).max(64.)
}

fn level_meter(a: &AudioState) -> (Stateful<Div>, f32) {
    let levels = vnab_media::audio::levels(&a.audio, a.position);
    let w = meter_width(levels.len());
    let names = lane_names(levels.len());
    let mut bars = div().flex().gap(px(6.)).h_full();
    for (i, (rms, peak)) in levels.iter().enumerate() {
        let frac = |db: f32| ((db + 60.0) / 60.0).clamp(0.0, 1.0);
        let bar = div()
            .relative()
            .w(px(12.))
            .flex_1()
            .min_h_0()
            .rounded(px(2.))
            .bg(rgb(0x1a1a22))
            .child(div().absolute().bottom_0().left_0().w_full().h(relative(frac(*rms))).bg(rgb(0x30d158)))
            .child(div().absolute().left_0().w_full().h(px(2.)).bg(rgb(0xffd60a)).bottom(relative(frac(*peak))));
        let num = if *peak <= -100.0 { "-∞".to_owned() } else { format!("{:.0}", peak) };
        bars = bars.child(
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(2.))
                .h_full()
                .child(div().text_size(px(10.)).text_color(rgb(secondary())).child(names.get(i).cloned().unwrap_or_default()))
                .child(bar)
                .child(div().text_size(px(10.)).text_color(rgb(secondary())).child(num)),
        );
    }
    let el = div()
        .id("meter")
        .flex_none()
        .flex()
        .flex_col()
        .items_center()
        .w(px(w))
        .py(px(4.))
        .child(bars.flex_1().min_h_0())
        .child(div().text_size(px(9.5)).text_color(rgb(tertiary())).child("dBFS"))
        .tooltip(tip(tr!("电平：绿色 RMS，黄线峰值（−60…0 dBFS）", "Level: green RMS, yellow line peak (−60…0 dBFS)")));
    (el, w)
}

fn waveform_canvas(peaks: Arc<Vec<Vec<(f32, f32)>>>, st: StudioTheme) -> AnyElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            let bw = f32::from(bounds.size.width);
            let bh = f32::from(bounds.size.height);
            let ch = peaks.len();
            if bw <= 2.0 || bh <= 2.0 || ch == 0 {
                return;
            }
            let ox = f32::from(bounds.origin.x);
            let oy = f32::from(bounds.origin.y);
            let gap = 6.0;
            let lane_h = ((bh - gap * (ch.saturating_sub(1) as f32)) / ch as f32).max(8.0);
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for (c, cols) in peaks.iter().enumerate() {
                    let top = oy + c as f32 * (lane_h + gap);
                    let mid = top + lane_h * 0.5;
                    // 声道泳道底色与零电平中线。
                    window.paint_quad(fill(Bounds::new(point(px(ox), px(top)), size(px(bw), px(lane_h))), rgba(0xffffff06)));
                    window.paint_quad(fill(Bounds::new(point(px(ox), px(mid)), size(px(bw), px(1.0))), rgba(0xffffff22)));
                    // ±50% 振幅参考线。
                    for &f in &[0.25f32, 0.75] {
                        window.paint_quad(fill(Bounds::new(point(px(ox), px(top + lane_h * f)), size(px(bw), px(1.0))), rgba(0xffffff0e)));
                    }
                    let n = cols.len();
                    if n == 0 {
                        continue;
                    }
                    let step = bw / n as f32;
                    let col_w = step.max(1.0);
                    let half = lane_h * 0.46;
                    let fill_col = if c % 2 == 0 { st.accent } else { st.guide_line };
                    for (i, &(lo, hi)) in cols.iter().enumerate() {
                        let y0 = mid - hi.clamp(-1.0, 1.0) * half;
                        let y1 = mid - lo.clamp(-1.0, 1.0) * half;
                        let h = (y1 - y0).max(1.0);
                        window.paint_quad(fill(
                            Bounds::new(point(px(ox + i as f32 * step), px(y0)), size(px(col_w), px(h))),
                            rgba(StudioTheme::with_alpha(fill_col, 0xcc)),
                        ));
                    }
                }
            });
        },
    )
    .absolute()
    .size_full()
    .into_any_element()
}

fn audio_props_tab(this: &Browser, a: &AudioState, markers: &[TimelineMarker]) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let mut list = crate::scrollbar::area_with("audio-props-scroll", &p.studio.bot_scroll)
        .flex_1()
        .min_h_0()
        .w_full()
        .pr(px(crate::scrollbar::GUTTER))
        .p(px(8.))
        .flex()
        .flex_col()
        .gap(px(5.));

    let kv = |k: &'static str, v: String| {
        div()
            .flex()
            .items_start()
            .gap(px(6.))
            .child(div().flex_none().w(px(82.)).text_size(px(11.)).text_color(rgb(tertiary())).child(k))
            .child(div().flex_1().min_w_0().font_family(MONO_FONT).text_size(px(11.)).text_color(rgb(text())).child(v))
    };

    let ch = a.audio.channels.len();
    let ch_desc = match ch {
        1 => tr!("1 (单声道)", "1 (Mono)").to_owned(),
        2 => tr!("2 (立体声)", "2 (Stereo)").to_owned(),
        n => n.to_string(),
    };
    list = list
        .child(kv(tr!("采样率", "Sample rate"), format!("{} Hz", a.audio.rate)))
        .child(kv(tr!("声道数", "Channels"), ch_desc))
        .child(kv(tr!("总采样帧", "Frames"), vnab_core::log::count(a.audio.frames())))
        .child(kv(tr!("时长", "Duration"), format!("{} ({:.3} s)", clock(a.audio.seconds(), true), a.audio.seconds())));

    if let Some((s0, s1)) = a.audio.loop_range {
        let rate = f64::from(a.audio.rate.max(1));
        list = list.child(kv(tr!("循环区间", "Loop range"), format!("{s0}..{s1} ({:.3} s – {:.3} s)", s0 as f64 / rate, s1 as f64 / rate)));
    }
    if !markers.is_empty() {
        list = list.child(kv(tr!("时间标记", "Markers"), markers.len().to_string()));
    }
    if let Some(err) = &a.player_error {
        list = list.child(div().pt(px(2.)).text_size(px(11.)).text_color(rgb(warning())).child(trf!("输出设备：{err}", "Output device: {err}")));
    }
    if !p.content.notes.is_empty() {
        list = list.child(div().my(px(4.)).h(px(1.)).bg(rgb(border())));
        for n in &p.content.notes {
            let (label, value, _) = vnab_core::browse::split_prop(n);
            list = list.child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .child(
                        div()
                            .flex_none()
                            .w(px(82.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(px(11.))
                            .text_color(rgb(tertiary()))
                            .child(label.unwrap_or(tr!("说明", "Note")).to_owned()),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .font_family(MONO_FONT)
                            .text_size(px(11.))
                            .text_color(rgb(secondary()))
                            .child(value.to_owned()),
                    ),
            );
        }
    }
    list.into_any_element()
}

fn audio_studio_dock(this: &Browser, a: &AudioState, markers: &[TimelineMarker], cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    if !this.settings.studio_dock {
        return studio::dock_collapsed_rail(tr!("音频", "Audio"), cx);
    }
    let st = crate::theme::studio();
    let width = this.settings.studio_dock_w;
    let rep = p.content.inspect.as_deref();
    let meta_cnt: usize = rep.map_or(0, |r| r.sections.iter().map(|s| s.rows.len()).sum());
    let mut meta_tab = DockTab::new("au-meta", tr!("元数据", "Metadata"));
    if meta_cnt > 0 {
        meta_tab = meta_tab.with_badge(meta_cnt.to_string());
    }
    let mut trk_tab = DockTab::new("au-tracks", tr!("轨道与标记", "Tracks & Markers"));
    if !markers.is_empty() {
        trk_tab = trk_tab.with_badge(markers.len().to_string());
    }
    let tabs = vec![DockTab::new("au-props", tr!("属性", "Properties")), meta_tab, trk_tab];
    let active = p.studio.audio_tab.min(2);
    let group = DockGroup::new("audio-dock", tabs, active, false);
    let weak_tab = cx.entity().downgrade();
    let header = vnab_studio::render_dock_group_header(
        &group,
        st,
        Some(studio::dock_hide_button(cx)),
        move |idx, _, cx| {
            let _ = weak_tab.update(cx, |this, cx| {
                if let Some(p) = &mut this.preview {
                    p.studio.audio_tab = idx;
                }
                cx.notify();
            });
        },
        None,
    );

    let weak_jump = cx.entity().downgrade();
    let jump_fn: MarkerJumpFn = Rc::new(move |sec, _, cx| {
        let _ = weak_jump.update(cx, |this, cx| {
            if let Some(a) = this.preview.as_mut().and_then(|p| p.audio.as_mut()) {
                a.seek(sec);
            }
            cx.notify();
        });
    });

    let body: AnyElement = match active {
        0 => audio_props_tab(this, a, markers),
        1 => studio::render_meta_panel(this, rep, &p.content.notes, &p.studio.bot_scroll, "audio-meta-scroll", Some(jump_fn), cx),
        _ => {
            let ch_names = lane_names(a.audio.channels.len());
            let mut panel = crate::scrollbar::area_with("audio-tracks-scroll", &p.studio.bot_scroll)
                .flex_1()
                .min_h_0()
                .w_full()
                .pr(px(crate::scrollbar::GUTTER))
                .flex()
                .flex_col();

            let mut tracks_box = div().p(px(8.)).border_b_1().border_color(rgb(border())).flex().flex_col().gap(px(4.));
            tracks_box = tracks_box
                .child(div().text_size(px(11.)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(secondary())).child(tr!("声道轨道", "Audio Channels")));
            for (ci, cname) in ch_names.iter().enumerate() {
                tracks_box = tracks_box.child(
                    div()
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(4.))
                        .bg(rgb(st.panel_alt))
                        .flex()
                        .items_center()
                        .justify_between()
                        .font_family(MONO_FONT)
                        .text_size(px(11.))
                        .child(format!("Ch {} ({cname})", ci + 1))
                        .child(div().text_color(rgb(secondary())).child(format!("{} Hz · f32", a.audio.rate))),
                );
            }
            panel = panel.child(tracks_box);
            if markers.is_empty() {
                panel = panel.child(
                    div().p(px(10.)).text_size(px(11.5)).text_color(rgb(tertiary())).child(tr!("此音频不包含循环或 Cue 标记", "No loop or cue markers")),
                );
            } else {
                panel = panel.child(vnab_studio::render_markers_list(markers, st, Some(jump_fn)));
            }
            panel.into_any_element()
        }
    };

    vnab_studio::render_dock_shell("audio-studio-dock", width, st)
        .relative()
        .child(header)
        .child(div().flex_1().min_h_0().w_full().flex().flex_col().child(body))
        .child(studio::dock_resize_handle(width, cx))
        .into_any_element()
}

pub fn view(this: &Browser, cx: &mut Context<Browser>) -> AnyElement {
    let Some(p) = &this.preview else { return div().into_any_element() };
    let Some(a) = p.audio.as_ref() else { return div().into_any_element() };
    let st = crate::theme::studio();
    let total = a.audio.seconds();
    let playing = a.player.as_ref().is_some_and(vnab_media::audio::Player::playing);
    let frac = if total > 0. { (a.position / total).clamp(0.0, 1.0) } else { 0. };
    let s = &this.settings;
    let markers = collect_audio_markers(&a.audio, p.content.inspect.as_deref());

    let mut controls = div()
        .flex()
        .items_center()
        .gap_2()
        .px(px(10.))
        .py(px(6.))
        .flex_wrap()
        .child(chip("a-play", if playing { tr!("暂停", "Pause") } else { tr!("播放", "Play") }, playing).on_click(cx.listener(|this, _, _, cx| {
            if let Some(p) = &mut this.preview {
                super::toggle_play(p);
            }
            cx.notify();
        })))
        .child(chip("a-stop", tr!("停止", "Stop"), false).on_click(cx.listener(|this, _, _, cx| {
            if let Some(a) = this.preview.as_mut().and_then(|p| p.audio.as_mut()) {
                a.set_playing(false);
                a.seek(0.0);
            }
            cx.notify();
        })))
        .child(small(format!("{} / {}", clock(a.position, false), clock(total, false))))
        .child(div().w(px(1.)).h(px(16.)).bg(rgb(border())))
        .child(chip("a-mode-spec", tr!("频谱", "Spectrogram"), a.view_mode == AudioViewMode::Spectrogram).on_click(cx.listener(|this, _, _, cx| {
            if let Some(a) = this.preview.as_mut().and_then(|p| p.audio.as_mut()) {
                a.view_mode = AudioViewMode::Spectrogram;
            }
            cx.notify();
        })))
        .child(chip("a-mode-wave", tr!("波形", "Waveform"), a.view_mode == AudioViewMode::Waveform).on_click(cx.listener(|this, _, _, cx| {
            if let Some(a) = this.preview.as_mut().and_then(|p| p.audio.as_mut()) {
                a.view_mode = AudioViewMode::Waveform;
            }
            cx.notify();
        })))
        .child(div().flex_1())
        .child(
            chip("a-auto", tr!("选中即播放", "Play on select"), s.audio_autoplay)
                .tooltip(tip(tr!("选中声音 / 影片就开始放", "Start sounds / movies when selected")))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.audio_autoplay = !this.settings.audio_autoplay;
                    this.save_settings();
                    cx.notify();
                })),
        )
        .child(chip("a-loop", tr!("循环", "Loop"), s.looping).on_click(cx.listener(|this, _, _, cx| {
            this.settings.looping = !this.settings.looping;
            this.save_settings();
            cx.notify();
        })))
        .child(
            chip("a-next", tr!("自动下一个", "Auto next"), s.auto_next)
                .tooltip(tip(tr!("放完换到这一栏后面第一个声音（循环开着时不换）", "When done, go on to the next sound in this column (not while looping)")))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.settings.auto_next = !this.settings.auto_next;
                    this.save_settings();
                    cx.notify();
                })),
        );
    let busy = a.pending.is_some();
    if a.view_mode == AudioViewMode::Spectrogram {
        for (i, sc) in Scale::ALL.into_iter().enumerate() {
            controls = controls.child(chip(("a-scale", i), sc.name(), s.spectrum_scale == sc).on_click(cx.listener(move |this, _, _, cx| {
                this.settings.spectrum_scale = sc;
                this.save_settings();
                cx.notify();
            })));
        }
        if busy {
            controls = controls.child(small(tr!("计算频谱…", "Computing…")));
        }
    }

    // 频谱/波形舞台：含声道泳道、循环区间阴影、Cue 标记与播放头。
    let ch = a.audio.channels.len().max(1);
    let total_h = ch as f32 * LANE_H + (ch as f32 - 1.0) * LANE_GAP;
    let nyquist = a.audio.rate as f32 / 2.0;
    let names = lane_names(ch);
    let axis_scale = if a.spectrogram.is_some() { a.scale } else { s.spectrum_scale };
    let cell = a.area.clone();
    let mut spec = div()
        .id("spectrum")
        .relative()
        .flex_1()
        .h_full()
        .overflow_hidden()
        .bg(rgb(0x0a0a10))
        .cursor_pointer()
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
                    p.drag = Some(Drag::SeekAudio);
                }
                cx.notify();
            }),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                cx.stop_propagation();
                super::open_preview_menu(this, ev.position, cx);
            }),
        );

    match a.view_mode {
        AudioViewMode::Spectrogram => {
            if let Some(img) = a.spectrogram.clone() {
                spec = spec.child(img_el(img).absolute().size_full().object_fit(ObjectFit::Fill));
            }
        }
        AudioViewMode::Waveform => {
            spec = spec.child(waveform_canvas(a.peaks.clone(), st));
        }
    }

    // 叠加绿色循环区间阴影及带标签的 Cue/Label 竖向标记线。
    if total > 0.0 {
        for (mi, m) in markers.iter().enumerate() {
            let x0 = (m.start_sec / total).clamp(0.0, 1.0) as f32;
            match m.kind {
                MarkerKind::Loop => {
                    let x1 = m.end_sec.map_or(1.0, |e| (e / total).clamp(0.0, 1.0)) as f32;
                    let w_rel = (x1 - x0).max(0.002);
                    spec = spec.child(
                        div()
                            .id(("a-loop-span", mi))
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(relative(x0))
                            .w(relative(w_rel))
                            .bg(rgba(st.loop_fill))
                            .border_l_2()
                            .border_r_2()
                            .border_color(rgb(st.success))
                            .child(
                                div()
                                    .absolute()
                                    .top(px(3.))
                                    .left(px(4.))
                                    .px(px(4.))
                                    .py(px(1.))
                                    .rounded(px(3.))
                                    .bg(rgba(StudioTheme::with_alpha(st.success, 0xd8)))
                                    .text_size(px(9.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(0x0a0a0a))
                                    .child(vnab_core::text::truncate(&m.label, 24)),
                            ),
                    );
                }
                MarkerKind::Cue | MarkerKind::Chapter | MarkerKind::Label => {
                    let col = if m.kind == MarkerKind::Cue { st.warn } else { st.accent_text };
                    spec = spec.child(
                        div().id(("a-cue-mark", mi)).absolute().top_0().bottom_0().left(relative(x0)).w(px(1.5)).bg(rgb(col)).child(
                            div()
                                .absolute()
                                .top(px(20.))
                                .left(px(3.))
                                .px(px(4.))
                                .py(px(1.))
                                .rounded(px(3.))
                                .bg(rgba(StudioTheme::with_alpha(col, 0xd0)))
                                .whitespace_nowrap()
                                .text_size(px(9.5))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0x0a0a0a))
                                .child(vnab_core::text::truncate(&m.label, 20)),
                        ),
                    );
                }
            }
        }
    }

    let mut axis = div().relative().w(px(40.)).h_full().flex_none();
    for c in 0..ch {
        let top = c as f32 * (LANE_H + LANE_GAP);
        spec = spec.child(
            div()
                .absolute()
                .left(px(4.))
                .top(relative((top + 4.0) / total_h))
                .px(px(4.))
                .rounded(px(3.))
                .bg(rgba(0x00000088))
                .text_size(px(11.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(0xffffff))
                .child(names.get(c).cloned().unwrap_or_default()),
        );
        if a.view_mode == AudioViewMode::Spectrogram {
            for (f, label) in freq_ticks(nyquist) {
                let y = top + (1.0 - axis_scale.position(f, nyquist)) * LANE_H;
                let rel_y = y / total_h;
                spec = spec.child(div().absolute().left_0().right_0().h(px(1.)).bg(rgba(0xffffff14)).top(relative(rel_y)));
                axis = axis.child(div().absolute().right(px(4.)).top(relative(rel_y)).mt(px(-7.)).text_size(px(10.)).text_color(rgb(tertiary())).child(label));
            }
        } else {
            for (pos_f, label) in [(0.08f32, "+1"), (0.5, "0"), (0.92, "−1")] {
                let rel_y = (top + pos_f * LANE_H) / total_h;
                axis = axis.child(div().absolute().right(px(4.)).top(relative(rel_y)).mt(px(-6.)).text_size(px(9.5)).text_color(rgb(tertiary())).child(label));
            }
        }
    }
    spec = spec.child(div().absolute().top_0().bottom_0().w(px(2.)).bg(rgb(0xffffff)).left(relative(frac as f32)));
    if let Some(err) = &a.player_error {
        spec = spec.child(
            div()
                .absolute()
                .bottom_2()
                .left_2()
                .right_2()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(4.))
                .bg(rgba(0x000000cc))
                .text_size(px(11.5))
                .text_color(rgb(warning()))
                .child(err.clone()),
        );
    }

    let (meter_el, meter_w) = level_meter(a);
    let mut times = div().relative().h(px(16.)).ml(px(40.)).mr(px(meter_w)).overflow_hidden();
    for t in time_ticks(total) {
        let x = if total > 0.0 { (t / total).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let label = div().text_size(px(10.)).whitespace_nowrap().text_color(rgb(tertiary())).child(clock(t, total < 10.0));
        let tick = div().w(px(1.)).h(px(5.)).bg(rgb(tertiary()));
        let item = if x > 0.92 {
            div().absolute().right(relative(1.0 - x)).top_0().flex().items_start().gap(px(2.)).child(label).child(tick)
        } else {
            div().absolute().left(relative(x)).top_0().flex().items_start().gap(px(2.)).child(tick).child(label)
        };
        times = times.child(item);
    }
    let body = div()
        .flex_1()
        .min_h_0()
        .mx(px(8.))
        .mt(px(4.))
        .flex()
        .flex_col()
        .child(div().flex_1().min_h_0().flex().child(axis).child(spec).child(meter_el))
        .child(times);
    let main_col = div().flex_1().min_w_0().h_full().flex().flex_col().pb(px(6.)).child(controls).child(body);
    div().size_full().flex().flex_row().child(main_col).child(audio_studio_dock(this, a, &markers, cx)).into_any_element()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use vnab_core::browse::{Audio, Frame};

    use super::{AudioState, clock, freq_ticks, lane_names, time_ticks, waveform_peaks};
    use crate::settings::Settings;

    #[test]
    fn clock_format() {
        assert_eq!(clock(0.0, false), "0:00");
        assert_eq!(clock(65.4, false), "1:05");
        assert_eq!(clock(3725.0, false), "1:02:05");
        assert_eq!(clock(-3.0, false), "0:00");
        assert_eq!(clock(2.36, true), "0:02.3");
    }

    #[test]
    fn ticks_and_lanes() {
        assert_eq!(time_ticks(0.0), Vec::<f64>::new());
        assert_eq!(time_ticks(3.0), vec![0.0, 0.5, 1.0, 1.5, 2.0, 2.5, 3.0]);
        assert_eq!(time_ticks(95.0).len(), 10);
        assert_eq!(freq_ticks(11025.0).last().map(|t| t.1), Some("10k"));
        assert_eq!(freq_ticks(22050.0).last().map(|t| t.1), Some("20k"));
        assert_eq!(lane_names(2), ["L", "R"]);
        assert_eq!(lane_names(3), ["1", "2", "3"]);
    }

    #[test]
    fn precomputed_peaks_reused_and_player_lazy_when_autoplay_off() {
        let audio = Arc::new(Audio { rate: 44_100, channels: vec![vec![0.25, -0.5, 0.75, -0.25]], loop_range: None });
        let peaks = waveform_peaks(&audio);
        let dummy = super::super::render_image(&Frame { width: 1, height: 1, channels: 4, pixels: vec![0, 0, 0, 255], delay_ms: 0 }).ok();
        let mut settings = Settings::default();
        settings.audio_autoplay = false;
        let mut state = AudioState::new(audio, dummy, Some(peaks.clone()), &settings);
        assert!(Arc::ptr_eq(&state.peaks, &peaks));
        assert!(state.player.is_none());
        assert!(state.player_error.is_none());
        state.seek(0.000_05);
        assert!((state.position - 0.000_05).abs() < 1e-6);
    }
}
