//! Static, seekable evaluation of the two verified game sequences.
//! Blueprints supply bindings, not executable code.
use crate::{
    assets::Catalog,
    game::Store,
    playback::{self, Play},
    read::{bytes, u},
    timeline::{Channel, Pose, Scene, range},
    zen::Package,
};
use anyhow::{Context, Result, bail, ensure};
use image::{RgbaImage, imageops};
use vnab_core::{
    Task,
    browse::{AnimStep, Animation, Body, Content, EngineSettings, Frame, Merged, SettingField, SettingKind, mesh::Camera},
};
const LP: &str = "sequence_remaining_lp";
pub const GLASS: &str = "Bacchus/Art/LevelSequence/LS_GlassShuffle.uasset";
pub const PUKE: &str = "Bacchus/Art/LevelSequence/LS_PukePlayer.uasset";
pub fn remaining_lp(settings: &EngineSettings) -> u32 {
    settings.get(LP).and_then(|v| v.as_str()).and_then(|s| s.parse().ok()).filter(|&i| i <= 2).unwrap_or(2)
}

pub fn play(store: &Store, cat: &Catalog, key: &str, lp: u32, poster: bool, task: &Task) -> Result<Play> {
    task.check()?;
    ensure!(matches!(key, GLASS | PUKE), "not a supported sequence");
    let data = store.get(key, 8 << 20)?;
    let p = Package::parse(&data, &store.classes)?;
    let name = p.export_name(p.export("LevelSequence")?);
    ensure!(key.ends_with(&format!("/{name}.uasset")));
    let mut s = Scene::new(&p, &data)?;
    if poster {
        // 7.5 s looks at the candles, 0.133 s shows the three separate glasses.
        let t = if key == PUKE { s.rate * 15 / 2 } else { s.rate * 4 / 30 };
        ensure!(t < s.end);
        s.poster = Some(t);
    }
    Ok(evaluate(&s, store, cat, &name, lp, task)?.play)
}

pub fn setting() -> SettingField {
    SettingField {
        key: LP,
        title: tr!("剧情镜头 · 剩余生命", "Cinematic · remaining lives").into(),
        note: tr!("预览失败演出时，按剩余生命熄灭蜡烛。", "Candles go out according to remaining lives in the loss preview.").into(),
        kind: SettingKind::Choice { default: "2".into(), options: (0..=2).map(|i| (i.to_string(), i.to_string())).collect() },
    }
}

pub fn attach(c: &mut Content, store: &Store, cat: &Catalog, p: &Package, x: &[u8], settings: &EngineSettings, task: &Task) -> Result<()> {
    let raw;
    let other;
    let (s, name) = if p.has("LevelSequence") {
        let name = p.export_name(p.export("LevelSequence")?);
        (Scene::new(p, x)?, name)
    } else {
        let key =
            if p.has("CBS_ScriptAsset") && p.exports.iter().any(|e| e.class == "BCS_ChobiCommand_PlaySequence" && p.command(e, x).as_deref() == Some(PUKE)) {
                PUKE
            } else if p.has("BlueprintGeneratedClass")
                && p.export_name(p.export("BlueprintGeneratedClass")?) == "GA_MainGameState_ShuffleDrinksOnBoard_C"
                && p.imports.iter().any(|s| s == GLASS)
            {
                GLASS
            } else {
                return Ok(());
            };
        raw = store.get(key, 8 << 20)?;
        other = Package::parse(&raw, &store.classes)?;
        (Scene::new(&other, &raw)?, other.export_name(other.export("LevelSequence")?))
    };
    let Preview { play, mut lines, note, warning } = evaluate(&s, store, cat, &name, remaining_lp(settings), task)?;
    c.notes.push(note);
    c.notes.extend(warning);
    if let Body::Text { lines: src, .. } = &mut c.body {
        lines.push(String::new());
        lines.append(src);
        *src = lines;
    }
    let f = play.frames.first().context("empty sequence")?;
    let title = format!("Sequencer · {name} · {} × {} · {} fps · {:.3} s", f.width, f.height, s.fps.min(30), s.end as f64 / s.rate as f64);
    let body = std::mem::replace(&mut c.body, play.body());
    c.merged = Some(Box::new(Merged { body, notes: vec![], info: std::mem::replace(&mut c.info, title) }));
    Ok(())
}

