//! SoundWave clips evaluated on the same integer MovieScene timeline as the picture.
use crate::{
    game::Store,
    read::{bytes, u},
    timeline::{Scene, range},
    zen::{Export, Package},
};
use anyhow::{Context, Result, ensure};
use std::{collections::HashMap, ops::Range, sync::Arc};
use vnab_core::{Task, browse::Audio};

const RATE: u32 = 48_000;
struct Cue<'a> {
    path: &'a str,
    ticks: Range<i32>,
    offset: i32,
    gain: f32,
}
fn embedded<'a>(s: &'a Scene, e: &Export) -> Result<Cue<'a>> {
    let d = e.data(s.data)?;
    ensure!(d.starts_with(&[1, 2, 141, 2, 9, 4, 18, 3, 1]) && d.len() == 55, "unknown MovieSceneAudioSection layout");
    // StartOffset is absent (zero); no volume/pitch curves are serialized on this track.
    Ok(Cue { path: s.pkg.reference(u(d, 9)? as i32)?, ticks: range(d, 25)?, offset: 0, gain: 1. })
}

fn director<'a>(s: &'a Scene, entry: &str, cue: &str) -> Result<(&'a str, f32)> {
    let e = s.pkg.exports.iter().find(|e| e.class == "Function" && s.pkg.export_name(e) == entry).context("sequence director")?;
    let d = e.data(s.data)?;
    // Serialized PlaySE call with a hard SoundWave reference, float gain and end parameters.
    let mut refs = d.windows(17).filter_map(|w| {
        if w[0] != 0x68 || w[5..7] != [0x17, 0x20] || w[11] != 0x1e {
            return None;
        }
        let path = s.pkg.reference(i32::from_le_bytes(w[7..11].try_into().ok()?)).ok()?;
        let gain = f32::from_le_bytes(w[12..16].try_into().ok()?);
        (path.ends_with(cue) && gain.is_finite() && (0.0..=2.).contains(&gain)).then_some((path, gain))
    });
    let selected = refs.next().with_context(|| format!("{entry} → {cue}"))?;
    ensure!(refs.next().is_none(), "ambiguous director sound");
    Ok(selected)
}

/// Resolve only the two verified entries of the glass director. Zen saves
/// smaller object references and larger field paths; file offsets are not VM offsets.
fn glass_entry<'a>(s: &'a Scene, name: &str) -> Result<Option<(&'a str, f32)>> {
    let p = s.pkg;
    let wrapper = p.exports.iter().find(|e| e.class == "Function" && p.export_name(e) == name).context("glass director wrapper")?;
    let d = wrapper.data(s.data)?;
    ensure!(
        u(d, 18)? == 18 && u(d, 22)? == 14 && bytes(d, 26, 1)? == [0x46] && bytes(d, 31, 1)? == [0x1d] && bytes(d, 36, 4)? == [0x16, 0x04, 0x0b, 0x53],
        "glass director wrapper schema"
    );
    let entry = u(d, 32)?;
    let graph = p.exports.get(u(d, 27)?.checked_sub(1).context("Ubergraph index")?).context("Ubergraph export")?;
    ensure!(graph.class == "Function" && p.export_name(graph) == "ExecuteUbergraph_LS_GlassShuffle_DirectorBP");
    let raw = graph.data(s.data)?;
    ensure!((64..=8192).contains(&raw.len()), "glass director size");
    let end = raw.len() - 12; // cooked UFunction suffix, outside the serialized script
    ensure!(raw[end - 1] == 0x53);
    let mut scripts = (8..end).filter(|&i| raw[i] == 0x4c && u(raw, i - 4).ok() == Some(end - i));
    let start = scripts.next().context("glass director script")?;
    ensure!(scripts.next().is_none(), "ambiguous glass director script");
    let len = u(raw, start - 8)?;
    let code = &raw[start..end];
    ensure!(len >= 24 && code.len() >= 68, "glass director length");
    // Push the return, then dispatch on the EntryPoint local variable.
    ensure!(
        u(code, 1)? == len - 3 && bytes(code, 5, 6)? == [0x4e, 0, 1, 0, 0, 0] && p.names.get(u(code, 11)?).is_some_and(|n| n == "EntryPoint"),
        "glass director dispatch"
    );
    let tail = &code[code.len() - 9..];
    ensure!(tail == [0x4d, 0x06, 0x0f, 0, 0, 0, 0x04, 0x0b, 0x53], "glass director exit block");
    match entry {
        // The initial flow-stack item is a void return. No PlaySE executed.
        v if v == len - 9 => Ok(None),
        // The adjacent entry jumps to VM offset 15, right after ComputedJump.
        v if v == len - 8 => {
            let b = &code[23..59];
            ensure!(
                b[..6] == [0x5f, 0, 1, 0, 0, 0]
                    && p.names.get(u(b, 6)?).is_some_and(|n| n == "CallFunc_PlaySE_ReturnValue")
                    && b[18] == 0x68
                    && b[23..25] == [0x17, 0x20]
                    && b[29] == 0x1e
                    && b[34..36] == [0x16, 0x4d],
                "glass director PlaySE block"
            );
            let path = p.reference(u(b, 25)? as i32)?;
            let gain = f32::from_bits(u(b, 30)? as u32);
            ensure!(path.starts_with("Bacchus/Audio/SE/") && (0.0..=2.).contains(&gain), "invalid glass PlaySE parameters");
            Ok(Some((path, gain)))
        }
        _ => anyhow::bail!("unsupported glass director entry 0x{entry:x}"),
    }
}

