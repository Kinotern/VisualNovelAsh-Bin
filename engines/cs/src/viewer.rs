//! 立绘查看器的数据部分：建图库（[`crate::gallery`]，有磁盘缓存）、
//! 按名字读图层并合成，实现 [`vnab_core::engine::Gallery`]。界面由前端（GPUI）画。
//!
//! 图层是 `image` 类别里的 HG 图片（引擎取图写死这个类别名，原版 cs2.exe `0x4249B4` 等处），按引擎的次序（补丁包、散文件、封包）
//! 取生效的那一份；补丁包里新增的也算（引擎只看成员名）。工作目录的 `pic\new` 里有这张图的汉化版时用它（[`crate::picwork`]，
//! `pic viewer --orig` 启动时只用原图）。解出来的图层按名字缓存。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{AnimStep, Animation};
use vnab_core::engine::{Facet, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf};

use crate::gallery::{self, Gallery, Plan};
use crate::merged::{File, Merged};
use crate::picture::Frame;
use crate::text::Codepage;

/// 建好的图库：合成器、方案、用到的表格。
pub struct Loaded {
    pub composer: Composer,
    pub data: Gallery,
    pub paths: gallery::TablePaths,
    /// `m2psb` 类别的人物模型；不在建索引时解析大文件。
    pub models: Vec<File>,
    /// m2config 的角色差分表，按 `ca01` 等模型前缀索引。
    presets: HashMap<String, Vec<ModelPreset>>,
    selectors: crate::model_gallery::Backend,
    /// m2config/<角色>.inc 的 #defval，先于表情差分应用。
    defaults: HashMap<String, BTreeMap<String, f64>>,
    /// 图库输入指纹，也用于查看器缓存昂贵的模型动作列表。
    pub stamp: String,
}

/// 打开封包、建图库：游戏的文件、这个程序、界面语言都没变时直接读磁盘缓存。
pub fn load(root: &Path, task: &Task) -> Result<Loaded> {
    load_with(root, None, task)
}

/// 同 [`load`]，但允许指定读取编码（GUI 设置的 `read_encoding`）；编码变更不与默认缓存串味。
pub fn load_with(root: &Path, read: Option<Codepage>, task: &Task) -> Result<Loaded> {
    let table = crate::browse::vfs::vpath_table(root)?;
    task.stage(tr!("打开封包", "Opening archives"), 0);
    image_ext(&table)?;
    let merged = Merged::build(root, &table, task)?;
    load_with_merged(root, &merged, read, task)
}

/// 复用已建好的 [`Merged`] 加载图库，避免重复扫封包建合并视图。
pub fn load_with_merged(root: &Path, merged: &Merged, read: Option<Codepage>, task: &Task) -> Result<Loaded> {
    let table = crate::browse::vfs::vpath_table(root)?;
    image_ext(&table)?;
    let composer = Composer::from_merged(root, merged);
    if !composer.empty_images.is_empty() {
        task.warn_list(vnab_core::log::Cat::Note, tr!("已跳过空图像文件", "Skipped empty image files"), &composer.empty_images);
    }
    let models = merged.files.iter().filter(|f| (f.extra || f.ns.eq_ignore_ascii_case("m2psb") || f.patch) && f.ext() == "psz").cloned().collect();
    let mut presets = HashMap::new();
    let mut defaults = HashMap::new();
    for file in merged.files.iter().filter(|f| !f.extra && f.ns.eq_ignore_ascii_case("m2config") && f.ext() == "inc") {
        task.check()?;
        let source = crate::text::decode(&file.read().with_context(|| file.source())?, Codepage::Cp932);
        let role = file.stem().to_lowercase();
        presets.insert(role.clone(), parse_model_presets(&source));
        defaults.insert(role, parse_model_defaults(&source));
    }
    let selectors = crate::model_gallery::Backend::load(root, merged, &table, task)?;
    let key = cache_key(root, &table, read);
    if let Some((data, paths)) = vnab_core::cache::read_bytes(CACHE_NS, &key, CACHE_MAGIC).and_then(|b| Gallery::from_bytes(&b)) {
        warn_missing(&data, task);
        return Ok(Loaded { composer, data, paths, models, presets, defaults, selectors, stamp: key });
    }
    let cp = match read {
        Some(c) => c,
        None => gallery_codepage(root, &table, merged, task)?,
    };
    let (t, paths) = raw_tables_with(root, &table, merged, cp, true, task)?;
    let mut data = gallery::build(&composer.names, &t);
    crate::gallery_sources::append_problem(root, &table, &t, &mut data);
    warn_missing(&data, task);
    let _ = vnab_core::cache::write_bytes_for(CACHE_NS, &key, CACHE_MAGIC, &data.to_bytes(&paths), root);
    Ok(Loaded { composer, data, paths, models, presets, defaults, selectors, stamp: key })
}

#[derive(Clone, Debug)]
struct ModelPreset {
    label: String,
    values: BTreeMap<String, f64>,
}

fn parse_model_defaults(source: &str) -> BTreeMap<String, f64> {
    let mut section = "";
    let mut out = BTreeMap::new();
    for raw in source.lines() {
        let line = raw.split("//").next().unwrap_or_default().trim();
        if line.starts_with('#') {
            section = line;
        } else if section == "#defval" {
            let mut fields = line.split_whitespace();
            if let (Some(name), Some(value)) = (fields.next(), fields.next())
                && let Ok(value) = value.parse::<f64>()
                && value.is_finite()
            {
                out.insert(name.to_owned(), value);
            }
        }
    }
    out
}

/// m2config/<角色>.inc：`#dif` 给差分类命名，`#pattern` 中 `%类 选项 标签` 后面是变量赋值。
fn parse_model_presets(source: &str) -> Vec<ModelPreset> {
    let mut section = "";
    let mut categories = HashMap::new();
    let mut out = Vec::new();
    let mut current: Option<ModelPreset> = None;
    for raw in source.lines() {
        let line = raw.split("//").next().unwrap_or_default().trim();
        if line.starts_with('#') {
            if let Some(p) = current.take() {
                if !p.values.is_empty() {
                    out.push(p)
                }
            }
            section = line;
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if section == "#dif" {
            let mut fields = line.split_whitespace();
            if let Some(id) = fields.next() {
                categories.insert(id.to_owned(), fields.collect::<Vec<_>>().join(" "));
            }
        } else if section == "#pattern" {
            if let Some(rest) = line.strip_prefix('%') {
                if let Some(p) = current.take() {
                    if !p.values.is_empty() {
                        out.push(p)
                    }
                }
                let mut fields = rest.split_whitespace();
                let (Some(group), Some(choice)) = (fields.next(), fields.next()) else { continue };
                let name = categories.get(group).map(String::as_str).unwrap_or(group);
                let label = fields.collect::<Vec<_>>().join(" ");
                current = Some(ModelPreset { label: format!("{name} {choice} · {label}"), values: BTreeMap::new() });
            } else if let Some(p) = &mut current {
                let mut fields = line.split_whitespace();
                if let (Some(name), Some(value)) = (fields.next(), fields.next())
                    && let Ok(value) = value.parse::<f64>()
                    && value.is_finite()
                {
                    p.values.insert(name.to_owned(), value);
                }
            }
        }
    }
    if let Some(p) = current
        && !p.values.is_empty()
    {
        out.push(p)
    }
    out
}

/// 立绘图库的自动编码。没有语音名单的游戏不能用说话人名与 `<voice>` 对照；
/// 此时从实际 CST 文本试编码，引擎默认 CP932，用户设置仍可覆盖。
fn gallery_codepage(root: &Path, table: &crate::vpath::Table, merged: &Merged, task: &Task) -> Result<Codepage> {
    if table.categories.iter().any(|c| c.voice.is_some()) {
        return crate::game::text_codepage(root);
    }
    for file in merged.files.iter().filter(|f| !f.extra && f.ext() == "cst") {
        task.check()?;
        let bytes = file.read()?;
        let scene = crate::cst::Scene::parse_read(&bytes, crate::text::Read::Auto(None))
            .or_else(|_| crate::cst::Scene::parse_with(&bytes, crate::text::ENGINE))
            .with_context(|| file.source())?;
        if scene.records.iter().any(|r| !r.text().is_ascii()) {
            return Ok(scene.codepage);
        }
    }
    Ok(crate::text::ENGINE)
}

/// 图不全、没列出的项：提醒。
fn warn_missing(g: &Gallery, task: &Task) {
    if g.missing.is_empty() {
        return;
    }
    let n = g.missing.len();
    task.warn_list(vnab_core::log::Cat::Note, trf!("图库有 {n} 项问题，详见列表", "Gallery has {n} unresolved issues; see the list"), &g.missing);
}

/// 缓存文件头：魔数 + 格式版本（改了 [`Gallery::to_bytes`] 的格式就加一）。
const CACHE_MAGIC: &[u8; 8] = b"VNABCSG\x0d";
/// 图库缓存作用域（位于本地缓存池 `engine/cs/gallery`）。
const CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("cs", vnab_core::cache::kind::GALLERY);

/// 缓存目录：本地缓存池 `engine/cs/gallery`。
#[cfg(test)]
pub fn cache_dir() -> Result<PathBuf> {
    vnab_core::cache::dir(CACHE_NS)
}

/// 图库缓存的键：由游戏目录、用到的输入文件（游戏目录里的文件、startup.xml 里各类别的散文件目录，每个的路径、
/// 大小、修改时间）、当前插件模块、界面语言与读取编码计算。
fn cache_key(root: &Path, table: &crate::vpath::Table, read: Option<Codepage>) -> String {
    let mut stamp = vnab_core::cache::Stamp::for_scope(CACHE_NS, 10);
    stamp.module();
    stamp.path(&root.canonicalize().unwrap_or_else(|_| root.to_path_buf()));
    stamp.bool(crate::i18n::zh());
    stamp.str(read.map_or("", Codepage::name));
    let mut dirs: Vec<PathBuf> = vec![root.to_path_buf(), root.join("config"), root.join("manual").join("image")];
    dirs.extend(table.used(|d| !d.is_empty()).filter(|c| !c.dir.is_empty()).map(|c| root.join(&c.dir)));
    dirs.sort();
    dirs.dedup();
    for d in dirs {
        let Ok(rd) = std::fs::read_dir(&d) else { continue };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        files.sort();
        for f in files {
            stamp.file(&f);
        }
    }
    stamp.finish_hex()
}

/// 脚本写明的各张表和剧本里的引用。脚本里写了的表读不出、剧本解不开都报错。
#[cfg(test)]
pub fn raw_tables(root: &Path, cp: Codepage, task: &Task) -> Result<(gallery::Tables, gallery::TablePaths)> {
    let table = crate::game::load_vpaths(root)?;
    let merged = Merged::build(root, &table, task)?;
    raw_tables_with(root, &table, &merged, cp, true, task)
}

/// 复用已经建好的 `Merged` 读取表格和剧本引用，避免重复扫封包。`scan_refs` 为 `false` 时跳过 `.cst` 引用扫描。
pub fn raw_tables_with(
    root: &Path, table: &crate::vpath::Table, merged: &Merged, cp: Codepage, scan_refs: bool, task: &Task,
) -> Result<(gallery::Tables, gallery::TablePaths)> {
    use crate::text::decode;
    let paths = gallery::TablePaths::of_game(merged, cp, task)?;
    let read = |p: &Option<String>| -> Result<Option<(String, Vec<u8>)>> {
        p.as_ref().map(|p| Ok((p.clone(), gallery::TablePaths::read_from_merged(merged, root, table, p)?))).transpose()
    };
    let refs = if scan_refs {
        let files: Vec<&File> = merged.files.iter().filter(|f| !f.extra && f.ext() == "cst").collect();
        task.stage(tr!("读剧本", "Reading scenes"), files.len() as u64);
        let scenes: Vec<crate::cst::Scene> = files
            .par_iter()
            .map(|f| {
                task.check()?;
                let s = crate::cst::Scene::parse_with(&f.read()?, cp).with_context(|| f.source());
                task.advance(1);
                s
            })
            .collect::<Result<_>>()?;
        task.stage(tr!("整理分类", "Sorting into groups"), 0);
        gallery::scene_refs(&scenes)
    } else {
        Default::default()
    };
    let mut t = gallery::Tables { refs, ext: image_ext(table)?, ..Default::default() };
    if let Some((p, b)) = read(&paths.charlist)? {
        t.chars = crate::charlist::parse(&b, cp).with_context(|| p)?;
    }
    if let Some((p, b)) = read(&paths.cglist)? {
        t.cg = crate::cglist::CgList::parse(&b).with_context(|| p)?.groups(cp);
    }
    for p in &paths.cglist_extra {
        let b = gallery::TablePaths::read_from_merged(merged, root, table, p)?;
        let source = p.rsplit_once(['/', '\\']).map_or(p.as_str(), |(_, name)| name).trim_end_matches(".dat");
        let mut groups = crate::cglist::CgList::parse(&b).with_context(|| p.to_string())?.groups(cp);
        for group in &mut groups {
            group.name = format!("{} [{}]", group.name, source);
        }
        t.cg.extend(groups);
    }
    t.bg_list = read(&paths.bglist)?.map(|(_, b)| gallery::parse_backgrounds_with_encoding(&b, cp)).transpose()?;
    if let Some(recovered) = crate::background_roster::recover(merged, table, cp, task)? {
        let names = t.bg_list.get_or_insert_default();
        names.extend(recovered);
        names.sort();
        names.dedup();
    }
    // A shared display command also displays UI and CG; it is not a category.
    t.bg_explicit_only = t.bg_list.is_some();
    if let Some((_, b)) = read(&paths.nametable)? {
        t.names = gallery::parse_name_table(&decode(&b, cp));
    }
    Ok((t, paths))
}

/// 取图的类别：名字由引擎写死。
pub const IMAGE: &str = "image";

/// image 类别的缺省扩展名。
fn image_ext(table: &crate::vpath::Table) -> Result<String> {
    let c = table.find(IMAGE).with_context(|| trf!("startup.xml 里没有类别 {IMAGE}", "startup.xml has no category {IMAGE}"))?;
    Ok(c.ext.to_lowercase())
}

// ---------------------------------------------------------------- 合成

/// 解出来的图层：第一帧摆到画布上。
type Layer = Arc<Frame>;

/// 同时限制字节数和条数的 LRU 图层缓存；超大单层解码后直接交给调用方。
#[derive(Default)]
struct LayerCache {
    bytes: usize,
    entries: HashMap<String, (Layer, u64)>,
    tick: u64,
}

impl LayerCache {
    const CAP: usize = 240;

    fn get(&mut self, key: &str) -> Option<Layer> {
        let (layer, stamp) = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        *stamp = self.tick;
        Some(layer.clone())
    }

    fn insert(&mut self, key: String, layer: Layer) {
        self.insert_with_budget(key, layer, 256 << 20);
    }

    fn insert_with_budget(&mut self, key: String, layer: Layer, budget: usize) {
        if let Some((old, _)) = self.entries.remove(&key) {
            self.bytes -= old.pixels.len();
        }
        let size = layer.pixels.len();
        if size > budget {
            return;
        }
        while self.entries.len() >= Self::CAP || self.bytes > budget - size {
            let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, stamp))| *stamp).map(|(key, _)| key.clone()) else { break };
            if let Some((old, _)) = self.entries.remove(&oldest) {
                self.bytes -= old.pixels.len();
            }
        }
        self.tick = self.tick.wrapping_add(1);
        self.bytes += size;
        self.entries.insert(key, (layer, self.tick));
    }
}

