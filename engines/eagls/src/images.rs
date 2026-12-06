//! 游戏里的全部图（图片封包的成员和散文件，按引擎找图的顺序）与图库的建立、合成。
//! `pic gallery`、浏览器的虚拟文件夹和图库数据（[`crate::viewer`]）共用。图库只供浏览（见 [`crate::gallery`]）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_core::cache::{self, Stamp};

use crate::classes::Class;
use crate::gallery::{self, Gallery, ImageInfo, Picture};
use crate::game::{Game, ext_of};
use crate::ini::Category;
use crate::pak::Archive;
use crate::screen::Assets;
use crate::text::{self, Codepage};
use crate::{fsx, gr, png};

/// 图片成员的底层格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PicFormat {
    Gr,
    RawBmp,
    Png,
}

/// 一张图从哪读及其格式。引擎找图的顺序（逆向笔记 §1.2 B1）：图片目录里的散文件 `名.bmp`、`名.png`、`名.gr`，
/// 再查图片封包里的 `名.bmp`、`名.png`、`名.gr`；先找到哪个用哪个。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Source {
    File(PathBuf, PicFormat),
    Member(usize, PicFormat),
}

/// 按引擎的顺序排的优先级（小的先）：散 bmp、散 png、散 gr、封包里的 bmp、封包里的 png、封包里的 gr。
fn rank(loose: bool, fmt: PicFormat) -> u8 {
    match (loose, fmt) {
        (true, PicFormat::RawBmp) => 0,
        (true, PicFormat::Png) => 1,
        (true, PicFormat::Gr) => 2,
        (false, PicFormat::RawBmp) => 3,
        (false, PicFormat::Png) => 4,
        (false, PicFormat::Gr) => 5,
    }
}

/// 有限容量 LRU 已解码像素缓存（立绘切表情复用底图，避免反复解密解压同一张 GR）。
#[derive(Default)]
struct PixelCache {
    entries: HashMap<String, (Arc<gr::Pixels>, u64)>,
    tick: u64,
}

impl PixelCache {
    const CAP: usize = 128;

    fn get(&mut self, key: &str) -> Option<Arc<gr::Pixels>> {
        let (px, stamp) = self.entries.get_mut(key)?;
        self.tick = self.tick.wrapping_add(1);
        *stamp = self.tick;
        Some(px.clone())
    }

    fn insert(&mut self, key: String, px: Arc<gr::Pixels>) {
        if !self.entries.contains_key(&key)
            && self.entries.len() >= Self::CAP
            && let Some(oldest) = self.entries.iter().min_by_key(|(_, (_, s))| *s).map(|(k, _)| k.clone())
        {
            self.entries.remove(&oldest);
        }
        self.tick = self.tick.wrapping_add(1);
        self.entries.insert(key, (px, self.tick));
    }
}

/// 游戏里的全部图：名字（小写、不带扩展名）→ 从哪读。
pub struct Images {
    arc: Option<Archive>,
    at: HashMap<String, (u8, Source)>,
    key: Vec<u8>,
    /// 工作目录：封包里的图 `pic\new` 里有汉化后的就用它（[`vnab_core::workplace::localized`]）；None = 只用原图。
    work: Option<PathBuf>,
    info: Mutex<HashMap<String, Option<ImageInfo>>>,
    sizes: Mutex<HashMap<String, Option<(u32, u32)>>>,
    decoded_cache: Mutex<PixelCache>,
}

/// 沙箱装载图片时问的：脚本里写的名字（可能带扩展名、大小写不一）→ 规范的名字和宽高。
impl Assets for Images {
    fn image(&self, name: &str) -> Option<(String, u32, u32)> {
        let key = image_key(name);
        let key = if self.at.contains_key(&key) { key } else { name.to_lowercase() };
        let (w, h) = self.size(&key)?;
        Some((key, w, h))
    }
}

/// 图的字节 → BMP 文件的字节：原始 BMP 原样，GR 解密解压。
pub fn image_bmp(bytes: &[u8], raw_bmp: bool, key: &[u8]) -> Result<Vec<u8>> {
    if raw_bmp { Ok(bytes.to_vec()) } else { gr::decode(bytes, key) }
}

/// 图的字节 → 像素（BMP / GR）。
pub fn image_pixels(bytes: &[u8], raw_bmp: bool, key: &[u8]) -> Result<gr::Pixels> {
    gr::bmp_pixels(&image_bmp(bytes, raw_bmp, key)?)
}