struct Preview {
    play: Play,
    lines: Vec<String>,
    note: String,
    warning: Option<String>,
}

fn evaluate(s: &Scene, store: &Store, cat: &Catalog, name: &str, lp: u32, task: &Task) -> Result<Preview> {
    let events = s.events()?;
    let mut lines = vec![format!("Sequencer · {name} · {} ticks/s · {} fps · {:.3} s", s.rate, s.fps, s.end as f64 / s.rate as f64)];
    for (tick, cb) in &events {
        lines.push(format!("{:.4} s · #{tick} → {cb}", *tick as f64 / s.rate as f64));
    }
    let show_progress = s.poster.is_none();
    if show_progress {
        task.stage(tr!("准备演出画面", "Preparing scene"), 0);
    }
    let rendered = (|| -> Result<_> {
        Ok(match name {
            "LS_PukePlayer" => {
                let event = events.iter().find(|(_, cb)| cb == "SequenceEvent").context("candle event")?.0;
                lines.push(format!("CS_Search_StartFromLose · IF !SearchResumed · LPLine > {lp} → Disable"));
                let play = camera(s, store, cat, event, lp, &mut lines, task)?;
                (
                    play,
                    trf!(
                        "剧情分支预览 · 非续玩 · 剩余生命 {} · 镜头抖动和视角为近似值",
                        "Branch preview · new loss · {} lives left · approximate shake and FOV",
                        lp
                    ),
                )
            }
            "LS_GlassShuffle" => {
                let play = glasses(s, store, cat, &mut lines, task)?;
                (play, tr!("洗杯演出 · 正面预览，使用蓝图默认杯型", "Shuffle · front view with default Blueprint glasses").into())
            }
            _ => bail!("unsupported sequence {name}"),
        })
    })();
    if show_progress {
        task.end_quiet();
    }
    let (mut play, note) = rendered?;
    let mut warning = None;
    if show_progress {
        match crate::sequence_audio::mix(s, store, name, lp, &events, &mut lines, task) {
            Ok(audio) => play.anim.audio = Some(audio),
            Err(err) => {
                task.check()?;
                let message = trf!("演出音效无法读取：{err:#}", "Cannot read sequence sound: {err:#}");
                lines.push(message.clone());
                warning = Some(message);
            }
        }
    }
    Ok(Preview { play, note, lines, warning })
}

// Preserve the original end tick, including partial display frames.
// Skip duplicate pixels without collapsing steps (scrubbing uses step indices).
fn sample(s: &Scene, task: &Task, mut draw: impl FnMut(i32) -> Result<Frame>) -> Result<Play> {
    let step = s.rate / s.fps.min(30);
    let mut anim = Animation { audio: None, ticks_per_second: s.rate as f64, looping: false, loop_from: 0, steps: vec![] };
    let mut frames = Vec::<Frame>::new();
    let mut size = 0;
    let window = s.poster.map_or(0..s.end, |t| t..t + 1);
    let samples = window.step_by(step as usize);
    let total = samples.len();
    if s.poster.is_none() {
        task.stage(tr!("生成演出预览", "Rendering scene preview"), total as u64);
    }
    let mut reported = 0;
    for (i, t) in samples.enumerate() {
        task.check()?;
        let mut f = draw(t)?;
        let ticks = step.min(s.end - t);
        if frames.last().is_none_or(|prev| prev.pixels != f.pixels) {
            size += f.pixels.len();
            ensure!(size <= 192 << 20, "sequence frame budget");
            f.delay_ms = (ticks * 1000 / s.rate) as u32;
            frames.push(f);
        }
        anim.steps.push(AnimStep { frame: Some(frames.len() - 1), ticks: ticks as u32 });
        let done = i + 1;
        if s.poster.is_none() && (done % 10 == 0 || done == total) {
            task.advance((done - reported) as u64);
            reported = done;
        }
    }
    Ok(Play { frames, anim, estimated: false })
}