type LayerMeta = (GalleryLayer, (u32, u32));

pub struct Composer {
    empty_images: Vec<String>,
    files: Vec<File>,
    /// 小写成员名 → 第几个文件。
    index: HashMap<String, usize>,
    /// 全部 HG 图片的成员名。
    pub names: Vec<String>,
    cache: Mutex<LayerCache>,
    /// 图层头部元信息缓存（`stdinfo`），避免重复解密或整图解析。
    meta_cache: Mutex<HashMap<String, LayerMeta>>,
    /// 游戏目录、工作目录（`pic\new` 里的汉化图）；没有工作目录时只用原图。
    root: PathBuf,
    work: Option<PathBuf>,
}

/// 帧在画布里的大小：画布装不下 偏移 + 尺寸 的往右下扩；溢出、大得离谱报错。
fn canvas_size_of(name: &str, width: u32, height: u32, offset_x: u32, offset_y: u32, canvas_width: u32, canvas_height: u32) -> Result<(u32, u32)> {
    let far = |offset: u32, size: u32| offset.checked_add(size).with_context(|| trf!("{name} 的偏移太大", "the offset of {name} is too large"));
    let (cw, ch) = (canvas_width.max(far(offset_x, width)?).max(1), canvas_height.max(far(offset_y, height)?).max(1));
    // 坏文件里的画布可能大得离谱：超过 16384×16384 就不摆，免得一下申请几十 GB。
    anyhow::ensure!(cw <= 16384 && ch <= 16384, "{}", trf!("{name} 的画布 {cw}×{ch} 太大", "The canvas of {name} ({cw}×{ch}) is too large"));
    Ok((cw, ch))
}

fn canvas_size(name: &str, f: &crate::hg::Frame) -> Result<(u32, u32)> {
    canvas_size_of(name, f.width, f.height, f.offset_x, f.offset_y, f.canvas_width, f.canvas_height)
}

// Empty placeholders cannot contain any HG header. Preserve inaccessible or
// nonempty sources so genuine read/decode errors are still reported on use.
fn has_image_bytes(src: &crate::merged::Src) -> bool {
    match src {
        crate::merged::Src::Member(archive, index) => archive.archive.entries.get(*index).is_none_or(|entry| entry.size != 0),
        crate::merged::Src::Loose(path) => std::fs::metadata(path).map_or(true, |meta| meta.len() != 0),
    }
}

impl Composer {
    /// image 类别的 HG 图片（引擎会用的那一份）和补丁包里新增的。
    pub fn open(root: &Path, table: &crate::vpath::Table, task: &Task) -> Result<Self> {
        task.stage(tr!("打开封包", "Opening archives"), 0);
        image_ext(table)?;
        let merged = Merged::build(root, table, task)?;
        Ok(Self::from_merged(root, &merged))
    }

    pub(crate) fn from_merged(root: &Path, merged: &Merged) -> Self {
        let mut out = Self {
            empty_images: Vec::new(),
            files: Vec::new(),
            index: HashMap::new(),
            names: Vec::new(),
            cache: Mutex::default(),
            meta_cache: Mutex::default(),
            root: root.to_path_buf(),
            work: None,
        };
        for f in &merged.files {
            let mine = f.patch || f.ns.eq_ignore_ascii_case(IMAGE);
            if mine && matches!(f.ext().as_str(), "hg3" | "hg2") {
                if !has_image_bytes(&f.src) {
                    out.empty_images.push(f.source());
                    continue;
                }
                out.index.insert(f.name.to_ascii_lowercase(), out.files.len());
                out.names.push(f.name.clone());
                out.files.push(f.clone());
            }
        }
        out.add_root_images(root);
        out
    }

