//! Non-package resources from Engine/Content. Keep original bytes for export.
use crate::read::Reader;
use anyhow::{Context, Result, ensure};
use resvg::{tiny_skia, usvg};
use vnab_core::{
    Task,
    browse::{Body, Frame},
};

pub fn svg(data: &[u8]) -> Result<Frame> {
    ensure!(data.len() <= 4 << 20, "SVG too large");
    // A packaged icon must never load files from the host.
    let opt = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver { resolve_data: Box::new(|_, _, _| None), resolve_string: Box::new(|_, _| None) },
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(std::str::from_utf8(data)?, &opt)?;
    let size = tree.size().to_int_size();
    let (width, height) = (size.width(), size.height());
    ensure!(width <= 4096 && height <= 4096, "SVG dimensions");
    let mut canvas = tiny_skia::Pixmap::new(width, height).context("SVG canvas")?;
    resvg::render(&tree, tiny_skia::Transform::identity(), &mut canvas.as_mut());
    let mut pixels = canvas.take();
    // tiny-skia stores premultiplied colors; the viewer accepts straight RGBA.
    for [r, g, b, a] in pixels.as_chunks_mut::<4>().0 {
        if *a != 0 && *a != 255 {
            let alpha = u16::from(*a);
            for c in [r, g, b] {
                *c = ((u16::from(*c) * 255 + alpha / 2) / alpha) as u8;
            }
        }
    }
    Ok(Frame { width, height, channels: 4, pixels, delay_ms: 0 })
}

pub fn locmeta(data: &[u8]) -> Result<Body> {
    let mut r = Reader(data);
    ensure!(r.take(16)? == [0x4f, 0xee, 0x4c, 0xa1, 0x68, 0x48, 0x55, 0x83, 0x6c, 0x4c, 0x46, 0xbd, 0x70, 0xda, 0x50, 0x7c]);
    let version = r.int(1)?;
    ensure!(version <= 2, "locmeta v{version}");
    let mut lines = vec![format!("{}: {}", tr!("源语言", "Native culture"), r.string()?), format!("{}: {}", tr!("资源文件", "Resource"), r.string()?)];
    if version >= 1 {
        for _ in 0..r.count(4096)? {
            lines.push(r.string()?);
        }
    }
    if version == 2 {
        lines.push(format!("Flags: 0x{:08x}", r.next()?));
    }
    ensure!(r.0.is_empty(), "trailing locmeta data");
    Ok(Body::text(lines, None))
}

pub fn locres(data: &[u8], task: &Task) -> Result<Body> {
    let mut r = Reader(data);
    ensure!(r.take(16)? == [0x0e, 0x14, 0x74, 0x75, 0x67, 0x4a, 0x03, 0xfc, 0x4a, 0x15, 0x90, 0x9d, 0xc3, 0x37, 0x7f, 0x1b]);
    let version = r.int(1)?;
    ensure!(matches!(version, 1 | 3), "locres v{version}");
    let offset = r.int(8)?;
    let (index, pool) = data.get(..offset).and_then(|head| head.get(25..)).map(|head| (head, &data[offset..])).context("locres string pool")?;
    let mut pool = Reader(pool);
    let mut strings = Vec::new();
    for i in 0..pool.count(500_000)? {
        if i % 1024 == 0 {
            task.check()?;
        }
        strings.push(pool.string()?);
        if version == 3 {
            pool.next()?;
        } // Reference count
    }
    ensure!(pool.0.is_empty(), "locres string pool length");
    let mut r = Reader(index);
    let total = if version == 3 { Some(r.count(500_000)?) } else { None };
    let mut lines = vec![];
    let mut budget = 64usize << 20;
    for _ in 0..r.count(100_000)? {
        task.check()?;
        if version == 3 {
            r.next()?;
        } // Namespace hash
        let ns = r.string()?;
        for _ in 0..r.count(500_000 - lines.len())? {
            if version == 3 {
                r.next()?;
            } // Key hash
            let key = r.string()?;
            r.next()?; // Source text hash
            let value = strings.get(r.next()?).context("locres string index")?;
            budget = budget.checked_sub(ns.len() + key.len() + value.len() + 4).context("locres preview too large")?;
            lines.push(format!("{ns}\t{key}\t{value}").replace('\r', "").replace('\n', "\\n"));
        }
    }
    ensure!(r.0.is_empty() && total.is_none_or(|n| n == lines.len()), "locres index length");
    if lines.is_empty() {
        lines.push(tr!("没有翻译条目", "No translations").into());
    }
    Ok(Body::text(lines, None))
}

