//! PUKEY mouth tracks: the rectangle is specified on a reference canvas, not the MP4's cooked size.
use crate::{assets::Catalog, game::Store, playback, read::Reader, zen::Package};
use anyhow::{Context, Result, ensure};
use image::{RgbaImage, imageops};
use std::sync::{Arc, Mutex};
use vnab_core::{
    Task,
    browse::{Frame, MovieSource},
    scene::{self, Scene},
};
use vnab_media::video::{Decoder, Item};
#[derive(Clone)]
pub struct Mouth {
    pub movie: String,
    pub textures: Vec<String>,
    pub rate: u32,
    canvas: (u32, u32),
    rect: [i32; 4],
    ys: Vec<i32>,
    selector: Vec<u8>,
}
impl Mouth {
    pub fn parse(pkg: &Package, x: &[u8]) -> Result<Vec<(String, Self)>> {
        let mut r = Reader(pkg.export("BCS_FamMouthDataAsset")?.data(x)?);
        ensure!(r.take(2)? == [0, 3]);
        let mut result = vec![];
        for _ in 0..r.count(512)? {
            ensure!(r.take(2)? == [0, 15]);
            let id = r.string()?;
            crate::read::safe(&id)?;
            let src = r.string()?;
            let path = src.strip_prefix("/Game/").and_then(|s| s.split_once('.')).context("mouth source")?.0;
            let movie = format!("{path}.uasset");
            let canvas = (r.count(16384)? as u32, r.count(16384)? as u32);
            let count = r.count(4096)?;
            let rate = r.count(240)? as u32;
            ensure!(canvas.0 > 0 && canvas.1 > 0 && rate > 0 && count > 0);
            for role in 1..=2 {
                ensure!(r.take(2)? == [0, 17]);
                let base = pkg.reference(r.next()? as i32)?;
                let mut textures = vec![base.to_string()];
                for _ in 0..r.count(255)? {
                    textures.push(pkg.reference(r.next()? as i32)?.to_string())
                }
                let _x = r.next()?;
                let y = r.count(16384)? as i32;
                r.take(8)?;
                let mut rect = [0; 4];
                for value in &mut rect {
                    *value = r.count(16384)? as i32
                }
                ensure!(rect[2] > 0 && rect[3] > 0 && r.next()? == count);
                let ys = (0..count).map(|_| Ok(r.count(16384)? as i32 - y + rect[1])).collect::<Result<Vec<_>>>()?;
                let n = r.count(count)?;
                ensure!(n == 0 || n == count);
                let selector = r.take(n)?.to_vec();
                ensure!(selector.iter().all(|&i| (i as usize) < textures.len()));
                result.push((format!("Mouth/{id}/A{role}"), Self { movie: movie.clone(), textures, canvas, rate, rect, ys, selector }));
            }
        }
        Ok(result)
    }
    pub fn selected(&self, i: usize) -> usize {
        self.selector.get(i).copied().unwrap_or(0) as usize
    }
    pub fn len(&self) -> usize {
        self.ys.len()
    }
    fn input(&self, store: &Store, cat: &Catalog) -> Result<MovieSource> {
        store.movie(cat.movie_path(&self.movie)?.context("mouth video")?)
    }
    fn patches(&self, store: &Store, cat: &Catalog, w: u32, h: u32) -> Result<Vec<RgbaImage>> {
        let (sx, sy) = (w as f64 / self.canvas.0 as f64, h as f64 / self.canvas.1 as f64);
        let width = (self.rect[2] as f64 * sx).round() as u32;
        let height = (self.rect[3] as f64 * sy).round() as u32;
        ensure!(width > 0 && width <= w && height > 0 && height <= h && width as u64 * height as u64 * self.textures.len() as u64 <= 16_000_000);
        self.textures
            .iter()
            .map(|k| {
                let tex = playback::texture(store, cat, k)?;
                ensure!(tex.dimensions() == (self.rect[2] as u32, self.rect[3] as u32), "mouth rectangle: {k}");
                Ok(imageops::resize(&tex, width, height, imageops::FilterType::Triangle))
            })
            .collect()
    }
    fn composite(&self, mut img: RgbaImage, patches: &[RgbaImage], i: usize) -> Frame {
        let which = self.selected(i);
        let x = (img.width() as f64 * self.rect[0] as f64 / self.canvas.0 as f64).round() as i64;
        let y = (img.height() as f64 * self.ys[i] as f64 / self.canvas.1 as f64).round() as i64;
        imageops::overlay(&mut img, &patches[which], x, y);
        playback::frame(img)
    }
    pub fn scene(&self, store: &Store, cat: &Catalog) -> Result<Scene> {
        let decoder = Decoder::open_playback(vnab_media::video::open_source(&self.input(store, cat)?)?, 48000, 2)?;
        let (w, h) = (decoder.info.width, decoder.info.height);
        ensure!(w > 0 && h > 0 && u64::from(w) * u64::from(h) <= 16_000_000);
        let patches = self.patches(store, cat, w, h)?;
        Ok(Scene { size: [w, h], fps: self.rate, source: Arc::new(Stream { mouth: self.clone(), patches, state: Mutex::new((decoder, 0)) }) })
    }
    pub fn still(&self, store: &Store, cat: &Catalog, task: &Task) -> Result<Frame> {
        let scene = self.scene(store, cat)?;
        Ok(scene.source.texture("0", task)?.frame)
    }
}
struct Stream {
    mouth: Mouth,
    patches: Vec<RgbaImage>,
    state: Mutex<(Decoder, usize)>,
}
impl scene::Source for Stream {
    fn sample(&self, request: scene::Request, task: &Task) -> Result<scene::Sample> {
        task.check()?;
        request.check()?;
        let idx = (request.time * self.mouth.rate as f64).floor() as usize % self.mouth.len();
        Ok(scene::Sample {
            draws: vec![scene::Draw { texture: idx.to_string(), matrix: [1., 0., 0., 1., 0., 0.], color: [1.; 4], mask: None, blend: scene::Blend::Over }],
            opaque: true,
            wait: None,
        })
    }
    fn texture(&self, key: &str, task: &Task) -> Result<scene::Texture> {
        let wanted = key.parse::<usize>()?;
        ensure!(wanted < self.mouth.len());
        let mut state = self.state.lock().map_err(|_| anyhow::anyhow!("movie lock"))?;
        let (dec, next) = &mut *state;
        if wanted < *next {
            dec.seek(0.)?;
            *next = 0;
        }
        loop {
            task.check()?;
            if let Item::Video { width, height, rgba, .. } = dec.next_item()?.context("short mouth animation")? {
                *next += 1;
                if *next == wanted + 1 {
                    let img = RgbaImage::from_raw(width, height, rgba).context("movie buffer")?;
                    return Ok(scene::Texture { frame: self.mouth.composite(img, &self.patches, wanted), sampling: Default::default() });
                }
            }
        }
    }
}
