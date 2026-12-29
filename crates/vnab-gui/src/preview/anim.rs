//! 动画时序控制：支持引擎动画程序（帧步进、隐藏步、tick 速率、循环）、逐帧时长与固定帧率。
//! 纯计算逻辑，由主浏览器的 33 ms 轮询推进。
//!
//! 打开预览时校验动画程序：若 tick 速率非正数或步骤引用不存在的帧，
//! 则记录为错误（在预览属性区以警告色展示），并回退到固定帧率播放。
//!
//! 默认按游戏的数据放（程序、各帧的时长）。“固定帧率”（设置里的 `anim_fps`）是用户手动的值：引擎没给出时长的几帧不自动播放，
//! 用户点播放时才按它放。

use anyhow::{Result, ensure};
use vnab_core::browse::{AnimStep, Animation, Body};

pub const SPEED_MIN: f64 = 0.1;
pub const SPEED_MAX: f64 = 8.0;
pub const FPS_MIN: f64 = 1.0;
pub const FPS_MAX: f64 = 60.0;

/// 提取动画播放程序：优先使用引擎自带程序（`real = true`），否则按逐帧时长构造。
/// 若所有步骤均为 0 tick 则返回 `None`，改按固定帧率播放。
pub fn program_of(body: &Body) -> Result<Option<(Animation, bool)>> {
    let (anim, real, frames) = match body {
        Body::Animation { anim, frames } => (anim.clone(), true, frames.len()),
        Body::Image(frames) if frames.len() > 1 && frames.iter().any(|f| f.delay_ms > 0) => {
            let steps = frames.iter().enumerate().map(|(i, f)| AnimStep { frame: Some(i), ticks: f.delay_ms }).collect();
            (Animation { audio: None, steps, ticks_per_second: 1000.0, looping: false, loop_from: 0 }, false, frames.len())
        }
        _ => return Ok(None),
    };
    validated(anim, real, frames)
}

fn validated(anim: Animation, real: bool, frames: usize) -> Result<Option<(Animation, bool)>> {
    let tps = anim.ticks_per_second;
    ensure!(tps.is_finite() && tps > 0.0, "{}", trf!("动画程序的每秒 tick 数是 {tps}", "The animation program runs at {tps} ticks per second"));
    if let Some((i, f)) = anim.steps.iter().enumerate().find_map(|(i, s)| s.frame.filter(|f| *f >= frames).map(|f| (i, f))) {
        anyhow::bail!(
            "{}",
            trf!("动画程序第 {i} 步要显示第 {f} 帧，只有 {frames} 帧", "Step {i} of the animation program shows frame {f}; there are {frames}")
        );
    }
    ensure!(anim.steps.is_empty() || anim.loop_from < anim.steps.len(), "animation loop start {} of {} steps", anim.loop_from, anim.steps.len());
    Ok((anim.steps.iter().map(|s| u64::from(s.ticks)).sum::<u64>() > 0).then_some((anim, real)))
}

/// 动画预览的播放时钟状态。
pub struct Clock {
    pub program: Option<Animation>,
    /// 程序是否来自引擎自身（界面显示为“步 k/N”）；`false` 表示由逐帧时长生成。
    pub real: bool,
    /// 动画程序被停用的错误原因。
    pub problem: Option<String>,
    pub frames: usize,
    /// 当前程序步骤索引。
    pub step: usize,
    /// 当前展示帧索引（遇到隐藏步时保留上一帧索引）。
    pub frame: usize,
    /// 当前步骤是否隐藏画面。
    pub hidden: bool,
    pub playing: bool,
    /// 是否按动画程序播放（`false` 时按固定帧率轮播所有帧）。
    pub by_program: bool,
    /// 动画程序播放倍速（`1.0` 为原速）。
    pub speed: f64,
    /// 固定帧率（FPS）。
    pub fps: f64,
    /// “循环”开关：开启时强制循环本身不循环的动画程序。
    pub loop_all: bool,
    /// 当前步骤/帧已累计停留的秒数。
    acc: f64,
    sound: Option<vnab_media::audio::Player>,
    sound_failed: bool,
    elapsed: f64,
    boundaries: Vec<f64>,
}