use crate::{
    archive::Archive,
    texture::Texture,
    zen::{Classes, Package},
};
use std::sync::Arc;
use vnab_core::browse::Media;

// Engine and plug-in content lives outside /Game. Keep each dependency in
// its own mount instead of merging engine defaults into the game's gallery.
pub enum Auxiliary {
    Image(Texture),
    Sound,
}
impl Auxiliary {
    pub fn probe(a: &Archive, stem: &str, classes: &Classes) -> Result<Option<Self>> {
        let entry = *a.entries.get(&format!("{stem}.uasset")).context("auxiliary owner")?;
        let data = a.get(entry, 64 << 10)?;
        let p = Package::parse(&data, classes)?;
        let bulk = a.entries.contains_key(&format!("{stem}.ubulk"));
        if p.has("Texture2D") {
            let t = Texture::parse(&p, &data)?;
            if t.slices == 1 && (!t.external || bulk) {
                return Ok(Some(Self::Image(t)));
            }
        }
        if bulk && p.has("SoundWave") && p.names.iter().any(|n| n == "BINKA") {
            return Ok(Some(Self::Sound));
        }
        Ok(None)
    }
    pub fn tag(&self) -> Media {
        match self {
            Self::Image(_) => Media::Image,
            Self::Sound => Media::Audio,
        }
    }
    pub fn preview(&self, a: &Archive, key: &str, bytes: &[u8], classes: &Classes, task: &Task) -> Result<(String, Body)> {
        let (stem, ext) = key.rsplit_once('.').context("asset suffix")?;
        let companion = |suffix: &str| a.get(*a.entries.get(&format!("{stem}.{suffix}")).context("missing companion")?, usize::MAX);
        let other;
        match self {
            Self::Image(t) => {
                let source = if t.external == (ext == "ubulk") {
                    bytes
                } else {
                    other = companion(if t.external { "ubulk" } else { "uasset" })?;
                    &other
                };
                Ok((t.label(), Body::Image(vec![crate::playback::frame(t.rgba(source, 0)?)])))
            }
            Self::Sound => {
                let (asset, bulk) = if ext == "ubulk" {
                    other = companion("uasset")?;
                    (other.as_slice(), bytes)
                } else {
                    other = companion("ubulk")?;
                    (bytes, other.as_slice())
                };
                let pkg = Package::parse(asset, classes)?;
                let audio = crate::binka::preview(&pkg, asset, bulk, task)?;
                Ok((format!("BINKA · {} Hz · {} ch · {:.2} s", audio.rate, audio.channels.len(), audio.seconds()), Body::Audio(Arc::new(audio))))
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn icon_is_straight_rgba_and_bounded() -> Result<()> {
        let icon = svg(br#"<svg xmlns="http://www.w3.org/2000/svg" width="2" height="1"><rect width="1" height="1" fill="red" opacity="0.5"/></svg>"#)?;
        assert_eq!(&icon.pixels[..3], &[255, 0, 0]);
        assert!((127..=128).contains(&icon.pixels[3]));
        assert_eq!(&icon.pixels[4..], &[0; 4]);
        assert!(svg(br#"<svg xmlns="http://www.w3.org/2000/svg" width="5000" height="1"/>"#).is_err());
        Ok(())
    }
    #[test]
    fn compact_translations_validate_string_index() -> Result<()> {
        let mut x = vec![0x0e, 0x14, 0x74, 0x75, 0x67, 0x4a, 3, 0xfc, 0x4a, 0x15, 0x90, 0x9d, 0xc3, 0x37, 0x7f, 0x1b, 1];
        x.extend(49u64.to_le_bytes());
        for v in [1u32, 0, 1, 0, 0, 0, 1, 3] {
            x.extend(v.to_le_bytes());
        }
        x.extend(b"OK\0");
        let task = Task::silent();
        let Body::Text { lines, .. } = locres(&x, &task)? else { panic!() };
        assert_eq!(lines[0], "\t\tOK");
        x[45] = 1;
        assert!(locres(&x, &task).is_err());
        x[17..25].fill(255);
        assert!(locres(&x, &task).is_err());
        Ok(())
    }
}
