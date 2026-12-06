//! 动作（motion3.json）：各参数、部件随时间的曲线。

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct File {
    #[serde(default)]
    version: Option<u32>,
    meta: Meta,
    #[serde(default)]
    curves: Vec<FileCurve>,
    #[serde(default)]
    user_data: Vec<FileUserData>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Meta {
    duration: f32,
    #[serde(default)]
    fps: f32,
    #[serde(default)]
    r#loop: bool,
    #[serde(default)]
    are_beziers_restricted: bool,
    #[serde(default)]
    fade_in_time: Option<f32>,
    #[serde(default)]
    fade_out_time: Option<f32>,
    #[serde(default)]
    curve_count: Option<u32>,
    #[serde(default)]
    total_segment_count: Option<u32>,
    #[serde(default)]
    total_point_count: Option<u32>,
    #[serde(default)]
    user_data_count: Option<u32>,
    #[serde(default)]
    total_user_data_size: Option<u32>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct FileUserData {
    time: f32,
    #[serde(default)]
    value: String,
}

/// 动作时间轴上的 `UserData` 事件。
#[derive(Debug, Clone, PartialEq)]
pub struct MotionUserData {
    pub time: f32,
    pub value: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct FileCurve {
    target: String,
    id: String,
    segments: Vec<f32>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Linear,
    Bezier,
    Stepped,
    InverseStepped,
}

/// 一段：类型、各点（时间、值）。
#[derive(Debug, Clone)]
struct Segment {
    kind: Kind,
    points: Vec<[f32; 2]>,
}

/// 曲线管什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Model,
    Parameter,
    PartOpacity,
}

#[derive(Debug, Clone)]
pub struct Curve {
    pub target: Target,
    pub id: String,
    first: [f32; 2],
    segments: Vec<Segment>,
}

#[derive(Debug, Clone)]
pub struct Motion {
    pub version: Option<u32>,
    pub duration: f32,
    pub fps: f32,
    pub looping: bool,
    restricted: bool,
    pub fade_in_time: Option<f32>,
    pub fade_out_time: Option<f32>,
    pub curve_count: Option<u32>,
    pub total_segment_count: Option<u32>,
    pub total_point_count: Option<u32>,
    pub user_data_count: Option<u32>,
    pub total_user_data_size: Option<u32>,
    pub curves: Vec<Curve>,
    pub user_data: Vec<MotionUserData>,
}

impl Motion {
    pub fn parse(b: &[u8]) -> Result<Self> {
        let f: File = super::json(b).context("motion3")?;
        ensure!(f.meta.duration.is_finite() && f.meta.duration >= 0.0, "motion3: bad duration");
        ensure!(f.meta.fps.is_finite() && f.meta.fps > 0.0, "motion3: bad Fps {}", f.meta.fps);
        let curves = f.curves.into_iter().map(Curve::read).collect::<Result<_>>()?;
        let user_data = f.user_data.into_iter().filter(|u| u.time.is_finite()).map(|u| MotionUserData { time: u.time, value: u.value }).collect();
        Ok(Self {
            version: f.version,
            duration: f.meta.duration,
            fps: f.meta.fps,
            looping: f.meta.r#loop,
            restricted: f.meta.are_beziers_restricted,
            fade_in_time: f.meta.fade_in_time,
            fade_out_time: f.meta.fade_out_time,
            curve_count: f.meta.curve_count,
            total_segment_count: f.meta.total_segment_count,
            total_point_count: f.meta.total_point_count,
            user_data_count: f.meta.user_data_count,
            total_user_data_size: f.meta.total_user_data_size,
            curves,
            user_data,
        })
    }

    #[must_use]
    pub fn are_beziers_restricted(&self) -> bool {
        self.restricted
    }

    /// 某一刻各曲线的值。
    pub fn values(&self, time: f32) -> impl Iterator<Item = (&Curve, f32)> {
        self.curves.iter().map(move |c| (c, c.value(time, self.restricted)))
    }
}

impl Curve {
    fn read(c: FileCurve) -> Result<Self> {
        let target = match c.target.as_str() {
            "Parameter" => Target::Parameter,
            "PartOpacity" => Target::PartOpacity,
            // 模型整体：不透明度、作用在 EyeBlink / LipSync 参数组上的值（见 [`super::Model::pose`]）。
            "Model" if matches!(c.id.as_str(), "Opacity" | "EyeBlink" | "LipSync") => Target::Model,
            t => anyhow::bail!("motion3: curve {t} {} is not understood", c.id),
        };
        let mut it = c.segments.iter().copied();
        let mut last = [it.next().context("motion3: empty curve")?, it.next().context("motion3: empty curve")?];
        let first = last;
        let mut segments = Vec::new();
        while let Some(kind) = it.next() {
            anyhow::ensure!(kind.fract() == 0.0, "motion3: segment type {kind}");
            let (kind, n) = match kind as i32 {
                0 => (Kind::Linear, 1),
                1 => (Kind::Bezier, 3),
                2 => (Kind::Stepped, 1),
                3 => (Kind::InverseStepped, 1),
                k => anyhow::bail!("motion3: segment type {k}"),
            };
            let mut points = vec![last];
            for _ in 0..n {
                points.push([it.next().context("motion3: truncated curve")?, it.next().context("motion3: truncated curve")?]);
            }
            last = points.last().copied().unwrap_or(last);
            segments.push(Segment { kind, points });
        }
        Ok(Self { target, id: c.id, first, segments })
    }

    fn value(&self, time: f32, restricted: bool) -> f32 {
        if time <= self.first[0] {
            return self.first[1];
        }
        for s in &self.segments {
            if s.points.last().is_some_and(|p| p[0] > time) {
                return s.value(time, restricted);
            }
        }
        self.segments.last().and_then(|s| s.points.last()).map_or(self.first[1], |p| p[1])
    }
}

impl Segment {
    fn value(&self, time: f32, restricted: bool) -> f32 {
        let (Some(a), Some(b)) = (self.points.first(), self.points.last()) else { return 0.0 };
        if time <= a[0] {
            return a[1];
        }
        let span = b[0] - a[0];
        let t = if span > 0.0 { ((time - a[0]) / span).max(0.0) } else { 1.0 };
        match (self.kind, self.points.as_slice()) {
            (Kind::Stepped, _) => a[1],
            (Kind::InverseStepped, _) => b[1],
            (Kind::Bezier, [p0, p1, p2, p3]) => {
                let t = if restricted { t } else { solve([p0[0], p1[0], p2[0], p3[0]], time) };
                let mix = |a: f32, b: f32| a + (b - a) * t;
                let (q0, q1, q2) = (mix(p0[1], p1[1]), mix(p1[1], p2[1]), mix(p2[1], p3[1]));
                mix(mix(q0, q1), mix(q1, q2))
            }
            _ => a[1] + (b[1] - a[1]) * t,
        }
    }
}

/// 三次贝塞尔的 x 等于 `x` 时的参数（x 单调）。
fn solve(p: [f32; 4], x: f32) -> f32 {
    let (mut lo, mut hi) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let t = (lo + hi) * 0.5;
        let u = 1.0 - t;
        let v = u * u * u * p[0] + 3.0 * u * u * t * p[1] + 3.0 * u * t * t * p[2] + t * t * t * p[3];
        if v < x {
            lo = t;
        } else {
            hi = t;
        }
    }
    (lo + hi) * 0.5
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curves() {
        let m = Motion::parse(
            br#"{"Version":3,"Meta":{"Duration":4.0,"Fps":30.0,"Loop":true,"AreBeziersRestricted":false},
            "Curves":[{"Target":"Parameter","Id":"a","Segments":[0,0, 0,1,10, 2,2,20, 3,3,30, 1,3.3,30,3.6,60,4,60]},
            {"Target":"PartOpacity","Id":"p","Segments":[0,1]}]}"#,
        )
        .unwrap();
        let at = |t: f32| m.values(t).next().unwrap().1;
        assert_eq!((at(0.5), at(1.5), at(2.5), at(9.0)), (5.0, 10.0, 30.0, 60.0));
        assert!((at(3.5) - 45.0).abs() < 3.0);
        assert_eq!(m.values(1.0).nth(1).map(|(c, v)| (c.target, v)), Some((Target::PartOpacity, 1.0)));
        assert!(Motion::parse(b"{}").is_err());
        let with = |meta: &str, curve: &str| format!(r#"{{"Meta":{{{meta}}},"Curves":[{curve}]}}"#);
        let ok = with(r#""Duration":1,"Fps":30"#, r#"{"Target":"Model","Id":"Opacity","Segments":[0,1]}"#);
        assert!(Motion::parse(ok.as_bytes()).is_ok());
        for bad in [
            with(r#""Duration":1"#, ""),
            with(r#""Duration":1,"Fps":30"#, r#"{"Target":"Model","Id":"Glow","Segments":[0,1]}"#),
            with(r#""Duration":1,"Fps":30"#, r#"{"Target":"Camera","Id":"x","Segments":[0,1]}"#),
            with(r#""Duration":1,"Fps":30"#, r#"{"Target":"Parameter","Id":"x","Segments":[0,1,0.5,1,2]}"#),
        ] {
            assert!(Motion::parse(bad.as_bytes()).is_err(), "{bad}");
        }
        // InverseStepped 在 time <= first_t 时应返回起点值而非终点值。
        let inv = Motion::parse(
            br#"{"Version":3,"Meta":{"Duration":3.0,"Fps":30.0,"Loop":false},
            "Curves":[{"Target":"Parameter","Id":"x","Segments":[1.0,5.0, 3,2.0,99.0]}]}"#,
        )
        .unwrap();
        let eval = |t: f32| inv.values(t).next().unwrap().1;
        assert_eq!((eval(0.0), eval(1.0), eval(1.5), eval(2.5)), (5.0, 5.0, 99.0, 99.0));

        // Version, FadeIn/FadeOut, 统计计数与 UserData 事件
        let full = Motion::parse(
            br#"{"Version":3,"Meta":{"Duration":2.5,"Fps":60.0,"Loop":true,"AreBeziersRestricted":true,"FadeInTime":0.25,"FadeOutTime":0.5,"CurveCount":1,"TotalSegmentCount":2,"TotalPointCount":4,"UserDataCount":2,"TotalUserDataSize":12},
            "Curves":[{"Target":"Parameter","Id":"x","Segments":[0.0,0.0,0,2.5,1.0]}],
            "UserData":[{"Time":0.5,"Value":"SE_Step"},{"Time":1.8,"Value":"LipStart"}]}"#,
        )
        .unwrap();
        assert_eq!(full.version, Some(3));
        assert_eq!(full.fade_in_time, Some(0.25));
        assert_eq!(full.fade_out_time, Some(0.5));
        assert_eq!(full.curve_count, Some(1));
        assert_eq!(full.total_segment_count, Some(2));
        assert_eq!(full.total_point_count, Some(4));
        assert_eq!(full.user_data_count, Some(2));
        assert_eq!(full.total_user_data_size, Some(12));
        assert!(full.are_beziers_restricted());
        assert_eq!(full.user_data, vec![MotionUserData { time: 0.5, value: "SE_Step".into() }, MotionUserData { time: 1.8, value: "LipStart".into() },]);
    }
}