impl Clock {
    #[must_use]
    pub fn new(body: &Body, frames: usize, autoplay: bool, fps: f64, loop_all: bool) -> Self {
        Self::with_program(program_of(body), frames, autoplay, fps, loop_all)
    }

    pub fn from_animation(anim: Animation, frames: usize, autoplay: bool, fps: f64, loop_all: bool) -> Self {
        Self::with_program(validated(anim, true, frames), frames, autoplay, fps, loop_all)
    }

    fn with_program(program: Result<Option<(Animation, bool)>>, frames: usize, autoplay: bool, fps: f64, loop_all: bool) -> Self {
        let (program, real, problem) = match program {
            Ok(Some((p, real))) => (Some(p), real, None),
            Ok(None) => (None, false, None),
            Err(e) => (None, false, Some(format!("{e:#}"))),
        };
        let mut c = Self {
            program,
            real,
            problem,
            frames,
            step: 0,
            frame: 0,
            hidden: false,
            playing: false,
            by_program: true,
            speed: 1.0,
            fps: fps.clamp(FPS_MIN, FPS_MAX),
            loop_all,
            acc: 0.0,
            sound: None,
            sound_failed: false,
            elapsed: 0.,
            boundaries: vec![],
        };
        if let Some(p) = c.program.as_mut()
            && let Some(a) = p.audio.as_ref()
        {
            let mut ticks = 0u64;
            let hz = p.ticks_per_second;
            c.boundaries.push(0.);
            for st in &p.steps {
                ticks += u64::from(st.ticks);
                c.boundaries.push(ticks as f64 / hz);
            }
            let ok = (8_000..=192_000).contains(&a.rate)
                && (1..=2).contains(&a.channels.len())
                && a.frames() > 0
                && a.loop_range.is_none()
                && a.channels.iter().all(|ch| ch.len() == a.frames() && ch.iter().all(|s| s.is_finite()))
                && (a.seconds() - c.boundaries.last().copied().unwrap_or(0.)).abs() <= 1. / f64::from(a.rate.max(1))
                && p.loop_from == 0;
            if !ok {
                p.audio = None;
                c.boundaries.clear();
                c.problem = Some(tr!("动画音轨与时序不匹配", "Animation audio does not match its timeline").into());
            }
        }
        c.apply_step();
        // 自动播放只按游戏的时序（引擎的程序、各帧的时长）；引擎没给时长的帧不自己挑一个帧率去放，等用户按“手动帧率”播放。
        c.playing = autoplay && c.program.is_some();
        c
    }

    /// 是否存在可播放动画（多帧或含有效动画程序）。
    #[must_use]
    pub fn animated(&self) -> bool {
        self.frames > 1 || self.program.is_some()
    }

    /// 当前是否处于按动画程序播放模式（而非固定帧率）。
    #[must_use]
    pub fn uses_program(&self) -> bool {
        self.by_program && self.program.is_some()
    }

    #[must_use]
    pub fn steps(&self) -> usize {
        self.program.as_ref().map_or(0, |p| p.steps.len())
    }

    fn looping(&self) -> bool {
        self.loop_all || (self.uses_program() && self.program.as_ref().is_some_and(|p| p.looping))
    }

    /// 当前步骤（或当前帧）应停留的秒数。
    #[must_use]
    pub fn wait(&self) -> f64 {
        match (&self.program, self.by_program) {
            (Some(p), true) => {
                let ticks = p.steps.get(self.step).map_or(0, |s| s.ticks);
                f64::from(ticks) / tps(p) / self.speed.clamp(SPEED_MIN, SPEED_MAX)
            }
            _ => 1.0 / self.fps.clamp(FPS_MIN, FPS_MAX),
        }
    }

    /// 返回步骤 `s` 的 `(帧索引, tick 数, 1× 下秒数)`；帧为 `None` 表示隐藏步。
    #[must_use]
    pub fn step_info(&self, s: usize) -> Option<(Option<usize>, u32, f64)> {
        let p = self.program.as_ref()?;
        let st = p.steps.get(s)?;
        Some((st.frame, st.ticks, f64::from(st.ticks) / tps(p)))
    }