/// 任意 EAGLS 图片格式（GR / BMP / PNG）→ 像素。
pub fn format_pixels(bytes: &[u8], fmt: PicFormat, key: &[u8]) -> Result<gr::Pixels> {
    match fmt {
        PicFormat::Gr => image_pixels(bytes, false, key),
        PicFormat::RawBmp => image_pixels(bytes, true, key),
        PicFormat::Png => {
            let (rgba, width, height) = png::decode(bytes)?;
            Ok(gr::Pixels { width, height, rgba, bits: 32 })
        }
    }
}

fn png_size(bytes: &[u8]) -> Result<(u32, u32)> {
    ensure!(bytes.len() >= 24 && bytes.starts_with(b"\x89PNG\r\n\x1a\n"), "{}", tr!("不是合法的 PNG 图片", "not a valid PNG image"));
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    ensure!(w > 0 && h > 0, "{}", tr!("PNG 尺寸无效", "invalid PNG dimensions"));
    Ok((w, h))
}

/// 成员名去掉扩展名、转小写。
fn image_key(name: &str) -> String {
    let lower = name.to_lowercase();
    lower.rsplit_once('.').map_or(lower.clone(), |(s, _)| s.to_owned())
}

impl Images {
    /// 测试用：只有散文件（未加密的 BMP）的图表，名字 → 路径。
    #[cfg(test)]
    pub(crate) fn from_files(files: Vec<(String, PathBuf)>) -> Self {
        let at = files.into_iter().map(|(k, p)| (k, (0, Source::File(p, PicFormat::RawBmp)))).collect();
        Self {
            arc: None,
            at,
            key: Vec::new(),
            work: None,
            info: Mutex::new(HashMap::new()),
            sizes: Mutex::new(HashMap::new()),
            decoded_cache: Mutex::default(),
        }
    }

    fn arc(&self) -> Result<&Archive> {
        self.arc.as_ref().context(tr!("没有图片封包", "no image archive"))
    }