fn camera(s: &Scene, store: &Store, cat: &Catalog, event: i32, lp: u32, lines: &mut Vec<String>, task: &Task) -> Result<Play> {
    let (guid, tracks) = s.tracks("CineCameraActor")?;
    let cut = s.section("MovieSceneCameraCutSection")?;
    ensure!(bytes(cut, 13, 16)? == guid, "camera cut binding");
    let active = range(cut, 100)?;
    let pose = Pose::parse(s.child(&tracks, "MovieScene3DTransformSection")?.data(s.data)?)?;
    let lens = s.property(&s.tracks("CameraComponent")?.1, "CurrentFocalLength")?;
    let fade = Channel::single(s.section("MovieSceneFadeSection")?)?;
    lines.push(format!("CineCameraActor · {active:?} · {} mm", lens.at(0)));
    let mut shakes = Vec::new();
    for e in &s.pkg.exports {
        let d = e.data(s.data)?;
        match e.class.as_str() {
            "MovieSceneCameraShakeSection" => {
                let path = s.pkg.reference(u(d, 8)? as i32)?;
                let window = range(d, 28)?;
                let strength = f32::from_bits(u(d, 12)? as u32);
                ensure!(path.ends_with("/BP_CameraShake_CameraHand.uasset") && (0.0..=1.).contains(&strength));
                lines.push(format!("{window:?} · {path} × {strength}"));
                shakes.push((window, strength));
            }
            "MovieSceneAudioSection" => lines.push(format!("{:?} · {}", range(d, 25)?, s.pkg.reference(u(d, 9)? as i32)?)),
            _ => (),
        }
    }
    let fire = Fire::load(store, cat, task)?;
    let mut stage = crate::level::stage(store, task)?;
    let mesh = &mut stage.mesh;
    mesh.viewpoints.clear();
    let mut cache = None;
    let black = playback::frame(RgbaImage::from_pixel(480, 270, image::Rgba([0, 0, 0, 255])));
    sample(s, task, |t| {
        let gain = (1. - fade.at(t)).clamp(0., 1.);
        if gain == 0. || !active.contains(&t) {
            return Ok(black.clone());
        }
        let xyz = pose.at(t);
        let mm = lens.at(t);
        ensure!(mm > 0.);
        // Approximate filmback (36 mm); the package only supplies a focal length channel.
        let fov = (2. * (18. / mm).atan()).to_degrees() as f32;
        let key = (xyz, fov, t >= event);
        if !matches!(&cache,Some((k,_)) if k==&key) {
            if t >= event {
                for c in &stage.candles {
                    if c.line > lp {
                        mesh.environment.lights[c.light].power = 0.;
                    }
                }
            }
            mesh.viewpoints.clear();
            mesh.viewpoints.push(crate::placement::cinematic(xyz, fov));
            cache = Some((key, mesh.draw_viewpoint(0, Camera::default(), 480)?));
        }
        let clean = &cache.as_ref().context("camera frame")?.1;
        let mut f = clean.clone();
        let mut img = RgbaImage::from_raw(f.width, f.height, std::mem::take(&mut f.pixels)).context("camera image")?;
        for c in &stage.candles {
            let (clip, start, looped) = if t >= event && c.line > lp { (&fire.out, event, false) } else { (&fire.burning, 0, true) };
            if let Some(frame) = clip.at((t - start) as f64 / s.rate as f64, looped) {
                flame(&mut img, &mesh.viewpoints[0], c.transform, frame);
            }
        }
        let lit = img.into_raw();
        f.pixels = vec![0; lit.len()];
        // Deterministic sub-shot motion instead of running the camera manager's random oscillator.
        let mut offset = [0, 0];
        for (window, scale) in &shakes {
            if window.contains(&t) {
                let phase = (t - window.start) as f32 / s.rate as f32 * std::f32::consts::TAU;
                offset = [(phase.sin() * scale * 9.).round() as i32, ((phase * 2.).sin() * scale * 9.).round() as i32];
            }
        }
        for (i, dst) in f.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = (i as i32 % 480 + offset[0]).clamp(0, 479);
            let y = (i as i32 / 480 + offset[1]).clamp(0, 269);
            let j = ((y * 480 + x) * 4) as usize;
            for (v, &source) in dst[..3].iter_mut().zip(&lit[j..j + 3]) {
                *v = (source as f64 * gain).round() as u8
            }
            dst[3] = 255;
        }
        Ok(f)
    })
}

