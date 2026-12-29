//! 立绘查看器的数据后端：按 params.dat 的合成方案列出立绘与 CG，
//! 合成、背景、导出。界面另写；这里只给 [`vnab_core::engine::Gallery`] 的数据。
//!
//! * 索引两层（**只供浏览**的归类，见 [`crate::compose`]）：立绘按“人物 → 服装 / 姿势”，不是人物立绘的素材归“其他素材”
//!   （按封包分，排在最后）；CG 按分组名。缺素材的方案照样列出，选中时显示缺了什么。
//! * 素材：直接读游戏封包；工作目录 `pic\new` 里有汉化图时用它（查看器以 `pic viewer --orig` 启动时只用原图）。
//! * 封包成员表缓存在本地缓存池 `engine\params\index`（见 [`crate::cache`]）。

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{AnimStep, Animation, Frame};
use vnab_core::engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf};
use vnab_core::log::{Cat, Line, count};

use crate::compose::{self, Library, Plan, PlanKind, Rendered};
use crate::params::Params;
use crate::pic::png::Level;

/// 不是人物立绘的素材放在这一节。
pub fn other_section() -> String {
    tr!("其他素材（图标、打码、演出等）", "Other assets (icons, mosaics, effects...)").to_owned()
}

/// 左栏的一项：立绘按“人物 → 服装 / 姿势”分，CG 按分组名分。
#[derive(Debug, Clone)]
struct Group {
    /// 立绘的人物名（或 [`other_section`]）；CG 为空。
    section: String,
    name: String,
    /// 不是人物立绘（排在最后）。
    other: bool,
    sp: bool,
    plans: Vec<usize>,
}

/// 一个游戏的图库。
pub struct ParamsGallery {
    lib: Arc<Library>,
    plans: Vec<Plan>,
    groups: Vec<Group>,
    /// 素材不全的方案数（照样列出）。
    pub missing: usize,
    /// 索引里列出“其他素材”（不是人物立绘的图标、特效……）。
    show_other: bool,
}

/// BGRA（或灰度 / BGR）帧 → RGBA 的浏览帧。
pub fn to_frame(f: &crate::pic::Frame, delay_ms: u32) -> Result<Frame> {
    let mut f = crate::pic::convert_channels(f, 4)?;
    for p in f.pixels.as_chunks_mut::<4>().0 {
        p.swap(0, 2);
    }
    Ok(Frame { width: f.width, height: f.height, channels: 4, pixels: f.pixels, delay_ms })
}

/// 合成结果 → 浏览帧：时间轴的每一步一帧，时长按引擎时钟（每秒 30 拍）。
fn frames_of(r: &Rendered) -> Result<Vec<Frame>> {
    let ms = |ticks: u32| (f64::from(ticks) * 1000.0 / f64::from(crate::pic::program::TICKS_PER_SECOND)).round() as u32;
    r.steps.iter().map(|&(i, ticks)| to_frame(r.frames.get(i).context(tr!("没有这一帧", "No such frame"))?, ms(ticks))).collect()
}

impl ParamsGallery {
    /// 建图库：读素材表（`prefer_new` 时 `new` 里的汉化图优先），按说话人名给立绘定人物（仅用于查看器浏览）。打不开的封包、缺的素材用 `task` 提醒。
    pub fn open(root: &Path, work: &Path, params: &Params, prefer_new: bool, task: &Task) -> Result<Self> {
        task.stage(tr!("读取素材", "Reading assets"), 0);
        let lib = Library::open_game_with(root, work, params, prefer_new, &compose::Progress::default(), true)
            .context(tr!("读取素材失败", "Cannot read the assets"))?;
        for p in &lib.problems {
            task.warn(Cat::Read, p.clone());
        }
        task.check()?;
        task.stage(tr!("整理合成方案", "Building layer sets"), 0);
        let speakers = compose::speakers_with(root, work, params).unwrap_or_else(|e| {
            task.warn(Cat::Note, trf!("立绘不按说话人归类 — 说话人无法读取：{e:#}", "sprites are not grouped by speaker — the speakers cannot be read: {e:#}"));
            Vec::new()
        });
        Self::finish_open(lib, params, &speakers, task)
    }

