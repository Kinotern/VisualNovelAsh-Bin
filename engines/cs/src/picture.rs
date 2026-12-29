//! 显示用的图片与动画时间轴（资源浏览器、立绘查看器共用）。
//!
//! HG 的每帧有自己的位置（在画布里的偏移），显示和导出时按画布大小摆好；ANM 给出逐步显示哪一帧、停多久。

/// 一张解出来的图：RGBA8，从上到下。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl Frame {
    pub fn new(width: u32, height: u32) -> Self {
        Self { width, height, pixels: vec![0; width as usize * height as usize * 4] }
    }

    /// 裁掉四周全透明的行列；整张都透明时原样返回。
    pub fn trimmed(&self) -> Frame {
        let (w, h) = (self.width as usize, self.height as usize);
        let opaque = |x: usize, y: usize| self.pixels[(y * w + x) * 4 + 3] != 0;
        let rows: Vec<usize> = (0..h).filter(|&y| (0..w).any(|x| opaque(x, y))).collect();
        let (Some(&y0), Some(&y1)) = (rows.first(), rows.last()) else { return self.clone() };
        let x0 = (0..w).find(|&x| (y0..=y1).any(|y| opaque(x, y))).unwrap_or(0);
        let x1 = (0..w).rev().find(|&x| (y0..=y1).any(|y| opaque(x, y))).unwrap_or(w - 1);
        let (tw, th) = (x1 - x0 + 1, y1 - y0 + 1);
        let mut out = Frame::new(tw as u32, th as u32);
        for y in 0..th {
            let src = ((y0 + y) * w + x0) * 4;
            out.pixels[y * tw * 4..(y + 1) * tw * 4].copy_from_slice(&self.pixels[src..src + tw * 4]);
        }
        out
    }

    /// 把 `src`（`w`×`h` 的 RGBA）按透明度叠到 (x, y)；超出画布的部分裁掉。
    pub fn blend(&mut self, src: &[u8], w: u32, h: u32, x: i64, y: i64) {
        for row in 0..h as i64 {
            let ty = y + row;
            if ty < 0 || ty >= i64::from(self.height) {
                continue;
            }
            for col in 0..w as i64 {
                let tx = x + col;
                if tx < 0 || tx >= i64::from(self.width) {
                    continue;
                }
                let s = ((row * i64::from(w) + col) * 4) as usize;
                let d = ((ty * i64::from(self.width) + tx) * 4) as usize;
                let a = u32::from(src[s + 3]);
                if a == 255 {
                    self.pixels[d..d + 4].copy_from_slice(&src[s..s + 4]);
                } else if a > 0 {
                    // 源在上的 alpha 合成（直通 alpha）。
                    let da = u32::from(self.pixels[d + 3]);
                    let out_a = a + da * (255 - a) / 255;
                    for c in 0..3 {
                        let sc = u32::from(src[s + c]) * a;
                        let dc = u32::from(self.pixels[d + c]) * da * (255 - a) / 255;
                        self.pixels[d + c] = ((sc + dc) / out_a.max(1)) as u8;
                    }
                    self.pixels[d + 3] = out_a as u8;
                }
            }
        }
    }
}

/// CatSystem2 的时间单位：每秒 60 拍。
pub const TICKS_PER_SECOND: f32 = 60.0;

/// 时间轴的一步：显示哪一帧（帧下标，−1 = 不显示），停多少拍。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub image: i32,
    pub ticks: u32,
}

/// 算好的时间轴：`steps[loop_from..]` 循环播放；`loop_from == steps.len()` 表示播完停在最后一步。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Timeline {
    pub steps: Vec<Step>,
    pub loop_from: usize,
}

impl Timeline {
    /// 一轮总共多少拍。
    pub fn total_ticks(&self) -> u32 {
        self.steps.iter().map(|s| s.ticks).sum()
    }

