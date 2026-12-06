//! 立绘查看器的数据部分（界面由 vnab 的 GUI 画）：两页（立绘、CG），清单由 [`crate::gallery`] 从游戏脚本算出来。
//!
//! 原查看器：顶栏切页（立绘 / CG），一页里有几类（游戏的几个绘制例程）时在左栏上面的下拉框里切换，左栏是两级分组
//! （立绘“人物 → 身体”，CG“名字开头 → 再细一段”），中栏是选中的二级分组里全部图的缩略图。这里照这个结构：
//!
//! * 索引：一级是“页 · 类 · 组”（下拉框的类并进一级的标题，GUI 的一级本来就可折叠），二级是二级分组；
//!   立绘页里不是人物的类（特效、界面零件等例程画的图）排在人物后面，自成一类列出（不再有开关：分在自己的类里，不会混进人物）。
//! * 变体：二级分组里的每张图；画出来是各层按引擎的办法合成好的一张。
//! * 信息：组、页、画布、各层（自下而上：图名、位置、大小、出处封包）。
//! * 背景：CG 页里单层的图，按图名取。
//! * 导出：`<输出目录>\<页>\<类>\<组>\<二级>\<名字>.png`；裁边、带背景（背景拉伸到画布，不裁）按选项。
//!   输出目录由宿主按页给（`<工作目录>\gallery\{sprite,cg,other}`，[`vnab_core::workplace::gallery`]）。
//! * 图：封包里的图在 `pic\new` 里有汉化后的就用它（`pic viewer --orig` 只看原图），见 [`crate::images::images`]。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::Frame;
use vnab_core::engine::{Gallery as GalleryView, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, Shelf};

use vnab_kit::frame::{over_background, trimmed};

use crate::gallery::{Category, Gallery, Picture};
use crate::images::{Images, file_name};
use crate::{fsx, png};

pub struct Viewer {
    data: Gallery,
    images: Images,
    /// 游戏的工作目录（导出时路径相对它写）。
    work: PathBuf,
}

/// 导出前按选项处理一张合成好的图：带背景时贴在背景上、不裁；否则按“裁边”。
pub fn for_export(f: Frame, options: &GalleryExport) -> anyhow::Result<Frame> {
    Ok(match &options.background {
        Some(bg) => over_background(&f, bg)?,
        None if options.trim => trimmed(&f)?,
        None => f,
    })
}

impl Viewer {
    pub fn new(data: Gallery, images: Images, work: PathBuf) -> Self {
        Self { data, images, work }
    }

    pub fn data(&self) -> &Gallery {
        &self.data
    }

    /// 一页显示的类（立绘页里非立绘素材的类排在人物后面）。
    fn page(&self, page: usize) -> &[Category] {
        match page {
            0 => &self.data.sprites,
            _ => &self.data.cg,
        }
    }

    fn page_name(page: usize) -> &'static str {
        if page == 0 { tr!("立绘", "Sprites") } else { "CG" }
    }

    /// 二级分组的键 `页/类/组/二级` → 各级下标。
    fn parse(item: &str) -> Option<[usize; 4]> {
        let mut it = item.split('/').map(str::parse::<usize>);
        Some([it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?, it.next()?.ok()?])
    }

    /// (页名, 类, 组, 二级) 和这张图。
    fn picture(&self, item: &str, variant: &str) -> Option<([String; 4], &Picture)> {
        let [p, c, g, s] = Self::parse(item)?;
        let i: usize = variant.parse().ok()?;
        let cat = self.page(p).get(c)?;
        let group = cat.groups.get(g)?;
        let sub = group.subs.get(s)?;
        let pic = sub.pictures.get(i)?;
        Some(([Self::page_name(p).to_owned(), cat.title.clone(), group.title.clone(), sub.title.clone()], pic))
    }

    fn find(&self, item: &str, variant: &str) -> Result<([String; 4], &Picture)> {
        self.picture(item, variant).with_context(|| trf!("图库里没有 {item} {variant}", "no {item} {variant} in the gallery"))
    }

    fn render_picture(&self, pic: &Picture) -> Result<Frame> {
        let (pixels, width, height) = self.images.render(pic)?;
        Ok(Frame { width, height, channels: 4, pixels, delay_ms: 0 })
    }
}