    fn apply_step(&mut self) {
        if !self.uses_program() {
            self.hidden = false;
            return;
        }
        match self.program.as_ref().and_then(|p| p.steps.get(self.step)).map(|s| s.frame) {
            Some(Some(f)) => {
                self.frame = f;
                self.hidden = false;
            }
            Some(None) => self.hidden = true,
            None => {}
        }
    }

    /// 前进到下一步/下一帧；非循环动画抵达末尾时返回 `false`。
    fn next(&mut self) -> bool {
        if self.uses_program() {
            if self.step + 1 < self.steps() {
                self.step += 1;
            } else if self.looping() {
                // 跳回循环起点；起点之前的步骤仅作为片头播放一次。
                self.step = self.program.as_ref().map_or(0, |p| p.loop_from.min(p.steps.len().saturating_sub(1)));
            } else {
                return false;
            }
            self.apply_step();
        } else if self.frame + 1 < self.frames {
            self.frame += 1;
        } else if self.looping() {
            self.frame = 0;
        } else {
            return false;
        }
        true
    }

    pub fn synced(&self) -> bool {
        !self.boundaries.is_empty()
    }
    pub fn time(&self) -> f64 {
        self.elapsed
    }
    pub fn duration(&self) -> f64 {
        self.boundaries.last().copied().unwrap_or(0.)
    }
    pub fn timeline_position(&self) -> f32 {
        if self.duration() > 0. { (self.elapsed / self.duration()) as f32 } else { 0. }
    }
    fn position_at(&mut self, t: f64) {
        self.elapsed = t.clamp(0., self.duration());
        self.step = self.boundaries.partition_point(|&s| s <= self.elapsed).saturating_sub(1).min(self.steps().saturating_sub(1));
        self.acc = self.elapsed - self.boundaries[self.step];
        self.apply_step();
    }
    fn move_to(&mut self, seconds: f64) {
        if let Some(p) = &self.sound {
            p.seek(seconds);
            p.take_ended();
        }
        self.position_at(seconds);
    }
    pub fn seek_fraction(&mut self, frac: f64) {
        if self.synced() {
            self.set_playing(false);
            self.move_to(frac.clamp(0., 1.) * self.duration());
        }
    }
    pub fn set_playing(&mut self, on: bool) {
        if !self.synced() {
            self.playing = on;
            return;
        }
        if on && !self.playing && self.elapsed >= self.duration() {
            self.move_to(0.);
        }
        if let Some(p) = &self.sound {
            if on {
                p.set_looping(self.looping());
            }
            p.set_transport_playing(on);
            if !on && self.playing {
                self.position_at(p.seconds());
            }
        }
        self.playing = on;
    }
    fn sync_advance(&mut self, dt: f64) -> bool {
        if !self.playing {
            return false;
        }
        if self.sound.is_none() && !self.sound_failed {
            let pending = self.program.as_ref().and_then(|a| a.audio.clone());
            if let Some(a) = pending {
                match vnab_media::audio::Player::new(a) {
                    Ok(player) => {
                        player.seek(self.elapsed);
                        player.set_looping(self.looping());
                        player.set_transport_playing(true);
                        self.sound = Some(player);
                    }
                    Err(e) => {
                        self.sound_failed = true;
                        self.problem = Some(trf!("无法播放音效：{e:#}", "Cannot play animation audio: {e:#}"));
                    }
                }
            }
        }
        let looping = self.looping();
        let at = if let Some(p) = &self.sound {
            p.set_looping(looping);
            // A different producer can round the waveform to the nearest sample.
            // EOF still means the last visual step, not an indefinitely running timer.
            let at = p.seconds();
            if !looping && p.take_ended() && (self.duration() - at).abs() < 0.001 { self.duration() } else { at }
        } else if looping {
            (self.elapsed + dt.clamp(0., 1.)).rem_euclid(self.duration())
        } else {
            self.elapsed + dt.clamp(0., 1.)
        };
        self.position_at(at);
        if !looping && self.elapsed >= self.duration() {
            self.set_playing(false);
        }
        true // also redraw the time label when two steps have the same picture
    }

