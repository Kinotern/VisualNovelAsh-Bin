//! The Steam Catboys installation stores full pictures outside its UnityFS thumbnails.
use crate::catalog::{Catalog, key};
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};
use vnab_core::{Task, browse::Frame, engine::Shelf, log::Cat};

pub fn applies(data: &Path) -> bool {
    data.file_name().is_some_and(|n| n == "NEKOPARA - Catboys Paradise_Data")
        && data.join("StreamingAssets/AdvMain/Windows/advmain.scenarios.asset").is_file()
        && data.join("StreamingAssets/fullinst").is_dir()
}

pub struct Still {
    pub path: PathBuf,
    pub shelf: Shelf,
    pub group: String,
    pub name: String,
    pub size: (u32, u32),
}

pub fn images(data: &Path, cat: &Catalog, task: &Task) -> Result<Vec<Still>> {
    let base = data.join("StreamingAssets");
    let mut seen = std::collections::HashSet::new();
    let mut sorted = cat.loose_textures().collect::<Vec<_>>();
    sorted.sort_unstable();
    let mut out = Vec::new();
    for (file, ty, label, thumb) in sorted {
        task.check()?;
        let leaf = Path::new(file);
        if leaf.file_name() != Some(leaf.as_os_str()) || !leaf.extension().is_some_and(|s| s.eq_ignore_ascii_case("jpg")) {
            continue;
        }
        let (dir, shelf) = if ty == "Event" { ("event", Shelf::Cg) } else { ("bg", Shelf::Other) };
        if !seen.insert((dir, key(file))) {
            continue;
        }
        // The overlapping preinstall images in this edition are exactly the
        // same images. Try the complete installation first.
        let Some(path) = ["fullinst", "preinst"].into_iter().map(|set| base.join(set).join(dir).join(file)).find(|p| p.is_file()) else {
            task.warn(Cat::Read, format!("Texture: {label} · {file} 不在安装目录"));
            continue;
        };
        let size = image::ImageReader::open(&path)?.with_guessed_format()?.into_dimensions()?;
        ensure!(size.0 > 0 && size.1 > 0 && u64::from(size.0) * u64::from(size.1) <= 64 * 1024 * 1024, "invalid JPEG size");
        out.push(Still { path, shelf, group: if thumb.is_empty() { key(file) } else { key(thumb) }, name: format!("{label} · {file}"), size });
    }
    Ok(out)
}

pub fn frame(path: &Path, size: (u32, u32)) -> Result<Frame> {
    let mut reader = image::ImageReader::open(path)?.with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(size.0);
    limits.max_image_height = Some(size.1);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let rgba = reader.decode().with_context(|| path.display().to_string())?.into_rgba8();
    ensure!(rgba.dimensions() == size, "JPEG changed after indexing");
    Ok(Frame { width: size.0, height: size.1, channels: 4, pixels: rgba.into_raw(), delay_ms: 0 })
}