    fn add_root_images(&mut self, root: &Path) {
        for directory in [root.to_path_buf(), root.join("manual").join("image")] {
            let Ok(entries) = std::fs::read_dir(&directory) else { continue };
            let mut paths: Vec<_> = entries
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "hg3" | "hg2" | "png" | "jpg" | "jpeg" | "bmp" | "webp"))
                })
                .collect();
            paths.sort();
            for path in paths {
                let mut file = File::loose_gallery_image(path.clone());
                file.name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
                let key = file.name.to_ascii_lowercase();
                if self.index.contains_key(&key) || !has_image_bytes(&file.src) {
                    continue;
                }
                self.index.insert(key, self.files.len());
                self.names.push(file.name.clone());
                self.files.push(file);
            }
        }
    }

    fn file(&self, name: &str) -> Result<&File> {
        let i = self.index.get(&name.to_ascii_lowercase()).with_context(|| trf!("游戏里没有图 {name}", "the game has no image {name}"))?;
        self.files.get(*i).context("file")
    }

    /// 图层的字节：`pic\new` 里有汉化图就用它，否则是游戏里的。
    fn read(&self, file: &File) -> Result<Vec<u8>> {
        if let Some(work) = &self.work
            && let Some(b) = crate::picwork::localized(work, crate::picwork::key_of_src(&self.root, &file.src).as_ref())?
        {
            return Ok(b);
        }
        file.read()
    }

    /// 只读图层前 `max_len` 字节（封包成员按 8 字节块只解前几块，散文件/汉化图只读前一段）。
    fn read_head(&self, file: &File, max_len: usize) -> Result<Vec<u8>> {
        if let Some(work) = &self.work
            && let Some(b) = crate::picwork::localized_head(work, crate::picwork::key_of_src(&self.root, &file.src).as_ref(), max_len)?
        {
            return Ok(b);
        }
        match &file.src {
            crate::merged::Src::Member(a, i) => {
                let mut buf = vec![0u8; max_len];
                let n = a.archive.read_at(a.bytes(), *i, 0, &mut buf)?;
                buf.truncate(n);
                Ok(buf)
            }
            crate::merged::Src::Loose(p) => {
                let f = std::fs::File::open(p).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))?;
                let mut buf = Vec::with_capacity(max_len);
                std::io::Read::read_to_end(&mut std::io::Read::take(f, max_len as u64), &mut buf)
                    .with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))?;
                Ok(buf)
            }
        }
    }

    /// 一个图层：第一帧摆到它的画布上。
    pub fn layer(&self, name: &str) -> Result<Layer> {
        let key = name.to_ascii_lowercase();
        if let Some(l) = self.cache.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Ok(l);
        }
        let file = self.file(name)?;
        let bytes = self.read(file)?;
        if !matches!(file.ext().as_str(), "hg3" | "hg2") {
            let image = image::load_from_memory(&bytes).with_context(|| file.source())?.to_rgba8();
            let layer = Arc::new(Frame { width: image.width(), height: image.height(), pixels: image.into_raw() });
            self.cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, layer.clone());
            return Ok(layer);
        }
        let image = crate::hg::Image::parse(&bytes).with_context(|| trf!("解析 {name} 失败", "Failed to parse {name}"))?;
        let f = image.frames.first().context(tr!("没有帧", "No frames"))?;
        let rgba = image.decode(0)?;
        let (cw, ch) = canvas_size(name, f)?;
        let mut out = Frame::new(cw, ch);
        out.blend(&rgba, f.width, f.height, i64::from(f.offset_x), i64::from(f.offset_y));
        let l = Arc::new(out);
        self.cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, l.clone());
        Ok(l)
    }

    /// 一个图层的位置（只读前 128 字节 `stdinfo` 头并缓存，不解压/不解密整张图）：
    /// 名字、在画布里的偏移、自己的尺寸、所在封包，以及摆好后的画布大小。
    pub fn layer_meta(&self, name: &str) -> Result<(GalleryLayer, (u32, u32))> {
        let key = name.to_ascii_lowercase();
        if let Some(cached) = self.meta_cache.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Ok(cached.clone());
        }
        let file = self.file(name)?;
        if !matches!(file.ext().as_str(), "hg3" | "hg2") {
            let frame = self.layer(name)?;
            let size = (frame.width, frame.height);
            let layer = GalleryLayer { name: name.to_owned(), size, source: file.source(), ..Default::default() };
            self.meta_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, (layer.clone(), size));
            return Ok((layer, size));
        }
        let head = self.read_head(file, 128)?;
        let info = match crate::hg::read_stdinfo(&head).with_context(|| trf!("解析 {name} 失败", "Failed to parse {name}"))? {
            Some(i) => i,
            None => {
                let full = self.read(file)?;
                crate::hg::read_stdinfo(&full).with_context(|| trf!("解析 {name} 失败", "Failed to parse {name}"))?.context(tr!("没有帧", "No frames"))?
            }
        };
        let canvas = canvas_size_of(name, info.width, info.height, info.offset_x, info.offset_y, info.canvas_width, info.canvas_height)?;
        let offset = (i32::try_from(info.offset_x)?, i32::try_from(info.offset_y)?);
        let layer = GalleryLayer { name: name.to_owned(), offset, size: (info.width, info.height), source: file.source(), ..Default::default() };
        let res = (layer, canvas);
        self.meta_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(key, res.clone());
        Ok(res)
    }

    /// 按顺序叠图层（画布取最大的）。
    pub fn compose(&self, layers: &[String]) -> Result<Frame> {
        let layers: Vec<Layer> = layers.iter().map(|m| self.layer(m)).collect::<Result<_>>()?;
        let mut out = canvas_of(&layers);
        for l in &layers {
            out.blend(&l.pixels, l.width, l.height, 0, 0);
        }
        Ok(out)
    }

    /// 方案里的一层（`index` 是 `layers` 的下标，自下而上），画在与 [`Self::compose`] 相同的画布上；下标越界时 None。
    /// 只解码目标层，其余层只读文件头取画布尺寸。
    pub fn compose_layer(&self, layers: &[String], index: usize) -> Result<Option<Frame>> {
        let Some(target_name) = layers.get(index) else {
            return Ok(None);
        };
        let target = self.layer(target_name)?;
        let (mut cw, mut ch) = (target.width.max(1), target.height.max(1));
        for (i, m) in layers.iter().enumerate() {
            if i == index {
                continue;
            }
            let (w, h) = if let Some(l) = self.cache.lock().unwrap_or_else(PoisonError::into_inner).get(&m.to_ascii_lowercase()) {
                (l.width, l.height)
            } else {
                self.layer_meta(m)?.1
            };
            cw = cw.max(w);
            ch = ch.max(h);
        }
        let mut out = Frame::new(cw, ch);
        out.blend(&target.pixels, target.width, target.height, 0, 0);
        Ok(Some(out))
    }
}

/// 合成的画布：各图层画布里最大的（至少 1×1），透明。
fn canvas_of(layers: &[Layer]) -> Frame {
    let (w, h) = layers.iter().fold((1, 1), |(w, h), l| (w.max(l.width), h.max(l.height)));
    Frame::new(w, h)
}

/// 方案的完整名字：立绘是“服装 · 表情”，其余就是说明。
pub fn plan_title(p: &Plan) -> String {
    if p.part.is_empty() { p.label.clone() } else { format!("{} · {}", p.part, p.label) }
}

fn to_core(f: Frame) -> vnab_core::browse::Frame {
    vnab_core::browse::Frame { width: f.width, height: f.height, channels: 4, pixels: f.pixels, delay_ms: 0 }
}

// ---------------------------------------------------------------- Gallery

/// 筛选维度的键：立绘文件（同一套图层上的差别）、尺寸（标准、L、LL、S……图层组名比基本组多出的部分）。
pub const FACET_FILE: &str = "file";
pub const FACET_SIZE: &str = "size";

/// 条目键（`s<分组>` / `c<分组>`）对应的分组。
fn group_of<'a>(data: &'a Gallery, item: &str) -> Option<&'a gallery::Group> {
    let (page, n) = item.split_at_checked(1)?;
    let n: usize = n.parse().ok()?;
    match page {
        "s" => data.sprites.get(n),
        "c" => data.cg.get(n),
        _ => None,
    }
}

/// 一组的筛选维度：立绘文件、尺寸各有不止一种时才给（与原查看器的两排 chip 相同）。
fn facets_of(g: &gallery::Group) -> Vec<Facet> {
    let mut out = Vec::new();
    if g.variants.len() > 1 {
        out.push((FACET_FILE.to_owned(), tr!("立绘文件", "Sprite file").to_owned(), g.variants.iter().map(|(v, _)| (v.clone(), v.clone())).collect()));
    }
    if g.sizes.len() > 1 {
        let label = |s: &String| if s.is_empty() { tr!("标准", "Normal").to_owned() } else { s.clone() };
        out.push((FACET_SIZE.to_owned(), tr!("尺寸", "Size").to_owned(), g.sizes.iter().map(|s| (s.clone(), label(s))).collect()));
    }
    out
}

/// 一组在选定的立绘文件、尺寸下的方案（没选的用第一个，选了这组没有的就没有方案）：(方案序号, “服装 · 表情”)。
fn plans_with(data: &Gallery, g: &gallery::Group, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
    let size = facets.get(FACET_SIZE).map_or("", String::as_str);
    let file = facets.get(FACET_FILE).map_or("", String::as_str);
    g.plans_of(&data.plans, size, file).filter_map(|i| Some((i.to_string(), plan_title(data.plans.get(i)?)))).collect()
}

/// 导出前的最后一步：有背景时贴到背景上（背景拉伸到画布大小，不裁边，结果不透明）；否则按 `trim` 裁掉透明边。
fn finish(f: Frame, trim: bool, background: Option<&vnab_core::browse::Frame>) -> Result<Frame> {
    let Some(bg) = background else { return Ok(if trim { f.trimmed() } else { f }) };
    let rgba = bg.to_rgba()?;
    let (bw, bh) = (bg.width as usize, bg.height as usize);
    anyhow::ensure!(bw > 0 && bh > 0 && rgba.len() == bw * bh * 4, "{}", tr!("背景图是空的或数据不完整", "The background image is empty or incomplete"));
    let (w, h) = (f.width as usize, f.height as usize);
    let mut out = Frame::new(f.width, f.height);
    for y in 0..h {
        let by = y * bh / h.max(1);
        for x in 0..w {
            let bx = x * bw / w.max(1);
            let at = (y * w + x) * 4;
            let (Some(s), Some(b)) = (f.pixels.get(at..at + 4), rgba.get((by * bw + bx) * 4..(by * bw + bx) * 4 + 4)) else { continue };
            let a = u32::from(s[3]);
            let d = &mut out.pixels[at..at + 4];
            for c in 0..3 {
                d[c] = ((u32::from(s[c]) * a + u32::from(b[c]) * (255 - a)) / 255) as u8;
            }
            d[3] = 255;
        }
    }
    Ok(out)
}

/// 一个游戏的立绘 / CG 数据。条目键：`s<分组>`（立绘）、`c<分组>`（CG）；方案键是方案序号。
pub struct CsGallery {
    loaded: Loaded,
    model_groups: Vec<(String, Vec<usize>)>,
}

impl CsGallery {
    /// `work`：工作目录，图层优先用它 `pic\new` 里的汉化图。
    pub fn new(mut loaded: Loaded, work: PathBuf) -> Self {
        loaded.composer.work = Some(work);
        let mut grouped: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for (i, file) in loaded.models.iter().enumerate() {
            let stem = file.stem();
            let person = stem.split('_').next().unwrap_or(&stem).to_owned();
            let person = if file.extra { format!("{} / {person}", file.ns) } else { person };
            grouped.entry(person).or_default().push(i);
        }
        Self { loaded, model_groups: grouped.into_iter().collect() }
    }

    pub fn data(&self) -> &Gallery {
        &self.loaded.data
    }

    fn group(&self, item: &str) -> Option<&gallery::Group> {
        group_of(&self.loaded.data, item)
    }

    fn plan(&self, variant: &str) -> Result<&Plan> {
        variant.parse::<usize>().ok().and_then(|i| self.loaded.data.plans.get(i)).with_context(|| trf!("没有方案 {variant}", "no plan {variant}"))
    }

    fn model_file(&self, item: &str, variant: &str) -> Option<&File> {
        let group = item.strip_prefix('m')?.parse::<usize>().ok()?;
        let (file, _) = variant.strip_prefix('p')?.split_once('.')?;
        let file = file.parse::<usize>().ok()?;
        self.model_groups.get(group)?.1.contains(&file).then(|| self.loaded.models.get(file)).flatten()
    }

    fn model_preset(&self, file: &File, variant: &str) -> Option<&ModelPreset> {
        let n = variant.rsplit_once(".f")?.1.parse::<usize>().ok()?;
        let key = file.stem().split('_').next()?.to_lowercase();
        self.loaded.presets.get(&key)?.get(n)
    }

