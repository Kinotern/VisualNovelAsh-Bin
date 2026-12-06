//! BISHOP 图库查看器（[`vnab_core::engine::Gallery`]）：
//!
//! - `Shelf::Cg`：直接由引擎原生 `cg.dat`（`CCGGallery` v1/v2）构建，按角色分页与分组展开全部多层差分
//!   （透明剥离 `*` 初始解锁标记与 `:s` 后缀，在 VFS `graphics` 槽按最终胜出者解析）；
//! - `Shelf::Sprite`：聚合 VFS `graphics` 槽内非 CG / 非背景的 `BSS-Composition` 多层组合图像（按内容魔数识别，不按封包名或前缀猜测）；
//! - 背景列表：严格依据 `bsxx.cfg` 中 `[main window] bg signature` 声明的前缀提供背景图；
//! - 索引元数据缓存严格归属 [`cache::Scope::engine`]`("bishop", kind::GALLERY)` 并经 [`cache::write_bytes_for`] 绑定游戏根目录。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Result, ensure};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use vnab_core::Task;
use vnab_core::browse::{Frame, LayerInfo, LayerSource, Layered};
use vnab_core::cache::{self, Scope, Stamp, kind};
use vnab_core::engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf};
use vnab_core::log::{Cat, Line};
use vnab_core::workplace;
use vnab_kit::frame::{over_background, trimmed};
use vnab_kit::incremental::atomic_write;

use crate::bsg::{self, DecodedImage};
use crate::data::CgDat;
use crate::game::{BishopData, VfsOrigin, VfsSlot};