    /// 复用 [`crate::browse::ParamsGame`] 的封包与说话人缓存打开图库，避免重复打开封包和重探 message.dat。
    pub(crate) fn open_shared(game: &crate::browse::ParamsGame, prefer_new: bool, task: &Task) -> Result<Self> {
        let params = game.params()?;
        task.stage(tr!("读取素材", "Reading assets"), 0);
        let lib = Library::open_shared(game, &params, prefer_new).context(tr!("读取素材失败", "Cannot read the assets"))?;
        for p in &lib.problems {
            task.warn(Cat::Read, p.clone());
        }
        task.check()?;
        task.stage(tr!("整理合成方案", "Building layer sets"), 0);
        let speakers = game.speakers();
        let slice: &[String] = match &speakers {
            Ok(s) => s.as_slice(),
            Err(e) => {
                task.warn(
                    Cat::Note,
                    trf!("立绘不按说话人归类 — 说话人无法读取：{e:#}", "sprites are not grouped by speaker — the speakers cannot be read: {e:#}"),
                );
                &[]
            }
        };
        Self::finish_open(lib, &params, slice, task)
    }

    fn finish_open(lib: Library, params: &Params, speakers: &[String], task: &Task) -> Result<Self> {
        let plans = compose::plans_with_speakers(params, speakers);
        let missing = plans.iter().filter(|p| p.layers.iter().any(|(r, _)| !lib.has(r))).count();
        if missing > 0 {
            task.warn(
                Cat::Note,
                tr!(
                    format!("{} 个方案的素材不全", count(missing)),
                    format!("{} {} {} missing assets", count(missing), vnab_core::log::noun(missing, "sets"), vnab_core::log::verb(missing, "has", "have"))
                ),
            );
        }
        let mut groups: Vec<Group> = Vec::new();
        let mut group_idx: HashMap<(bool, String, String), usize> = HashMap::new();
        for (i, p) in plans.iter().enumerate() {
            let sp = p.kind != PlanKind::Cg;
            // 立绘：人物 → 服装；不是人物立绘的放进“其他素材”。CG：分组名。
            let (section, name, other) = match (&p.character, sp) {
                (Some(c), true) => (c.clone(), p.outfit.clone(), false),
                (None, true) => (other_section(), p.outfit.clone(), true),
                _ => (String::new(), p.group.clone(), false),
            };
            let key = (sp, section.clone(), name.clone());
            match group_idx.get(&key) {
                Some(&idx) => groups[idx].plans.push(i),
                None => {
                    group_idx.insert(key, groups.len());
                    groups.push(Group { section, name, other, sp, plans: vec![i] });
                }
            }
        }
        groups.sort_by(|a, b| (!a.sp, a.other, &a.section, &a.name).cmp(&(!b.sp, b.other, &b.section, &b.name)));
        task.end(Line::ok(
            Cat::Read,
            tr!(
                format!("{} 组，{} 个方案", count(groups.len()), count(plans.len())),
                format!(
                    "{} {}, {} {}",
                    count(groups.len()),
                    vnab_core::log::noun(groups.len(), "groups"),
                    count(plans.len()),
                    vnab_core::log::noun(plans.len(), "sets")
                )
            ),
        ));
        Ok(Self { lib: Arc::new(lib), plans, groups, missing, show_other: false })
    }

    fn group(&self, item: &str) -> Option<&Group> {
        item.parse::<usize>().ok().and_then(|i| self.groups.get(i))
    }

    fn plan(&self, item: &str, variant: &str) -> Result<&Plan> {
        let g = self.group(item).context(tr!("没有这一组", "No such group"))?;
        let i = variant.parse::<usize>().ok().filter(|i| g.plans.contains(i)).context(tr!("这一组里没有这个方案", "No such set in this group"))?;
        self.plans.get(i).context(tr!("没有这个方案", "No such set"))
    }

    /// 方案的输出相对路径（不含扩展名），如 `sp/sp00/0012_st01a+fa03`。
    #[cfg(test)]
    pub fn plan_name(&self, item: &str, variant: &str) -> Option<String> {
        self.plan(item, variant).ok().map(|p| p.name.clone())
    }