    fn model_values(&self, file: &File, variant: &str) -> BTreeMap<String, f64> {
        let role = file.stem().split('_').next().unwrap_or_default().to_lowercase();
        let mut values = self.loaded.defaults.get(&role).cloned().unwrap_or_default();
        if let Some(preset) = self.model_preset(file, variant) {
            values.extend(preset.values.iter().map(|(name, value)| (name.clone(), *value)));
        }
        values
    }

    fn model_package(&self, file: &File) -> Result<Arc<vnab_psb::emote::Package>> {
        use vnab_psb::emote;

        emote::cached(&format!("cs|{}|{}|{}", self.loaded.composer.root.display(), self.loaded.stamp, file.source()), || {
            let b = file.read().with_context(|| file.source())?;
            Ok(Arc::new(crate::psb::parse(&b).with_context(|| file.source())?))
        })
    }

    fn selected_still(&self, item: &str, variant: &str, max: u32, task: &Task) -> Result<Frame> {
        let selected = self.loaded.selectors.selected(item, variant)?;
        if let Some(layers) = &selected.layers {
            let frame = self.loaded.composer.compose(layers)?;
            if frame.width.max(frame.height) <= max {
                return Ok(frame);
            }
            let pixels = image::RgbaImage::from_raw(frame.width, frame.height, frame.pixels).context("invalid HG canvas")?;
            let thumb = image::imageops::thumbnail(&pixels, max.max(1), max.max(1));
            return Ok(Frame { width: thumb.width(), height: thumb.height(), pixels: thumb.into_raw() });
        }
        let package = self.model_package(&selected.file)?;
        let play = selector_play(&package, &selected)?;
        let image = package.still_with_values(&play, &selected.values, max, task)?;
        Ok(Frame { width: image.width, height: image.height, pixels: image.rgba })
    }

    fn model_still(&self, file: &File, variant: &str, max: u32, task: &Task) -> Result<Frame> {
        let package = self.model_package(file)?;
        let plays = package.model.plays();
        let image = if self.model_preset(file, variant).is_some() {
            let (_, play) = plays.first().with_context(|| trf!("{} 没有默认姿势", "{} has no default pose", file.name))?;
            package.still_with_values(play, &self.model_values(file, variant), max, task)
        } else {
            let action = model_action(variant).with_context(|| trf!("无效动作 {variant}", "invalid action {variant}"))?;
            let (_, play) = plays.get(action).with_context(|| trf!("{} 没有动作 {action}", "{} has no action {action}", file.name))?;
            package.still_with_values(play, &self.model_values(file, variant), max, task)
        }
        .with_context(|| file.source())?;
        Ok(Frame { width: image.width, height: image.height, pixels: image.rgba })
    }
}

fn selector_play(package: &vnab_psb::emote::Package, selected: &crate::model_gallery::Selected) -> Result<vnab_psb::emote::Play> {
    selected.play(&package.model)
}

fn model_action(variant: &str) -> Option<usize> {
    variant.rsplit_once(".a")?.1.split_once(".l")?.0.parse().ok()
}

fn model_length(variant: &str) -> Option<usize> {
    variant.rsplit_once(".l")?.1.parse().ok()
}

/// 索引里的一类：(查看器的页, 分类名, [(条目键, 名字)])。
type Shelved = (Shelf, String, Vec<(String, String)>);

impl CsGallery {
    /// 索引和每一类所在的查看器页：立绘配置里的人物 → 立绘，鉴赏表（CG 模式）→ CG，两者都不在的图层组
    /// （图标、演出等，按剧本命令分节）→ 其他。
    fn shelved(&self) -> Vec<Shelved> {
        let d = &self.loaded.data;
        let mut out: Vec<Shelved> = Vec::new();
        let mut others: Vec<Shelved> = Vec::new();
        let label = |g: &gallery::Group| if g.name.is_empty() { g.section.clone() } else { g.name.clone() };
        for (i, g) in d.sprites.iter().enumerate() {
            let head = if g.other { Shelf::Other.title() } else { tr!("立绘", "Sprites") };
            let (list, shelf) = if g.other { (&mut others, Shelf::Other) } else { (&mut out, Shelf::Sprite) };
            let cat = vnab_kit::gallery::group_name(head, &g.section, shelf);
            let entry = (format!("s{i}"), label(g));
            match list.iter_mut().find(|(_, c, _)| *c == cat) {
                Some((_, _, v)) => v.push(entry),
                None => list.push((shelf, cat, vec![entry])),
            }
        }
        let cg: Vec<(String, String)> = d.cg.iter().enumerate().map(|(i, g)| (format!("c{i}"), label(g))).collect();
        if !cg.is_empty() {
            out.push((Shelf::Cg, "CG".to_owned(), cg));
        }
        out.extend(others);
        out
    }
}

impl vnab_core::engine::Gallery for CsGallery {
    fn stamp(&self) -> Option<String> {
        (!self.loaded.stamp.is_empty()).then(|| self.loaded.stamp.clone())
    }

    fn index(&self) -> Vec<GalleryGroup> {
        let plans = &self.loaded.data.plans;
        let item = |(key, label): (String, String)| {
            let n = self.group(&key).map_or(0, |g| g.plans_of(plans, "", "").filter(|&i| i < plans.len()).count());
            GalleryItem::new(key, label, Some(n))
        };
        let mut groups: Vec<GalleryGroup> =
            self.shelved().into_iter().map(|(shelf, name, items)| GalleryGroup { name, shelf, items: items.into_iter().map(item).collect() }).collect();
        let mut standalone = Vec::new();
        let mut active = Vec::new();
        for (i, (name, files)) in self.model_groups.iter().enumerate() {
            let item = GalleryItem::new(format!("m{i}"), name.clone(), None);
            if files.first().is_some_and(|&n| self.loaded.models[n].extra) {
                standalone.push(item);
            } else {
                active.push(item);
            }
        }
        if !standalone.is_empty() {
            groups.push(GalleryGroup { name: tr!("独立封包模型", "Standalone archive models").into(), shelf: Shelf::Other, items: standalone });
        }
        let selectors = self.loaded.selectors.index();
        if !active.is_empty() {
            // Configuration tables can expose only a subset of installed outfits.
            // Keep the complete model/action inventory reachable on the sprite page.
            let name = if selectors.is_empty() { "E-mote PSZ".to_owned() } else { tr!("模型与动作", "Models and motions").to_owned() };
            let shelf = Shelf::Sprite;
            groups.insert(0, GalleryGroup { name, shelf, items: active });
        }
        groups.extend(selectors);
        groups
    }

    /// 不选筛选维度时的方案：第一个立绘文件、第一个尺寸（标准）。其他的用 [`Self::variants_with`] 选。
    fn variants(&self, item: &str) -> Vec<(String, String)> {
        self.variants_with(item, &BTreeMap::new())
    }

    fn facets(&self, item: &str) -> Vec<Facet> {
        if item.starts_with('t') {
            return self.loaded.selectors.facets(item);
        }
        self.group(item).map(facets_of).unwrap_or_default()
    }

    fn facets_with(&self, item: &str, selected: &BTreeMap<String, String>) -> Vec<Facet> {
        if item.starts_with('t') {
            return self.loaded.selectors.facets_with(item, selected);
        }
        self.facets(item)
    }

    fn variants_with(&self, item: &str, facets: &BTreeMap<String, String>) -> Vec<(String, String)> {
        if item.starts_with('t') {
            return self.loaded.selectors.variants_with(item, facets);
        }
        if let Some(i) = item.strip_prefix('m').and_then(|n| n.parse::<usize>().ok()) {
            return self
                .model_groups
                .get(i)
                .map(|(_, files)| {
                    files
                        .iter()
                        .flat_map(|&n| {
                            let file = &self.loaded.models[n];
                            let mut actions: Vec<(String, String)> = match self.model_package(file) {
                                Ok(package) => package
                                    .model
                                    .plays()
                                    .into_iter()
                                    .enumerate()
                                    .map(|(a, (name, play))| (format!("p{n}.a{a}.l{}", package.model.length(&play)), format!("{} · {name}", file.stem())))
                                    .collect(),
                                Err(_) => vec![(format!("p{n}.a0.l1"), format!("{} · {}", file.stem(), tr!("解析失败", "parse failed")))],
                            };
                            if let Some(presets) = self.loaded.presets.get(&file.stem().split('_').next().unwrap_or_default().to_lowercase()) {
                                actions.extend(
                                    presets.iter().enumerate().map(|(p, preset)| (format!("p{n}.f{p}"), format!("{} · {}", file.stem(), preset.label))),
                                );
                            }
                            actions
                        })
                        .collect()
                })
                .unwrap_or_default();
        }
        self.group(item).map(|g| plans_with(&self.loaded.data, g, facets)).unwrap_or_default()
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<vnab_core::browse::Frame>> {
        task.check()?;
        if item.starts_with('t') {
            return Ok(vec![to_core(self.selected_still(item, variant, 4096, task)?)]);
        }
        if item.starts_with('m') {
            let file = self.model_file(item, variant).with_context(|| trf!("没有模型 {item}/{variant}", "no model {item}/{variant}"))?;
            return Ok(vec![to_core(self.model_still(file, variant, 4096, task)?)]);
        }
        let p = self.plan(variant)?;
        Ok(vec![to_core(self.loaded.composer.compose(&p.layers)?)])
    }

    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        if item.starts_with('t') {
            let selected = self.loaded.selectors.selected(item, variant)?;
            if selected.layers.is_some() {
                return Ok(None);
            }
            let package = self.model_package(&selected.file)?;
            let play = selector_play(&package, &selected)?;
            if package.model.length(&play) <= 1 {
                return Ok(None);
            }
            let (list, delay) = package.preview_frames_with_values(&play, &selected.values, 1280, task)?;
            let frames = list
                .into_iter()
                .map(|im| vnab_core::browse::Frame { width: im.width, height: im.height, channels: 4, pixels: im.rgba, delay_ms: delay })
                .collect::<Vec<_>>();
            let steps = (0..frames.len()).map(|i| AnimStep { frame: Some(i), ticks: delay.max(1) }).collect();
            return Ok(Some(GalleryMedia::Animation { frames, anim: Animation { audio: None, steps, ticks_per_second: 1000.0, looping: true, loop_from: 0 } }));
        }
        if !item.starts_with('m') || model_length(variant).unwrap_or(1) <= 1 {
            return Ok(None);
        }
        task.check()?;
        let file = self.model_file(item, variant).with_context(|| trf!("没有模型 {item}/{variant}", "no model {item}/{variant}"))?;
        let package = self.model_package(file)?;
        let plays = package.model.plays();
        let action = model_action(variant).with_context(|| trf!("无效动作 {variant}", "invalid action {variant}"))?;
        let (_, play) = plays.get(action).with_context(|| trf!("{} 没有动作 {action}", "{} has no action {action}", file.name))?;
        let (list, delay) = package.preview_frames_with_values(play, &self.model_values(file, variant), 1280, task)?;
        let frames: Vec<vnab_core::browse::Frame> = list
            .into_iter()
            .map(|image| vnab_core::browse::Frame { width: image.width, height: image.height, channels: 4, pixels: image.rgba, delay_ms: delay })
            .collect();
        let steps = (0..frames.len()).map(|frame| AnimStep { frame: Some(frame), ticks: delay.max(1) }).collect();
        Ok(Some(GalleryMedia::Animation { frames, anim: Animation { audio: None, steps, ticks_per_second: 1000.0, looping: true, loop_from: 0 } }))
    }