    /// 全部图名，按名字排好。
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.at.keys().cloned().collect();
        v.sort();
        v
    }

    /// 原始字节和格式。封包里的图在 `pic\new` 里有汉化后的（同样的格式）时是它。
    fn raw(&self, name: &str) -> Result<(std::borrow::Cow<'_, [u8]>, PicFormat)> {
        let (_, source) = self.at.get(name).with_context(|| trf!("没有图 {name}", "no image named {name}"))?;
        Ok(match source {
            Source::Member(i, fmt) => {
                let arc = self.arc()?;
                let member = arc.index.entries.get(*i).map(|e| e.name.as_str()).unwrap_or_default();
                let new = match &self.work {
                    Some(w) => vnab_core::workplace::localized(w, &crate::game::stem(&arc.idx_path), member)?,
                    None => None,
                };
                match new {
                    Some(b) => (std::borrow::Cow::Owned(b), *fmt),
                    None => (std::borrow::Cow::Borrowed(arc.read(*i)?), *fmt),
                }
            }
            Source::File(path, fmt) => (std::borrow::Cow::Owned(fsx::read(path)?), *fmt),
        })
    }

    /// 解码一张图（命中有限容量 LRU 缓存时直接返回共享 `Arc`）。
    fn decoded(&self, name: &str) -> Result<Arc<gr::Pixels>> {
        if let Some(px) = self.decoded_cache.lock().unwrap_or_else(PoisonError::into_inner).get(name) {
            return Ok(px);
        }
        let (bytes, fmt) = self.raw(name)?;
        let px = Arc::new(format_pixels(&bytes, fmt, &self.key).with_context(|| name.to_owned())?);
        self.decoded_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned(), px.clone());
        Ok(px)
    }

    /// 解码一张图。
    pub fn pixels(&self, name: &str) -> Result<gr::Pixels> {
        Ok((*self.decoded(name)?).clone())
    }

    /// 图在哪：`封包名/成员名`，或散文件的路径。
    pub fn location(&self, name: &str) -> Option<String> {
        Some(match &self.at.get(name)?.1 {
            Source::Member(i, _) => {
                let arc = self.arc.as_ref()?;
                format!("{}/{}", arc.name(), arc.index.entries.get(*i)?.name)
            }
            Source::File(path, _) => path.display().to_string(),
        })
    }

    /// 一张图的出处：（命名空间 = 封包名去扩展名 / 散文件所在目录名，原来的文件名，是不是散文件）。
    pub fn origin(&self, name: &str) -> Option<(String, String, bool)> {
        let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        Some(match &self.at.get(name)?.1 {
            Source::Member(i, _) => {
                let arc = self.arc.as_ref()?;
                (stem(&arc.idx_path), arc.index.entries.get(*i)?.name.clone(), false)
            }
            Source::File(path, _) => {
                let dir = path.parent().and_then(|d| d.file_name()).map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                (dir, path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), true)
            }
        })
    }

    /// 一张图的原始字节（封包成员或散文件）。
    pub fn bytes(&self, name: &str) -> Result<std::borrow::Cow<'_, [u8]>> {
        Ok(self.raw(name)?.0)
    }

    /// 宽高：只读文件头（记住）。读不出来报错。
    pub fn size_of(&self, name: &str) -> Result<(u32, u32)> {
        let (b, fmt) = self.raw(name)?;
        match fmt {
            PicFormat::RawBmp => gr::bmp_size(&b),
            PicFormat::Gr => gr::size(&b, &self.key),
            PicFormat::Png => png_size(&b),
        }
    }

    /// 宽高（浏览、沙箱用；读不出来的是 None，记住）。
    pub fn size(&self, name: &str) -> Option<(u32, u32)> {
        if let Some(v) = self.sizes.lock().unwrap_or_else(PoisonError::into_inner).get(name) {
            return *v;
        }
        let v = self.size_of(name).ok();
        self.sizes.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned(), v);
        v
    }

    /// 大小和透明情况（解码一次，记住；只供浏览的分组用）。
    pub fn info(&self, name: &str) -> Option<ImageInfo> {
        if let Some(v) = self.info.lock().unwrap_or_else(PoisonError::into_inner).get(name) {
            return *v;
        }
        let v = self.decoded(name).ok().map(|p| {
            let clear = p.rgba.as_chunks::<4>().0.iter().filter(|c| c[3] == 0).count();
            ImageInfo { width: p.width, height: p.height, clear: clear as f32 / (p.width * p.height).max(1) as f32 }
        });
        self.info.lock().unwrap_or_else(PoisonError::into_inner).insert(name.to_owned(), v);
        v
    }

    /// 把一张图的各层叠起来：RGBA、宽、高。
    pub fn render(&self, pic: &Picture) -> Result<(Vec<u8>, u32, u32)> {
        let layers = self.layers_of(pic)?;
        if let [(p, 0, 0)] = layers.as_slice()
            && pic.canvas.is_none_or(|c| c == (p.width, p.height))
        {
            return Ok((p.rgba.clone(), p.width, p.height));
        }
        let (w, h) = canvas_of(pic, &layers);
        Ok((stack(&layers, w, h, pic.keyed), w, h))
    }

    /// 一张图的一层（`index` 是 `pic.layers` 的下标，自下而上），按引擎画第一层的办法画在与 [`Self::render`] 相同的画布上：
    /// RGBA、宽、高。下标越界时 None。只解码目标层，其余层仅读文件头算画布大小。
    pub fn render_layer(&self, pic: &Picture, index: usize) -> Result<Option<(Vec<u8>, u32, u32)>> {
        let Some(target) = pic.layers.get(index) else {
            return Ok(None);
        };
        let px = self.decoded(&target.image)?;
        let (w, h) = match pic.canvas {
            Some(c) => c,
            None => {
                let mut mw = (target.x.max(0) as u32).saturating_add(px.width);
                let mut mh = (target.y.max(0) as u32).saturating_add(px.height);
                for (i, l) in pic.layers.iter().enumerate() {
                    if i == index {
                        continue;
                    }
                    let (lw, lh) = self.size_of(&l.image)?;
                    mw = mw.max((l.x.max(0) as u32).saturating_add(lw));
                    mh = mh.max((l.y.max(0) as u32).saturating_add(lh));
                }
                (mw.max(1), mh.max(1))
            }
        };
        let one = (px, target.x, target.y);
        Ok(Some((stack(std::slice::from_ref(&one), w, h, pic.keyed), w, h)))
    }

    /// 各层的像素和位置，自下而上。
    fn layers_of(&self, pic: &Picture) -> Result<Vec<(Arc<gr::Pixels>, i32, i32)>> {
        pic.layers.iter().map(|l| Ok((self.decoded(&l.image)?, l.x, l.y))).collect()
    }
}