    /// 索引里列不列“其他素材”（不是人物立绘的图标、打码、演出；原查看器的“显示非立绘素材”，默认不列）。
    #[must_use]
    pub fn with_show_other(mut self, on: bool) -> Self {
        self.show_other = on;
        self
    }

    /// 合成一个方案并按导出选项处理（带背景 / 裁边），返回 BGRA 帧。
    fn rendered(&self, item: &str, variant: &str, options: &GalleryExport, bg: Option<&Backdrop>) -> Result<(String, Vec<crate::pic::Frame>)> {
        let plan = self.plan(item, variant)?;
        Ok((plan.name.clone(), finish(compose::render(&self.lib, plan)?.frames, options.trim, bg)))
    }
}

/// 导出用的背景：RGBA，按画布大小拉伸。
struct Backdrop {
    width: usize,
    height: usize,
    rgba: Vec<u8>,
}

impl Backdrop {
    fn of(f: &Frame) -> Result<Self> {
        let rgba = f.to_rgba()?;
        let (width, height) = (f.width as usize, f.height as usize);
        if width == 0 || height == 0 || rgba.len() != width * height * 4 {
            anyhow::bail!("{}", tr!("背景图是空的或数据不完整", "The background image is empty or incomplete"));
        }
        Ok(Self { width, height, rgba })
    }
}

/// 导出前的处理：带背景时贴满画布（不裁边）；否则按 `trim` 裁掉透明边（各帧共用一个框）。
fn finish(frames: Vec<crate::pic::Frame>, trim: bool, bg: Option<&Backdrop>) -> Vec<crate::pic::Frame> {
    match bg {
        Some(b) => frames.iter().map(|f| over_background(f, b)).collect(),
        None if trim => trim_frames(frames),
        None => frames,
    }
}

/// 裁掉四周的透明边：各帧共用一个框（所有帧不透明部分的外接矩形），动画裁完不会跳。全透明时原样返回。
fn trim_frames(frames: Vec<crate::pic::Frame>) -> Vec<crate::pic::Frame> {
    let mut b: Option<(usize, usize, usize, usize)> = None;
    for f in &frames {
        if f.channels != 4 {
            return frames;
        }
        let w = f.width as usize;
        for (i, p) in f.pixels.as_chunks::<4>().0.iter().enumerate() {
            if p[3] > 0 {
                let (x, y) = (i % w, i / w);
                b = Some(match b {
                    None => (x, y, x, y),
                    Some((x0, y0, x1, y1)) => (x0.min(x), y0.min(y), x1.max(x), y1.max(y)),
                });
            }
        }
    }
    let Some((x0, y0, x1, y1)) = b else { return frames };
    let (cw, ch) = (x1 - x0 + 1, y1 - y0 + 1);
    frames
        .into_iter()
        .map(|f| {
            if (cw, ch) == (f.width as usize, f.height as usize) {
                return f;
            }
            let w = f.width as usize;
            let mut out = crate::pic::Frame::new(cw as u32, ch as u32, 4);
            let n = cw.min(w.saturating_sub(x0));
            for y in 0..ch.min((f.height as usize).saturating_sub(y0)) {
                let src = &f.pixels[((y0 + y) * w + x0) * 4..][..n * 4];
                out.pixels[y * cw * 4..][..n * 4].copy_from_slice(src);
            }
            out
        })
        .collect()
}

/// 把 BGRA 立绘贴到背景上（背景按最近邻拉伸到画布大小，结果不透明）。
fn over_background(f: &crate::pic::Frame, bg: &Backdrop) -> crate::pic::Frame {
    let (w, h) = (f.width as usize, f.height as usize);
    let mut out = crate::pic::Frame::new(f.width, f.height, 4);
    if f.channels != 4 {
        return out;
    }
    for y in 0..h {
        let by = y * bg.height / h;
        for x in 0..w {
            let bx = x * bg.width / w;
            let s = &f.pixels[(y * w + x) * 4..][..4];
            let b = &bg.rgba[(by * bg.width + bx) * 4..][..4];
            let a = u32::from(s[3]);
            let d = &mut out.pixels[(y * w + x) * 4..][..4];
            // 背景是 RGBA，画布是 BGRA。
            for (c, bc) in [(0, 2), (1, 1), (2, 0)] {
                d[c] = ((u32::from(s[c]) * a + u32::from(b[bc]) * (255 - a)) / 255) as u8;
            }
            d[3] = 255;
        }
    }
    out
}