const GALLERY_CACHE_SCOPE: Scope<'static> = Scope::engine("bishop", kind::GALLERY);
const GALLERY_CACHE_MAGIC: &[u8; 16] = b"VNAB_BSH_GAL02\0\0";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CachedGalleryIndex {
    cg_items: Vec<CgItemEntry>,
    sprite_items: Vec<SpriteItemEntry>,
    bg_keys: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CgItemEntry {
    key: String,
    group_name: String,
    label: String,
    variants: Vec<CgVariantSpec>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CgVariantSpec {
    var_key: String,
    label: String,
    /// 自底向上叠加的干净 VFS `graphics` 键名（已剥离 `*` 与 `:s`）及原始键名。
    layers: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SpriteItemEntry {
    key: String,
    group_name: String,
    label: String,
    /// `(var_key, label, graphics_vfs_key)`。
    variants: Vec<(String, String, String)>,
}

/// BISHOP 图库查看器后端。
pub struct BishopGallery {
    data: Arc<BishopData>,
    stamp_hex: String,
    cg_items: Vec<CgItemEntry>,
    sprite_items: Vec<SpriteItemEntry>,
    by_key: HashMap<String, (Shelf, usize)>,
    bg_keys: Vec<(String, String)>,
    /// 解码图像尺寸头缓存（加速批量 `info()` 查询）。
    probe_cache: Mutex<HashMap<String, (u32, u32)>>,
}

impl BishopGallery {
    /// 基于已打开的 [`BishopData`] 构建图库（命中磁盘缓存时跳过重建索引）。
    pub fn build(data: Arc<BishopData>) -> Result<Option<Self>> {
        let stamp_hex = compute_gallery_stamp(&data);
        let cached = match read_cached_index(&stamp_hex) {
            Some(c) => c,
            None => {
                let built = build_index(&data);
                let _ = write_cached_index(&stamp_hex, &data.root, &built);
                built
            }
        };

        if cached.cg_items.is_empty() && cached.sprite_items.is_empty() {
            return Ok(None);
        }

        let mut by_key = HashMap::with_capacity(cached.cg_items.len() + cached.sprite_items.len());
        for (i, item) in cached.cg_items.iter().enumerate() {
            by_key.insert(item.key.clone(), (Shelf::Cg, i));
        }
        for (i, item) in cached.sprite_items.iter().enumerate() {
            by_key.insert(item.key.clone(), (Shelf::Sprite, i));
        }

        Ok(Some(Self {
            data,
            stamp_hex,
            cg_items: cached.cg_items,
            sprite_items: cached.sprite_items,
            by_key,
            bg_keys: cached.bg_keys,
            probe_cache: Mutex::new(HashMap::new()),
        }))
    }

    fn read_graphics_bytes(&self, key: &str) -> Result<Option<(Vec<u8>, String)>> {
        let Some(entry) = self.data.lookup(VfsSlot::Graphics, key) else { return Ok(None) };
        let src = entry.active.display_source();
        if !workplace::originals_only()
            && let VfsOrigin::Archive { archive_key, member_path, .. } = &entry.active
            && let Some(loc) = workplace::localized(&self.data.work, archive_key, member_path)?
        {
            return Ok(Some((loc, format!("{src} ({})", workplace::localized_note()))));
        }
        let bytes = self.data.read_origin(&entry.active)?;
        Ok(Some((bytes, src)))
    }

    fn probe_graphics_dims(&self, key: &str) -> Option<(u32, u32)> {
        if let Some(&dims) = self.probe_cache.lock().unwrap_or_else(PoisonError::into_inner).get(key) {
            return Some(dims);
        }
        let (bytes, _) = self.read_graphics_bytes(key).ok()??;
        let dims = if bsg::is_bsg_magic(&bytes) {
            bsg::probe(&bytes).ok().map(|p| p.dimensions())
        } else {
            bsg::decode_standard_image(&bytes).ok().map(|f| (f.width, f.height))
        }?;
        self.probe_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key.to_owned(), dims);
        Some(dims)
    }

    fn decode_graphics_key(&self, key: &str) -> Result<DecodedImage> {
        let (bytes, _) =
            self.read_graphics_bytes(key)?.ok_or_else(|| anyhow::anyhow!("{}", trf!("图库缺少图像资源：{key}", "Gallery missing image resource: {key}")))?;
        if bsg::is_bsg_magic(&bytes) {
            bsg::decode(&bytes)
        } else {
            let frame = bsg::decode_standard_image(&bytes)?;
            let mut hdr = bsg::BsgHeader::parse(&bsg::encode_bsg_mode0(&frame, None)?)?;
            hdr.pos_x = 0;
            hdr.pos_y = 0;
            Ok(DecodedImage::Single(bsg::DecodedBsg { header: hdr, frame }))
        }
    }

    /// 展开单个 CG 变体或立绘为自底向上的扁平图层列表 `(画布宽, 画布高, Vec<GalleryDecodedLayer>)`。
    fn resolve_layers(&self, item: &str, variant: &str) -> Result<(u32, u32, Vec<ResolvedLayer>)> {
        let &(shelf, idx) = self.by_key.get(item).ok_or_else(|| anyhow::anyhow!("{}", trf!("未找到图库条目：{item}", "Gallery item not found: {item}")))?;
        match shelf {
            Shelf::Cg => {
                let entry = &self.cg_items[idx];
                let var = entry
                    .variants
                    .iter()
                    .find(|v| v.var_key == variant)
                    .or_else(|| entry.variants.first())
                    .ok_or_else(|| anyhow::anyhow!("{}", trf!("未找到差分：{item}/{variant}", "Variant not found: {item}/{variant}")))?;
                let mut canvas_w = 0u32;
                let mut canvas_h = 0u32;
                let mut layers = Vec::new();
                for (clean_key, raw_key) in &var.layers {
                    let dec = self.decode_graphics_key(clean_key)?;
                    match dec {
                        DecodedImage::Single(s) => {
                            canvas_w = canvas_w.max((i32::from(s.header.pos_x).max(0) as u32) + s.frame.width);
                            canvas_h = canvas_h.max((i32::from(s.header.pos_y).max(0) as u32) + s.frame.height);
                            layers.push(ResolvedLayer {
                                name: raw_key.clone(),
                                left: i32::from(s.header.pos_x),
                                top: i32::from(s.header.pos_y),
                                opacity: s.header.opacity(),
                                alpha_blend: s.header.blend_mode != 0,
                                frame: s.frame,
                            });
                        }
                        DecodedImage::Composition(c) => {
                            canvas_w = canvas_w.max(c.canvas_width);
                            canvas_h = canvas_h.max(c.canvas_height);
                            for (li, l) in c.layers.into_iter().enumerate() {
                                let lname = if li == 0 { raw_key.clone() } else { format!("{raw_key}#{li}") };
                                layers.push(ResolvedLayer {
                                    name: lname,
                                    left: i32::from(l.header.pos_x),
                                    top: i32::from(l.header.pos_y),
                                    opacity: l.header.opacity(),
                                    alpha_blend: l.header.blend_mode != 0,
                                    frame: l.frame,
                                });
                            }
                        }
                    }
                }
                if canvas_w == 0 || canvas_h == 0 {
                    (canvas_w, canvas_h) = self.data.meta.screen.ok_or_else(|| {
                        anyhow::anyhow!(
                            "{}",
                            tr!("图库条目无有效图层尺寸且缺少 bsxx.cfg 窗口分辨率", "Gallery item has no layer dimensions and bsxx.cfg screen size is missing")
                        )
                    })?;
                }
                Ok((canvas_w, canvas_h, layers))
            }
            Shelf::Sprite | Shelf::Other => {
                let entry = &self.sprite_items[idx];
                let (_, _, gkey) = entry
                    .variants
                    .iter()
                    .find(|(vk, _, _)| vk == variant)
                    .or_else(|| entry.variants.first())
                    .ok_or_else(|| anyhow::anyhow!("{}", trf!("未找到差分：{item}/{variant}", "Variant not found: {item}/{variant}")))?;
                let dec = self.decode_graphics_key(gkey)?;
                match dec {
                    DecodedImage::Single(s) => {
                        let cw = s.frame.width.max(1);
                        let ch = s.frame.height.max(1);
                        Ok((
                            cw,
                            ch,
                            vec![ResolvedLayer {
                                name: gkey.clone(),
                                left: 0,
                                top: 0,
                                opacity: s.header.opacity(),
                                alpha_blend: s.header.blend_mode != 0,
                                frame: s.frame,
                            }],
                        ))
                    }
                    DecodedImage::Composition(c) => {
                        let cw = c.canvas_width.max(1);
                        let ch = c.canvas_height.max(1);
                        let layers = c
                            .layers
                            .into_iter()
                            .enumerate()
                            .map(|(li, l)| ResolvedLayer {
                                name: format!("{gkey}#{li}"),
                                left: i32::from(l.header.pos_x),
                                top: i32::from(l.header.pos_y),
                                opacity: l.header.opacity(),
                                alpha_blend: l.header.blend_mode != 0,
                                frame: l.frame,
                            })
                            .collect();
                        Ok((cw, ch, layers))
                    }
                }
            }
        }
    }
}

#[derive(Clone)]
struct ResolvedLayer {
    name: String,
    left: i32,
    top: i32,
    opacity: u8,
    alpha_blend: bool,
    frame: Frame,
}

fn composite_resolved(cw: u32, ch: u32, layers: &[ResolvedLayer], visible_bottom_up: &[bool]) -> Result<Frame> {
    ensure!(visible_bottom_up.len() == layers.len(), "{}", tr!("图层可见表长度不一致", "Layer visibility length mismatch"));
    let mut canvas = vec![0u8; (cw as usize) * (ch as usize) * 4];
    for (l, &vis) in layers.iter().zip(visible_bottom_up) {
        if !vis {
            continue;
        }
        bsg::blit_rgba(&mut canvas, cw, ch, &l.frame, l.left, l.top, l.opacity, l.alpha_blend);
    }
    Ok(Frame { width: cw, height: ch, channels: 4, pixels: canvas, delay_ms: 0 })
}

struct GalleryLayerSource {
    cw: u32,
    ch: u32,
    /// 自底向上存储。
    layers: Vec<ResolvedLayer>,
}

impl LayerSource for GalleryLayerSource {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        ensure!(own.len() == self.layers.len(), "{}", tr!("图层可见表长度不一致", "Layer visibility length mismatch"));
        let bottom_up: Vec<bool> = own.iter().rev().copied().collect();
        composite_resolved(self.cw, self.ch, &self.layers, &bottom_up)
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        let count = self.layers.len();
        ensure!(index < count, "{}", trf!("图层下标 {index} 越界", "Layer index {index} out of bounds"));
        Ok(self.layers[count - 1 - index].frame.clone())
    }
}

impl Gallery for BishopGallery {
    fn index(&self) -> Vec<GalleryGroup> {
        let mut out = Vec::new();
        // 按 group_name 聚合 CG（保持原始页序）
        let mut cg_order: Vec<String> = Vec::new();
        let mut cg_by_group: HashMap<String, Vec<GalleryItem>> = HashMap::new();
        for item in &self.cg_items {
            if !cg_by_group.contains_key(&item.group_name) {
                cg_order.push(item.group_name.clone());
            }
            cg_by_group.entry(item.group_name.clone()).or_default().push(GalleryItem::new(item.key.clone(), item.label.clone(), Some(item.variants.len())));
        }
        for name in cg_order {
            if let Some(items) = cg_by_group.remove(&name) {
                out.push(GalleryGroup { name, shelf: Shelf::Cg, items });
            }
        }

        // 按 group_name 聚合 Sprite
        let mut sp_order: Vec<String> = Vec::new();
        let mut sp_by_group: HashMap<String, Vec<GalleryItem>> = HashMap::new();
        for item in &self.sprite_items {
            if !sp_by_group.contains_key(&item.group_name) {
                sp_order.push(item.group_name.clone());
            }
            sp_by_group.entry(item.group_name.clone()).or_default().push(GalleryItem::new(item.key.clone(), item.label.clone(), Some(item.variants.len())));
        }
        for name in sp_order {
            if let Some(items) = sp_by_group.remove(&name) {
                out.push(GalleryGroup { name, shelf: Shelf::Sprite, items });
            }
        }
        out
    }

    fn stamp(&self) -> Option<String> {
        Some(self.stamp_hex.clone())
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        let Some(&(shelf, idx)) = self.by_key.get(item) else { return Vec::new() };
        match shelf {
            Shelf::Cg => self.cg_items[idx].variants.iter().map(|v| (v.var_key.clone(), v.label.clone())).collect(),
            Shelf::Sprite | Shelf::Other => self.sprite_items[idx].variants.iter().map(|(vk, lbl, _)| (vk.clone(), lbl.clone())).collect(),
        }
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        let (cw, ch, layers) = self.resolve_layers(item, variant)?;
        let vis = vec![true; layers.len()];
        Ok(vec![composite_resolved(cw, ch, &layers, &vis)?])
    }

    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        let (cw, ch, layers) = self.resolve_layers(item, variant)?;
        if layer >= layers.len() {
            return Ok(None);
        }
        let mut vis = vec![false; layers.len()];
        vis[layer] = true;
        Ok(Some(composite_resolved(cw, ch, &layers, &vis)?))
    }

    fn layered(&self, item: &str, variant: &str) -> Result<Option<Layered>> {
        let (cw, ch, layers) = self.resolve_layers(item, variant)?;
        if layers.len() < 2 {
            return Ok(None);
        }
        let count = layers.len();
        let composite = composite_resolved(cw, ch, &layers, &vec![true; count])?;
        let mut info_layers = Vec::with_capacity(count);
        for panel_idx in 0..count {
            let l = &layers[count - 1 - panel_idx];
            info_layers.push(LayerInfo {
                name: l.name.clone(),
                parent: None,
                group: false,
                left: i64::from(l.left),
                top: i64::from(l.top),
                width: i64::from(l.frame.width),
                height: i64::from(l.frame.height),
                opacity: l.opacity,
                visible: true,
                blend: if l.alpha_blend { "normal".into() } else { "opaque".into() },
                blend_title: if l.alpha_blend { tr!("正常", "Normal").into() } else { tr!("不透明", "Opaque").into() },
                pixels: true,
                note: None,
                label: None,
                exclusive: false,
                props: Vec::new(),
                placeholder: false,
            });
        }
        Ok(Some(Layered { width: cw, height: ch, layers: info_layers, composite, source: Arc::new(GalleryLayerSource { cw, ch, layers }), export_dir: None }))
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        self.bg_keys.clone()
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        if self.data.lookup(VfsSlot::Graphics, key).is_none() {
            return Ok(None);
        }
        let dec = self.decode_graphics_key(key)?;
        Ok(Some(dec.to_frame()?))
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let &(shelf, idx) = self.by_key.get(item)?;
        match shelf {
            Shelf::Cg => {
                let entry = &self.cg_items[idx];
                let var = entry.variants.iter().find(|v| v.var_key == variant).or_else(|| entry.variants.first())?;
                let mut layers = Vec::with_capacity(var.layers.len());
                let mut missing = Vec::new();
                let mut canvas = self.data.meta.screen.unwrap_or((0, 0));
                for (clean_key, raw_key) in &var.layers {
                    if let Some(vfs) = self.data.lookup(VfsSlot::Graphics, clean_key) {
                        let size = self.probe_graphics_dims(clean_key).unwrap_or((0, 0));
                        canvas = (canvas.0.max(size.0), canvas.1.max(size.1));
                        layers.push(GalleryLayer {
                            name: clean_key.clone(),
                            offset: (0, 0),
                            size,
                            label: if raw_key != clean_key { raw_key.clone() } else { String::new() },
                            note: String::new(),
                            source: vfs.active.display_source(),
                        });
                    } else {
                        missing.push(clean_key.clone());
                    }
                }
                let problem = (!missing.is_empty()).then(|| trf!("缺失图层：{}", "Missing layers: {}", missing.join(", ")));
                Some(GalleryInfo { group: entry.group_name.clone(), kind: "CG (cg.dat)".to_owned(), canvas, frames: 1, layers, problem })
            }
            Shelf::Sprite | Shelf::Other => {
                let entry = &self.sprite_items[idx];
                let (_, _, gkey) = entry.variants.iter().find(|(vk, _, _)| vk == variant).or_else(|| entry.variants.first())?;
                let vfs = self.data.lookup(VfsSlot::Graphics, gkey)?;
                let probed = self.probe_graphics_dims(gkey);
                let size = probed.unwrap_or((0, 0));
                let problem = probed.is_none().then(|| trf!("无法读取图像尺寸：{gkey}", "Cannot probe image dimensions: {gkey}"));
                Some(GalleryInfo {
                    group: entry.group_name.clone(),
                    kind: "BSS-Composition".to_owned(),
                    canvas: size,
                    frames: 1,
                    layers: vec![GalleryLayer {
                        name: gkey.clone(),
                        offset: (0, 0),
                        size,
                        label: String::new(),
                        note: String::new(),
                        source: vfs.active.display_source(),
                    }],
                    problem,
                })
            }
        }
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        task.stage(tr!("导出图库 PNG", "Exporting gallery PNGs"), items.len() as u64);
        let written: Vec<bool> = items
            .par_iter()
            .map(|(item, variant)| {
                let label = format!("{item}/{variant}");
                let res = task.each(label, || -> Result<bool> {
                    task.check()?;
                    let frames = self.render(item, variant, task)?;
                    let Some(first) = frames.first() else { return Ok(false) };
                    let frame = if let Some(ref bg) = options.background {
                        over_background(first, bg)?
                    } else if options.trim {
                        trimmed(first)?
                    } else {
                        first.clone()
                    };
                    let png_bytes = bsg::encode_png(&frame)?;
                    let shelf = self.by_key.get(item).map_or(Shelf::Other, |x| x.0);
                    let shelf_dir = workplace::gallery(shelf).under(out);
                    let safe_item = sanitize_filename(item);
                    let safe_var = sanitize_filename(variant);
                    let dest = shelf_dir.join(format!("{safe_item}_{safe_var}.png"));
                    atomic_write(&dest, |tmp| {
                        std::fs::write(tmp, &png_bytes)?;
                        Ok(())
                    })?;
                    Ok(true)
                });
                res.ok().flatten().unwrap_or(false)
            })
            .collect();
        let count = written.into_iter().filter(|&b| b).count();
        task.put(Line::ok(Cat::Export, tr!("图库", "Gallery")).to(out, &[]).value(crate::cmd::qty(count, "张图", "images")));
        Ok(count)
    }
}