// Local X/Z projection relative to the common Actor0 attachment. No RNG or
// guessed cocktail contents: all three actors start from the BP template.
fn glasses(s: &Scene, store: &Store, cat: &Catalog, lines: &mut Vec<String>, task: &Task) -> Result<Play> {
    let (root, tracks) = s.tracks("Actor0")?;
    let origin = Pose::parse(s.child(&tracks, "MovieScene3DTransformSection")?.data(s.data)?)?.at(0);
    lines.push(format!("Actor0 · {:?}", &origin[..3]));
    let mut actors = vec![];
    for name in ["BP_Glass_L", "BP_Glass_C", "BP_Glass_R"] {
        let (_, tracks) = s.tracks(name)?;
        let attach = s.child(&tracks, "MovieScene3DAttachSection")?.data(s.data)?;
        ensure!(bytes(attach, 11, 16)? == root && range(attach, 39)?.contains(&0) && range(attach, 39)?.end >= s.end, "attachment {name}");
        let pose = Pose::parse(s.child(&tracks, "MovieScene3DTransformSection")?.data(s.data)?)?;
        let light = s.property(&tracks, "ShuffleBrightness")?;
        lines.push(format!("{name} → Actor0 · {:?}", &pose.at(0)[..3]));
        actors.push((pose, light));
    }
    let raw = store.get("Bacchus/Gameplay/Prop/Glass/BP_Glass.uasset", 8 << 20)?;
    let bp = Package::parse(&raw, &store.classes)?;
    let e =
        bp.exports.iter().find(|e| e.class == "PaperFlipbookComponent" && bp.export_name(e) == "PaperFlipbook_Glass_GEN_VARIABLE").context("glass template")?;
    let path = bp.reference(u(e.data(&raw)?, 10)? as i32)?;
    lines.push(format!("PaperFlipbook_Glass → {path}"));
    let mut source = Clip::load(store, cat, path, task)?;
    source.fit_glass(task)?;
    sample(s, task, |t| {
        let sprite = source
            .at(t as f64 / s.rate as f64, false)
            .or_else(|| source.anim.steps.last()?.frame.and_then(|i| source.frames.get(i)))
            .context("glass sprite")?;
        let mut out = RgbaImage::new(640, 360);
        let mut order = actors.iter().map(|(pose, light)| (pose.at(t), light.at(t))).collect::<Vec<_>>();
        order.sort_by(|a, b| b.0[1].total_cmp(&a.0[1]));
        for (p, light) in order {
            let mut img = sprite.clone();
            for px in img.pixels_mut() {
                for v in &mut px.0[..3] {
                    *v = (*v as f64 * light.clamp(0., 1.)).round() as u8;
                }
            }
            imageops::overlay(
                &mut out,
                &img,
                (320. + p[0] * 7.).round() as i64 - i64::from(img.width() / 2),
                (250. - p[2] * 7.).round() as i64 - i64::from(img.height() / 2),
            );
        }
        Ok(playback::frame(out))
    })
}

