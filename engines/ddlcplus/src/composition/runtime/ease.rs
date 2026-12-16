//! DDLC Plus `RenpyEasedTransform.Update` and its easing functions.
use super::super::placement::Placement;
use anyhow::{Result, bail, ensure};

#[derive(Debug, Clone)]
pub(super) struct Ease {
    pub start: Placement,
    pub destination: Placement,
    pub duration: f64,
    pub elapsed: f64,
    pub kind: i64,
}

impl Ease {
    pub fn new(start: Placement, destination: Placement, duration: f64, kind: i64) -> Result<Self> {
        ensure!(duration.is_finite() && duration >= 0., "invalid ATL ease duration");
        ensure!((0..=16).contains(&kind), "unsupported ATL ease kind {kind}");
        Ok(Self { start, destination, duration, elapsed: 0., kind })
    }

    /// Returns true when the C# iterator's `t > Duration` exit condition is met.
    pub fn tick(&mut self, dt: f64, current: &mut Placement) -> Result<bool> {
        self.elapsed += dt;
        let t = if self.duration == 0. { 1. } else { (self.elapsed / self.duration).clamp(0., 1.) };
        let weight = curve(self.kind, t)?;
        // RenpyEasedTransform.Update only writes these fields. In particular it does
        // not ease FixedAlpha, tile counts, or Additive.
        for i in [0, 1, 2, 4, 5, 6, 7, 10, 11, 12] {
            if self.destination.mask & (1 << i) != 0 {
                let v = (1. - weight) * self.start.values[i] + weight * self.destination.values[i];
                current.set(i, v)?;
            }
        }
        Ok(self.duration == 0. || self.elapsed > self.duration)
    }
}

pub(super) fn curve(kind: i64, t: f64) -> Result<f64> {
    let t = t.clamp(0., 1.);
    let out_pow = |p: i32| t.powi(p);
    let in_pow = |p: i32| 1. - (1. - t).powi(p);
    let bounce = |t: f64| {
        let n = 2.75_f64;
        let s = n * n;
        if t < 1. / n {
            s * t * t
        } else if t < 2. / n {
            1. + s * ((t - 1.5 / n).powi(2) - (-0.5 / n).powi(2))
        } else if t < 2.5 / n {
            1. + s * ((t - 2.25 / n).powi(2) - (-0.25 / n).powi(2))
        } else {
            1. + s * ((t - 2.625 / n).powi(2) - (-0.125 / n).powi(2))
        }
    };
    let elastic = |t: f64| 1. + 2_f64.powf(-10. * t) * ((t - 0.075) * std::f64::consts::TAU / 0.3).sin();
    let value = match kind {
        0 => t,
        1 => 0.5 - (std::f64::consts::PI * t).cos() / 2.,
        // These names follow the shipped C# code, even though some conventions
        // call the same curves by the opposite names.
        2 => ((1. - t) * std::f64::consts::FRAC_PI_2).cos(),
        3 => 1. - (t * std::f64::consts::FRAC_PI_2).cos(),
        4 => bounce(t),
        5 => 1. - bounce(1. - t),
        6 => in_pow(2),
        7 => out_pow(2),
        8 => {
            if t < 0.5 {
                (2. * t).powi(3) / 2.
            } else {
                1. - (2. * (1. - t)).powi(3) / 2.
            }
        }
        9 => in_pow(3),
        10 => out_pow(3),
        11 => in_pow(4),
        12 => out_pow(4),
        13 => in_pow(5),
        14 => out_pow(5),
        15 => elastic(t),
        16 => 1. - elastic(1. - t),
        _ => bail!("unsupported ATL ease kind {kind}"),
    };
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shipped_in_out_names_and_end_boundary() {
        assert!((curve(2, 0.25).unwrap() - 0.38268343236508984).abs() < 1e-12);
        assert!((curve(3, 0.25).unwrap() - 0.07612046748871326).abs() < 1e-12);
        let mut a = Placement::default();
        let mut b = Placement::default();
        b.set(2, 0.).unwrap();
        let mut ease = Ease::new(a.clone(), b, 1., 0).unwrap();
        assert!(!ease.tick(1., &mut a).unwrap());
        assert!(ease.tick(0.01, &mut a).unwrap());
    }
}
