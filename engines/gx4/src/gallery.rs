//! 图库：CG（`Visual.pac`）与立绘（`Stand_c.pac`）分组，供立绘查看器使用。
//!
//! 分组规则（引擎资源命名决定）：
//! * `Visual.pac`：`EV_<角色/场景>_…` 与 4K 版 `ZEV_……` 归到同一组，组名 `CG · <前缀>`；
//! * `Stand_c.pac`：`<角色>_<衣装><表情>`，按首个下划线前的角色名分组；
//! * `Thumbnail.pac` / `System*Update*.pac`：`其他` 分页。

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::MovieSource;
use vnab_core::browse::{Frame, Layered};
use vnab_core::engine::{Facet, Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf};

use crate::game::ArchiveInfo;
use crate::pac::PacArchive;
use crate::spm::Spm;

/// 一组差分。
#[derive(Debug, Clone)]
struct Group {
    shelf: Shelf,
    name: String,
    /// 所属封包显示名（`Visual.pac` / `Update\VisualUpdate1.pac`）。
    label: String,
    items: Vec<(String, String)>,
}

/// 图库数据源。
pub struct Gx4Gallery {
    root: PathBuf,
    groups: Vec<Group>,
    pacs: HashMap<String, Arc<PacArchive>>,
    spm_pages: HashMap<String, SpmPage>,
    frame_cache: Mutex<FrameCache>,
}

const FRAME_CACHE_LIMIT: usize = 64 * 1024 * 1024;