impl GalleryView for Viewer {
    /// 查看器的页：立绘页里人物的类（游戏的立绘绘制例程）→ 立绘，立绘页里不是人物的类（特效、界面零件等例程画的图）→ 其他，
    /// CG 页 → CG。类名是“类 · 组”（页名在页签上）。
    fn index(&self) -> Vec<GalleryGroup> {
        let mut out = Vec::new();
        for p in 0..2 {
            for (c, cat) in self.page(p).iter().enumerate() {
                let shelf = match (p, cat.other) {
                    (0, false) => Shelf::Sprite,
                    (0, true) => Shelf::Other,
                    _ => Shelf::Cg,
                };
                for (g, group) in cat.groups.iter().enumerate() {
                    let items = group
                        .subs
                        .iter()
                        .enumerate()
                        .map(|(s, sub)| GalleryItem::new(format!("{p}/{c}/{g}/{s}"), sub.title.clone(), Some(sub.pictures.len())))
                        .collect();
                    out.push(GalleryGroup { name: format!("{} · {}", cat.title, group.title), shelf, items });
                }
            }
        }
        out
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        let Some([p, c, g, s]) = Self::parse(item) else { return Vec::new() };
        let Some(sub) = self.page(p).get(c).and_then(|cat| cat.groups.get(g)).and_then(|group| group.subs.get(s)) else { return Vec::new() };
        sub.pictures.iter().enumerate().map(|(i, pic)| (i.to_string(), pic.name.clone())).collect()
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        let (_, pic) = self.find(item, variant)?;
        Ok(vec![self.render_picture(pic)?])
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for pic in self.data.cg.iter().flat_map(|c| &c.groups).flat_map(|g| &g.subs).flat_map(|s| &s.pictures) {
            if let [layer] = pic.layers.as_slice()
                && seen.insert(layer.image.clone())
            {
                out.push((layer.image.clone(), pic.name.clone()));
            }
        }
        out
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        let p = self.images.pixels(key)?;
        Ok(Some(Frame { width: p.width, height: p.height, channels: 4, pixels: p.rgba, delay_ms: 0 }))
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let ([page, cat, group, sub], pic) = self.picture(item, variant)?;
        let layers: Vec<GalleryLayer> = pic
            .layers
            .iter()
            .map(|l| GalleryLayer {
                name: l.image.clone(),
                offset: (l.x, l.y),
                size: self.images.size(&l.image).unwrap_or((0, 0)),
                source: self.images.location(&l.image).unwrap_or_default(),
                ..Default::default()
            })
            .collect();
        // 画布：显示命令里写的大小；没有就是能装下各层的大小（和合成时一样）。
        let canvas = pic.canvas.unwrap_or_else(|| {
            let w = layers.iter().map(|l| l.offset.0.max(0).unsigned_abs() + l.size.0).max().unwrap_or(0);
            let h = layers.iter().map(|l| l.offset.1.max(0).unsigned_abs() + l.size.1).max().unwrap_or(0);
            (w, h)
        });
        Some(GalleryInfo { group: format!("{cat} · {group} · {sub}"), kind: page, canvas, frames: 1, layers, problem: None })
    }

    /// 一层（[`Self::info`] 的图层下标，自下而上），画在与 [`Self::render`] 相同的画布上（“设为背景”用底层）。
    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        let (_, pic) = self.find(item, variant)?;
        Ok(self.images.render_layer(pic, layer)?.map(|(pixels, width, height)| Frame { width, height, channels: 4, pixels, delay_ms: 0 }))
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport { trim: true, background: None }, task)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        task.stage(tr!("导出", "Exporting"), items.len() as u64);
        let mut used_paths: HashSet<String> = HashSet::with_capacity(items.len());
        type ExportJob<'a> = (&'a str, &'a str, Option<(&'a Picture, PathBuf)>);
        // 先按顺序分配唯一的输出路径，避免并发重名竞争，再使用 rayon 并行解码合成与编码 PNG。
        let jobs: Vec<ExportJob<'_>> = items
            .iter()
            .map(|(item, variant)| {
                let resolved = self.picture(item, variant).map(|(titles, pic)| {
                    let dir = titles.iter().fold(out.to_path_buf(), |d, t| d.join(safe_export_part(t)));
                    let base = safe_export_part(&pic.name);
                    let target = unique_png_path(&dir, &base, &mut used_paths);
                    (pic, target)
                });
                (item.as_str(), variant.as_str(), resolved)
            })
            .collect();
        let results: Vec<bool> = jobs
            .par_iter()
            .map(|&(item, variant, ref resolved)| {
                let r = task.each(format!("{item} {variant}"), || -> Result<()> {
                    let (pic, target) = match resolved {
                        Some((p, t)) => (*p, t),
                        None => anyhow::bail!("{}", trf!("图库里没有 {item} {variant}", "no {item} {variant} in the gallery")),
                    };
                    let f = for_export(self.render_picture(pic)?, options)?;
                    fsx::write(target, &png::encode(&f.pixels, f.width, f.height)?)
                });
                task.advance(1);
                r.map(|o| o.is_some())
            })
            .collect::<Result<_, _>>()?;
        let done = results.iter().filter(|&&ok| ok).count();
        use vnab_core::log::{Cat, Line};
        let line = Line::ok(Cat::Export, tr!("图库", "Gallery")).to(out, &[self.work.as_path()]);
        task.end(line.value(crate::cmd::counted(done, "张图", "images")));
        Ok(done)
    }
}

