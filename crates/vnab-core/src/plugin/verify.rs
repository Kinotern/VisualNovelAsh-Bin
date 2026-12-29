//! 对比同一引擎直接调用与经插件 ABI 环回调用的结果一致性（供各引擎 crate 测试使用）。

use std::path::Path;

use anyhow::{Context as _, Result, ensure};

use super::abi::Entry;
use crate::browse::{Audio, Body, Content, EngineSettings, Frame, Item, Layered, Loc, MovieSource};
use crate::engine::{Engine, Gallery, Game};
use crate::task::Task;

/// 一致性核对的采样上限配置。
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// 每个目录均匀抽样预览的条目数。
    pub per_folder: usize,
    /// 全程预览总条目数上限。
    pub previews: usize,
    /// 图库抽样渲染的差分数量上限。
    pub pictures: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { per_folder: 3, previews: 200, pictures: 20 }
    }
}

/// 本次核对覆盖的统计计数。
#[derive(Debug, Clone, Copy, Default)]
pub struct Compared {
    pub folders: usize,
    pub previews: usize,
    pub pictures: usize,
}

fn same<T: PartialEq + std::fmt::Debug>(what: &str, a: &T, b: &T) -> Result<()> {
    ensure!(a == b, "{what}: {a:?} / {b:?}");
    Ok(())
}

fn shown<T: std::fmt::Debug>(v: &T) -> String {
    format!("{v:?}")
}

fn same_frames(a: &[Frame], b: &[Frame]) -> Result<()> {
    same("frame count", &a.len(), &b.len())?;
    for (x, y) in a.iter().zip(b) {
        same("frame", &(x.width, x.height, x.channels, x.delay_ms), &(y.width, y.height, y.channels, y.delay_ms))?;
        ensure!(x.pixels == y.pixels, "pixels differ");
    }
    Ok(())
}

fn same_audio(a: &Audio, b: &Audio) -> Result<()> {
    same("audio", &(a.rate, a.loop_range, a.channels.len()), &(b.rate, b.loop_range, b.channels.len()))?;
    let bits = |c: &[f32]| c.iter().map(|s| s.to_bits()).collect::<Vec<_>>();
    for (x, y) in a.channels.iter().zip(&b.channels) {
        ensure!(bits(x) == bits(y), "samples differ");
    }
    Ok(())
}