#[derive(Default)]
struct FrameCache {
    frames: HashMap<String, Arc<Frame>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl FrameCache {
    fn get(&mut self, key: &str) -> Option<Arc<Frame>> {
        let frame = Arc::clone(self.frames.get(key)?);
        self.order.retain(|entry| entry != key);
        self.order.push_back(key.to_owned());
        Some(frame)
    }

    fn insert(&mut self, key: String, frame: Arc<Frame>) {
        let bytes = frame.pixels.len();
        if bytes > FRAME_CACHE_LIMIT {
            return;
        }
        while self.bytes + bytes > FRAME_CACHE_LIMIT {
            let Some(oldest) = self.order.pop_front() else { break };
            if let Some(evicted) = self.frames.remove(&oldest) {
                self.bytes -= evicted.pixels.len();
            }
        }
        self.bytes += bytes;
        self.order.push_back(key.clone());
        self.frames.insert(key, frame);
    }
}

struct SpmPage {
    stand_label: String,
    spm: Arc<Spm>,
    page: usize,
}

impl Gx4Gallery {
    /// 按封包索引建图库（只读 TOC，不解码）。
    pub fn build(root: &Path, archives: &[ArchiveInfo], task: &Task) -> Result<Self> {
        let mut groups: Vec<Group> = Vec::new();
        let mut pacs = HashMap::new();
        let mut stands: Vec<(String, Vec<String>)> = Vec::new();
        for a in archives {
            task.check()?;
            let stem = a.stem.to_ascii_lowercase();
            // 语音/音效封包不属于图库
            if stem.contains("voice") || stem.contains("bgm") || stem.contains("se") {
                continue;
            }
            let shelf = if stem.contains("visual") {
                Shelf::Cg
            } else if stem.contains("stand") {
                Shelf::Sprite
            } else {
                Shelf::Other
            };
            let Ok(opened) = PacArchive::open(&a.path) else {
                continue;
            };
            let arc = Arc::new(opened);
            if shelf == Shelf::Sprite {
                stands.push((a.label.clone(), arc.entries().iter().map(|e| e.name.clone()).collect()));
                pacs.insert(a.label.clone(), arc);
                task.advance(1);
                continue;
            }
            let mut buckets: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
            for e in arc.entries() {
                let key = group_key(shelf, &e.name);
                let label = variant_label(shelf, &e.name);
                buckets.entry(key).or_default().push((e.name.clone(), label));
            }
            for (name, mut items) in buckets {
                items.sort_by(|a, b| a.0.cmp(&b.0));
                groups.push(Group { shelf, name, label: a.label.clone(), items });
            }
            pacs.insert(a.label.clone(), arc);
            task.advance(1);
        }
        let mut spm_pages = HashMap::new();
        let spm_archive = pacs.iter().find(|(label, _)| label.eq_ignore_ascii_case("SPM.pac")).map(|(_, arc)| Arc::clone(arc));
        for (stand_label, names) in stands {
            let known: HashSet<String> = names.iter().map(|n| n.to_ascii_lowercase()).collect();
            let mut referenced = HashSet::new();
            let mut buckets: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
            if let Some(spm_archive) = &spm_archive {
                let mut candidates: Vec<(String, Arc<Spm>, Vec<String>)> = Vec::new();
                let mut overlays = HashSet::new();
                for (i, entry) in spm_archive.entries().iter().enumerate() {
                    task.check()?;
                    if !known.contains(&entry.name.to_ascii_lowercase()) {
                        continue;
                    }
                    let Ok(bytes) = spm_archive.payload(i) else { continue };
                    let Ok(parsed) = crate::spm::parse(bytes) else { continue };
                    let images: Vec<String> = parsed.images.iter().map(|image| stand_member_name(image).to_owned()).collect();
                    if !images.iter().all(|image| known.contains(&image.to_ascii_lowercase())) {
                        continue;
                    }
                    for page in &parsed.pages {
                        for chip in page.chip_rows.iter().skip(1) {
                            if let Some(name) = images.get(chip.image_no as usize) {
                                overlays.insert(name.to_ascii_lowercase());
                            }
                        }
                    }
                    candidates.push((entry.name.clone(), Arc::new(parsed), images));
                }
                for (name, parsed, images) in candidates {
                    // An SPM whose own image is another SPM's second chip describes a local
                    // expression layer, not a complete standalone character composition.
                    if overlays.contains(&name.to_ascii_lowercase()) {
                        continue;
                    }
                    let mut added = false;
                    for (page, data) in parsed.pages.iter().enumerate() {
                        if data.chip_rows.is_empty() {
                            continue;
                        }
                        let key = format!("@spm:{stand_label}:{name}:{page:03}");
                        let expression = parsed
                            .anims
                            .iter()
                            .find(|a| a.pats.iter().any(|(_, pages)| pages.contains(&(page as i32))))
                            .map(|a| a.name.clone())
                            .unwrap_or_else(|| trf!("第 {} 页", "page {}", page + 1));
                        let label = format!("{} · {expression}", variant_label(Shelf::Sprite, &name));
                        buckets.entry(group_key(Shelf::Sprite, &name)).or_default().push((key.clone(), label));
                        spm_pages.insert(key, SpmPage { stand_label: stand_label.clone(), spm: Arc::clone(&parsed), page });
                        added = true;
                    }
                    if added {
                        referenced.extend(images.into_iter().map(|image| image.to_ascii_lowercase()));
                    }
                }
            }
            // Keep unreferenced images visible in other GX4 games with incomplete SPM metadata.
            for name in names {
                if !referenced.contains(&name.to_ascii_lowercase()) {
                    buckets.entry(group_key(Shelf::Sprite, &name)).or_default().push((name.clone(), variant_label(Shelf::Sprite, &name)));
                }
            }
            for (name, mut items) in buckets {
                items.sort_by(|a, b| a.0.cmp(&b.0));
                groups.push(Group { shelf: Shelf::Sprite, name, label: stand_label.clone(), items });
            }
        }
        for subdir in ["Movie", "Update"] {
            let dir = root.join(subdir);
            let Ok(entries) = std::fs::read_dir(&dir) else { continue };
            for entry in entries.flatten() {
                let path = entry.path();
                if !path.is_file()
                    || !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dat"))
                    || !crate::head16(&path).is_some_and(|h| h.starts_with(crate::unity::BUNDLE_MAGIC))
                {
                    continue;
                }
                let stem = path.file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
                let label = format!("{subdir}\\{}", entry.file_name().to_string_lossy());
                groups.push(Group { shelf: Shelf::Other, name: trf!("影片 · {stem}", "Movie · {stem}"), label, items: vec![(stem.clone(), stem)] });
            }
        }
        Ok(Self { root: root.to_path_buf(), groups, pacs, spm_pages, frame_cache: Mutex::new(FrameCache::default()) })
    }

