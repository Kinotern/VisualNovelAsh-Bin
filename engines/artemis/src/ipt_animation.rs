//! IPT animation stays as paths/timing until a frame is requested.
use crate::{catalog::Catalog, ipt};
use anyhow::{Context, Result, ensure};
use std::{io::Read, sync::Arc};
use vnab_core::{
    Task,
    browse::{AnimStep, Animation, Body, Frame},
    scene::{self, Scene},
};
struct Entry {
    path: String,
    size: [u32; 2],
}
pub struct Player {
    catalog: Arc<Catalog>,
    entries: Vec<Entry>,
    delay: f64,
    looping: bool,
    size: [u32; 2],
}
impl Player {
    pub fn open(catalog: Arc<Catalog>, name: &str, task: &Task) -> Result<Option<Arc<Self>>> {
        if crate::game::extension(name) != "ipt" {
            return Ok(None);
        }
        let member = catalog.resolve(name)?;
        let Some(spec) = ipt::animation_spec(&member.read(task)?)? else { return Ok(None) };
        let parent = member.name.rsplit_once('/').map_or("", |p| p.0);
        let mut entries = Vec::new();
        let mut size = [0, 0];
        for file in spec.files {
            task.check()?;
            let image = catalog.image_member(&file, parent)?;
            let wh = if crate::game::extension(&image.name) == "png" {
                let mut head = [0; 24];
                image.stream()?.read_exact(&mut head)?;
                ensure!(&head[..8] == b"\x89PNG\r\n\x1a\n" && &head[12..16] == b"IHDR", "invalid animation PNG header");
                [u32::from_be_bytes(head[16..20].try_into()?), u32::from_be_bytes(head[20..24].try_into()?)]
            } else {
                let f = catalog.render(&image.name, task)?.into_iter().next().context("empty animation source")?;
                [f.width, f.height]
            };
            ensure!(wh[0] > 0 && wh[1] > 0 && u64::from(wh[0]) * u64::from(wh[1]) <= 64 * 1024 * 1024, "animation frame exceeds limit");
            size = [size[0].max(wh[0]), size[1].max(wh[1])];
            entries.push(Entry { path: image.name, size: wh });
        }
        ensure!(u64::from(size[0]) * u64::from(size[1]) <= 64 * 1024 * 1024, "animation canvas exceeds limit");
        Ok(Some(Arc::new(Self { catalog, entries, delay: spec.delay, looping: spec.looping, size })))
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn size(&self) -> [u32; 2] {
        self.size
    }
    pub fn variant(&self, key: &str) -> Result<usize> {
        let index = if key == "0" { 0 } else { key.strip_prefix("frame:").context("invalid animation variant")?.parse()? };
        ensure!(index < self.len(), "animation frame index out of range");
        Ok(index)
    }
    pub fn frame(&self, index: usize, task: &Task) -> Result<Frame> {
        let entry = self.entries.get(index).context("animation frame index out of range")?;
        let mut f = self.catalog.render(&entry.path, task)?.into_iter().next().context("empty animation frame")?;
        f.check()?;
        f.delay_ms = (((index + 1) as f64 * self.delay).round() - (index as f64 * self.delay).round()) as u32;
        Ok(f)
    }
    pub fn variants(&self) -> Vec<(String, String)> {
        std::iter::once(("0".into(), tr!("播放动画", "Play animation").into()))
            .chain((0..self.len()).map(|i| (format!("frame:{i}"), trf!("第 {} 帧", "Frame {}", i + 1))))
            .collect()
    }
    pub fn scene(self: &Arc<Self>) -> Scene {
        Scene { size: self.size(), fps: 60, source: self.clone() }
    }
    pub fn info(&self, key: &str) -> Result<vnab_core::engine::GalleryInfo> {
        let i = self.variant(key)?;
        let entry = &self.entries[i];
        Ok(vnab_core::engine::GalleryInfo {
            kind: tr!("IPT 动画", "IPT animation").into(),
            canvas: if key == "0" { (self.size[0], self.size[1]) } else { (entry.size[0], entry.size[1]) },
            frames: if key == "0" { self.len() } else { 1 },
            layers: vec![vnab_core::engine::GalleryLayer {
                name: entry.path.clone(),
                source: entry.path.clone(),
                size: (entry.size[0], entry.size[1]),
                ..Default::default()
            }],
            ..Default::default()
        })
    }
    pub fn thumbnail(&self, key: &str, max: u32) -> Result<Frame> {
        let f = self.frame(self.variant(key)?, &Task::silent())?;
        let image = image::RgbaImage::from_raw(f.width, f.height, f.pixels).context("invalid animation frame")?;
        let image = image::DynamicImage::ImageRgba8(image).thumbnail(max.max(1), max.max(1)).to_rgba8();
        Ok(Frame { width: image.width(), height: image.height(), channels: 4, pixels: image.into_raw(), delay_ms: 0 })
    }
    pub fn browser(&self, task: &Task) -> Result<(Body, Option<String>)> {
        let bytes = self
            .entries
            .iter()
            .try_fold(0u64, |total, e| total.checked_add(u64::from(e.size[0]) * u64::from(e.size[1]) * 4))
            .context("animation size overflow")?;
        if bytes > 128 << 20 {
            return Ok((
                Body::Image(vec![{
                    let mut f = self.frame(0, task)?;
                    f.delay_ms = 0;
                    f
                }]),
                Some(tr!("动画：可在图库中播放并逐帧查看。", "Animation: play or inspect individual frames in the gallery.").into()),
            ));
        }
        let mut frames = Vec::new();
        let mut steps = Vec::new();
        for i in 0..self.len() {
            task.check()?;
            let f = self.frame(i, task)?;
            steps.push(AnimStep { frame: Some(i), ticks: f.delay_ms });
            frames.push(f);
        }
        Ok((Body::Animation { frames, anim: Animation { audio: None, steps, ticks_per_second: 1000., looping: self.looping, loop_from: 0 } }, None))
    }
}
impl scene::Source for Player {
    fn sample(&self, request: scene::Request, task: &Task) -> Result<scene::Sample> {
        task.check()?;
        request.check()?;
        let step = ((request.time * 1000. + 1e-7) / self.delay).floor() as usize;
        let i = if self.looping { step % self.len() } else { step.min(self.len() - 1) };
        Ok(scene::Sample {
            opaque: false,
            wait: None,
            draws: vec![scene::Draw {
                texture: self.entries[i].path.clone(),
                matrix: [1., 0., 0., 1., 0., 0.],
                color: [1.; 4],
                mask: None,
                blend: scene::Blend::Over,
            }],
        })
    }
    fn texture(&self, key: &str, task: &Task) -> Result<scene::Texture> {
        let i = self.entries.iter().position(|e| e.path == key).context("unknown animation texture")?;
        Ok(scene::Texture { frame: self.frame(i, task)?, sampling: Default::default() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use vnab_core::{
        browse::{EngineSettings, Loc},
        engine::{Gallery, GalleryMedia, Game},
    };
    struct Temp(PathBuf);
    impl Temp {
        fn new() -> Self {
            let p = std::env::temp_dir().join(format!(
                "vnab-ipt-player-{}-{}",
                std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
            ));
            std::fs::create_dir_all(p.join("image/anime")).unwrap();
            Self(p)
        }
        fn png(&self, name: &str, w: u32, h: u32, color: [u8; 4]) {
            image::RgbaImage::from_pixel(w, h, image::Rgba(color)).save(self.0.join(format!("image/anime/{name}.png"))).unwrap();
        }
        fn ipt(&self, body: &str) {
            std::fs::write(self.0.join("image/anime/test.ipt"), body).unwrap();
        }
        fn player(&self) -> Arc<Player> {
            Player::open(Arc::new(Catalog::open(&self.0, &Task::silent()).unwrap()), "image/anime/test.ipt", &Task::silent()).unwrap().unwrap()
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            if self.0.parent() == Some(std::env::temp_dir().as_path()) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }
    #[test]
    fn native_timing_looping_frame_selection_and_exports_match() -> Result<()> {
        let t = Temp::new();
        t.png("a", 1, 1, [1, 2, 3, 255]);
        t.png("b", 2, 1, [4, 5, 6, 255]);
        let text = "ipt={mode='anime_full',base={w=2,h=1,time=62.5,max=2,loop=0},{'a'},{'b'}}";
        t.ipt(text);
        let p = t.player();
        let scene = p.scene();
        let task = Task::silent();
        let key = |time| scene.source.sample(scene::Request { inputs: Vec::new(), time, seed: 1 }, &task).unwrap().draws[0].texture.clone();
        assert!(key(0.).ends_with("a.png"));
        assert!(key(0.0625).ends_with("b.png"));
        assert!(key(100.).ends_with("b.png"));
        assert_eq!(p.size(), [2, 1]);
        assert_eq!(p.variant("frame:1")?, 1);
        assert!(p.variant("frame:2").is_err());
        assert_eq!(p.info("frame:0")?.canvas, (1, 1));
        let (body, note) = p.browser(&task)?;
        assert!(note.is_none());
        let Body::Animation { frames, anim } = body else { anyhow::bail!("small native animation expected") };
        assert_eq!(frames.len(), 2);
        assert!(!anim.looping);
        assert_eq!(anim.steps.iter().map(|s| s.ticks).collect::<Vec<_>>(), [63, 62]);
        let lib = crate::gallery::Library::open(&t.0, &task)?;
        assert!(matches!(lib.media("image/anime/test.ipt", "0", &task)?, Some(GalleryMedia::Scene(_))));
        assert_eq!(lib.variants("image/anime/test.ipt").len(), 3);
        let out = t.0.join("out");
        std::fs::create_dir(&out)?;
        lib.export(&[("image/anime/test.ipt".into(), "frame:1".into())], &out, &task)?;
        let exported = image::open(std::fs::read_dir(&out)?.next().unwrap()?.path())?.to_rgba8();
        assert_eq!(exported.as_raw(), &[4, 5, 6, 255, 4, 5, 6, 255]);
        t.ipt(&text.replace("loop=0", "loop=-1"));
        let scene = t.player().scene();
        assert!(scene.source.sample(scene::Request { inputs: Vec::new(), time: 0.125, seed: 1 }, &task)?.draws[0].texture.ends_with("a.png"));
        std::fs::remove_file(t.0.join("image/anime/a.png"))?;
        let sample = scene.source.sample(scene::Request { inputs: Vec::new(), time: 0., seed: 1 }, &task)?; // Sampling paths requires no image decode.
        assert!(scene.source.texture(&sample.draws[0].texture, &task).is_err());
        Ok(())
    }
    #[test]
    fn large_animation_file_preview_does_not_expand_the_sequence() -> Result<()> {
        let t = Temp::new();
        t.png("a", 1600, 900, [1, 2, 3, 255]);
        t.ipt(&format!("ipt={{mode='anime_full',base={{w=1600,h=900,time=71,max=119,loop=0}},{}}}", "{'a'},".repeat(119)));
        let p = t.player();
        let (body, note) = p.browser(&Task::silent())?;
        let Body::Image(frames) = body else { anyhow::bail!("bounded still preview expected") };
        assert_eq!(frames.len(), 1);
        assert_eq!((frames[0].width, frames[0].height), (1600, 900));
        assert!(note.is_some());
        assert_eq!(p.variants().len(), 120);
        let browser = crate::game::Browser::new(&t.0);
        let content = browser.load(&Loc::Path(t.0.join("image/anime/test.ipt")), &EngineSettings::default(), &Task::silent())?;
        assert!(matches!(content.body,Body::Image(ref f) if f.len()==1));
        assert!(!content.notes.is_empty());
        Ok(())
    }
}