impl Gallery for ParamsGallery {
    /// 查看器的页：人物立绘（`sp`、params.dat 里有人物）→ 立绘，CG 方案 → CG，不是人物立绘的立绘方案（“其他素材”）→ 其他。
    fn index(&self) -> Vec<GalleryGroup> {
        let mut out: Vec<GalleryGroup> = Vec::new();
        for (i, g) in self.groups.iter().enumerate().filter(|(_, g)| self.show_other || !g.other) {
            let shelf = match (g.sp, g.other) {
                (false, _) => Shelf::Cg,
                (true, false) => Shelf::Sprite,
                (true, true) => Shelf::Other,
            };
            let name = if g.sp { vnab_kit::gallery::group_name(tr!("立绘", "Sprites"), &g.section, shelf) } else { "CG".to_owned() };
            let label = if g.name.is_empty() { tr!("（未分组）", "(ungrouped)").to_owned() } else { g.name.clone() };
            let item = GalleryItem::new(i.to_string(), label, Some(g.plans.len()));
            match out.last_mut().filter(|c| c.name == name && c.shelf == shelf) {
                Some(c) => c.items.push(item),
                None => out.push(GalleryGroup { name, shelf, items: vec![item] }),
            }
        }
        out
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        let one = |i: &usize| {
            let p = self.plans.get(*i)?;
            let lost = p.layers.iter().any(|(r, _)| !self.lib.has(r));
            Some((i.to_string(), format!("{:04} {}{}", p.index, p.label, if lost { tr!("（缺素材）", " (missing assets)") } else { "" })))
        };
        self.group(item).map(|g| g.plans.iter().filter_map(one).collect()).unwrap_or_default()
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        frames_of(&compose::render(&self.lib, self.plan(item, variant)?)?)
    }