    fn thumb(&self, item: &str, variant: &str, max_px: u32) -> Result<Option<vnab_core::browse::Frame>> {
        if item.starts_with('t') {
            return Ok(Some(to_core(self.selected_still(item, variant, max_px, &Task::silent())?)));
        }
        let Some(file) = self.model_file(item, variant) else { return Ok(None) };
        Ok(Some(to_core(self.model_still(file, variant, max_px, &Task::silent())?)))
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        if item.starts_with('t') {
            return Some(match self.loaded.selectors.selected(item, variant) {
                Ok(selected) if selected.layers.is_some() => {
                    let mut canvas = (0, 0);
                    let mut layers: Vec<GalleryLayer> = selected
                        .layers
                        .as_ref()
                        .unwrap()
                        .iter()
                        .map(|name| match self.loaded.composer.layer_meta(name) {
                            Ok((layer, (w, h))) => {
                                canvas.0 = canvas.0.max(w);
                                canvas.1 = canvas.1.max(h);
                                layer
                            }
                            Err(error) => GalleryLayer { name: name.clone(), source: format!("{error:#}"), ..Default::default() },
                        })
                        .collect();
                    layers.extend(selected.skipped_layers.iter().map(|name| GalleryLayer {
                        name: name.clone(),
                        source: tr!("未提供该可选图层", "Optional layer is not provided").into(),
                        ..Default::default()
                    }));
                    GalleryInfo { group: selected.group, kind: "HG".into(), canvas, frames: 1, layers, problem: None }
                }
                Ok(selected) => GalleryInfo {
                    group: item.into(),
                    kind: format!("CHTABLE3 · {}", selected.motion_label),
                    canvas: (0, 0),
                    frames: self.model_package(&selected.file).and_then(|p| selector_play(&p, &selected).map(|play| p.model.length(&play))).unwrap_or(1),
                    layers: vec![GalleryLayer { name: selected.file.name.clone(), source: selected.file.source(), ..Default::default() }],
                    problem: None,
                },
                Err(error) => {
                    GalleryInfo { group: item.into(), kind: "CHTABLE3".into(), canvas: (0, 0), frames: 0, layers: vec![], problem: Some(format!("{error:#}")) }
                }
            });
        }
        if let Some(file) = self.model_file(item, variant) {
            return Some(GalleryInfo {
                group: self.model_groups.get(item.strip_prefix('m')?.parse::<usize>().ok()?)?.0.clone(),
                kind: "E-mote".to_owned(),
                canvas: (0, 0),
                frames: model_length(variant).unwrap_or(1),
                layers: vec![GalleryLayer { name: file.name.clone(), source: file.source(), ..GalleryLayer::default() }],
                problem: None,
            });
        }
        let g = self.group(item)?;
        let p = self.plan(variant).ok()?;
        let group = if g.section.is_empty() { g.name.clone() } else { format!("{} · {}", g.section, g.name) };
        let kind = if item.starts_with('c') {
            "CG"
        } else if g.other {
            tr!("其他素材", "Other assets")
        } else {
            tr!("立绘", "Sprite")
        };
        // 种类后面带上立绘文件、图层组和尺寸（原查看器信息栏里的几项）。
        let mut kind = vec![kind.to_owned()];
        if !p.part.is_empty() {
            kind.push(trf!("立绘文件 {}", "sprite file {}", p.part));
        }
        kind.push(trf!("图层组 {}", "layer group {}", p.group));
        if !p.size.is_empty() {
            kind.push(trf!("尺寸 {}", "size {}", p.size));
        }
        // 图层只读文件头；读不出的照样列出名字（尺寸为 0，归档处写原因）。
        let mut canvas = (0u32, 0u32);
        let layers = p
            .layers
            .iter()
            .map(|name| match self.loaded.composer.layer_meta(name) {
                Ok((layer, (w, h))) => {
                    canvas = (canvas.0.max(w), canvas.1.max(h));
                    layer
                }
                Err(e) => GalleryLayer { name: name.clone(), source: format!("{e:#}"), ..GalleryLayer::default() },
            })
            .collect();
        Some(GalleryInfo { group, kind: kind.join(" · "), canvas, frames: 1, layers, problem: None })
    }

    /// 一层（[`Self::info`] 的图层下标，自下而上），画在与 [`Self::render`] 相同的画布上（“设为背景”用底层）。
    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<vnab_core::browse::Frame>> {
        if item.starts_with('t') {
            let selected = self.loaded.selectors.selected(item, variant)?;
            return match selected.layers {
                Some(layers) => Ok(self.loaded.composer.compose_layer(&layers, layer)?.map(to_core)),
                None => Ok(None),
            };
        }
        if item.starts_with('m') {
            return Ok(None);
        }
        let p = self.plan(variant)?;
        Ok(self.loaded.composer.compose_layer(&p.layers, layer)?.map(to_core))
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        self.loaded.data.backgrounds.iter().map(|b| (b.clone(), b.clone())).collect()
    }

    fn background(&self, key: &str) -> Result<Option<vnab_core::browse::Frame>> {
        if !self.loaded.data.backgrounds.iter().any(|b| b == key) {
            return Ok(None);
        }
        Ok(Some(to_core((*self.loaded.composer.layer(key)?).clone())))
    }