/// 将图库标题清洗为合法单段路径名：替换非法字符并避开空串及 Windows 保留设备名（CON / NUL / COM1…）。
fn safe_export_part(title: &str) -> String {
    let clean = file_name(title);
    let candidate = if clean.is_empty() { "_".to_owned() } else { clean };
    if vnab_core::fsx::check_path_part(&candidate).is_err() || vnab_core::fsx::check_path_part(&format!("{candidate}.png")).is_err() {
        format!("_{candidate}")
    } else {
        candidate
    }
}

/// 生成批次内不分大小写唯一的 `.png` 输出路径（冲突时追加 `_2`、`_3`…）。
fn unique_png_path(dir: &Path, base: &str, used: &mut HashSet<String>) -> PathBuf {
    let mut n = 1usize;
    loop {
        let name = if n == 1 { format!("{base}.png") } else { format!("{base}_{n}.png") };
        let candidate = dir.join(name);
        let key = candidate.to_string_lossy().replace('\\', "/").to_lowercase();
        if used.insert(key) {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trims_transparent_border() {
        let mut px = vec![0u8; 4 * 4 * 4];
        px[(4 + 1) * 4 + 3] = 255;
        px[(2 * 4 + 2) * 4 + 3] = 9;
        let f = trimmed(&Frame { width: 4, height: 4, channels: 4, pixels: px, delay_ms: 0 }).unwrap();
        assert_eq!((f.width, f.height), (2, 2));
        let empty = Frame { width: 2, height: 1, channels: 4, pixels: vec![0; 8], delay_ms: 0 };
        assert_eq!(trimmed(&empty).unwrap().width, 2);
    }

    /// 导出选项：裁边只裁透明边；不裁时原样；带背景时贴上（拉伸）、不裁、不透明。
    #[test]
    fn export_options() {
        // 4×2：只有 (1,0) 是不透明的红点，其余透明。
        let mut px = vec![0u8; 4 * 2 * 4];
        px[4..8].copy_from_slice(&[255, 0, 0, 255]);
        let f = Frame { width: 4, height: 2, channels: 4, pixels: px, delay_ms: 0 };
        let t = for_export(f.clone(), &GalleryExport { trim: true, background: None }).unwrap();
        assert_eq!((t.width, t.height, &t.pixels[..]), (1, 1, &[255u8, 0, 0, 255][..]));
        let n = for_export(f.clone(), &GalleryExport { trim: false, background: None }).unwrap();
        assert_eq!((n.width, n.height), (4, 2));
        // 背景 1×1 的蓝（RGB）：拉伸到 4×2，红点盖在上面，其余是蓝；即使要求裁边也不裁。
        let bg = Frame { width: 1, height: 1, channels: 3, pixels: vec![0, 0, 255], delay_ms: 0 };
        let b = for_export(f, &GalleryExport { trim: true, background: Some(bg) }).unwrap();
        assert_eq!((b.width, b.height), (4, 2));
        assert_eq!(&b.pixels[..4], &[0, 0, 255, 255]);
        assert_eq!(&b.pixels[4..8], &[255, 0, 0, 255]);
        assert!(b.pixels.chunks(4).all(|p| p[3] == 255));
    }

    /// 各层的画布按引擎的办法叠起来（第一层整块拷，之后的按透明度盖上去、透明度累加），应与 render 相同；
    /// 每层都是画布大小，越界下标给 None。返回层数。
    fn check_layers(v: &Viewer, item: &str, variant: &str) -> usize {
        let info = v.info(item, variant).unwrap();
        let whole = v.render(item, variant, &Task::silent()).unwrap().remove(0);
        let mut stacked = vec![0u8; whole.pixels.len()];
        for i in 0..info.layers.len() {
            let l = v.layer_image(item, variant, i).unwrap().unwrap();
            assert_eq!((l.width, l.height, l.channels), (whole.width, whole.height, 4), "{item}/{variant} 第 {i} 层");
            for (d, s) in stacked.as_chunks_mut::<4>().0.iter_mut().zip(l.pixels.as_chunks::<4>().0) {
                let sa = u32::from(s[3]);
                if i == 0 {
                    *d = *s;
                } else if sa > 0 {
                    for c in 0..3 {
                        d[c] = ((u32::from(s[c]) * sa + u32::from(d[c]) * (255 - sa)) / 255) as u8;
                    }
                    d[3] = (u32::from(d[3]) + sa).min(255) as u8;
                }
            }
        }
        assert!(stacked == whole.pixels, "{item}/{variant}：各层叠起来与合成结果不同");
        assert!(v.layer_image(item, variant, info.layers.len()).unwrap().is_none());
        info.layers.len()
    }

    /// 两层：身体 4×3 不透明放在 (1,0)，表情 2×2 有一个半透明像素放在 (2,1)；画布 6×4（显示命令写的）。
    #[test]
    fn layer_images_stack_to_render() {
        let tmp = crate::samples::TempDir::new("layers");
        let bmp = |name: &str, w: u32, h: u32, f: &dyn Fn(usize) -> [u8; 4]| {
            let mut rgba = Vec::new();
            for i in 0..(w * h) as usize {
                rgba.extend_from_slice(&f(i));
            }
            let p = crate::gr::Pixels { width: w, height: h, rgba, bits: 32 };
            let path = tmp.0.join(format!("{name}.bmp"));
            fsx::write(&path, &crate::gr::new_bmp(&p, &[])).unwrap();
            (name.to_owned(), path)
        };
        let images = Images::from_files(vec![
            bmp("body", 4, 3, &|_| [10, 20, 30, 255]),
            bmp("face", 2, 2, &|i| {
                if i == 0 {
                    [200, 0, 0, 128]
                } else if i == 3 {
                    [0, 200, 0, 255]
                } else {
                    [0; 4]
                }
            }),
        ]);
        let layer = |image: &str, x, y| crate::gallery::Layer { image: image.into(), x, y };
        let pic = Picture { name: "p".into(), layers: vec![layer("body", 1, 0), layer("face", 2, 1)], canvas: Some((6, 4)), keyed: false };
        let sub = crate::gallery::Sub { title: "s".into(), pictures: vec![pic] };
        let cat = Category { title: "c".into(), groups: vec![crate::gallery::Group { title: "g".into(), subs: vec![sub] }], other: false };
        let v = Viewer::new(Gallery { sprites: vec![cat], cg: Vec::new() }, images, PathBuf::new());
        assert_eq!(check_layers(&v, "0/0/0/0", "0"), 2);
        let bottom = v.layer_image("0/0/0/0", "0", 0).unwrap().unwrap();
        assert_eq!((bottom.width, bottom.height), (6, 4));
        assert_eq!(bottom.pixels[3], 0, "身体左边透明");
        assert_eq!(&bottom.pixels[4..8], &[10, 20, 30, 255]);
        assert!(v.layer_image("0/0/0/9", "0", 0).is_err());
    }

    #[test]
    fn export_sanitizes_reserved_device_names_and_disambiguates_collisions() {
        assert_eq!(safe_export_part("CON"), "_CON");
        assert_eq!(safe_export_part("nul"), "_nul");
        assert_eq!(safe_export_part("COM1"), "_COM1");
        assert_eq!(safe_export_part("LPT9.txt"), "_LPT9.txt");
        assert_eq!(safe_export_part("   "), "_");
        assert_eq!(safe_export_part("normal_cg"), "normal_cg");

        let mut used = HashSet::new();
        let dir = Path::new("out");
        let p1 = unique_png_path(dir, "Pose", &mut used);
        let p2 = unique_png_path(dir, "pose", &mut used);
        let p3 = unique_png_path(dir, "POSE", &mut used);
        assert_eq!(p1, dir.join("Pose.png"));
        assert_eq!(p2, dir.join("pose_2.png"));
        assert_eq!(p3, dir.join("POSE_3.png"));
    }

    /// 样本游戏：每个游戏的第一组立绘、第一组 CG 的第一张图，逐层取图叠起来与合成结果相同（状态 2 的图跳过：
    /// 那种按颜色字节盖的合成没法从各层的画布还原）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
    fn sample_layer_images() {
        let mut checked = 0;
        for root in crate::samples::games() {
            let work = crate::samples::TempDir::new("layers-work");
            let game = crate::game::Game::open(Some(root.clone()), Some(work.0.clone()), None).unwrap();
            let (data, images) = crate::images::load(&game, game.auto_codepage().unwrap(), &Task::silent()).unwrap();
            let v = Viewer::new(data, images, work.0.clone());
            let mut picked = Vec::new();
            for cg in [false, true] {
                let found = v.index().into_iter().filter(|c| (c.shelf == Shelf::Cg) == cg).flat_map(|c| c.items).map(|i| i.key).find_map(|item| {
                    v.variants(&item).into_iter().map(|(k, _)| k).find(|k| v.picture(&item, k).is_some_and(|(_, p)| !p.keyed)).map(|k| (item, k))
                });
                if let Some((item, variant)) = found {
                    picked.push(format!("{item}/{variant} {} 层", check_layers(&v, &item, &variant)));
                    checked += 1;
                }
            }
            eprintln!("{}: {}", root.display(), picked.join("，"));
        }
        assert!(checked > 0);
    }
}