fn sanitize_filename(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.') { c } else { '_' }).collect()
}

fn build_index(data: &BishopData) -> CachedGalleryIndex {
    let mut cg_items = Vec::new();

    if let Some(ref cg) = data.cg {
        for (pi, page) in cg.pages.iter().enumerate() {
            let group_name = trf!("CG 页 {}", "CG Page {}", pi + 1);
            for (gi, grp) in page.iter().enumerate() {
                let first_key = grp
                    .thumb_id
                    .and_then(|id| cg.string(id))
                    .or_else(|| grp.variations.first().and_then(|v| v.base_layers.first()).and_then(|&id| cg.string(id)))
                    .map(|raw| CgDat::split_key(raw).0.to_owned())
                    .unwrap_or_else(|| format!("p{:02}_g{:02}", pi + 1, gi + 1));

                let mut variants = Vec::new();
                for (vi, var) in grp.variations.iter().enumerate() {
                    let base: Vec<(String, String)> =
                        var.base_layers.iter().filter_map(|&id| cg.string(id)).map(|raw| (CgDat::split_key(raw).0.to_owned(), raw.to_owned())).collect();
                    if base.is_empty() {
                        continue;
                    }
                    // 基础变体（不叠加可选液体/附属组）
                    let base_label = base.last().map_or_else(|| format!("v{:02}", vi + 1), |(_, r)| r.clone());
                    variants.push(CgVariantSpec { var_key: format!("v{vi:03}"), label: base_label, layers: base.clone() });

                    // 每个可选附加子图层组各自展开为一个可浏览变体
                    for (oi, opt) in var.opt_groups.iter().enumerate() {
                        let extra: Vec<(String, String)> =
                            opt.iter().filter_map(|&id| cg.string(id)).map(|raw| (CgDat::split_key(raw).0.to_owned(), raw.to_owned())).collect();
                        if extra.is_empty() {
                            continue;
                        }
                        let mut combined = base.clone();
                        let tag = extra.iter().map(|(_, r)| r.as_str()).collect::<Vec<_>>().join("+");
                        combined.extend(extra);
                        variants.push(CgVariantSpec { var_key: format!("v{vi:03}_o{oi:02}"), label: format!("{} + {tag}", vi + 1), layers: combined });
                    }
                }
                if !variants.is_empty() {
                    cg_items.push(CgItemEntry {
                        key: format!("cg:p{pi:02}:g{gi:03}"),
                        group_name: group_name.clone(),
                        label: format!("{:02} · {first_key}", gi + 1),
                        variants,
                    });
                }
            }
        }
    }

    let mut cg_keys: HashSet<String> = HashSet::new();
    if let Some(ref cg) = data.cg {
        for page in &cg.pages {
            for grp in page {
                if let Some(id) = grp.thumb_id
                    && let Some(raw) = cg.string(id)
                {
                    cg_keys.insert(CgDat::split_key(raw).0.to_ascii_lowercase());
                }
                for var in &grp.variations {
                    for &id in var.base_layers.iter().chain(var.opt_groups.iter().flat_map(|g| g.iter())) {
                        if let Some(raw) = cg.string(id) {
                            cg_keys.insert(CgDat::split_key(raw).0.to_ascii_lowercase());
                        }
                    }
                }
            }
        }
    }

    // 背景严格按 `bsxx.cfg` 声明的 `[main window] bg signature` 匹配；多层立绘严格按内容魔数 `BSS-Composition` 识别。
    let bg_sig = data.meta.bg_signature.as_deref().map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty());
    let mut sprite_groups: BTreeMap<String, Vec<(String, String, String)>> = BTreeMap::new();
    let mut bg_keys: Vec<(String, String)> = Vec::new();
    for (key, entry) in &data.slots[VfsSlot::Graphics as usize] {
        if entry.link_target.is_some() {
            continue;
        }
        let low = key.to_ascii_lowercase();
        if let Some(ref sig) = bg_sig
            && low.starts_with(sig.as_str())
        {
            bg_keys.push((key.clone(), key.clone()));
            continue;
        }
        if cg_keys.contains(&low) {
            continue;
        }
        let is_comp = data.read_origin(&entry.active).is_ok_and(|raw| raw.starts_with(bsg::COMP_MAGIC));
        if is_comp {
            let tree = entry.active.tree_path();
            let grp = tree.rsplit_once('/').map_or_else(|| entry.active.display_source(), |(dir, _)| dir.to_owned());
            sprite_groups.entry(grp).or_default().push((key.clone(), key.clone(), key.clone()));
        }
    }
    let sprite_items = sprite_groups
        .into_iter()
        .map(|(grp, variants)| SpriteItemEntry { key: format!("sp:{grp}"), group_name: tr!("立绘", "Sprites").to_owned(), label: grp, variants })
        .collect();

    CachedGalleryIndex { cg_items, sprite_items, bg_keys }
}