pub fn mix(s: &Scene, store: &Store, name: &str, lp: u32, events: &[(i32, String)], lines: &mut Vec<String>, task: &Task) -> Result<Arc<Audio>> {
    ensure!(s.rate == 24000 && (1..=288000).contains(&s.end), "sequence timebase");
    let mut cues = vec![];
    for e in &s.pkg.exports {
        if e.class == "MovieSceneAudioSection" {
            cues.push(embedded(s, e)?);
        }
    }
    match name {
        "LS_PukePlayer" if lp < 3 => {
            let (path, gain) = director(s, "ExecuteUbergraph_LS_PukePlayer_DirectorBP", "/ExtinguishLife.uasset")?;
            let tick = events.iter().find(|(_, e)| e == "SequenceEvent").context("candle trigger")?.0;
            cues.push(Cue { path, ticks: tick..s.end, offset: 0, gain });
        }
        "LS_GlassShuffle" => {
            for (tick, e) in events {
                if !matches!(e.as_str(), "PlaySE_PutGlass" | "PlaySE_ShuffleGlass") {
                    continue;
                }
                if let Some((path, gain)) = glass_entry(s, e)? {
                    cues.push(Cue { path, ticks: *tick..s.end, offset: 0, gain });
                } else {
                    lines.push(trf!("{e}：蓝图直接返回，不播放音效", "{e}: Blueprint returns without playing sound"));
                }
            }
        }
        _ => (),
    }
    ensure!(!cues.is_empty() && cues.len() <= 16, "unsupported sequence sound");
    let mut dst = Audio { rate: RATE, channels: vec![vec![0.; s.end as usize * 2]; 2], loop_range: None };
    let mut decoded = HashMap::new();
    for cue in cues {
        task.check()?;
        if !decoded.contains_key(cue.path) {
            let data = store.get(cue.path, 8 << 20)?;
            let pkg = Package::parse(&data, &store.classes)?;
            let bulk = format!("{}.ubulk", cue.path.strip_suffix(".uasset").context("SoundWave name")?);
            let raw = store.get(&bulk, 32 << 20)?;
            let sound = crate::binka::preview(&pkg, &data, &raw, task)?;
            decoded.insert(cue.path, sound);
        }
        let stop = add(&mut dst, &decoded[cue.path], &cue, task)?;
        lines.push(format!("SE · {:.4} s .. {:.4} s → {}", f64::from(cue.ticks.start) / 24000., stop as f64 / f64::from(RATE), cue.path));
    }
    for ch in &mut dst.channels {
        for x in ch {
            *x = x.clamp(-1., 1.);
        }
    }
    Ok(Arc::new(dst))
}

fn add(dst: &mut Audio, src: &Audio, cue: &Cue, task: &Task) -> Result<usize> {
    ensure!(
        (1..=2).contains(&src.channels.len()) && src.rate > 0 && src.frames() > 0 && src.channels.iter().all(|ch| ch.len() == src.frames()),
        "invalid cue PCM"
    );
    ensure!(cue.ticks.start >= 0 && cue.ticks.end >= cue.ticks.start && cue.offset >= 0 && cue.ticks.end as usize * 2 <= dst.frames(), "cue range");
    let ratio = f64::from(src.rate) / f64::from(RATE);
    let start = cue.ticks.start as usize * 2;
    let mut stop = start;
    for i in start..cue.ticks.end as usize * 2 {
        if i % 4096 == 0 {
            task.check()?;
        }
        let sample = ((i - start) as f64 + f64::from(cue.offset) * 2.) * ratio;
        let left = sample as usize;
        if left >= src.frames() {
            break;
        }
        let right = (left + 1).min(src.frames() - 1);
        let frac = (sample - left as f64) as f32;
        for ch in 0..2 {
            let lane = &src.channels[ch.min(src.channels.len() - 1)];
            dst.channels[ch][i] += (lane[left] + (lane[right] - lane[left]) * frac) * cue.gain;
        }
        stop = i + 1;
    }
    Ok(stop)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stage_pcm_ticks_and_clip() -> Result<()> {
        let mut dst = Audio { rate: RATE, channels: vec![vec![0.; 40]; 2], loop_range: None };
        let src = Audio { rate: 24000, channels: vec![vec![0., 0.25, 0.5, 0.75, 1.]], loop_range: None };
        let cue = Cue { path: "", ticks: 3..5, offset: 1, gain: 1. };
        assert_eq!(add(&mut dst, &src, &cue, &Task::silent())?, 10);
        assert_eq!(&dst.channels[0][4..12], &[0., 0., 0.25, 0.375, 0.5, 0.625, 0., 0.]);
        assert_eq!(dst.channels[0], dst.channels[1]);
        Ok(())
    }
}