    /// 不带选项的导出：整张画布（不裁边、不贴背景）。
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }

    /// 导出 PNG，文件名是方案的导出名：带背景时贴在背景上（不裁边），否则按 `trim` 裁掉透明边。
    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        if items.iter().any(|(item, _)| item.starts_with('t')) {
            let mut written = 0;
            let mut rest = Vec::new();
            for (item, variant) in items {
                task.check()?;
                if !item.starts_with('t') {
                    rest.push((item.clone(), variant.clone()));
                    continue;
                }
                let frame = finish(self.selected_still(item, variant, 4096, task)?, options.trim, options.background.as_ref())?;
                let png = crate::hg::png_encode(&frame.pixels, frame.width, frame.height)?;
                let mut identity = vnab_core::cache::Stamp::for_scope(vnab_core::cache::Scope::engine("cs", "selector-export"), 1);
                identity.str(item).str(variant);
                let suffix = identity.finish_hex();
                crate::fsx::write(&out.join(format!("CHTABLE3_{item}_{}.png", &suffix[..16])), &png)?;
                written += 1;
            }
            return Ok(written + if rest.is_empty() { 0 } else { self.export_with(&rest, out, options, task)? });
        }
        let (models, pictures): (Vec<_>, Vec<_>) = items.iter().cloned().partition(|(item, _)| item.starts_with('m'));
        if !models.is_empty() {
            task.stage(tr!("导出立绘", "Exporting sprites"), models.len() as u64);
            let mut written = 0;
            for (item, variant) in &models {
                task.check()?;
                let file = self.model_file(item, variant).with_context(|| trf!("没有模型 {item}/{variant}", "no model {item}/{variant}"))?;
                let done = task.each(&file.name, || -> Result<()> {
                    let f = finish(self.model_still(file, variant, 4096, task)?, options.trim, options.background.as_ref())?;
                    let png = crate::hg::png_encode(&f.pixels, f.width, f.height)?;
                    let suffix = variant.split_once('.').and_then(|(_, rest)| rest.split('.').next()).unwrap_or("a0");
                    crate::fsx::write(&out.join(format!("E-mote_{}_{suffix}.png", file.stem())), &png)
                })?;
                written += usize::from(done.is_some());
                task.advance(1);
            }
            task.end_quiet();
            if pictures.is_empty() {
                return Ok(written);
            }
            return Ok(written + self.export_with(&pictures, out, options, task)?);
        }
        // 两张不同的图文件名相同（Windows 不分大小写）会互相覆盖：一张都不写。表里同一个方案写了两次的是同一张图。
        let mut names: BTreeMap<String, &Plan> = BTreeMap::new();
        for (_, variant) in items {
            let p = self.plan(variant)?;
            match names.insert(p.name.to_lowercase(), p) {
                Some(other) if other.layers != p.layers => {
                    anyhow::bail!(
                        "{}",
                        trf!(
                            "两张不同的图文件名都是 {}.png（{} / {}）",
                            "two different pictures are both named {}.png ({} / {})",
                            p.name,
                            other.layers.join("+"),
                            p.layers.join("+")
                        )
                    )
                }
                _ => {}
            }
        }
        task.stage(tr!("导出立绘", "Exporting sprites"), items.len() as u64);
        let done: Vec<bool> = items
            .par_iter()
            .map(|(_, variant)| {
                let r = task.each(variant, || -> Result<()> {
                    let plan = self.plan(variant)?;
                    let f = finish(self.loaded.composer.compose(&plan.layers)?, options.trim, options.background.as_ref())?;
                    let png = crate::hg::png_encode(&f.pixels, f.width, f.height)?;
                    crate::fsx::write(&out.join(format!("{}.png", plan.name)), &png)
                });
                task.advance(1);
                r.map(|o| o.is_some())
            })
            .collect::<Result<_, _>>()?;
        let n = done.iter().filter(|&&d| d).count();
        // 结果行由调用的人写（命令行的 `pic gallery --render`、界面的查看器）。
        task.end_quiet();
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use vnab_core::engine::{Gallery as _, GalleryExport};

    use super::*;
    use crate::gallery::Group;

    #[test]
    fn root_hg_images_are_discoverable_without_overriding_category_sources() {
        let dir = crate::samples::temp_dir("root-images");
        let (bytes, _) = crate::hg::tests::synth(crate::hg::Version::Hg3(0x300), &[(3, 2)]);
        std::fs::write(dir.0.join("extra.hg3"), &bytes).unwrap();
        let mut gallery = sample();
        gallery.loaded.composer.work = None;
        gallery.loaded.composer.root = dir.0.clone();
        gallery.loaded.composer.add_root_images(&dir.0);
        assert_eq!(gallery.loaded.composer.names, ["extra.hg3"]);
        gallery.loaded.composer.add_root_images(&dir.0);
        assert_eq!(gallery.loaded.composer.names.len(), 1);
        let image = gallery.loaded.composer.layer("extra.hg3").unwrap();
        assert!(image.pixels.chunks_exact(4).any(|p| p[3] != 0));
    }

    #[test]
    fn empty_hg_sources_are_excluded_but_nonempty_and_unreadable_sources_are_not_hidden() {
        let dir = crate::samples::temp_dir("empty-hg");
        let path = dir.0.join("placeholder.hg3");
        std::fs::write(&path, []).unwrap();
        let source = crate::merged::Src::Loose(path.clone());
        assert!(!has_image_bytes(&source));
        std::fs::write(&path, b"bad").unwrap();
        assert!(has_image_bytes(&source));
        std::fs::remove_file(path).unwrap();
        assert!(has_image_bytes(&source));
    }

    #[test]
    fn layer_cache_limits_bytes_and_keeps_recent_layers() {
        let mut cache = LayerCache::default();
        let layer = || Arc::new(Frame::new(1, 1));
        cache.insert_with_budget("a".into(), layer(), 8);
        cache.insert_with_budget("b".into(), layer(), 8);
        assert!(cache.get("a").is_some());
        cache.insert_with_budget("c".into(), layer(), 8);
        assert!(cache.get("b").is_none());
        assert_eq!(cache.bytes, 8);
        cache.insert_with_budget("a".into(), layer(), 8);
        assert_eq!(cache.bytes, 8);
        cache.insert_with_budget("a".into(), Arc::new(Frame::new(3, 1)), 8);
        assert!(cache.get("a").is_none());
        assert!(cache.get("c").is_some());
        assert_eq!(cache.bytes, 4);
    }

    #[test]
    #[ignore = "installed game: every CHTABLE3 default must render, including HG/profile collisions"]
    fn sample_all_configured_defaults() -> Result<()> {
        use vnab_core::engine::Gallery as _;
        let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
        let gallery = CsGallery::new(load(&root, &Task::silent())?, root.join("workplace"));
        let groups = gallery.loaded.selectors.index();
        let mut count = 0;
        let mut failures = Vec::new();
        for item in groups.iter().flat_map(|g| &g.items) {
            let variant = gallery.variants(&item.key)[0].0.clone();
            match gallery.thumb(&item.key, &variant, 128) {
                Ok(Some(frame)) => {
                    frame.check()?;
                    anyhow::ensure!(frame.pixels.chunks_exact(4).any(|p| p[3] != 0), "empty default portrait {}", item.label);
                    count += 1;
                    if item.label.eq_ignore_ascii_case("StRei01") {
                        if let Some(out) = std::env::var_os("VNAB_CS_AUDIT_OUT") {
                            let out = PathBuf::from(out);
                            std::fs::create_dir_all(&out)?;
                            image::save_buffer(out.join("StRei01-default.png"), &frame.pixels, frame.width, frame.height, image::ColorType::Rgba8)?;
                        }
                    }
                    println!("DEFAULT_PASS {}", item.label);
                }
                Ok(None) => failures.push(format!("{}: no thumbnail", item.label)),
                Err(e) => failures.push(format!("{}: {e:#}", item.label)),
            }
        }
        for failure in &failures {
            println!("DEFAULT_FAILURE {failure}");
        }
        println!("ALL_DEFAULTS passed={count} failures={}", failures.len());
        anyhow::ensure!(failures.is_empty(), "default selection failures");
        Ok(())
    }

    #[test]
    #[ignore = "installed game: render dependent HG options through the public gallery API"]
    fn sample_rei_stage_choices() -> Result<()> {
        use vnab_core::engine::Gallery as _;
        let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
        let gallery = CsGallery::new(load(&root, &Task::silent())?, root.join("workplace"));
        let groups = gallery.loaded.selectors.index();
        let mut rendered = 0;
        for item in groups.iter().flat_map(|g| &g.items).filter(|i| i.label.to_ascii_lowercase().starts_with("strei01")) {
            // Each changed stage is resolved again with its legal dependent tail.
            // This exercises the same path used when clicking a facet in the UI.
            for (key, _, options) in gallery.facets(&item.key) {
                for option in options.first().into_iter().chain(options.last()).map(|o| &o.0).collect::<std::collections::BTreeSet<_>>() {
                    let facets = BTreeMap::from([(key.clone(), option.clone())]);
                    let variant = gallery.variants_with(&item.key, &facets)[0].0.clone();
                    let selected = gallery.loaded.selectors.selected(&item.key, &variant)?;
                    anyhow::ensure!(selected.layers.is_some(), "HG recipe was routed to a model");
                    let frame = gallery.thumb(&item.key, &variant, 192)?.context("missing HG thumbnail")?;
                    frame.check()?;
                    anyhow::ensure!(frame.pixels.chunks_exact(4).any(|p| p[3] != 0), "empty HG option");
                    rendered += 1;
                    println!("REI_OPTION {} {key}={option}: {} layers", item.label, selected.layers.as_ref().unwrap().len());
                }
            }
        }
        anyhow::ensure!(rendered > 0, "no Rei HG recipes checked");
        println!("REI_OPTIONS rendered={rendered}");
        Ok(())
    }

    #[test]
    #[ignore = "read-only exact HG source and gallery read-path diagnostic"]
    fn sample_exact_hg_source() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
        let name = std::env::var("VNAB_CS_HG_MEMBER").context("member")?;
        let loaded = load(&root, &Task::silent())?;
        let file = loaded.composer.file(&name)?;
        let raw = file.read()?;
        let effective = loaded.composer.read(file)?;
        println!(
            "HG_SOURCE {} raw={} effective={} head={:02x?} work={:?}",
            file.source(),
            raw.len(),
            effective.len(),
            &effective[..effective.len().min(64)],
            loaded.composer.work
        );
        let image = crate::hg::Image::parse(&effective)?;
        println!("HG_META {:?}", image.frames.iter().map(|f| (f.id, f.width, f.height, f.bpp)).collect::<Vec<_>>());
        loaded.composer.layer(&name)?;
        println!("EXACT_HG_PASS");
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_CS_AUDIT_GAME; all static sprite/other plans and background frames"]
    fn sample_complete_static_sprites_and_backgrounds() -> Result<()> {
        audit_static_images(true)
    }

    #[test]
    #[ignore = "requires VNAB_CS_AUDIT_GAME; verify the complete current background classification"]
    fn sample_complete_backgrounds() -> Result<()> {
        audit_static_images(false)
    }

    fn audit_static_images(include_sprites: bool) -> Result<()> {
        use std::collections::BTreeSet;
        let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
        let loaded = load(&root, &Task::silent())?;
        let ids: BTreeSet<_> = if include_sprites { loaded.data.sprites.iter().flat_map(|g| g.plans.iter().copied()).collect() } else { BTreeSet::new() };
        let mut failures = Vec::new();
        println!("STATIC_START groups={} plans={} backgrounds={}", loaded.data.sprites.len(), ids.len(), loaded.data.backgrounds.len());
        for (ordinal, id) in ids.iter().enumerate() {
            let plan = &loaded.data.plans[*id];
            let result = loaded.composer.compose(&plan.layers).and_then(|frame| {
                let image = to_core(frame);
                image.check()?;
                if !image.pixels.chunks_exact(4).any(|p| p[3] != 0) {
                    for layer in &plan.layers {
                        anyhow::ensure!(loaded.composer.layer(layer)?.pixels.chunks_exact(4).all(|p| p[3] == 0), "compositor lost source alpha");
                    }
                    println!("STATIC_TRANSPARENT {} sources={:?}", plan.name, plan.layers);
                }
                Ok(())
            });
            if let Err(e) = result {
                failures.push(format!("{}: {e:#}", plan.name));
            }
            if ordinal % 200 == 0 {
                println!("STATIC_PROGRESS {}/{}", ordinal + 1, ids.len());
            }
        }
        for name in &loaded.data.backgrounds {
            let result = loaded.composer.compose(std::slice::from_ref(name)).and_then(|frame| {
                let image = to_core(frame);
                image.check()?;
                if image.pixels.chunks_exact(4).all(|p| p[3] == 0) {
                    anyhow::ensure!(loaded.composer.layer(name)?.pixels.chunks_exact(4).all(|p| p[3] == 0), "background compositor lost alpha");
                    let file = loaded.composer.file(name)?;
                    let source = crate::hg::Image::parse(&loaded.composer.read(file)?)?;
                    println!("BACKGROUND_TRANSPARENT {name} source_frames={}", source.frames.len());
                }
                Ok(())
            });
            if let Err(e) = result {
                failures.push(format!("background {name}: {e:#}"));
            }
        }
        for fail in &failures {
            println!("STATIC_FAILURE {fail}");
        }
        println!(
            "STATIC_COMPLETE groups={} plans={} backgrounds={} failures={}",
            loaded.data.sprites.len(),
            ids.len(),
            loaded.data.backgrounds.len(),
            failures.len()
        );
        anyhow::ensure!(failures.is_empty(), "{} static composition failures", failures.len());
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_CS_AUDIT_GAME; renders every declared CG plan without exporting assets"]
    fn sample_complete_cg_compositions() -> Result<()> {
        use std::collections::BTreeSet;
        use std::io::Write;
        let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("set VNAB_CS_AUDIT_GAME")?);
        let task = Task::silent();
        let loaded = load(&root, &task)?;
        let mut report: Box<dyn Write> =
            if let Some(path) = std::env::var_os("VNAB_CS_CG_REPORT") { Box::new(std::fs::File::create(path)?) } else { Box::new(std::io::sink()) };
        writeln!(report, "status\tplan\tlayers_or_reason")?;
        for missing in &loaded.data.missing {
            writeln!(report, "MISSING\t\t{}", missing.replace(['\t', '\n', '\r'], " "))?;
        }
        let plans: BTreeSet<usize> = loaded.data.cg.iter().flat_map(|g| g.plans.iter().copied()).collect();
        let start_at = std::env::var("VNAB_CS_CG_START").ok().map(|s| s.parse::<usize>()).transpose()?.unwrap_or(0);
        anyhow::ensure!(start_at <= plans.len(), "CG resume offset outside plan list");
        let mut failures = Vec::new();
        let mut passed = 0;
        for (ordinal, id) in plans.iter().enumerate().skip(start_at) {
            let plan = &loaded.data.plans[*id];
            let result = loaded.composer.compose(&plan.layers).and_then(|frame| {
                let frame = to_core(frame);
                frame.check()?;
                anyhow::ensure!(frame.pixels.chunks_exact(4).any(|pixel| pixel[3] != 0), "fully transparent CG");
                Ok(())
            });
            match result {
                Ok(()) => {
                    passed += 1;
                    writeln!(report, "PASS\t{}\t{}", plan.name, plan.layers.join("+"))?;
                }
                Err(error) => {
                    let message = format!("{}: {error:#}", plan.name);
                    writeln!(report, "FAIL\t{}\t{error:#}", plan.name)?;
                    println!("CG FAIL {message}");
                    failures.push(message);
                }
            }
            if ordinal % 100 == 0 {
                println!("CG PROGRESS {}/{}", ordinal + 1, plans.len());
                report.flush()?;
            }
        }
        println!(
            "CG COMPLETE game={} declared_groups={} composed={} failures={} missing_records={}",
            root.display(),
            loaded.data.cg.len(),
            passed,
            failures.len(),
            loaded.data.missing.len()
        );
        report.flush()?;
        anyhow::ensure!(failures.is_empty(), "{} CG composition failures", failures.len());
        Ok(())
    }

    #[test]
    #[ignore = "requires VNAB_CS_AUDIT_GAME with Amakano2+; read-only selected model checks"]
    fn sample_chtable3_gallery() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("set VNAB_CS_AUDIT_GAME")?);
        let loaded = load(&root, &Task::silent())?;
        let groups = loaded.selectors.index();
        let count: usize = groups.iter().map(|g| g.items.len()).sum();
        anyhow::ensure!(count == 30, "expected all 30 declared poses, got {count}");
        for item in groups.iter().flat_map(|g| &g.items) {
            let variants = loaded.selectors.variants_with(&item.key, &BTreeMap::new());
            anyhow::ensure!(variants.len() == 1, "missing default selection: {}", item.label);
            let selected = loaded.selectors.selected(&item.key, &variants[0].0)?;
            anyhow::ensure!(!selected.values.is_empty(), "no mapped values for {}", item.label);
        }
        let gallery = CsGallery::new(loaded, root.join("workplace"));
        for (label, choices, expected, checks) in [
            ("StYuuh01al", [6, 1, 1, 4, 1], "styuuh01fal.psz", vec![("face_eye_open", 20.0), ("face_mouth", 30.0), ("fade_w", 1.0)]),
            ("Stchit01l", [3, 1, 2, 8, 1], "stchit01gl.psz", vec![("face_cheek", 4.0)]),
            ("StRei02l", [4, 1, 2, 4, 4], "strei02fl.psz", vec![("face_eyebrow", 30.0)]),
        ] {
            let item = groups.iter().flat_map(|g| &g.items).find(|i| i.label == label).context("missing declared pose")?;
            let mut facets = BTreeMap::new();
            for (depth, choice) in choices.into_iter().enumerate() {
                let current = gallery.facets_with(&item.key, &facets);
                let key = current.get(depth).context("missing dynamic stage")?.0.clone();
                facets.insert(key, choice.to_string());
            }
            let variants = gallery.variants_with(&item.key, &facets);
            let (variant, _) = variants.first().context("no selected variant")?;
            let selected = gallery.loaded.selectors.selected(&item.key, variant)?;
            anyhow::ensure!(selected.file.name.eq_ignore_ascii_case(expected), "wrong model {}", selected.file.name);
            for (name, value) in checks {
                anyhow::ensure!(selected.values.get(name) == Some(&value), "wrong {label} parameter {name}");
            }
            let package = gallery.model_package(&selected.file)?;
            println!(
                "SELECT {label} model={} requested={}/{} base={:?} plays={:?}",
                selected.file.name,
                selected.group,
                selected.motion_label,
                package.model.base,
                package.model.plays().iter().map(|(n, _)| n).collect::<Vec<_>>()
            );
            let frame = gallery.thumb(&item.key, variant, 128)?.context("empty selected thumbnail")?;
            frame.check()?;
            anyhow::ensure!(frame.pixels.chunks_exact(4).any(|p| p[3] != 0), "empty alpha {label}");
        }
        println!("CHTABLE3 PASS poses={count} composed_selections=3");
        Ok(())
    }

    #[test]
    fn model_variant_identifies_file_action_and_duration() {
        assert_eq!(model_action("p12.a3.l80"), Some(3));
        assert_eq!(model_length("p12.a3.l80"), Some(80));
        assert_eq!(model_action("p12.aX.l80"), None);
    }

    #[test]
    fn model_config_patterns_supply_real_face_variables() {
        let source = "#dif\n1 眉\n2 嘴\n#pattern\n%1 0 无\nface_eyebrow 99\n%1 1 笑\nface_eyebrow 20\n%2 1 开口\nface_mouth 30\n#chain\n%1 2 不再读取\nface_eyebrow 40\n";
        let presets = parse_model_presets(source);
        assert_eq!(presets.len(), 3);
        assert_eq!(presets[0].values.get("face_eyebrow"), Some(&99.0));
        assert_eq!(presets[1].label, "眉 1 · 笑");
        assert_eq!(presets[1].values.get("face_eyebrow"), Some(&20.0));
        assert_eq!(presets[2].values.get("face_mouth"), Some(&30.0));
        let defaults = parse_model_defaults("#defval\nfade_z 1.0\nface_mouth 10\n#pattern\nface_mouth 30\n");
        assert_eq!(defaults.get("fade_z"), Some(&1.0));
        assert_eq!(defaults.get("face_mouth"), Some(&10.0));
    }

    fn plan(label: &str, part: &str, size: &str, group: &str) -> Plan {
        Plan {
            label: label.into(),
            part: part.into(),
            variant: String::new(),
            name: format!("{part}_{label}{size}"),
            group: group.into(),
            size: size.into(),
            layers: vec![format!("{group}_1.hg3")],
        }
    }

    /// 两种尺寸的立绘组、一组非立绘素材、一组 CG；没有封包（合成不了，但索引、筛选、信息都能算）。
    fn sample() -> CsGallery {
        let data = Gallery {
            plans: vec![
                plan("A", "p_1", "", "zq01"),
                plan("B", "p_1", "", "zq01"),
                plan("A", "p_1", "big", "zq01big"),
                plan("B", "p_1", "big", "zq01big"),
                plan("底图 1", "", "", "yy"),
                plan("差分", "", "", "mm7"),
            ],
            sprites: vec![
                Group {
                    section: "人物甲".into(),
                    name: "制服".into(),
                    other: false,
                    sizes: vec![String::new(), "big".into()],
                    variants: vec![(String::new(), String::new())],
                    plans: vec![0, 1, 2, 3],
                },
                Group {
                    section: "其他".into(),
                    name: "yy".into(),
                    other: true,
                    sizes: vec![String::new()],
                    variants: vec![(String::new(), String::new())],
                    plans: vec![4],
                },
            ],
            cg: vec![Group {
                section: String::new(),
                name: "g1".into(),
                other: false,
                sizes: vec![String::new()],
                variants: vec![(String::new(), String::new())],
                plans: vec![5],
            }],
            backgrounds: Vec::new(),
            missing: Vec::new(),
        };
        let composer = Composer {
            empty_images: Vec::new(),
            files: Vec::new(),
            index: HashMap::new(),
            names: Vec::new(),
            cache: Mutex::default(),
            meta_cache: Mutex::default(),
            root: PathBuf::new(),
            work: None,
        };
        CsGallery::new(
            Loaded {
                composer,
                data,
                paths: gallery::TablePaths::default(),
                models: Vec::new(),
                presets: HashMap::new(),
                defaults: HashMap::new(),
                selectors: Default::default(),
                stamp: String::new(),
            },
            PathBuf::from("W"),
        )
    }

    #[test]
    fn index_lists_other_assets_last() {
        let keys = |g: &CsGallery| g.index().into_iter().flat_map(|c| c.items.into_iter().map(|x| x.key)).collect::<Vec<_>>();
        assert_eq!(keys(&sample()), ["s0", "c0", "s1"]);
    }

    #[test]
    fn facets_narrow_variants() {
        let g = sample();
        let f = g.facets("s0");
        assert_eq!(f.len(), 1);
        let (key, _, choices) = &f[0];
        assert_eq!(key, FACET_SIZE);
        assert_eq!(choices.iter().map(|c| c.0.as_str()).collect::<Vec<_>>(), ["", "big"]);
        assert_eq!(choices[1].1, "big");
        // 只有一种尺寸、一个立绘文件的组没有筛选维度；不存在的条目也没有。
        assert!(g.facets("c0").is_empty() && g.facets("s1").is_empty() && g.facets("x9").is_empty());
        // 标签不再带尺寸；默认（不选）是第一个尺寸。
        assert_eq!(g.variants("s0"), [("0".to_owned(), "p_1 · A".to_owned()), ("1".to_owned(), "p_1 · B".to_owned())]);
        let pick = |v: &str| BTreeMap::from([(FACET_SIZE.to_owned(), v.to_owned())]);
        assert_eq!(g.variants_with("s0", &pick("big")).iter().map(|v| v.0.as_str()).collect::<Vec<_>>(), ["2", "3"]);
        // 选了这一组没有的：没有方案，不悄悄换成第一个。
        assert!(g.variants_with("s0", &pick("nope")).is_empty());
        assert!(g.variants_with("c0", &pick("big")).is_empty());
        assert_eq!(g.variants("c0"), [("5".to_owned(), "差分".to_owned())]);
    }

    #[test]
    fn info_lists_layers_even_without_archives() {
        let g = sample();
        let i = g.info("s0", "2").unwrap();
        assert_eq!(i.group, "人物甲 · 制服");
        assert!(i.kind.contains("zq01big") && i.kind.contains("big") && i.kind.contains("p_1"), "{}", i.kind);
        assert_eq!((i.frames, i.canvas), (1, (0, 0)));
        assert_eq!(i.layers.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(), ["zq01big_1.hg3"]);
        assert!(g.info("c0", "5").unwrap().kind.starts_with("CG"));
        assert!(g.info("s0", "99").is_none() && g.info("q", "0").is_none());
    }

    /// 两个方案同名：报错，不互相覆盖。
    #[test]
    fn export_name_collisions_are_errors() {
        let mut g = sample();
        g.loaded.data.plans[1].name = g.loaded.data.plans[0].name.to_uppercase();
        g.loaded.data.plans[1].layers = vec!["other.hg3".into()];
        let tmp = crate::samples::temp_dir("collide");
        let items = [("s0".to_owned(), "0".to_owned()), ("s0".to_owned(), "1".to_owned())];
        let e = g.export_with(&items, &tmp.0, &GalleryExport::default(), &vnab_core::Task::silent()).unwrap_err();
        assert!(format!("{e:#}").contains(".png"));
    }

    /// 4×3 画布中间一个半透明像素。
    fn dot() -> Frame {
        let mut f = Frame::new(4, 3);
        f.pixels[(4 + 1) * 4..(4 + 1) * 4 + 4].copy_from_slice(&[200, 0, 0, 128]);
        f
    }

    #[test]
    fn export_options() {
        // 不裁边：整张画布原样。
        let plain = finish(dot(), false, None).unwrap();
        assert_eq!((plain.width, plain.height), (4, 3));
        assert_eq!(plain, dot());
        // 裁边：只剩那个像素。
        let t = finish(dot(), true, None).unwrap();
        assert_eq!((t.width, t.height, t.pixels.clone()), (1, 1, vec![200, 0, 0, 128]));
        // 带背景：不裁边（即使 trim），背景拉伸到画布、结果不透明。
        let bg = vnab_core::browse::Frame { width: 2, height: 1, channels: 3, pixels: vec![0, 0, 100, 0, 0, 100], delay_ms: 0 };
        let b = finish(dot(), true, Some(&bg)).unwrap();
        assert_eq!((b.width, b.height), (4, 3));
        assert!(b.pixels.chunks(4).all(|p| p[3] == 255));
        assert_eq!(&b.pixels[0..4], &[0, 0, 100, 255]);
        let mid = &b.pixels[(4 + 1) * 4..(4 + 1) * 4 + 4];
        assert_eq!(mid, &[100, 0, 49, 255]);
        // 坏背景报错。
        let empty = vnab_core::browse::Frame { width: 0, height: 0, channels: 4, pixels: Vec::new(), delay_ms: 0 };
        assert!(finish(dot(), false, Some(&empty)).is_err());
        // 默认选项不裁边。
        let o = GalleryExport::default();
        assert!(!o.trim && o.background.is_none());
    }

    /// 样本游戏：建图库的时间和分组，缓存读回来与重建的一样。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_gallery() {
        for root in crate::samples::games() {
            let task = vnab_core::Task::silent();
            let table = crate::game::load_vpaths(&root).unwrap();
            let cp = crate::game::text_codepage(&root).unwrap();
            let composer = super::Composer::open(&root, &table, &task).unwrap();
            let (tables, _) = super::raw_tables(&root, cp, &task).unwrap();
            let data = crate::gallery::build(&composer.names, &tables);
            if let Ok(dir) = super::cache_dir() {
                let key = super::cache_key(&root, &table, None);
                let _ = std::fs::remove_file(dir.join(format!("{key}.bin")));
            }
            let first = super::load(&root, &task).unwrap();
            let again = super::load(&root, &task).unwrap();
            assert!(first.data == data && again.data == data && again.paths == first.paths);
            let g = super::CsGallery::new(again, root.join("workplace"));
            let index = g.index();
            eprintln!("{}: {} categories", root.display(), index.len());
            // 每类的第一项能合成出来。
            for items in index.iter().take(4).map(|c| &c.items) {
                let Some(key) = items.first().map(|i| &i.key) else { continue };
                if let Some((v, _)) = g.variants(key).first() {
                    let frames = g.render(key, v, &task).unwrap();
                    assert!(frames[0].width > 0);
                }
            }
        }
    }

    /// 样本游戏：有尺寸维度的组按尺寸筛选；信息的画布与合成结果一致、图层有归档；三种导出选项写到临时目录。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_gallery_facets_info_export() {
        let mut checked = 0;
        for root in crate::samples::games() {
            let task = vnab_core::Task::silent();
            let tmp = crate::samples::temp_dir("gallery-export");
            let g = super::CsGallery::new(super::load(&root, &task).unwrap(), tmp.0.clone());
            let items: Vec<String> = g.index().into_iter().flat_map(|c| c.items.into_iter().map(|x| x.key)).collect();
            // 尺寸：每个尺寸的方案互不相交，合起来正好是这一组的全部。
            let mut sized = 0;
            for key in &items {
                let Some(group) = g.group(key) else { continue };
                for (fk, _, choices) in g.facets(key) {
                    let mut all: Vec<String> = Vec::new();
                    for (v, _) in &choices {
                        let got = g.variants_with(key, &BTreeMap::from([(fk.clone(), v.clone())]));
                        assert!(!got.is_empty(), "{key} {fk}={v}");
                        all.extend(got.into_iter().map(|x| x.0));
                    }
                    if fk == FACET_SIZE && group.variants.len() <= 1 {
                        all.sort_by_key(|k| k.parse::<usize>().unwrap_or(usize::MAX));
                        let mut want: Vec<String> = group.plans.iter().map(usize::to_string).collect();
                        want.sort_by_key(|k| k.parse::<usize>().unwrap_or(usize::MAX));
                        assert_eq!(all, want, "{key}");
                        sized += 1;
                    }
                }
            }
            eprintln!("{}: {} 个条目，{sized} 个有尺寸维度", root.display(), items.len());
            // 全部方案的导出文件名：相同的是同一张图。
            let mut seen: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
            for key in &items {
                for (v, _) in g.variants(key) {
                    let p = g.plan(&v).unwrap();
                    let old = seen.insert(p.name.to_lowercase(), p.layers.clone());
                    assert!(old.is_none_or(|o| o == p.layers), "{}", p.name);
                }
            }
            // 前几个条目的第一个方案：信息、三种导出。
            for key in items.iter().take(3) {
                let Some((v, _)) = g.variants(key).into_iter().next() else { continue };
                let info = g.info(key, &v).unwrap();
                let frame = g.render(key, &v, &task).unwrap().remove(0);
                assert_eq!(info.canvas, (frame.width, frame.height), "{key}");
                assert!(!info.layers.is_empty() && info.layers.iter().all(|l| !l.source.is_empty() && l.size.0 > 0), "{key}");
                eprintln!("  {key} {}: {} · {:?} · {} 层", info.group, info.kind, info.canvas, info.layers.len());
                let bg = vnab_core::browse::Frame { width: 1, height: 1, channels: 4, pixels: vec![10, 20, 30, 255], delay_ms: 0 };
                let opts = [
                    ("plain", GalleryExport::default()),
                    ("trim", GalleryExport { trim: true, background: None }),
                    ("bg", GalleryExport { trim: true, background: Some(bg) }),
                ];
                let mut sizes = Vec::new();
                for (sub, o) in &opts {
                    let out = tmp.0.join(sub);
                    assert_eq!(g.export_with(&[(key.clone(), v.clone())], &out, o, &task).unwrap(), 1);
                    let file = std::fs::read_dir(&out).unwrap().flatten().next().unwrap().path();
                    let (px, w, h) = crate::hg::png_decode(&std::fs::read(file).unwrap()).unwrap();
                    if *sub == "bg" {
                        assert!(px.chunks(4).all(|p| p[3] == 255));
                    }
                    sizes.push((w, h));
                }
                assert_eq!(sizes[0], (frame.width, frame.height));
                assert_eq!(sizes[2], sizes[0], "带背景不裁边");
                assert!(sizes[1].0 <= sizes[0].0 && sizes[1].1 <= sizes[0].1);
                for (sub, _) in &opts {
                    let _ = std::fs::remove_dir_all(tmp.0.join(sub));
                }
                checked += 1;
            }
        }
        assert!(checked > 0);
    }

    /// 逐层取图，叠在透明画布上，与 render 的结果相同；每层都是画布大小，越界下标给 None。返回层数。
    fn check_layers(g: &CsGallery, item: &str, variant: &str) -> usize {
        let task = vnab_core::Task::silent();
        let info = g.info(item, variant).unwrap();
        let whole = g.render(item, variant, &task).unwrap().remove(0);
        let mut stacked = Frame::new(whole.width, whole.height);
        for i in 0..info.layers.len() {
            let l = g.layer_image(item, variant, i).unwrap().unwrap();
            assert_eq!((l.width, l.height, l.channels), (whole.width, whole.height, 4), "{item}/{variant} 第 {i} 层");
            stacked.blend(&l.pixels, l.width, l.height, 0, 0);
        }
        assert!(stacked.pixels == whole.pixels, "{item}/{variant}：各层叠起来与合成结果不同");
        assert!(g.layer_image(item, variant, info.layers.len()).unwrap().is_none());
        info.layers.len()
    }

    /// 两层：底图 4×3 不透明，表情 6×2 有一个半透明像素；画布取最大（6×3），底层画在整张画布上。
    #[test]
    fn layer_images_stack_to_render() {
        let mut g = sample();
        let mut base = Frame::new(4, 3);
        for p in base.pixels.chunks_mut(4) {
            p.copy_from_slice(&[10, 20, 30, 255]);
        }
        let mut face = Frame::new(6, 2);
        face.pixels[4..8].copy_from_slice(&[200, 0, 0, 128]);
        face.pixels[20..24].copy_from_slice(&[0, 200, 0, 255]);
        {
            let mut cache = g.loaded.composer.cache.lock().unwrap();
            cache.insert("base.hg3".into(), Arc::new(base));
            cache.insert("face.hg3".into(), Arc::new(face));
        }
        g.loaded.data.plans[0].layers = vec!["base.hg3".into(), "face.hg3".into()];
        assert_eq!(check_layers(&g, "s0", "0"), 2);
        let bottom = g.layer_image("s0", "0", 0).unwrap().unwrap();
        assert_eq!((bottom.width, bottom.height), (6, 3));
        assert_eq!(&bottom.pixels[0..4], &[10, 20, 30, 255]);
        assert_eq!(bottom.pixels[4 * 4 + 3], 0, "底图以外透明");
        // 缺图层（没有封包）时报错，与 render 一样。
        assert!(g.layer_image("s0", "1", 0).is_err() && g.layer_image("s0", "99", 0).is_err());
    }

    /// 样本游戏：每个游戏的第一组立绘、第一组 CG 的第一个方案，逐层取图叠起来与合成结果相同。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_layer_images() {
        let mut checked = 0;
        for root in crate::samples::games() {
            let task = vnab_core::Task::silent();
            let table = crate::game::load_vpaths(&root).unwrap();
            let cp = crate::game::text_codepage(&root).unwrap();
            let composer = super::Composer::open(&root, &table, &task).unwrap();
            let (tables, paths) = super::raw_tables(&root, cp, &task).unwrap();
            let data = crate::gallery::build(&composer.names, &tables);
            let tmp = crate::samples::temp_dir("layers");
            let g = super::CsGallery::new(
                Loaded {
                    composer,
                    data,
                    paths,
                    models: Vec::new(),
                    presets: HashMap::new(),
                    defaults: HashMap::new(),
                    selectors: Default::default(),
                    stamp: String::new(),
                },
                tmp.0.clone(),
            );
            let index = g.index();
            let mut picked = Vec::new();
            for cg in [false, true] {
                let item = index.iter().find(|c| (c.shelf == Shelf::Cg) == cg).and_then(|c| c.items.first()).map(|i| i.key.clone());
                if let Some(item) = item
                    && let Some((v, _)) = g.variants(&item).into_iter().next()
                {
                    picked.push(format!("{item}/{v} {} 层", check_layers(&g, &item, &v)));
                    checked += 1;
                }
            }
            eprintln!("{}: {}", root.display(), picked.join("，"));
        }
        assert!(checked > 0);
    }
}