/// 画布：显示命令里写的大小；没有就取能装下全部层的大小。
fn canvas_of(pic: &Picture, layers: &[(Arc<gr::Pixels>, i32, i32)]) -> (u32, u32) {
    pic.canvas.unwrap_or_else(|| {
        let w = layers.iter().map(|(p, x, _)| (*x).max(0) as u32 + p.width).max().unwrap_or(1);
        let h = layers.iter().map(|(p, _, y)| (*y).max(0) as u32 + p.height).max().unwrap_or(1);
        (w, h)
    })
}

/// 和引擎的合成一样：第一层整块拷进去（连透明度），之后的按自己的透明度盖上去，透明度累加、封顶 255。
/// `keyed`（状态 2 的层）：不看透明度，颜色的每个字节不是 0 才盖上去。
fn stack(layers: &[(Arc<gr::Pixels>, i32, i32)], w: u32, h: u32, keyed: bool) -> Vec<u8> {
    let mut out = vec![0u8; w as usize * h as usize * 4];
    let (wi, hi) = (w as i32, h as i32);
    for (k, (p, ox, oy)) in layers.iter().enumerate() {
        let (pw, ph) = (p.width as i32, p.height as i32);
        let y0 = 0.max(-*oy);
        let y1 = ph.min(hi - *oy);
        let x0 = 0.max(-*ox);
        let x1 = pw.min(wi - *ox);
        if y0 >= y1 || x0 >= x1 {
            continue;
        }
        let span = (x1 - x0) as usize;
        for sy in y0..y1 {
            let dy = (sy + *oy) as usize;
            let src_row = &p.rgba[(sy as usize * p.width as usize + x0 as usize) * 4..][..span * 4];
            let dst_row = &mut out[(dy * w as usize + (x0 + *ox) as usize) * 4..][..span * 4];
            if !keyed && k == 0 {
                dst_row.copy_from_slice(src_row);
                continue;
            }
            for (d, s) in dst_row.as_chunks_mut::<4>().0.iter_mut().zip(src_row.as_chunks::<4>().0) {
                if keyed {
                    for c in 0..3 {
                        if k == 0 || s[c] != 0 {
                            d[c] = s[c];
                        }
                    }
                } else {
                    let sa = u32::from(s[3]);
                    if sa == 255 {
                        d[..3].copy_from_slice(&s[..3]);
                        d[3] = 255;
                    } else if sa > 0 {
                        let inv = 255 - sa;
                        for c in 0..3 {
                            d[c] = ((u32::from(s[c]) * sa + u32::from(d[c]) * inv) / 255) as u8;
                        }
                        d[3] = (u32::from(d[3]) + sa).min(255) as u8;
                    }
                }
            }
        }
    }
    // 状态 2 的层上屏时全是 0 的地方不画：这里当作透明（某几个颜色字节是 0 的点，引擎那里会透出底下那一个字节，这里不分）。
    if keyed {
        for p in out.as_chunks_mut::<4>().0 {
            p[3] = if p[..3] == [0, 0, 0] { 0 } else { 255 };
        }
    }
    out
}

/// 图片目录（`EAGLS.INI` 的 `HD_CGFolderName`）里的散图和图片封包，按引擎找图的顺序。读不了报错。
/// `localized`：封包里的图在 `pic\new` 里有汉化后的就用它（查看器、图库；移植包用原图）。
pub fn images(game: &Game, localized: bool) -> Result<Images> {
    let mut at: HashMap<String, (u8, Source)> = HashMap::new();
    let mut put = |key: String, r: u8, source: Source| match at.get(&key) {
        Some((old, _)) if *old <= r => {}
        _ => {
            at.insert(key, (r, source));
        }
    };
    let arc = match game.archive_of(Category::Cg) {
        Some(p) => Some(game.open_archive(&p)?),
        None => None,
    };
    if let Some(arc) = &arc {
        for (i, e) in arc.index.entries.iter().enumerate() {
            match Class::of(Some(Category::Cg), &e.name) {
                Class::Gr => put(image_key(&e.name), rank(false, PicFormat::Gr), Source::Member(i, PicFormat::Gr)),
                Class::RawBmp => put(image_key(&e.name), rank(false, PicFormat::RawBmp), Source::Member(i, PicFormat::RawBmp)),
                Class::Png => put(image_key(&e.name), rank(false, PicFormat::Png), Source::Member(i, PicFormat::Png)),
                _ => {}
            }
        }
    }
    if let Some(dir) = game.loose_dir(Category::Cg).filter(|d| d.is_dir()) {
        for e in std::fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
            let p = e.with_context(|| dir.display().to_string())?.path();
            let name = crate::game::file_name(&p);
            match ext_of(&name).as_str() {
                "bmp" if p.is_file() => put(image_key(&name), rank(true, PicFormat::RawBmp), Source::File(p, PicFormat::RawBmp)),
                "png" if p.is_file() => put(image_key(&name), rank(true, PicFormat::Png), Source::File(p, PicFormat::Png)),
                "gr" if p.is_file() => put(image_key(&name), rank(true, PicFormat::Gr), Source::File(p, PicFormat::Gr)),
                _ => {}
            }
        }
    }
    let work = localized.then(|| game.work.clone());
    Ok(Images {
        arc,
        at,
        key: game.keys.data.clone(),
        work,
        info: Mutex::new(HashMap::new()),
        sizes: Mutex::new(HashMap::new()),
        decoded_cache: Mutex::default(),
    })
}