    fn thumb(&self, item: &str, variant: &str, _max_px: u32) -> Result<Option<Frame>> {
        let rendered = compose::render(&self.lib, self.plan(item, variant)?)?;
        let first = rendered.steps.first().and_then(|&(i, _)| rendered.frames.get(i)).or_else(|| rendered.frames.first());
        first.map(|f| to_frame(f, 0)).transpose()
    }

    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        task.check()?;
        let rendered = compose::render(&self.lib, self.plan(item, variant)?)?;
        if rendered.steps.len() <= 1 && rendered.frames.len() <= 1 {
            return Ok(None);
        }
        let frames: Vec<Frame> = rendered.frames.iter().map(|f| to_frame(f, 0)).collect::<Result<_>>()?;
        let steps: Vec<AnimStep> = rendered.steps.iter().map(|&(i, ticks)| AnimStep { frame: Some(i), ticks }).collect();
        let anim = Animation { audio: None, steps, ticks_per_second: f64::from(crate::pic::program::TICKS_PER_SECOND), looping: true, loop_from: 0 };
        Ok(Some(GalleryMedia::Animation { frames, anim }))
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        self.lib
            .backgrounds()
            .into_iter()
            .map(|k| {
                let label = k.rsplit_once(":\\").map_or(k.as_str(), |(_, n)| n).to_owned();
                (k, label)
            })
            .collect()
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        let Some(a) = self.lib.get(key)? else { return Ok(None) };
        a.frames.first().map(|(_, _, f)| to_frame(f, 0)).transpose()
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }

    /// 导出 PNG：`background` 时贴在背景上、贴满画布（不裁边）；否则 `trim` 时裁掉透明边（各帧共用一个框）。
    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        let bg = options.background.as_ref().map(Backdrop::of).transpose()?;
        task.stage(tr!("导出", "Export"), items.len() as u64);
        let results: Vec<(String, Result<usize>)> = items
            .par_iter()
            .map(|(item, variant)| {
                let r = (|| -> Result<usize> {
                    task.check()?;
                    let (name, frames) = self.rendered(item, variant, options, bg.as_ref())?;
                    for (k, f) in frames.iter().enumerate() {
                        let file = if frames.len() > 1 { format!("{name}/{k:04}.png") } else { format!("{name}.png") };
                        crate::fsx::write(&out.join(file), &crate::pic::png::encode(f, Level::Fast)?)?;
                    }
                    Ok(frames.len())
                })();
                task.advance(1);
                (format!("{item}/{variant}"), r)
            })
            .collect();
        task.check()?;
        let mut images = 0;
        for (name, r) in results {
            match r {
                Ok(n) => images += n,
                Err(e) => task.item_failed(name, &e)?,
            }
        }
        // 结果由调用的一方写（命令行的合计行、查看器的提示），这里只结束进度。
        task.end_quiet();
        Ok(images)
    }

    /// 信息面板：组、种类、画布、帧数、图层（自下而上：资源名、在画面上的位置、大小、来自哪个封包 / 文件）。
    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let g = self.group(item)?;
        let plan = self.plan(item, variant).ok()?;
        let group = match (g.sp, g.section.is_empty()) {
            (true, false) => format!("{} · {}", g.section, g.name),
            _ => g.name.clone(),
        };
        let kind = match (g.sp, g.other) {
            (false, _) => "CG",
            (true, false) => tr!("立绘", "Sprite"),
            (true, true) => tr!("其他素材", "Other asset"),
        }
        .to_owned();
        let mut layers = Vec::with_capacity(plan.layers.len());
        let mut frames = 1;
        let mut rect: Option<(i64, i64, i64, i64)> = None;
        for (res, at) in &plan.layers {
            let (asset, problem) = match self.lib.get(res) {
                Ok(Some(a)) => (Some(a), None),
                Ok(None) => (None, Some(tr!("（缺失）", "(missing)").to_owned())),
                Err(e) => (None, Some(trf!("（无法读取：{e:#}）", "(unreadable: {e:#})"))),
            };
            let first = asset.as_ref().and_then(|a| a.frames.first());
            let (offset, size) = match (asset.as_ref(), first) {
                (Some(a), Some((x, y, f))) => (compose::place(a, (*x, *y), *at), (f.width, f.height)),
                _ => (at.map_or((0, 0), |(x, y)| (i64::from(x), i64::from(y))), (0, 0)),
            };
            if let Some(a) = &asset {
                frames = frames.max(a.frames.len());
            }
            if size != (0, 0) {
                let (l, t) = offset;
                let (r, b) = (l + i64::from(size.0), t + i64::from(size.1));
                rect = Some(rect.map_or((l, t, r, b), |(x0, y0, x1, y1)| (x0.min(l), y0.min(t), x1.max(r), y1.max(b))));
            }
            let source = problem.or_else(|| self.lib.source(res)).unwrap_or_default();
            // 偏移来自文件头，不可信：超出 i32 的饱和（与原来 saturating_add 的做法相同）。
            let clamp = |v: i64| v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32;
            layers.push(GalleryLayer { name: res.clone(), offset: (clamp(offset.0), clamp(offset.1)), size, source, ..Default::default() });
        }
        // 立绘画布是固定画面；CG 是各层第一帧的外接矩形（与合成一致）。
        let canvas =
            plan.canvas.unwrap_or_else(|| rect.map_or((0, 0), |(x0, y0, x1, y1)| (u32::try_from(x1 - x0).unwrap_or(0), u32::try_from(y1 - y0).unwrap_or(0))));
        Some(GalleryInfo { group, kind, canvas, frames, layers, problem: None })
    }

    /// 一层（[`Gallery::info`] 的图层下标，自下而上）的第一帧，画在与 [`Gallery::render`] 相同的画布上（“设为背景”用底层）。
    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        compose::render_layer(&self.lib, self.plan(item, variant)?, layer)?.map(|f| to_frame(&f, 0)).transpose()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compose::Library;
    use crate::pic::Frame as Bgra;

    /// w×h 的透明画布，`dots` 处画不透明的蓝点（BGRA）。
    fn canvas(w: u32, h: u32, dots: &[(usize, usize)]) -> Bgra {
        let mut f = Bgra::new(w, h, 4);
        for &(x, y) in dots {
            f.pixels[(y * w as usize + x) * 4..][..4].copy_from_slice(&[255, 0, 0, 255]);
        }
        f
    }

    /// 裁边：所有帧共用一个框（两帧的点合起来的外接矩形），不是各裁各的。
    #[test]
    fn trim_shares_one_box() {
        let frames = vec![canvas(10, 8, &[(2, 1)]), canvas(10, 8, &[(5, 4)])];
        let out = finish(frames, true, None);
        assert!(out.iter().all(|f| (f.width, f.height) == (4, 4)));
        assert_eq!(out[0].pixels[3], 255);
        assert_eq!(out[1].pixels[(3 * 4 + 3) * 4 + 3], 255);
        // 不裁边时原样；全透明时也原样。
        assert_eq!(finish(vec![canvas(10, 8, &[(2, 1)])], false, None)[0].width, 10);
        assert_eq!(finish(vec![canvas(10, 8, &[])], true, None)[0].width, 10);
    }

    /// 带背景：背景拉伸到画布、不裁边（即使要求裁边）、结果不透明；背景是 RGBA，画布是 BGRA。
    #[test]
    fn background_fills_canvas_without_trim() {
        // 2×1 的背景：左红右绿。
        let bg = Frame { width: 2, height: 1, channels: 4, pixels: vec![255, 0, 0, 255, 0, 255, 0, 255], delay_ms: 0 };
        let bg = Backdrop::of(&bg).unwrap();
        let out = finish(vec![canvas(4, 2, &[(0, 0)])], true, Some(&bg));
        let f = &out[0];
        assert_eq!((f.width, f.height), (4, 2));
        let px = |x: usize, y: usize| &f.pixels[(y * 4 + x) * 4..][..4];
        assert_eq!(px(0, 0), [255, 0, 0, 255]); // 立绘的蓝点（BGRA）
        assert_eq!(px(1, 1), [0, 0, 255, 255]); // 左半边：红背景（BGRA）
        assert_eq!(px(3, 1), [0, 255, 0, 255]); // 右半边：绿背景
        assert!(Backdrop::of(&Frame::default()).is_err());
    }

    /// 直通 alpha 的“源盖在目标上”（与合成相同的算法），把各层的画布叠起来。
    fn stack(layers: &[Frame]) -> Vec<u8> {
        let mut out = vec![0u8; layers[0].pixels.len()];
        for l in layers {
            for (d, s) in out.as_chunks_mut::<4>().0.iter_mut().zip(l.pixels.as_chunks::<4>().0) {
                let sa = u32::from(s[3]);
                if sa == 0 {
                    continue;
                }
                let da = u32::from(d[3]) * (255 - sa) / 255;
                let a = sa + da;
                for c in 0..3 {
                    d[c] = ((u32::from(s[c]) * sa + u32::from(d[c]) * da) / a) as u8;
                }
                d[3] = a as u8;
            }
        }
        out
    }

    /// 图库的全部图层 → 各层画布；检查每层都是画布大小，叠起来与 render 的第一帧相同。
    fn check_layers(g: &ParamsGallery, item: &str, variant: &str) -> usize {
        let info = g.info(item, variant).unwrap();
        let frames = g.render(item, variant, &Task::silent()).unwrap();
        let first = &frames[0];
        assert_eq!(info.canvas, (first.width, first.height), "{item}/{variant}");
        let layers: Vec<Frame> = (0..info.layers.len()).filter_map(|i| g.layer_image(item, variant, i).unwrap()).collect();
        assert!(!layers.is_empty(), "{item}/{variant}");
        for l in &layers {
            assert_eq!((l.width, l.height, l.channels), (first.width, first.height, 4), "{item}/{variant}");
        }
        assert!(stack(&layers) == first.pixels, "{item}/{variant}：各层叠起来与合成结果不同");
        assert!(g.layer_image(item, variant, info.layers.len()).unwrap().is_none());
        layers.len()
    }

    /// 合成图层：两层（底图 4×3 在 (1,1)，表情 2×2 在 (2,2)），CG 画布是外接矩形；
    /// 立绘画布固定 8×6。各层画在同一画布上，叠起来与合成结果相同；越界的下标给 None。
    #[test]
    fn layer_images_stack_to_render() {
        let solid = |w: u32, h: u32, bgra: [u8; 4]| {
            let mut f = Bgra::new(w, h, 4);
            for p in f.pixels.as_chunks_mut::<4>().0 {
                *p = bgra;
            }
            f
        };
        let mut face = solid(2, 2, [0, 0, 255, 128]);
        face.pixels[3] = 0; // 左上角透明
        let lib = Library::from_assets(vec![
            (r"cg:\base.png".to_owned(), compose::Asset { frames: vec![(1, 1, solid(4, 3, [255, 0, 0, 255]))], origin: (1, 1), program: None }),
            (r"cg:\face.png".to_owned(), compose::Asset { frames: vec![(2, 2, face.clone())], origin: (2, 2), program: None }),
        ]);
        let plan = |canvas: Option<(u32, u32)>| Plan {
            name: "t".into(),
            group: "g".into(),
            index: 0,
            label: String::new(),
            layers: vec![(r"cg:\base.png".into(), None), (r"cg:\face.png".into(), Some((3, 2)))],
            canvas,
            kind: if canvas.is_some() { PlanKind::Sprite } else { PlanKind::Cg },
            character: None,
            outfit: String::new(),
        };
        let g = ParamsGallery {
            lib: Arc::new(lib),
            plans: vec![plan(None), plan(Some((8, 6)))],
            groups: vec![
                Group { section: String::new(), name: "cg".into(), other: false, sp: false, plans: vec![0] },
                Group { section: "x".into(), name: "sp".into(), other: false, sp: true, plans: vec![1] },
            ],
            missing: 0,
            show_other: false,
        };
        // CG：外接矩形 (1,1)–(5,4)，即 4×3；底层铺满画布。
        assert_eq!(check_layers(&g, "0", "0"), 2);
        let base = g.layer_image("0", "0", 0).unwrap().unwrap();
        assert_eq!((base.width, base.height), (4, 3));
        assert!(base.pixels.as_chunks::<4>().0.iter().all(|p| *p == [0, 0, 255, 255]));
        // 立绘：固定画布，底层在 (1,1)。
        assert_eq!(check_layers(&g, "1", "1"), 2);
        let base = g.layer_image("1", "1", 0).unwrap().unwrap();
        assert_eq!((base.width, base.height), (8, 6));
        assert_eq!(base.pixels[3], 0);
        assert_eq!(base.pixels[(8 + 1) * 4 + 3], 255);
        assert!(g.layer_image("1", "1", 2).unwrap().is_none());
        assert!(g.layer_image("9", "0", 0).is_err());
    }

    /// 样本：每个游戏挑第一组立绘、第一组 CG 的第一个方案，逐层取图叠起来与合成结果相同。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_layer_images() {
        for game in crate::samples::games_with("scr.arc") {
            let tmp = crate::samples::Temp::new("layers");
            let params = Params::load(&game).unwrap();
            let g = ParamsGallery::open(&game, &tmp.0, &params, false, &Task::silent()).unwrap();
            let index = g.index();
            let mut picked = Vec::new();
            for sp in [true, false] {
                let item = index.iter().find(|c| (c.shelf == Shelf::Cg) != sp).and_then(|c| c.items.first()).map(|i| i.key.clone());
                if let Some(item) = item
                    && let Some((variant, _)) = g.variants(&item).into_iter().next()
                {
                    let n = check_layers(&g, &item, &variant);
                    picked.push(format!("{}/{} {n} 层", item, g.plan_name(&item, &variant).unwrap_or_default()));
                }
            }
            eprintln!("{:<6} {}", crate::samples::short(&game), picked.join("，"));
        }
    }
}