    fn find(&self, item: &str) -> Option<&Group> {
        self.groups.iter().find(|g| item_key(g) == item)
    }

    fn layered_page(&self, variant: &str) -> Result<Option<Layered>> {
        let Some(page) = self.spm_pages.get(variant) else { return Ok(None) };
        crate::spm_view::build(&page.spm, page.page, |image| self.cached_stand_frame(&page.stand_label, stand_member_name(image))).map(Some)
    }

    fn cached_stand_frame(&self, label: &str, name: &str) -> Result<Arc<Frame>> {
        let key = format!("{label}::{name}").to_ascii_lowercase();
        if let Some(frame) = self.frame_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&key) {
            return Ok(frame);
        }
        let archive = self.pacs.get(label).context("stand archive missing from gallery")?;
        let decoded = Arc::new(crate::game::render_pac_member_frame(archive, name)?);
        let mut cache = self.frame_cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(frame) = cache.get(&key) {
            return Ok(frame);
        }
        cache.insert(key, Arc::clone(&decoded));
        Ok(decoded)
    }

    fn render_frame(&self, g: &Group, variant: &str, max_px: u32) -> Result<Frame> {
        if is_movie(g) {
            return vnab_core::media::video_frame(&movie_source(&self.root, g)?, max_px);
        }
        if let Some(layered) = self.layered_page(variant)? {
            return Ok(layered.composite);
        }
        let arc = self.pacs.get(&g.label).context("archive missing from gallery")?;
        crate::game::render_pac_member_frame(arc, variant)
    }
}

fn stand_member_name(image: &str) -> &str {
    let name = image.rsplit(['/', '\\']).next().unwrap_or(image);
    name.strip_suffix(".png").or_else(|| name.strip_suffix(".PNG")).unwrap_or(name)
}

fn item_key(g: &Group) -> String {
    format!("{}::{}", shelf_tag(g.shelf), g.name)
}

fn shelf_tag(s: Shelf) -> &'static str {
    match s {
        Shelf::Cg => "cg",
        Shelf::Sprite => "sprite",
        Shelf::Other => "other",
    }
}

fn is_movie(g: &Group) -> bool {
    g.label.to_ascii_lowercase().ends_with(".dat")
}

fn movie_source(root: &Path, g: &Group) -> Result<MovieSource> {
    let path = root.join(g.label.replace('\\', "/"));
    let (_, data) = crate::cmd::extract_movie(&path)?;
    Ok(MovieSource::Bytes(Arc::new(data)))
}

/// 把 `ZEV_` / `ZBG_` 归一成 `EV_` / `BG_`，返回 `(基名, 是否 4K 版)`。
fn normalize(name: &str) -> (&str, bool) {
    if let Some(rest) = name.strip_prefix('Z')
        && (rest.starts_with("EV_") || rest.starts_with("BG_"))
    {
        return (rest, true);
    }
    (name, false)
}

/// 组名：按命名前缀归并（`EV_`/`ZEV_` 同组）。
fn group_key(shelf: Shelf, name: &str) -> String {
    let (base, _) = normalize(name);
    match shelf {
        Shelf::Cg => base.split('_').take(2).collect::<Vec<_>>().join("_"),
        Shelf::Sprite | Shelf::Other => base.split('_').next().unwrap_or(base).to_owned(),
    }
}

/// 差分标签：去掉组前缀，4K 版单独标注。
fn variant_label(shelf: Shelf, name: &str) -> String {
    let (base, is_4k) = normalize(name);
    let tail = match shelf {
        Shelf::Cg => base.splitn(3, '_').nth(2).map_or_else(|| base.to_owned(), str::to_owned),
        Shelf::Sprite => base.split_once('_').map_or(base, |(_, tail)| tail).to_owned(),
        Shelf::Other => base.to_owned(),
    };
    if is_4k { format!("{tail}（4K）") } else { tail }
}