    /// 推进 `dt` 秒，返回画面是否发生变化。
    pub fn advance(&mut self, dt: f64) -> bool {
        if self.synced() {
            return self.sync_advance(dt);
        }
        if !self.playing || !self.animated() {
            return false;
        }
        self.acc += dt.clamp(0.0, 1.0);
        let mut changed = false;
        // 0 tick 步骤立即跳过；上限循环用于防止异常程序死循环。
        for _ in 0..10_000 {
            let w = self.wait();
            if self.acc < w {
                return changed;
            }
            self.acc -= w;
            if !self.next() {
                self.playing = false;
                self.acc = 0.0;
                return true;
            }
            changed = true;
        }
        self.acc = 0.0;
        changed
    }

    /// 判断是否已停在非循环动画的最后一步/最后一帧。
    #[must_use]
    pub fn at_end(&self) -> bool {
        !self.looping() && if self.uses_program() { self.step + 1 >= self.steps() } else { self.frame + 1 >= self.frames }
    }

    /// 切换播放/暂停；停在末尾后再次播放则从头开始。
    pub fn toggle(&mut self) {
        if self.synced() {
            self.set_playing(!self.playing);
            return;
        }
        if self.playing {
            self.playing = false;
            return;
        }
        if self.at_end() {
            self.step = 0;
            self.frame = 0;
            self.apply_step();
        }
        self.acc = 0.0;
        self.playing = self.animated();
    }

    /// 跳转到步骤 `s` 并暂停。
    pub fn goto_step(&mut self, s: usize) {
        if s < self.steps() {
            if self.synced() {
                self.set_playing(false);
                self.move_to(self.boundaries[s]);
                return;
            }
            self.step = s;
            self.acc = 0.0;
            self.playing = false;
            self.apply_step();
        }
    }

    /// 跳转到帧 `f` 并暂停；程序模式下定位到首个展示该帧的步骤。
    pub fn goto_frame(&mut self, f: usize) {
        if f >= self.frames {
            return;
        }
        if self.synced() {
            if let Some(i) = self.program.as_ref().and_then(|p| p.steps.iter().position(|s| s.frame == Some(f))) {
                self.goto_step(i);
            }
            return;
        }
        self.frame = f;
        self.hidden = false;
        self.playing = false;
        self.acc = 0.0;
        if let Some(s) = self.program.as_ref().and_then(|p| p.steps.iter().position(|st| st.frame == Some(f))) {
            self.step = s;
        }
    }

    /// 向前（`-1`）或向后（`+1`）步进并循环回绕，同时暂停播放。
    pub fn nudge(&mut self, delta: isize) {
        if self.uses_program() {
            let n = self.steps();
            self.goto_step(wrap(self.step, delta, n));
        } else if self.frames > 0 {
            self.goto_frame(wrap(self.frame, delta, self.frames));
        }
    }

    pub fn set_by_program(&mut self, on: bool) {
        if self.synced() {
            return;
        }
        self.by_program = on;
        self.acc = 0.0;
        self.apply_step();
    }

    /// 重置为按动画程序 1× 倍速并回到第 0 步。
    pub fn reset(&mut self) {
        if self.synced() {
            self.move_to(0.);
            return;
        }
        self.by_program = true;
        self.speed = 1.0;
        self.step = 0;
        self.acc = 0.0;
        self.apply_step();
    }

    /// 判断重置按钮当前是否会产生变化。
    #[must_use]
    pub fn can_reset(&self) -> bool {
        self.program.is_some() && (!self.by_program || (self.speed - 1.0).abs() > 1e-3)
    }