fn compute_gallery_stamp(data: &BishopData) -> String {
    let mut st = Stamp::for_scope(GALLERY_CACHE_SCOPE, 1);
    st.path(&data.root);
    st.file(&data.root.join("cg.dat"));
    st.file(&data.root.join("bsxx.cfg"));
    for (k, arc) in &data.archives {
        if k.to_ascii_lowercase().starts_with("graphics") {
            st.str(k);
            st.file(&arc.path);
        }
    }
    st.finish_hex()
}

fn read_cached_index(key: &str) -> Option<CachedGalleryIndex> {
    let bytes = cache::read_bytes(GALLERY_CACHE_SCOPE, key, GALLERY_CACHE_MAGIC)?;
    let text = std::str::from_utf8(&bytes).ok()?;
    toml::from_str(text).ok()
}

fn write_cached_index(key: &str, game_root: &Path, index: &CachedGalleryIndex) -> Result<()> {
    let text = toml::to_string(index)?;
    let _ = cache::write_bytes_for(GALLERY_CACHE_SCOPE, key, GALLERY_CACHE_MAGIC, text.as_bytes(), game_root)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bsa;

    #[test]
    fn gallery_renders_multi_layer_cg_with_colon_modifier() {
        let tmp = std::env::temp_dir().join(format!("vnab_bishop_gal_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let f_base = Frame { width: 8, height: 8, channels: 4, pixels: [50, 100, 150, 255].repeat(64), delay_ms: 0 };
        let f_over = Frame { width: 4, height: 4, channels: 4, pixels: [250, 20, 20, 255].repeat(16), delay_ms: 0 };
        let b1 = bsg::encode_bsg_mode1(&f_base, None).unwrap();
        let b2 = bsg::encode_single_layer_composition(&f_over, 8, 8, 2, 2).unwrap();
        bsa::pack(&tmp.join("Graphics.bsa"), bsa::Version::V3, &[("ev/cg01.bsg", b1.as_slice()), ("ev/cg01_t.bsg", b2.as_slice())]).unwrap();
        std::fs::write(tmp.join("cg.dat"), CgDat::synthetic_v2(&["*cg01", "cg01_t:s"])).unwrap();

        let data = Arc::new(BishopData::open(tmp.clone(), None).unwrap());
        let gal = BishopGallery::build(data).unwrap().unwrap();
        let idx = gal.index();
        assert_eq!(idx.len(), 1);
        assert_eq!(idx[0].shelf, Shelf::Cg);
        let item_key = &idx[0].items[0].key;
        let vars = gal.variants(item_key);
        assert_eq!(vars.len(), 1);
        let frames = gal.render(item_key, &vars[0].0, &Task::silent()).unwrap();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].pixel_rgba(0, 0), Some([50, 100, 150, 255]));
        assert_eq!(frames[0].pixel_rgba(2, 2), Some([250, 20, 20, 255]));
        let layered = gal.layered(item_key, &vars[0].0).unwrap().unwrap();
        assert_eq!(layered.layers.len(), 2);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