fn same_movie(a: &MovieSource, b: &MovieSource) -> Result<()> {
    same("movie", &shown(a), &shown(b))?;
    match (a, b) {
        (MovieSource::Bytes(x), MovieSource::Bytes(y)) => ensure!(x == y, "movie bytes differ"),
        (MovieSource::Open(x), MovieSource::Open(y)) => {
            use std::io::{Read, Seek, SeekFrom};
            let (mut x, mut y) = (x()?, y()?);
            let end = x.seek(SeekFrom::End(0))?;
            same("movie length", &end, &y.seek(SeekFrom::End(0))?)?;
            for at in [0, end / 2, end.saturating_sub(5000)] {
                let part = |s: &mut dyn crate::browse::MovieStream| -> Result<Vec<u8>> {
                    s.seek(SeekFrom::Start(at))?;
                    let mut v = Vec::new();
                    s.take(100_000).read_to_end(&mut v)?;
                    Ok(v)
                };
                ensure!(part(&mut *x)? == part(&mut *y)?, "movie stream differs at {at}");
            }
        }
        (MovieSource::WithAudio { video: v, audio: x, .. }, MovieSource::WithAudio { video: w, audio: y, .. }) => {
            same_movie(v, w)?;
            same_audio(x, y)?;
        }
        (MovieSource::Scored { video: v, scores: x }, MovieSource::Scored { video: w, scores: y }) => {
            same_movie(v, w)?;
            same("scores", &shown(x), &shown(y))?;
            if let (Some(x), Some(y)) = (x.first(), y.first()) {
                let (x, y) = ((x.audio)(), (y.audio)());
                same("score", &x.is_ok(), &y.is_ok())?;
                if let (Ok(x), Ok(y)) = (x, y) {
                    same_audio(&x, &y)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

/// 分层图：画布、图层、合成图一样；隔着接口重新合成（全部显示、只显示一层）、取单层（有图的第一层、层组、越界）
/// 结果也一样（出错的也要都出错）。
fn same_layered(a: &Layered, b: &Layered) -> Result<()> {
    same("layered", &(a.width, a.height, &a.layers, &a.export_dir), &(b.width, b.height, &b.layers, &b.export_dir))?;
    same_frames(std::slice::from_ref(&a.composite), std::slice::from_ref(&b.composite))?;
    let n = a.layers.len();
    let mut tries = vec![vec![true; n]];
    tries.extend(a.layers.iter().position(|l| l.pixels).map(|i| a.tree().solo(&a.own(), i)));
    for own in &tries {
        let (x, y) = (a.source.compose(own), b.source.compose(own));
        same("compose", &x.is_ok(), &y.is_ok())?;
        if let (Ok(x), Ok(y)) = (x, y) {
            same_frames(&[x], &[y])?;
        }
    }
    let picks = [a.layers.iter().position(|l| l.pixels), a.layers.iter().position(|l| l.group), Some(n)];
    for i in picks.into_iter().flatten() {
        let (x, y) = (a.source.layer(i), b.source.layer(i));
        same("layer", &x.is_ok(), &y.is_ok())?;
        if let (Ok(x), Ok(y)) = (x, y) {
            same_frames(&[x], &[y])?;
        }
    }
    Ok(())
}

fn same_animation(a: &crate::browse::Animation, b: &crate::browse::Animation) -> Result<()> {
    same("animation", &shown(a), &shown(b))?;
    match (&a.audio, &b.audio) {
        (Some(x), Some(y)) => same_audio(x, y),
        (None, None) => Ok(()),
        _ => anyhow::bail!("animation audio presence differs"),
    }
}

fn same_body(a: &Body, b: &Body) -> Result<()> {
    match (a, b) {
        (Body::Image(x), Body::Image(y)) => same_frames(x, y),
        (Body::Animation { frames: x, anim: p }, Body::Animation { frames: y, anim: q }) => {
            same_animation(p, q)?;
            same_frames(x, y)
        }
        (Body::Layered(x), Body::Layered(y)) => same_layered(x, y),
        (Body::Live2d(x), Body::Live2d(y)) => {
            same(
                "live2d",
                &(&x.mosaic_tag, x.mosaic_cell.to_bits(), x.premultiplied, &x.export_dir),
                &(&y.mosaic_tag, y.mosaic_cell.to_bits(), y.premultiplied, &y.export_dir),
            )?;
            ensure!(x.bytes == y.bytes, "live2d bytes differ");
            Ok(())
        }
        (Body::Audio(x), Body::Audio(y)) => same_audio(x, y),
        (Body::Text { lines: x, table: t, tree: r, syntax: sx }, Body::Text { lines: y, table: u, tree: s, syntax: sy }) => {
            ensure!(x == y && sx == sy && shown(t) == shown(u) && shown(r) == shown(s), "text differs");
            Ok(())
        }
        (Body::Video(x), Body::Video(y)) => same_movie(x, y),
        (Body::Mesh(x), Body::Mesh(y)) => {
            ensure!(x == y, "different mesh");
            Ok(())
        }
        (Body::Info(x), Body::Info(y)) => same("info", x, y),
        _ => anyhow::bail!("different kinds of preview"),
    }
}

pub(crate) fn same_content(a: &Content, b: &Content) -> Result<()> {
    same("content", &(&a.key, &a.name, &a.info, &a.notes), &(&b.key, &b.name, &b.info, &b.notes))?;
    ensure!(a.bytes == b.bytes, "bytes differ");
    same("edit", &shown(&a.edit), &shown(&b.edit))?;
    same_body(&a.body, &b.body)?;
    same("diff", &a.diff, &b.diff)?;
    same("inspect", &a.inspect, &b.inspect)?;
    match (&a.merged, &b.merged) {
        (None, None) => Ok(()),
        (Some(x), Some(y)) => {
            same("merged", &(&x.info, &x.notes), &(&y.info, &y.notes))?;
            same_body(&x.body, &y.body)
        }
        _ => anyhow::bail!("merged differs"),
    }
}

fn row(i: &Item) -> String {
    format!("{} {:?} {} {:?} {} {} {} {} {:?}", i.name, i.kind, i.size, i.count, i.loc.key(), i.loc.name(), i.loc.file_name(), i.loc.raw_name(), i.tag)
}

/// 在 `0..len` 中均匀步进抽样，使总样本数不超过 `most`。
fn spread(len: usize, most: usize) -> impl Iterator<Item = usize> {
    (0..len).step_by(len.div_ceil(most.max(1)).max(1))
}

struct Walk<'a> {
    a: &'a dyn Game,
    b: &'a dyn Game,
    s: EngineSettings,
    limits: Limits,
    n: Compared,
}

impl Walk<'_> {
    fn folder(&mut self, a: &Loc, b: &Loc, depth: usize) -> Result<()> {
        let (x, y) = (self.a.children(a, &self.s), self.b.children(b, &self.s));
        let (x, y) = match (x, y) {
            (Ok(x), Ok(y)) => (x, y),
            (Err(x), Err(y)) => return same("error", &format!("{x:#}"), &format!("{y:#}")),
            (x, y) => anyhow::bail!("children: {:?} / {:?}", x.err(), y.err()),
        };
        self.n.folders += 1;
        same("children", &x.iter().map(row).collect::<Vec<_>>(), &y.iter().map(row).collect::<Vec<_>>())?;
        let folder = |i: &Item| match &i.loc {
            Loc::Path(p) => p.is_dir() || self.a.is_archive(p),
            Loc::Engine(l) => l.is_container(),
        };
        let files: Vec<usize> = (0..x.len()).filter(|&i| x.get(i).is_some_and(|i| !folder(i))).collect();
        let dirs: Vec<usize> = (0..x.len()).filter(|i| !files.contains(i)).collect();
        for n in spread(files.len(), self.limits.per_folder) {
            let Some((p, q)) = files.get(n).and_then(|&i| Some((x.get(i)?, y.get(i)?))) else { continue };
            if self.n.previews >= self.limits.previews {
                return Ok(());
            }
            self.preview(p, q).with_context(|| p.loc.name())?;
        }
        if depth < 8 {
            for n in spread(dirs.len(), 12) {
                let Some((p, q)) = dirs.get(n).and_then(|&i| Some((x.get(i)?, y.get(i)?))) else { continue };
                // 跳过先前运行生成的工作目录，不属于游戏原始文件。
                if p.name.eq_ignore_ascii_case("workplace") {
                    continue;
                }
                self.check_item_actions(p, q).with_context(|| p.loc.name())?;
                self.folder(&p.loc, &q.loc, depth + 1)?;
            }
        }
        Ok(())
    }

    /// 对比直调与 FFI 的 `item_tools` / `export_actions` / `import_actions`，并执行菜单契约校验。
    fn check_item_actions(&self, p: &Item, q: &Item) -> Result<()> {
        let a_tools = self.a.item_tools(p, &self.s);
        let b_tools = self.b.item_tools(q, &self.s);
        same("tools", &a_tools, &b_tools)?;
        let a_exp = self.a.export_actions(p, &self.s);
        let b_exp = self.b.export_actions(q, &self.s);
        same("export actions", &a_exp, &b_exp)?;
        let a_imp = self.a.import_actions(p, &self.s);
        let b_imp = self.b.import_actions(q, &self.s);
        same("import actions", &a_imp, &b_imp)?;
        crate::browse::check_item_menu(p, &a_tools, &a_exp, &a_imp)?;
        Ok(())
    }

    fn preview(&mut self, p: &Item, q: &Item) -> Result<()> {
        let task = Task::silent();
        match (self.a.load(&p.loc, &self.s, &task), self.b.load(&q.loc, &self.s, &task)) {
            (Ok(x), Ok(y)) => same_content(&x, &y)?,
            (Err(x), Err(y)) => same("error", &format!("{x:#}"), &format!("{y:#}"))?,
            (x, y) => anyhow::bail!("load: {:?} / {:?}", x.err(), y.err()),
        }
        self.check_item_actions(p, q)?;
        let text = |g: &dyn crate::engine::Game, i: &Item| g.search_text(i, &self.s, &task).map_err(|e| format!("{e:#}"));
        same("search text", &text(self.a, p), &text(self.b, q))?;
        if let Loc::Engine(_) = p.loc {
            ensure!(p.loc.read().ok() == q.loc.read().ok(), "raw bytes differ");
            same("cache key", &p.loc.cache_key(), &q.loc.cache_key())?;
        }
        self.n.previews += 1;
        Ok(())
    }

    fn gallery(&mut self, x: &dyn Gallery, y: &dyn Gallery) -> Result<()> {
        let task = Task::silent();
        let index = x.index();
        same("gallery", &index, &y.index())?;
        same("stamp", &x.stamp(), &y.stamp())?;
        same("backgrounds", &x.backgrounds(), &y.backgrounds())?;
        let items: Vec<&String> = index.iter().flat_map(|g| g.items.iter().map(|i| &i.key)).collect();
        for n in spread(items.len(), self.limits.pictures) {
            let Some(item) = items.get(n) else { continue };
            let variants = x.variants(item);
            same("variants", &variants, &y.variants(item))?;
            same("facets", &x.facets(item), &y.facets(item))?;
            let selected = x.facets(item).into_iter().filter_map(|(key, _, options)| options.last().map(|(value, _)| (key, value.clone()))).collect();
            same("facets_with", &x.facets_with(item, &selected), &y.facets_with(item, &selected))?;
            let Some((v, _)) = variants.last() else { continue };
            match (x.render(item, v, &task), y.render(item, v, &task)) {
                (Ok(a), Ok(b)) => same_frames(&a, &b)?,
                (a, b) => same("render", &a.err().map(|e| format!("{e:#}")), &b.err().map(|e| format!("{e:#}")))?,
            }
            same("info", &shown(&x.info(item, v)), &shown(&y.info(item, v)))?;
            match (x.layered(item, v), y.layered(item, v)) {
                (Ok(Some(a)), Ok(Some(b))) => same_layered(&a, &b)?,
                (Ok(a), Ok(b)) => same("layered", &a.is_some(), &b.is_some())?,
                (a, b) => same("layered", &a.err().map(|e| format!("{e:#}")), &b.err().map(|e| format!("{e:#}")))?,
            }
            match (x.thumb(item, v, 256), y.thumb(item, v, 256)) {
                (Ok(Some(a)), Ok(Some(b))) => same_frames(&[a], &[b])?,
                (Ok(a), Ok(b)) => same("thumb", &a.is_some(), &b.is_some())?,
                (a, b) => same("thumb", &a.err().map(|e| format!("{e:#}")), &b.err().map(|e| format!("{e:#}")))?,
            }
            match (x.media(item, v, &task), y.media(item, v, &task)) {
                (Ok(Some(a)), Ok(Some(b))) => {
                    use crate::engine::GalleryMedia as GM;
                    match (a, b) {
                        (GM::Scene(x), GM::Scene(y)) => {
                            same("scene metadata", &(x.size, x.fps), &(y.size, y.fps))?;
                            for time in [0., 0.5, 2., 0.25] {
                                let request = crate::scene::Request { inputs: Vec::new(), time, seed: 1 };
                                let a = x.source.sample(request.clone(), &task)?;
                                let b = y.source.sample(request, &task)?;
                                same("scene sample", &shown(&a), &shown(&b))?;
                                for d in &a.draws {
                                    for key in std::iter::once(&d.texture).chain(d.mask.iter().map(|m| &m.texture)) {
                                        let tx = x.source.texture(key, &task)?;
                                        let ty = y.source.texture(key, &task)?;
                                        same("scene sampler", &shown(&tx.sampling), &shown(&ty.sampling))?;
                                        same_frames(&[tx.frame], &[ty.frame])?;
                                    }
                                }
                            }
                        }
                        (GM::Layered(x), GM::Layered(y)) => same_layered(&x, &y)?,
                        (GM::Live2d { live2d: x, motion: mx }, GM::Live2d { live2d: y, motion: my }) => {
                            same(
                                "gallery_live2d",
                                &(&x.mosaic_tag, x.mosaic_cell.to_bits(), x.premultiplied, &x.export_dir, &mx),
                                &(&y.mosaic_tag, y.mosaic_cell.to_bits(), y.premultiplied, &y.export_dir, &my),
                            )?;
                            ensure!(x.bytes == y.bytes, "gallery live2d bytes differ");
                        }
                        (GM::Animation { frames: fx, anim: ax }, GM::Animation { frames: fy, anim: ay }) => {
                            same_animation(&ax, &ay)?;
                            same_frames(&fx, &fy)?;
                        }
                        (GM::Video(vx), GM::Video(vy)) => same_movie(&vx, &vy)?,
                        _ => anyhow::bail!("different kinds of gallery media"),
                    }
                }
                (Ok(a), Ok(b)) => same("media", &a.is_some(), &b.is_some())?,
                (a, b) => same("media", &a.err().map(|e| format!("{e:#}")), &b.err().map(|e| format!("{e:#}")))?,
            }
            self.n.pictures += 1;
        }
        Ok(())
    }
}

/// 在指定游戏目录上对比直调引擎 `direct` 与经插件入口 `entry` 调用的结果。
pub fn verify(direct: &'static dyn Engine, entry: Entry, root: &Path, limits: Limits) -> Result<Compared> {
    let far = super::loopback(entry)?;
    same("engine", &(direct.id(), direct.name(), direct.subdirs(), direct.supersedes()), &(far.id(), far.name(), far.subdirs(), far.supersedes()))?;
    same("text", &(direct.description(), direct.help()), &(far.description(), far.help()))?;
    same("menu", &shown(&direct.menu()), &shown(&far.menu()))?;
    same("settings", &shown(&direct.settings()), &shown(&far.settings()))?;
    same("support", &shown(&direct.support()), &shown(&far.support()))?;
    same("layout", &direct.layout_evidence(root).ok(), &far.layout_evidence(root).ok())?;
    same("local layout", &direct.local_layout_evidence(root).ok(), &far.local_layout_evidence(root).ok())?;
    let (a, b) = (direct.open(root)?, far.open(root)?);
    same("game", &(a.root(), a.work(), a.engine().id()), &(b.root(), b.work(), b.engine().id()))?;
    let mut w = Walk { a: &*a, b: &*b, s: EngineSettings::new(), limits, n: Compared::default() };
    same("analyze", &a.analyze(), &b.analyze())?;
    for lang_zh in [true, false] {
        crate::i18n::with_zh(lang_zh, || -> Result<()> {
            let at = a.tools(&w.s);
            let bt = b.tools(&w.s);
            same("tools", &at, &bt)?;
            // 按 `Tool::group` 分组独立校验整作工具菜单契约。
            let mut by_group: std::collections::BTreeMap<&str, Vec<crate::browse::Tool>> = std::collections::BTreeMap::new();
            for t in &at {
                by_group.entry(t.group.as_str()).or_default().push(t.clone());
            }
            for (grp, list) in by_group {
                crate::browse::check_tools(grp, &list)?;
            }
            Ok(())
        })?;
    }
    let top = Loc::Path(root.to_path_buf());
    w.folder(&top, &top, 0)?;
    // 开启 `virtual_paths = true` 时同步校验合并虚拟路径树与菜单契约。
    let mut vfs_settings = EngineSettings::new();
    vfs_settings.insert(crate::browse::VIRTUAL_PATHS.into(), true.into());
    let mut w_vfs = Walk { a: &*a, b: &*b, s: vfs_settings, limits, n: Compared::default() };
    w_vfs.folder(&top, &top, 0)?;
    w.n.folders += w_vfs.n.folders;
    w.n.previews += w_vfs.n.previews;
    let task = Task::silent();
    // 带任务的打开、列出（界面用的）隔着接口和直接调一样。
    let c = far.open_task(root, &task)?;
    same("open_task", &(a.root(), a.work()), &(c.root(), c.work()))?;
    let names = |v: Vec<Item>| v.into_iter().map(|i| (i.name, i.kind)).collect::<Vec<_>>();
    same("children_task", &names(a.children(&top, &w.s)?), &names(c.children_task(&top, &w.s, &task)?))?;
    match (a.gallery(&w.s, &task)?, b.gallery(&w.s, &task)?) {
        (Some(x), Some(y)) => w.gallery(&*x, &*y)?,
        (x, y) => same("gallery", &x.is_some(), &y.is_some())?,
    }
    Ok(w.n)
}
