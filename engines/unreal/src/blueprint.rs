//! Bind cooked TimelineTemplate tracks to local rich curves and their callbacks.
//! Their clocks are independent, not simultaneous Sequencer layers.
use crate::{
    placement::fields,
    read::Reader,
    zen::{Export, Package},
};
use anyhow::{Context, Result, ensure};
use std::collections::HashSet;

fn float(r: &mut Reader) -> Result<f32> {
    let v = f32::from_bits(r.next()? as u32);
    ensure!(v.is_finite());
    Ok(v)
}
fn fname(p: &Package, r: &mut Reader) -> Result<String> {
    let name = p.names.get(r.next()?).filter(|n| n.len() <= 1024).context("timeline name")?;
    let number = r.next()?;
    Ok(if number == 0 { name.clone() } else { format!("{name}_{}", number - 1) })
}
fn curve(e: &Export, x: &[u8], lines: &mut Vec<String>) -> Result<()> {
    let mut r = Reader(e.data(x)?);
    let axes = fields(&mut r)?;
    let vector = e.class == "CurveVector";
    let n = if vector { 3 } else { 1 };
    ensure!((vector || e.class == "CurveFloat") && !axes[if vector { 3 } else { 2 }..].contains(&true));
    if !axes[..n].contains(&true) {
        lines.push(tr!("    无内置关键帧", "    No embedded keys").into());
    }
    for (i, &set) in axes.iter().take(n).enumerate() {
        if !set {
            continue;
        }
        ensure!(r.take(2)? == [0, 3], "rich curve schema");
        let mut prev = f32::NEG_INFINITY;
        let axis = if vector {
            ["X", "Y", "Z"][i]
        } else if axes[1] {
            "Event"
        } else {
            "F"
        };
        for _ in 0..r.count(2048)? {
            let mode = r.take(3)?[0];
            let t = float(&mut r)?;
            let value = float(&mut r)?;
            r.take(16)?;
            ensure!(t >= prev && lines.len() < 8192, "rich curve order or size");
            prev = t;
            let interpolation = match mode {
                0 => "Linear",
                1 => "Constant",
                2 => "Cubic",
                _ => "?",
            };
            lines.push(format!("    {axis} · {t:.4} s → {value:.5} · {interpolation}"));
        }
    }
    if !vector && axes[1] {
        ensure!(r.take(1)? == [1], "event curve flag");
    }
    ensure!(r.0.len() == 4, "curve tail");
    Ok(())
}
pub fn describe(p: &Package, x: &[u8]) -> Result<Vec<String>> {
    let mut lines = vec![];
    let mut seen = HashSet::new();
    for e in p.exports.iter().filter(|e| e.class == "TimelineTemplate") {
        let mut r = Reader(e.data(x)?);
        let f = fields(&mut r)?;
        ensure!(f.iter().enumerate().all(|(i, &v)| !v || matches!(i,0|3|6..=8|11|13..=16)) && lines.len() < 8192);
        let mut label = format!("Timeline · {}", p.export_name(e));
        if f[0] {
            label.push_str(&format!(" · {:.3} s", float(&mut r)?));
        }
        if f[3] {
            r.take(1)?;
        }
        lines.push(label);
        for (i, &on) in f.iter().enumerate().take(9).skip(6) {
            if !on {
                continue;
            }
            for _ in 0..r.count(32)? {
                ensure!(r.take(3)? == [128, 9, 8], "timeline track");
                let callback = if i == 6 { Some(fname(p, &mut r)?) } else { None };
                let idx = r.next()?.checked_sub(1).context("curve id")?;
                let track = match callback {
                    Some(name) => name,
                    None => fname(p, &mut r)?,
                };
                let name = fname(p, &mut r)?;
                let src = p.exports.get(idx).context("curve export")?;
                ensure!(src.class == if i == 8 { "CurveVector" } else { "CurveFloat" });
                lines.push(format!("  {name} → {} · {track}", p.export_name(src)));
                curve(src, x, &mut lines)?;
                seen.insert(idx);
            }
        }
        ensure!(r.0.len() == 52, "template tail");
        // Timeline GUID, variable name, direction property, then both callbacks.
        r.take(32)?;
        let update = fname(p, &mut r)?;
        let end = fname(p, &mut r)?;
        lines.push(format!("  {update} → {end}"));
        lines.push(String::new());
    }
    for (i, e) in p.exports.iter().enumerate() {
        if matches!(e.class.as_str(), "CurveFloat" | "CurveVector") && !seen.contains(&i) {
            ensure!(lines.len() < 8192);
            lines.push(p.export_name(e));
            curve(e, x, &mut lines)?;
        }
    }
    Ok(lines)
}
