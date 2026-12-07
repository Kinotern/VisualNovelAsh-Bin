//! PGD gallery backed by PAC indexes. Images are decoded only when selected.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::Frame;
use vnab_core::engine::{Gallery, GalleryGroup, GalleryItem, Shelf};

use crate::game::SoftpalGame;

struct Group {
    shelf: Shelf,
    archive: usize,
    name: String,
    entries: Vec<usize>,
}

pub struct SoftpalGallery {
    game: SoftpalGame,
    groups: Vec<Group>,
}

fn shelf(stem: &str) -> Shelf {
    if stem.starts_with("st") || stem == "face" {
        Shelf::Sprite
    } else if stem.starts_with("ev") || stem.starts_with("bk") || stem.starts_with("etc") || stem == "update2" {
        Shelf::Cg
    } else {
        Shelf::Other
    }
}

fn group_name(name: &str, shelf: Shelf) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    if shelf == Shelf::Sprite {
        stem.split('_').next().unwrap_or(stem).to_owned()
    } else if stem.starts_with("EV") || stem.starts_with("BK") {
        stem.chars().take(5).collect()
    } else {
        stem.split('_').next().unwrap_or(stem).to_owned()
    }
}

impl SoftpalGallery {
    pub fn build(game: &SoftpalGame) -> Self {
        let mut groups = Vec::new();
        for (archive, pack) in game.packs.iter().enumerate() {
            let stem = pack.label.trim_end_matches(".pac").to_ascii_lowercase();
            let shelf = shelf(&stem);
            let mut buckets = BTreeMap::<String, Vec<usize>>::new();
            for (i, entry) in pack.data.entries().iter().enumerate() {
                if entry.name.to_ascii_lowercase().ends_with(".pgd") {
                    buckets.entry(group_name(&entry.name, shelf)).or_default().push(i);
                }
            }
            for (name, entries) in buckets {
                groups.push(Group { shelf, archive, name, entries });
            }
        }
        Self { game: game.clone(), groups }
    }

    fn item_key(g: &Group) -> String {
        format!("{}::{}", g.archive, g.name)
    }
    fn find(&self, key: &str) -> Option<&Group> {
        self.groups.iter().find(|g| Self::item_key(g) == key)
    }
    fn entry(&self, item: &str, variant: &str) -> Result<(&Group, usize)> {
        let group = self.find(item).context("gallery group not found")?;
        let (archive, index) = variant.split_once(':').context("invalid gallery variant")?;
        let archive: usize = archive.parse()?;
        let index: usize = index.parse()?;
        anyhow::ensure!(archive == group.archive && group.entries.contains(&index), "gallery variant not in group");
        Ok((group, index))
    }
}

impl Gallery for SoftpalGallery {
    fn index(&self) -> Vec<GalleryGroup> {
        let mut out = Vec::new();
        for (shelf, title) in [(Shelf::Sprite, tr!("立绘", "Sprites")), (Shelf::Cg, "CG"), (Shelf::Other, tr!("其他", "Other"))] {
            for (archive, pack) in self.game.packs.iter().enumerate() {
                let items: Vec<_> = self
                    .groups
                    .iter()
                    .filter(|g| g.shelf == shelf && g.archive == archive)
                    .map(|g| GalleryItem::new(Self::item_key(g), g.name.clone(), Some(g.entries.len())))
                    .collect();
                if !items.is_empty() {
                    out.push(GalleryGroup { name: format!("{title} · {}", pack.label), shelf, items });
                }
            }
        }
        out
    }
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        let Some(group) = self.find(item) else { return Vec::new() };
        group.entries.iter().map(|&i| (format!("{}:{i}", group.archive), self.game.packs[group.archive].data.entries()[i].name.clone())).collect()
    }
    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        let (group, index) = self.entry(item, variant)?;
        Ok(vec![self.game.render_member(&self.game.packs[group.archive], index)?])
    }
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        std::fs::create_dir_all(out)?;
        let mut done = 0;
        for (item, variant) in items {
            task.check()?;
            let (group, index) = self.entry(item, variant)?;
            let frame = self.game.render_member(&self.game.packs[group.archive], index)?;
            let pack = &self.game.packs[group.archive];
            let name = &pack.data.entries()[index].name;
            let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
            let file = std::fs::File::create(out.join(format!("{}_{}.png", pack.label.trim_end_matches(".pac"), stem)))?;
            let mut png = png::Encoder::new(file, frame.width, frame.height);
            png.set_color(png::ColorType::Rgba);
            png.set_depth(png::BitDepth::Eight);
            png.write_header()?.write_image_data(&frame.pixels)?;
            done += 1;
        }
        Ok(done)
    }
}