/// 读游戏的全部脚本（按 `cp` 解码）和图名，建图库（只供浏览）。读不了的脚本记进 `task`（图库照样建，命令最后报失败）。
pub fn load(game: &Game, cp: Codepage, task: &Task) -> Result<(Gallery, Images)> {
    task.check()?;
    let images = images(game, true)?;
    // 建好的图库存进 vnab_core::cache（engine/eagls/gallery）：游戏的文件、这个程序本身、界面语言、读取编码都没变时直接用。
    let cache_key = gallery_cache_key(game, cp)?;
    if let Some(ref key) = cache_key
        && let Some(bytes) = cache::read_bytes(GALLERY_CACHE_NS, key, GALLERY_CACHE_MAGIC)
        && let Some(g) = Gallery::from_bytes(&bytes)
    {
        return Ok((g, images));
    }
    let scripts: Vec<(String, String)> = crate::port::scripts(game, task)?.into_iter().map(|s| (s.member.clone(), text::decode(&s.script.body, cp))).collect();
    task.check()?;
    task.stage(tr!("运行脚本、整理分类", "Running the scripts and sorting"), 0);
    let gallery = gallery::build_with(&scripts, &images.names(), &images, game.ini.screen()?, cp, &|name| images.info(name));
    if let Some(ref key) = cache_key {
        let _ = cache::write_bytes_for(GALLERY_CACHE_NS, key, GALLERY_CACHE_MAGIC, &gallery.to_bytes(), &game.root);
    }
    Ok((gallery, images))
}

const GALLERY_CACHE_NS: cache::Scope<'static> = cache::Scope::engine("eagls", cache::kind::GALLERY);
const GALLERY_CACHE_MAGIC: &[u8; 16] = b"VNAB_EAGLS_GAL6\0";

/// 图库缓存的键：由游戏目录、各封包和散文件（路径、大小、修改时间）、EAGLS.INI、当前模块指纹、
/// 界面语言、读取编码算出来。哪一个的修改时间取不到就不用缓存（None）；目录读不了报错。
fn gallery_cache_key(game: &Game, cp: Codepage) -> Result<Option<String>> {
    let mut stamp = Stamp::for_scope(GALLERY_CACHE_NS, 4);
    if !stamp.module() {
        return Ok(None);
    }
    stamp.path(&game.root).bool(crate::i18n::zh()).str(cp.name()).bytes(&game.keys.data);
    let mut files = vec![game.root.join(crate::ini::FILE)];
    for (_, idx, dir) in &game.categories {
        files.push(idx.clone());
        files.push(idx.with_extension("pak"));
        if dir.is_dir() {
            for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
                files.push(e.with_context(|| dir.display().to_string())?.path());
            }
        }
    }
    files.sort();
    for f in files.iter().filter(|f| f.exists()) {
        if !stamp.file(f) {
            return Ok(None);
        }
    }
    Ok(Some(stamp.finish_hex()))
}

/// 标题 → 能当文件名 / 目录名用的写法（不能用的字符换成 `_`，去掉首尾空格和结尾的点）。
pub fn file_name(title: &str) -> String {
    title.replace(['\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_").trim().trim_end_matches('.').to_owned()
}