impl Gallery for Gx4Gallery {
    fn index(&self) -> Vec<GalleryGroup> {
        let mut out: Vec<GalleryGroup> = Vec::new();
        for (shelf, title) in [(Shelf::Cg, tr!("CG", "CG")), (Shelf::Sprite, tr!("立绘", "Sprites")), (Shelf::Other, tr!("其他", "Other"))] {
            let items: Vec<GalleryItem> =
                self.groups.iter().filter(|g| g.shelf == shelf).map(|g| GalleryItem::new(item_key(g), g.name.clone(), Some(g.items.len()))).collect();
            if !items.is_empty() {
                out.push(GalleryGroup { name: title.to_owned(), shelf, items });
            }
        }
        out
    }

    fn stamp(&self) -> Option<String> {
        Some(format!("gx4:spm-expressions-v1:{}:{}", self.groups.len(), self.spm_pages.len()))
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.find(item).map(|g| g.items.clone()).unwrap_or_default()
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let source = self.spm_pages.get(variant)?;
        let page = source.spm.pages.get(source.page)?;
        let min_x = page.chip_rows.iter().map(|c| c.dst[0]).min()?;
        let min_y = page.chip_rows.iter().map(|c| c.dst[1]).min()?;
        let max_x = page.chip_rows.iter().map(|c| c.dst[2]).max()?;
        let max_y = page.chip_rows.iter().map(|c| c.dst[3]).max()?;
        let layers = page
            .chip_rows
            .iter()
            .filter_map(|chip| {
                let name = source.spm.images.get(chip.image_no as usize)?;
                Some(GalleryLayer {
                    name: stand_member_name(name).to_owned(),
                    offset: (chip.dst[0] - min_x, chip.dst[1] - min_y),
                    size: ((chip.dst[2] - chip.dst[0]).max(0) as u32, (chip.dst[3] - chip.dst[1]).max(0) as u32),
                    source: source.stand_label.clone(),
                    ..GalleryLayer::default()
                })
            })
            .collect();
        Some(GalleryInfo {
            group: self.find(item)?.name.clone(),
            kind: tr!("SPM 表情组合", "SPM expression composition").into(),
            canvas: (page.width.max(max_x - min_x).max(0) as u32, page.height.max(max_y - min_y).max(0) as u32),
            frames: 1,
            layers,
            problem: None,
        })
    }

    fn facets(&self, item: &str) -> Vec<Facet> {
        let Some(g) = self.find(item) else { return Vec::new() };
        let mut small = 0usize;
        let mut big = 0usize;
        for (name, _) in &g.items {
            if normalize(name).1 {
                big += 1;
            } else {
                small += 1;
            }
        }
        let mut values = Vec::new();
        if small > 0 {
            values.push(("std".to_owned(), tr!("标准分辨率", "standard").to_owned()));
        }
        if big > 0 {
            values.push(("4k".to_owned(), "4K".to_owned()));
        }
        if values.len() < 2 {
            return Vec::new();
        }
        vec![("res".to_owned(), tr!("分辨率", "Resolution").to_owned(), values)]
    }