struct Clip {
    frames: Vec<RgbaImage>,
    anim: Animation,
}
impl Clip {
    fn load(store: &Store, cat: &Catalog, path: &str, task: &Task) -> Result<Self> {
        let play = playback::render(store, cat, path, false, task)?;
        let frames = play.frames.into_iter().map(|f| RgbaImage::from_raw(f.width, f.height, f.pixels).context("flipbook pixels")).collect::<Result<_>>()?;
        Ok(Self { frames, anim: play.anim })
    }
    // One crop for the whole flipbook, so droplets don't shift the glass.
    fn fit_glass(&mut self, task: &Task) -> Result<()> {
        let (w, h) = self.frames.first().context("glass frame")?.dimensions();
        let (mut left, mut top, mut right, mut bottom) = (w, h, 0, 0);
        for img in &self.frames {
            task.check()?;
            ensure!(img.dimensions() == (w, h), "mixed glass canvases");
            for (x, y, p) in img.enumerate_pixels() {
                if p[3] > 0 {
                    left = left.min(x);
                    top = top.min(y);
                    right = right.max(x + 1);
                    bottom = bottom.max(y + 1);
                }
            }
        }
        ensure!(right > left && bottom > top, "transparent glass");
        let (sw, sh) = (right - left, bottom - top);
        let scale = (120. / f64::from(sw)).min(160. / f64::from(sh));
        let tw = (sw as f64 * scale).round().max(1.) as u32;
        let th = (sh as f64 * scale).round().max(1.) as u32;
        ensure!(self.frames.len() * tw as usize * th as usize <= 16_000_000, "sprite budget");
        for img in &mut self.frames {
            task.check()?;
            *img = imageops::thumbnail(&*imageops::crop_imm(&*img, left, top, sw, sh), tw, th);
        }
        Ok(())
    }
    fn at(&self, seconds: f64, looped: bool) -> Option<&RgbaImage> {
        let mut ticks = (seconds * self.anim.ticks_per_second) as u64;
        if looped {
            ticks = ticks.checked_rem(self.anim.steps.iter().map(|s| u64::from(s.ticks)).sum())?;
        }
        for s in &self.anim.steps {
            if ticks < u64::from(s.ticks) {
                return self.frames.get(s.frame?);
            }
            ticks -= u64::from(s.ticks);
        }
        None
    }
}
struct Fire {
    burning: Clip,
    out: Clip,
}
impl Fire {
    fn load(store: &Store, cat: &Catalog, task: &Task) -> Result<Self> {
        let raw = store.get("Bacchus/Gameplay/Prop/Candle/BP_LPCandle.uasset", 4 << 20)?;
        let p = Package::parse(&raw, &store.classes)?;
        let d = p.export("PaperFlipbookComponent")?.data(&raw)?;
        let burn = p.reference(u(d, 9)? as i32)?;
        let out = p.imports.iter().find(|s| s.ends_with("/PF_FIRE_A_TYPEB_OUT.uasset")).context("Disable flipbook")?;
        Ok(Self { burning: Clip::load(store, cat, burn, task)?, out: Clip::load(store, cat, out, task)? })
    }
}

// The candle BP turns its paper sprite towards the active camera. Preserve
// the component's authored scale and pivot in the perspective projection.
fn flame(dst: &mut RgbaImage, view: &vnab_core::browse::mesh::Viewpoint, transform: crate::placement::Transform, img: &RgbaImage) {
    let p = transform.vertex([0.; 5]);
    let axis = |a: [f32; 3]| (0..3).map(|i| a[i] * (p[i] - view.position[i])).sum::<f32>();
    let z = axis(view.axes[2]);
    if z < 1. {
        return;
    }
    let focal = dst.width() as f32 * 0.5 / (view.fov.to_radians() * 0.5).tan();
    let scale = focal / z;
    let x = dst.width() as f32 * 0.5 + axis(view.axes[0]) * scale;
    let y = dst.height() as f32 * 0.5 + axis(view.axes[1]) * scale;
    let up = transform.vertex([0., 0., img.height() as f32, 0., 0.]);
    let h = ((0..3).map(|i| (up[i] - p[i]).powi(2)).sum::<f32>().sqrt() * scale).round();
    let w = (h * img.width() as f32 / img.height() as f32).round();
    if !(1.0..=512.).contains(&w) || !(1.0..=512.).contains(&h) || x.abs() > 1024. || y.abs() > 1024. {
        return;
    }
    let sprite = imageops::thumbnail(img, w as u32, h as u32);
    imageops::overlay(dst, &sprite, (x - w * 0.5).round() as i64, (y - h * 0.5).round() as i64);
}