    /// 第 `step` 步显示的帧；越界是 −1。
    pub fn image(&self, step: usize) -> i32 {
        self.steps.get(step).map_or(-1, |s| s.image)
    }

    /// 是否循环（`steps[loop_from..]` 不空）。
    pub fn loops(&self) -> bool {
        self.loop_from < self.steps.len()
    }

    /// 交给预览的动画程序：每步显示的帧下标（−1 或越界 = 不显示），拍数，每秒 60 拍。
    /// `frames` 是实际有的帧数。循环点不在开头时（前面有一段只放一次的引子），`loop_from` 给出循环起点。
    pub fn to_animation(&self, frames: usize) -> vnab_core::browse::Animation {
        let steps =
            self.steps.iter().map(|s| vnab_core::browse::AnimStep { frame: usize::try_from(s.image).ok().filter(|&i| i < frames), ticks: s.ticks }).collect();
        vnab_core::browse::Animation {
            audio: None,
            steps,
            ticks_per_second: f64::from(TICKS_PER_SECOND),
            looping: self.loops(),
            loop_from: if self.loops() { self.loop_from } else { 0 },
        }
    }

    /// 下一步：到末尾时回到循环点；不循环的停在最后一步（返回 None）。
    pub fn next(&self, step: usize) -> Option<usize> {
        if step + 1 < self.steps.len() {
            Some(step + 1)
        } else if self.loop_from < self.steps.len() {
            Some(self.loop_from)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blend_clips_and_mixes() {
        let mut f = Frame::new(2, 2);
        f.blend(&[255, 0, 0, 255, 0, 0, 255, 128], 2, 1, 1, 1);
        // 只有 (1,1) 落在画布里，且是不透明红。
        assert_eq!(&f.pixels[12..16], &[255, 0, 0, 255]);
        assert_eq!(&f.pixels[0..4], &[0, 0, 0, 0]);
    }

    #[test]
    fn trim_transparent_border() {
        let mut f = Frame::new(4, 3);
        f.pixels[(4 + 2) * 4 + 3] = 255; // 第 1 行第 2 列
        let t = f.trimmed();
        assert_eq!((t.width, t.height), (1, 1));
        assert_eq!(t.pixels[3], 255);
        assert_eq!(Frame::new(2, 2).trimmed().width, 2);
    }

    #[test]
    fn timeline_loops() {
        let t = Timeline { steps: vec![Step { image: 0, ticks: 2 }, Step { image: 1, ticks: 3 }], loop_from: 1 };
        assert_eq!(t.total_ticks(), 5);
        assert_eq!(t.next(1), Some(1));
        assert_eq!(t.image(5), -1);
    }

    /// 动画程序：−1 和越界的帧是隐藏步，拍数原样；循环看 loop_from。
    #[test]
    fn to_animation_hidden_and_looping() {
        let steps = vec![Step { image: 0, ticks: 2 }, Step { image: -1, ticks: 5 }, Step { image: 7, ticks: 1 }, Step { image: 1, ticks: 3 }];
        let a = Timeline { steps: steps.clone(), loop_from: 0 }.to_animation(2);
        let got: Vec<(Option<usize>, u32)> = a.steps.iter().map(|s| (s.frame, s.ticks)).collect();
        assert_eq!(got, [(Some(0), 2), (None, 5), (None, 1), (Some(1), 3)]);
        assert!(a.looping);
        assert!((a.ticks_per_second - 60.0).abs() < f64::EPSILON);
        // 播完停住。
        let once = Timeline { steps: steps.clone(), loop_from: steps.len() }.to_animation(2);
        assert!(!once.looping && once.steps.len() == 4);
        // 循环点在中间：仍是循环的。
        assert!(Timeline { steps, loop_from: 2 }.to_animation(2).looping);
        assert_eq!(Timeline { steps: vec![Step { image: 0, ticks: 1 }; 3], loop_from: 2 }.to_animation(2).loop_from, 2);
        assert!(!Timeline::default().to_animation(0).looping);
    }
}