    fn variants_with(&self, item: &str, facets: &std::collections::BTreeMap<String, String>) -> Vec<(String, String)> {
        let all = self.variants(item);
        match facets.get("res").map(String::as_str) {
            Some("4k") => all.into_iter().filter(|(n, _)| normalize(n).1).collect(),
            Some("std") => all.into_iter().filter(|(n, _)| !normalize(n).1).collect(),
            _ => all,
        }
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        let g = self.find(item).with_context(|| trf!("图库里没有 {item}", "gallery item not found: {item}"))?;
        let frame = self.render_frame(g, variant, 0)?;
        task.check()?;
        Ok(vec![frame])
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        let mut n = 0usize;
        for (item, variant) in items {
            task.check()?;
            let g = match self.find(item) {
                Some(g) => g,
                None => continue,
            };
            if is_movie(g) {
                match movie_source(&self.root, g) {
                    Ok(MovieSource::Bytes(data)) => {
                        let dir = out.join(shelf_tag(g.shelf));
                        std::fs::create_dir_all(&dir)?;
                        let ext = if data.get(4..8) == Some(b"ftyp") { "mp4" } else { "bin" };
                        std::fs::write(dir.join(format!("{}.{ext}", crate::cmd::export_stem(variant))), data.as_slice())?;
                        n += 1;
                    }
                    Ok(_) => unreachable!("{}", tr!("GX4 影片从 UnityFS 提取为内存码流", "GX4 movies are extracted from UnityFS as in-memory streams")),
                    Err(e) => task.warn(vnab_core::log::Cat::Export, format!("{variant}: {e}")),
                }
                continue;
            }
            match self.render_frame(g, variant, 0) {
                Ok(f) => {
                    let dir = out.join(shelf_tag(g.shelf));
                    std::fs::create_dir_all(&dir)?;
                    let p = dir.join(format!("{}.png", crate::cmd::export_stem(variant)));
                    crate::cmd::write_png(&p, f.width, f.height, &f.pixels)?;
                    n += 1;
                }
                Err(e) => {
                    task.warn(vnab_core::log::Cat::Export, format!("{variant}: {e}"));
                }
            }
        }
        Ok(n)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, _options: &GalleryExport, task: &Task) -> Result<usize> {
        self.export(items, out, task)
    }

    fn media(&self, item: &str, _variant: &str, _task: &Task) -> Result<Option<GalleryMedia>> {
        let g = self.find(item).with_context(|| trf!("图库里没有 {item}", "gallery item not found: {item}"))?;
        if is_movie(g) {
            Ok(Some(GalleryMedia::Video(movie_source(&self.root, g)?)))
        } else {
            self.layered_page(_variant).map(|layered| layered.map(GalleryMedia::Layered))
        }
    }

    fn thumb(&self, item: &str, variant: &str, max_px: u32) -> Result<Option<Frame>> {
        let g = self.find(item).with_context(|| trf!("图库里没有 {item}", "gallery item not found: {item}"))?;
        if is_movie(g) { Ok(Some(self.render_frame(g, variant, max_px)?)) } else { Ok(None) }
    }
}

/// 供 `Game::gallery` 使用。
pub fn create(root: &Path, archives: &[ArchiveInfo], task: &Task) -> Result<Arc<dyn Gallery>> {
    Ok(Arc::new(Gx4Gallery::build(root, archives, task)?))
}

/// 立绘分组名（`MIKI_0101BS` → `MIKI`），给命令行列表用。
#[must_use]
pub fn sprite_group(name: &str) -> &str {
    name.split('_').next().unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cg_groups_merge_zev_into_ev() {
        let a = group_key(Shelf::Cg, "EV_MIKI_01A");
        let b = group_key(Shelf::Cg, "ZEV_MIKI_01A");
        assert_eq!(a, "EV_MIKI");
        assert_eq!(a, b, "4K 版应并入同组");
    }

    #[test]
    fn sprite_groups_by_character() {
        assert_eq!(group_key(Shelf::Sprite, "MIKI_0101AS"), "MIKI");
        assert_eq!(group_key(Shelf::Sprite, "CHIHIRO_0101BS"), "CHIHIRO");
    }

    #[test]
    fn variant_labels_drop_prefix_and_flag_4k() {
        assert_eq!(variant_label(Shelf::Cg, "EV_MIKI_01A"), "01A");
        assert_eq!(variant_label(Shelf::Cg, "ZEV_MIKI_01A"), "01A（4K）");
        assert_eq!(variant_label(Shelf::Sprite, "MIKI_0101AS"), "0101AS");
    }

    #[test]
    fn shelf_tags_are_stable() {
        assert_eq!(item_key(&Group { shelf: Shelf::Cg, name: "EV_X".into(), label: String::new(), items: vec![] }), "cg::EV_X");
        assert_eq!(shelf_tag(Shelf::Sprite), "sprite");
    }

    #[test]
    fn sprite_group_helper() {
        assert_eq!(sprite_group("YUI_0101AA"), "YUI");
    }
}
