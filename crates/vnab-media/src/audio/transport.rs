//! Generation-stamped PCM cursor shared between controls and the output device.
use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use vnab_core::browse::Audio;

#[derive(Clone, Copy, Default)]
struct Transport {
    sample: f64,
    playing: bool,
    looping: bool,
    ended: bool,
    generation: u64,
}
impl Transport {
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
    }
    fn seek(&mut self, sample: f64) {
        self.sample = sample;
        self.ended = false;
        self.invalidate();
    }
    fn play(&mut self, playing: bool) {
        if self.playing != playing {
            self.playing = playing;
            if playing {
                self.ended = false;
            }
            self.invalidate();
        }
    }
    fn set_looping(&mut self, looping: bool) {
        if self.looping != looping {
            self.looping = looping;
            self.invalidate();
        }
    }
}
pub struct Player {
    _stream: cpal::Stream,
    state: Arc<Mutex<Transport>>,
    rate: u32,
    total: usize,
}

impl Player {
    pub fn new(audio: Arc<Audio>) -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().context(tr!("没有可用的音频输出设备", "No audio output device available"))?;
        let config = device.default_output_config().context(tr!("读取音频输出设置失败", "Failed to read the audio output config"))?;
        let out_ch = usize::from(config.channels());
        let step = f64::from(audio.rate) / f64::from(config.sample_rate());
        let stream_config = config.config();
        let state = Arc::new(Mutex::new(Transport::default()));
        let transport = state.clone();
        let total = audio.frames();
        let rate = audio.rate;
        let err = |e| eprintln!("{}", trf!("音频输出出错：{e}", "Audio output error: {e}"));
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => {
                device.build_output_stream::<f32, _, _>(stream_config, move |out, _| fill(out, out_ch, &audio, &transport, step, |x| x), err, None)
            }
            cpal::SampleFormat::I16 => device.build_output_stream::<i16, _, _>(
                stream_config,
                move |out, _| fill(out, out_ch, &audio, &transport, step, |x| (x.clamp(-1., 1.) * 32767.) as i16),
                err,
                None,
            ),
            other => bail!(trf!("不支持的输出采样格式 {other:?}", "Unsupported output sample format {other:?}")),
        }
        .context(tr!("打开音频输出失败", "Failed to open the audio output"))?;
        stream.play().context(tr!("启动音频输出失败", "Failed to start the audio output"))?;
        Ok(Self { _stream: stream, state, rate, total })
    }
    fn lock(&self) -> MutexGuard<'_, Transport> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
    pub fn set_looping(&self, on: bool) {
        self.lock().set_looping(on);
    }
    pub fn take_ended(&self) -> bool {
        std::mem::take(&mut self.lock().ended)
    }
    pub fn playing(&self) -> bool {
        self.lock().playing
    }
    pub fn set_playing(&self, on: bool) {
        let mut p = self.lock();
        if on && self.total > 0 && p.sample >= self.total as f64 - f64::from(self.rate) * 0.01 {
            p.seek(0.);
        }
        p.play(on);
    }
    /// Exact transport control for synchronized animation, without near-end auto-rewind.
    pub fn set_transport_playing(&self, on: bool) {
        self.lock().play(on);
    }
    pub fn seconds(&self) -> f64 {
        self.lock().sample / f64::from(self.rate.max(1))
    }
    pub fn seek(&self, seconds: f64) {
        if seconds.is_finite() {
            self.lock().seek((seconds * f64::from(self.rate)).clamp(0., self.total as f64));
        }
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.lock().play(false);
    }
}

/// 写入一帧输出样本：单声道复制到所有输出声道，多声道按序对应，超出源声道数填静音。
fn write_frame<T: Copy + Default>(frame: &mut [T], src: &Audio, i: usize, j: usize, k: f32, conv: &impl Fn(f32) -> T) {
    if src.channels.len() == 1 {
        let data = &src.channels[0];
        let v = conv(data[i] + (data[j] - data[i]) * k);
        frame.fill(v);
        return;
    }
    for (c, o) in frame.iter_mut().enumerate() {
        if let Some(data) = src.channels.get(c) {
            *o = conv(data[i] + (data[j] - data[i]) * k);
        } else {
            *o = T::default();
        }
    }
}