    /// 按当前播放时序生成 GIF 帧序列：`(帧索引或 None 空白帧, 厘秒)` 与是否循环；
    /// 连续同帧步骤合并，0 时长步骤折叠到后续步骤。
    #[must_use]
    pub fn sequence(&self) -> (Vec<(Option<usize>, f64)>, bool) {
        let raw: Vec<(Option<usize>, f64)> = match (&self.program, self.by_program) {
            (Some(p), true) => {
                let k = 100.0 / tps(p) / self.speed.clamp(SPEED_MIN, SPEED_MAX);
                p.steps.iter().map(|s| (s.frame, f64::from(s.ticks) * k)).collect()
            }
            _ => (0..self.frames).map(|i| (Some(i), 100.0 / self.fps.clamp(FPS_MIN, FPS_MAX))).collect(),
        };
        let mut merged: Vec<(Option<usize>, f64)> = Vec::new();
        for (img, cs) in raw {
            match merged.last_mut() {
                Some(m) if m.0 == img || m.1 <= 0.0 => {
                    m.0 = img;
                    m.1 += cs;
                }
                _ => merged.push((img, cs)),
            }
        }
        (merged, self.looping())
    }
}

fn tps(p: &Animation) -> f64 {
    p.ticks_per_second
}

fn wrap(cur: usize, delta: isize, n: usize) -> usize {
    if n == 0 {
        return 0;
    }
    let n = isize::try_from(n).unwrap_or(isize::MAX);
    let c = isize::try_from(cur).unwrap_or(0);
    usize::try_from((c + delta).rem_euclid(n)).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_core::browse::Frame;

    fn body(steps: &[(Option<usize>, u32)], looping: bool, frames: usize) -> Body {
        let frames = (0..frames).map(|_| Frame { width: 1, height: 1, channels: 4, pixels: vec![0; 4], delay_ms: 0 }).collect();
        let steps = steps.iter().map(|&(frame, ticks)| AnimStep { frame, ticks }).collect();
        Body::Animation { frames, anim: Animation { audio: None, steps, ticks_per_second: 10.0, looping, loop_from: 0 } }
    }

    #[test]
    fn looping_program_with_intro() {
        // 第 0 步为片头，循环从第 1 步重新开始。
        let mut b = body(&[(Some(0), 1), (Some(1), 1), (Some(2), 1)], true, 3);
        if let Body::Animation { anim, .. } = &mut b {
            anim.loop_from = 1;
        }
        let mut c = Clock::new(&b, 3, true, 12.0, false);
        let mut seen = vec![c.step];
        for _ in 0..5 {
            assert!(c.advance(0.1));
            seen.push(c.step);
        }
        assert_eq!(seen, [0, 1, 2, 1, 2, 1]);
        assert!(c.playing);
    }

    #[test]
    fn program_steps_hidden_and_stop() {
        // 10 ticks/s：步骤 0 显示帧 1（0.2 s），步骤 1 隐藏（0.1 s），步骤 2 显示帧 0（0.3 s）。
        let b = body(&[(Some(1), 2), (None, 1), (Some(0), 3)], false, 2);
        let mut c = Clock::new(&b, 2, true, 12.0, false);
        assert_eq!((c.step, c.frame, c.hidden, c.playing), (0, 1, false, true));
        assert!(!c.advance(0.15));
        assert!(c.advance(0.1));
        // 隐藏步下保留上一帧索引不变。
        assert_eq!((c.step, c.frame, c.hidden), (1, 1, true));
        assert!(c.advance(0.1));
        assert_eq!((c.step, c.frame, c.hidden), (2, 0, false));
        // 非循环模式停留在最后一步。
        assert!(c.advance(0.5));
        assert_eq!((c.step, c.playing), (2, false));
        assert!(c.at_end());
        // 末尾后再次播放从头开始。
        c.toggle();
        assert_eq!((c.step, c.frame, c.playing), (0, 1, true));
    }

    #[test]
    fn loop_setting_and_program_loop() {
        let b = body(&[(Some(0), 1), (Some(1), 1)], false, 2);
        let mut c = Clock::new(&b, 2, true, 12.0, true);
        c.advance(0.25);
        assert_eq!((c.step, c.playing), (0, true));
        let b = body(&[(Some(0), 1), (Some(1), 1)], true, 2);
        let mut c = Clock::new(&b, 2, true, 12.0, false);
        c.advance(0.25);
        assert_eq!((c.step, c.playing), (0, true));
        assert!(!c.at_end());
    }

    #[test]
    fn speed_and_fixed_rate() {
        let b = body(&[(Some(0), 10), (Some(1), 10)], false, 3);
        let mut c = Clock::new(&b, 3, true, 4.0, false);
        c.speed = 2.0;
        // 1× 下每步 1 s，2× 下每步 0.5 s。
        assert!((c.wait() - 0.5).abs() < 1e-9);
        assert!(c.advance(0.55));
        assert_eq!(c.step, 1);
        assert!(c.can_reset());
        // 固定帧率 4 FPS 播放全部帧，非循环时停在最后一帧。
        c.set_by_program(false);
        c.frame = 0;
        assert!((c.wait() - 0.25).abs() < 1e-9);
        c.advance(0.3);
        assert_eq!(c.frame, 1);
        c.advance(1.0);
        assert_eq!((c.frame, c.playing), (2, false));
        c.reset();
        assert!(c.uses_program() && (c.speed - 1.0).abs() < 1e-9 && !c.can_reset());
    }

    #[test]
    fn frame_delays_and_navigation() {
        let frames = vec![Frame { width: 1, height: 1, channels: 4, pixels: vec![0; 4], delay_ms: 50 }; 3];
        let b = Body::Image(frames);
        let mut c = Clock::new(&b, 3, false, 12.0, true);
        assert!(c.program.is_some() && !c.real && !c.playing);
        assert!((c.wait() - 0.05).abs() < 1e-9);
        c.nudge(-1);
        assert_eq!(c.frame, 2);
        c.goto_frame(1);
        assert_eq!((c.step, c.frame), (1, 1));
        // 全 0 时长程序回退到固定帧率。
        assert!(program_of(&body(&[(Some(0), 0)], true, 1)).unwrap().is_none());
        // 坏的程序：报出来，按固定帧率放。
        let mut bad = body(&[(Some(5), 1)], true, 2);
        assert!(program_of(&bad).is_err());
        assert!(Clock::new(&bad, 2, false, 12.0, false).problem.is_some());
        if let Body::Animation { anim, .. } = &mut bad {
            anim.steps[0].frame = Some(0);
            anim.ticks_per_second = 0.0;
        }
        assert!(program_of(&bad).is_err());
    }

    #[test]
    fn synced_pause_seek_and_replay() {
        let mut b = body(&[(Some(0), 1), (Some(0), 2), (Some(1), 1)], false, 2);
        let Body::Animation { anim, .. } = &mut b else { unreachable!() };
        anim.audio = Some(std::sync::Arc::new(vnab_core::browse::Audio { rate: 48000, channels: vec![vec![0.; 19200]], loop_range: None }));
        let mut c = Clock::new(&b, 2, false, 12., false);
        assert!(c.synced());
        c.sound_failed = true; // wall-clock fallback without opening a device
        c.toggle();
        c.advance(0.21);
        assert_eq!((c.step, c.frame, c.playing), (1, 0, true));
        c.toggle();
        assert!(!c.advance(0.2));
        assert!((c.time() - 0.21).abs() < 1e-12);
        c.seek_fraction(0.875);
        assert_eq!((c.step, c.frame, c.playing), (2, 1, false));
        c.toggle();
        c.advance(0.02);
        assert!((c.time() - 0.37).abs() < 1e-12); // last frame, not yet at EOF
        c.advance(0.2);
        assert!(!c.playing && c.time() == 0.4);
        c.toggle();
        assert_eq!((c.time(), c.step, c.frame, c.playing), (0., 0, 0, true));
        c.seek_fraction(0.5);
        c.seek_fraction(0.25);
        assert_eq!((c.time(), c.step, c.playing), (0.1, 1, false));
    }

    #[test]
    fn gif_sequence_merges() {
        let b = body(&[(Some(0), 1), (Some(0), 1), (None, 0), (Some(1), 2), (None, 1)], false, 2);
        let c = Clock::new(&b, 2, false, 12.0, false);
        let (seq, looping) = c.sequence();
        assert!(!looping);
        let rounded: Vec<(Option<usize>, i64)> = seq.iter().map(|&(f, cs)| (f, cs.round() as i64)).collect();
        assert_eq!(rounded, vec![(Some(0), 20), (Some(1), 20), (None, 10)]);
    }
}