fn fill<T: Copy + Default>(out: &mut [T], out_ch: usize, src: &Audio, state: &Mutex<Transport>, step: f64, conv: impl Fn(f32) -> T) {
    // Never block the real-time callback on a UI action.
    let snapshot = state.try_lock().ok().map(|s| *s);
    let Some(snapshot) = snapshot.filter(|s| s.playing) else {
        out.fill(T::default());
        return;
    };
    let total = src.channels.iter().map(Vec::len).min().unwrap_or(0);
    let mut pos = snapshot.sample;
    let mut ended = out_ch == 0 || total == 0 || !step.is_finite() || step <= 0.;
    if ended {
        out.fill(T::default());
    } else {
        let bounds =
            snapshot.looping.then(|| src.loop_range.filter(|&(a, b)| a < b && b <= total as u64).map_or((0, total), |(a, b)| (a as usize, b as usize)));
        for frame in out.chunks_mut(out_ch) {
            if let Some((a, b)) = bounds
                && pos >= b as f64
            {
                pos = a as f64 + (pos - a as f64).rem_euclid((b - a) as f64);
            }
            let i = pos as usize;
            if i >= total {
                frame.fill(T::default());
                ended = true;
                continue;
            }
            let j = match bounds {
                Some((a, b)) if i + 1 >= b && i >= a => a,
                _ => (i + 1).min(total - 1),
            };
            write_frame(frame, src, i, j, (pos - i as f64).clamp(0., 1.) as f32, &conv);
            pos += step;
        }
    }
    // Discard stale samples, cursor and EOF together. There was no lock held
    // during sample conversion; UI may have paused, dragged, or restarted.
    if let Ok(mut current) = state.try_lock()
        && current.generation == snapshot.generation
    {
        current.sample = pos.min(total as f64);
        if ended {
            current.playing = false;
            current.ended = true;
        }
    } else {
        out.fill(T::default());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn state(playing: bool, looping: bool) -> Mutex<Transport> {
        Mutex::new(Transport { playing, looping, ..Default::default() })
    }
    fn clip() -> Audio {
        Audio { rate: 48000, channels: vec![vec![0.125, 0.25, 0.375, 0.5]], loop_range: None }
    }
    #[test]
    fn animation_pause_scrub_and_restart() {
        let st = state(true, false);
        let src = clip();
        let render = || {
            let mut out = [0.; 2];
            fill(&mut out, 1, &src, &st, 1., |s| s);
            out
        };
        assert_eq!(render(), [0.125, 0.25]);
        st.lock().unwrap().play(false);
        assert_eq!(render(), [0., 0.]);
        assert_eq!(st.lock().unwrap().sample, 2.);
        st.lock().unwrap().seek(1.);
        st.lock().unwrap().seek(3.);
        assert_eq!(render(), [0., 0.]);
        st.lock().unwrap().play(true);
        assert_eq!(render(), [0.5, 0.]);
        assert!(st.lock().unwrap().ended);
        st.lock().unwrap().seek(0.);
        st.lock().unwrap().play(true);
        assert_eq!(render(), [0.125, 0.25]);
    }
    #[test]
    fn controls_discard_an_in_flight_block_and_its_eof() {
        let src = clip();
        for op in ["pause", "seek", "replay"] {
            let st = state(true, false);
            st.lock().unwrap().seek(3.);
            let mut out = [9.; 4];
            let first = Cell::new(true);
            // Interrupt conversion of the last sample before the old EOF.
            fill(&mut out, 1, &src, &st, 1., |x| {
                if first.replace(false) {
                    let mut p = st.lock().unwrap();
                    match op {
                        "pause" => p.play(false),
                        "seek" => {
                            p.seek(1.);
                            p.seek(2.);
                        }
                        _ => {
                            p.play(false);
                            p.seek(0.);
                            p.play(true);
                        }
                    }
                }
                x
            });
            assert_eq!(out, [0.; 4], "{op}: stale audio");
            let now = *st.lock().unwrap();
            assert!(!now.ended, "{op}: stale EOF");
            assert_eq!(now.playing, op != "pause");
            assert_eq!(
                now.sample,
                match op {
                    "pause" => 3.,
                    "seek" => 2.,
                    _ => 0.,
                }
            );
            let mut next = [0.];
            fill(&mut next, 1, &src, &st, 1., |x| x);
            assert_eq!(
                next,
                match op {
                    "pause" => [0.],
                    "seek" => [0.375],
                    _ => [0.125],
                }
            );
        }
    }
    #[test]
    fn fill_loop_range_seek_and_channels() {
        let make_state = || state(true, true);
        // loop_range = [2, 5)：前奏 0, 1 后在 2, 3, 4 循环。
        let a = Audio { rate: 48_000, channels: vec![vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0]], loop_range: Some((2, 5)) };
        let s = make_state();
        let mut out = vec![0f32; 9];
        fill(&mut out, 1, &a, &s, 1.0, |x| x);
        assert_eq!(out, vec![0.0, 1.0, 2.0, 3.0, 4.0, 2.0, 3.0, 4.0, 2.0]);

        // Seek keeps the loop and changes the sample cursor.
        s.lock().unwrap().seek(1.);
        let mut out2 = vec![0f32; 4];
        fill(&mut out2, 1, &a, &s, 1.0, |x| x);
        assert_eq!(out2, vec![1.0, 2.0, 3.0, 4.0]);

        // 2 声道输出到 6 声道（5.1）：前两声道按序映射，其余填静音 0.0。
        let stereo = Audio { rate: 48_000, channels: vec![vec![0.25, 0.5], vec![-0.25, -0.5]], loop_range: None };
        let s51 = make_state();
        s51.lock().unwrap().set_looping(false);
        let mut out51 = vec![9.0f32; 12];
        fill(&mut out51, 6, &stereo, &s51, 1.0, |x| x);
        assert_eq!(out51, vec![0.25, -0.25, 0.0, 0.0, 0.0, 0.0, 0.5, -0.5, 0.0, 0.0, 0.0, 0.0]);

        // 单声道输出到 6 声道：复制到全部声道。
        let mono = Audio { rate: 48_000, channels: vec![vec![0.75]], loop_range: None };
        let sm = make_state();
        sm.lock().unwrap().set_looping(false);
        let mut outm = vec![0.0f32; 6];
        fill(&mut outm, 6, &mono, &sm, 1.0, |x| x);
        assert_eq!(outm, vec![0.75; 6]);

        // 0 声道 / 空音频不 panic，并正确置 ended。
        let empty = Audio { rate: 48_000, channels: Vec::new(), loop_range: None };
        let se = make_state();
        let mut oute = vec![1.0f32; 4];
        fill(&mut oute, 2, &empty, &se, 1.0, |x| x);
        assert_eq!(oute, vec![0.0; 4]);
        let se = se.lock().unwrap();
        assert!(!se.playing && se.ended);
    }
}
