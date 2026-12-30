//! 立绘 / CG 查看器的数据部分（界面由 vnab 的 GUI 画）。怎么分组只供浏览：
//!
//! * CG 鉴赏：框架的 `es.CGMODE.*` 定义，一格一项，里面是这一格的各张差分（找不到的也列出来，打开时报错）；
//! * 立绘 / 事件 CG / 背景：框架目录表（`ES.FOLDER.DEFINE`）里那几个目录下的图，一级是子目录，二级是最里层的目录，变体是里面的图；
//! * 其他图（界面零件等，设置里打开才列）：按所在目录。没有目录表的游戏全部按目录列。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::browse::{Frame, MovieSource};
use vnab_core::encoding::Codepage;
use vnab_core::engine::{Gallery, GalleryExport, GalleryGroup, GalleryInfo, GalleryItem, GalleryLayer, GalleryMedia, Shelf};

use vnab_core::workplace;
use vnab_kit::frame::{over_background, trimmed};

use crate::assets::{self, Assets, Media, Source};
use crate::eris::{BG, EV, STAND};
use crate::game::Game;
use crate::{fsx, images};

/// 一张图。
#[derive(Debug, Clone)]
struct Picture {
    name: String,
    /// 虚拟路径。
    path: String,
    /// 找不到的是 None。
    source: Option<Source>,
    nested: Option<NestedPicture>,
}

#[derive(Debug, Clone)]
struct NestedPicture {
    filename: String,
    data: Arc<[u8]>,
}

impl Picture {
    fn found(&self) -> Result<&Source> {
        self.source.as_ref().with_context(|| trf!("游戏里没有 {}", "the game has no {}", self.path))
    }
}

/// 二级分组。
#[derive(Debug, Clone)]
struct Item {
    title: String,
    pictures: Vec<Picture>,
}

/// 一级分组的种类（枚举保存，避免按已翻译字符串判断导致切换语言后失效）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    CgGallery,
    Sprite,
    Cg,
    Background,
    Other,
}

impl Kind {
    fn title(self) -> &'static str {
        match self {
            Kind::CgGallery => tr!("CG 鉴赏", "CG gallery"),
            Kind::Sprite => tr!("立绘", "Sprites"),
            Kind::Cg => "CG",
            Kind::Background => tr!("背景", "Backgrounds"),
            Kind::Other => tr!("其他", "Other"),
        }
    }
}

/// 一级分组。
#[derive(Debug, Clone)]
struct Group {
    kind: Kind,
    title: String,
    items: Vec<Item>,
    /// 查看器的哪一页：ERIS 框架的立绘目录 → 立绘，CG 鉴赏和 CG 目录 → CG，背景和其余的图 → 其他。
    shelf: Shelf,
}

pub struct Viewer {
    assets: Arc<Assets>,
    groups: Vec<Group>,
    work: PathBuf,
}

fn is_image(path: &str) -> bool {
    let ext = crate::game::ext_of(path);
    crate::browse::tree::IMAGE_EXTS.contains(&ext.as_str()) || crate::browse::tree::VIDEO_EXTS.contains(&ext.as_str())
}

fn is_video(path: &str) -> bool {
    let ext = crate::game::ext_of(path);
    ext != "ymv" && crate::browse::tree::VIDEO_EXTS.contains(&ext.as_str())
}

/// 只去掉最后文件名段的扩展名。
fn strip_file_ext(path: &str) -> String {
    match path.rsplit_once(['\\', '/']) {
        Some((dir, file)) => match file.rsplit_once('.').filter(|(s, _)| !s.is_empty()) {
            Some((s, _)) => format!("{dir}\\{s}"),
            None => path.to_owned(),
        },
        None => path.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map_or(path, |(s, _)| s).to_owned(),
    }
}

/// 导出用的单个路径段消毒：把 Windows 非法字符、路径分隔符、控制字符、段尾点/空格和保留设备名做百分比转义，
/// 防止报错或越界写到输出目录之外。
fn safe_part(raw: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(raw.len());
    for c in raw.chars() {
        let bad = c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '%');
        if bad {
            for b in c.encode_utf8(&mut [0; 4]).as_bytes() {
                let _ = write!(out, "%{b:02X}");
            }
        } else {
            out.push(c);
        }
    }
    let trimmed = out.trim_end_matches(['.', ' ']);
    if trimmed.len() < out.len() {
        let tail = out[trimmed.len()..].to_owned();
        out.truncate(trimmed.len());
        for b in tail.as_bytes() {
            let _ = write!(out, "%{b:02X}");
        }
    }
    if out.is_empty() {
        return "_".to_owned();
    }
    if vnab_core::fsx::check_path_part(&out).is_err() {
        let first = out.as_bytes()[0];
        let rest = out[1..].to_owned();
        out = format!("%{first:02X}{rest}");
    }
    out
}

fn file_sig(p: &Path) -> Option<(u64, u128)> {
    let m = std::fs::metadata(p).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    Some((m.len(), t))
}

/// 目录下的图 → 一级（上层目录）、二级（最里层目录；直接位于根目录下的单文件各自成项，不按文件名前缀猜测分组）。
fn folders(kind: Kind, shelf: Shelf, root: &str, pictures: &[Picture]) -> Vec<Group> {
    let mut tree: BTreeMap<String, BTreeMap<String, Vec<Picture>>> = BTreeMap::new();
    for p in pictures {
        let rel = p.path.strip_prefix(root).unwrap_or(&p.path).trim_start_matches('\\');
        let dir = rel.rsplit_once('\\').map_or("", |(d, _)| d);
        let (outer, inner) = dir.rsplit_once('\\').unwrap_or(("", dir));
        tree.entry(outer.to_owned()).or_default().entry(inner.to_owned()).or_default().push(p.clone());
    }
    let mut out = Vec::new();
    for (outer, inners) in tree {
        let mut items = Vec::new();
        for (inner, list) in inners {
            if inner.is_empty() {
                for p in list {
                    items.push(Item { title: p.name.clone(), pictures: vec![p] });
                }
            } else {
                items.push(Item { title: inner, pictures: list });
            }
        }
        out.push(Group { kind, title: outer, items, shelf });
    }
    out
}

/// EUPHORIA HD uses cg\stand\<number>_<person>\st_<person><form>_<variant>.png.
/// Keep the whole form token (including 'x'), and never infer semantic names from suffixes.
fn sprite_form(person: &str, file: &str) -> Option<String> {
    let (number, code) = person.split_once('_')?;
    if number.len() != 2 || !number.bytes().all(|b| b.is_ascii_digit()) || code.is_empty() {
        return None;
    }
    let stem = strip_file_ext(file);
    let (form, variant) = stem.strip_prefix("st_")?.split_once('_')?;
    let suffix = form.strip_prefix(code)?;
    let digits = suffix.strip_suffix('x').unwrap_or(suffix);
    (digits.len() == 2 && digits.bytes().all(|b| b.is_ascii_digit()) && !variant.is_empty()).then(|| form.to_owned())
}

fn euphoria_sprites(root: &str, pictures: &[Picture]) -> Vec<Group> {
    let mut people: BTreeMap<&str, BTreeMap<String, Vec<Picture>>> = BTreeMap::new();
    let mut unclassified = Vec::new();
    for p in pictures {
        let form = p.path.strip_prefix(root).and_then(|s| s.split_once('\\')).and_then(|(person, file)| {
            (!file.contains('\\')).then_some(())?;
            Some((person, sprite_form(person, file)?))
        });
        if let Some((person, form)) = form {
            people.entry(person).or_default().entry(form).or_default().push(p.clone());
        } else {
            unclassified.push(p.clone());
        }
    }
    let mut groups: Vec<_> = people
        .into_iter()
        .map(|(person, forms)| Group {
            kind: Kind::Sprite,
            title: person.to_owned(),
            shelf: Shelf::Sprite,
            items: forms.into_iter().map(|(title, pictures)| Item { title, pictures }).collect(),
        })
        .collect();
    groups.extend(folders(Kind::Sprite, Shelf::Sprite, root, &unclassified));
    groups
}

impl Viewer {
    /// `read`：读取编码（None = 试出来的）。框架的分类之外的图（界面零件等）都在最后的“其他”里。
    pub fn load(game: &Game, read: Option<Codepage>) -> Result<Self> {
        Self::load_with(game, read, &crate::game::KeyOverride::Default)
    }

    /// 同 [`Self::load`]，支持传入脚本密钥覆盖（供 GUI 设置）。
    pub fn load_with(game: &Game, read: Option<Codepage>, key_ov: &crate::game::KeyOverride) -> Result<Self> {
        Self::load_with_task(game, read, key_ov, &Task::silent())
    }

    /// 同 [`Self::load_with`]，仅收集 ERIS 框架定义（不运行跨过程 [`crate::flow::Flow`] 分析），并支持响应 [`Task`] 取消请求。
    pub fn load_with_task(game: &Game, read: Option<Codepage>, key_ov: &crate::game::KeyOverride, task: &Task) -> Result<Self> {
        task.check()?;
        let assets = game.assets.clone();
        let mut all: Vec<Picture> = Vec::new();
        // 生效的封包成员，和框架的目录里的散文件（谁优先照引擎）；图库只需要 ERIS 的目录和 CG 鉴赏定义。
        let media_only = assets.archive_only() || assets.config_version == crate::version::Version::MEDIA_ONLY;
        let euphoria_hd = media_only && assets.config.title.split_ascii_whitespace().next().is_some_and(|title| title.eq_ignore_ascii_case("euphoria"));
        let euphoria_stands = euphoria_hd
            || (assets.archive_only()
                && assets.map.contains_key("cg\\stand\\01_nem\\st_nem01_1001b.png")
                && assets.map.contains_key("cg\\stand\\02_kan\\st_kan02_1011ct.png"));
        let e = if media_only {
            let mut folders = BTreeMap::new();
            // Euphoria HD stores PNG assets in these distinct directories.
            // Do not infer layer combinations or CG unlock slots.
            if euphoria_hd || assets.archive_only() {
                folders.extend([(STAND, "cg\\stand\\".into()), (EV, "cg\\ev\\".into()), (BG, "cg\\bg\\".into())]);
            }
            Arc::new(crate::eris::Eris { folders, ..Default::default() })
        } else {
            game.eris_with_task(read, key_ov, task)?
        };
        task.check()?;
        let mut loose_set: HashSet<String> = HashSet::new();
        let mut scanned_roots: Vec<String> = Vec::new();
        for dir in e.folders.values() {
            if let Some(norm) = assets::normalize(dir) {
                scanned_roots.push(format!("{norm}\\"));
            }
            for name in assets.loose_names(dir)? {
                if is_image(&name) {
                    loose_set.insert(name);
                }
            }
        }
        let mut paths: BTreeSet<String> = assets.map.keys().filter(|p| is_image(p)).cloned().collect();
        paths.extend(loose_set.iter().cloned());
        let mut stems: HashMap<String, usize> = HashMap::with_capacity(paths.len());
        let path_stems: Vec<(String, String)> = paths
            .into_iter()
            .map(|p| {
                let st = strip_file_ext(&p);
                *stems.entry(st.clone()).or_default() += 1;
                (p, st)
            })
            .collect();
        // `loose_first` 且不在已扫目录内时，按父目录缓存磁盘存在性，避免上万次同步 stat()。
        let mut dir_exists: HashMap<String, bool> = HashMap::new();
        for (path, stem) in path_stems {
            let file = path.rsplit('\\').next().unwrap_or(&path);
            // 同一个目录里只有扩展名不同的：名字带上扩展名。
            let name = if stems.get(&stem) == Some(&1) { strip_file_ext(file) } else { file.to_owned() };
            let source = if !assets.loose_first {
                assets.map.get(&path).map(|&(a, i)| Source::Member(a, i)).or_else(|| loose_set.contains(&path).then(|| Source::File(assets.loose_path(&path))))
            } else if loose_set.contains(&path) {
                Some(Source::File(assets.loose_path(&path)))
            } else if scanned_roots.iter().any(|r| path.starts_with(r.as_str())) {
                assets.map.get(&path).map(|&(a, i)| Source::Member(a, i))
            } else {
                let parent = path.rsplit_once('\\').map_or("", |(d, _)| d);
                let has_dir = *dir_exists.entry(parent.to_owned()).or_insert_with(|| if parent.is_empty() { true } else { assets.loose_path(parent).is_dir() });
                if has_dir { assets.find(&path) } else { assets.map.get(&path).map(|&(a, i)| Source::Member(a, i)) }
            };
            all.push(Picture { name, source, path, nested: None });
        }
        let mut groups = Vec::new();
        let mut used: BTreeSet<String> = BTreeSet::new();
        let mut items = Vec::new();
        for g in &e.cg_groups {
            let one = |n: &String| {
                let wanted = format!("{}{n}", e.folder(EV).unwrap_or_default());
                match assets.locate(&wanted, Media::Image) {
                    Some((path, source)) => Picture { name: n.clone(), path, source: Some(source), nested: None },
                    None => Picture { name: n.clone(), path: wanted, source: None, nested: None },
                }
            };
            let pictures: Vec<Picture> = g.names.iter().map(one).collect();
            used.extend(pictures.iter().map(|p| p.path.clone()));
            if let Some(first) = pictures.first() {
                items.push(Item { title: first.name.clone(), pictures });
            }
        }
        if !items.is_empty() {
            groups.push(Group { kind: Kind::CgGallery, title: String::new(), items, shelf: Shelf::Cg });
        }
        for (n, kind, shelf) in [(STAND, Kind::Sprite, Shelf::Sprite), (EV, Kind::Cg, Shelf::Cg), (BG, Kind::Background, Shelf::Other)] {
            let Some(root) = e.folder(n).and_then(assets::normalize).map(|r| format!("{r}\\")) else { continue };
            // 鉴赏里有的 CG 不再列一遍。
            let list: Vec<Picture> = all.iter().filter(|p| p.path.starts_with(&root) && !used.contains(&p.path)).cloned().collect();
            used.extend(list.iter().map(|p| p.path.clone()));
            if n == STAND && euphoria_stands {
                groups.extend(euphoria_sprites(&root, &list));
            } else {
                groups.extend(folders(kind, shelf, &root, &list));
            }
        }
        let rest: Vec<Picture> = all.into_iter().filter(|p| !used.contains(&p.path)).collect();
        groups.extend(folders(Kind::Other, Shelf::Other, "", &rest));
        if euphoria_hd {
            task.check()?;
            match Self::selection_masks(&assets) {
                Ok(group) => groups.extend(group),
                Err(e) => task.warn(vnab_core::log::Cat::Read, format!("btn_c01_mask.lzh: {e:#}")),
            }
        }
        Ok(Self { assets, groups, work: game.work.clone() })
    }

    fn selection_masks(assets: &Assets) -> Result<Option<Group>> {
        const MASKS: &str = "cgsys\\csel\\btn_c01_mask.lzh";
        // Respect the mounted YPF/update order. Do not scan backup or patch directories.
        let Some(&(a, i)) = assets.map.get(MASKS) else { return Ok(None) };
        let arc = &assets.archives[a];
        let entry = arc.entry(i)?;
        anyhow::ensure!(entry.size.max(entry.stored) as usize <= crate::lha::MAX_INPUT, "nested LHA exceeds gallery limit");
        let mut items = Vec::new();
        let mut names = HashSet::new();
        for member in crate::lha::read(&arc.read(i)?)? {
            if crate::game::ext_of(&member.name) != "png" {
                continue;
            }
            anyhow::ensure!(images::detect(&member.data) == Some(images::Format::Png), "invalid nested PNG: {}", member.name);
            anyhow::ensure!(
                images::size(&member.data).is_some_and(|(w, h)| (1..=2048).contains(&w) && (1..=2048).contains(&h)),
                "invalid mask dimensions: {}",
                member.name
            );
            anyhow::ensure!(names.insert(member.name.to_ascii_lowercase()), "duplicate nested PNG: {}", member.name);
            let name = strip_file_ext(&member.name);
            let picture = Picture {
                name: name.clone(),
                path: format!("{MASKS}\\{}", member.name),
                source: Some(Source::Member(a, i)),
                nested: Some(NestedPicture { filename: member.name, data: member.data.into() }),
            };
            items.push(Item { title: name, pictures: vec![picture] });
        }
        items.sort_by_key(|i| i.title.to_ascii_lowercase());
        Ok((!items.is_empty()).then(|| Group { kind: Kind::Other, title: MASKS.into(), items, shelf: Shelf::Other }))
    }

    fn group_title(g: &Group) -> String {
        let kind = g.kind.title();
        if g.title.is_empty() { kind.to_owned() } else { format!("{kind} · {}", g.title) }
    }

    fn item(&self, key: &str) -> Option<(&Group, &Item)> {
        let (g, i) = key.split_once('/')?;
        let g = self.groups.get(g.parse::<usize>().ok()?)?;
        Some((g, g.items.get(i.parse::<usize>().ok()?)?))
    }

    fn picture(&self, item: &str, variant: &str) -> Result<(&Group, &Item, &Picture)> {
        let found = self.item(item).and_then(|(g, i)| Some((g, i, i.pictures.get(variant.parse::<usize>().ok()?)?)));
        found.with_context(|| trf!("图库里没有 {item} {variant}", "no {item} {variant} in the gallery"))
    }

    /// 图的字节：封包成员在 pic\new 里有汉化后的图就用它（`pic viewer --orig` 启动的只用原图）。
    fn bytes(&self, s: &Source) -> Result<Vec<u8>> {
        if let Source::Member(a, i) = s
            && let Some(arc) = self.assets.archives.get(*a)
            && let Some(b) = workplace::localized(&self.work, &crate::game::stem(&arc.path), arc.entry(*i)?.path())?
        {
            return Ok(b);
        }
        self.assets.read_source(s)
    }

    /// 只读尺寸：优先用前 4 KB 文件头解析尺寸（免去全量解压），JPEG 头较长等情况再回退全量读取。
    fn movie_source(&self, source: &Source) -> Result<MovieSource> {
        Ok(match source {
            Source::File(p) => MovieSource::File(p.clone()),
            Source::Member(..) => MovieSource::Bytes(Arc::new(self.bytes(source)?)),
        })
    }

    fn size_of(&self, s: &Source) -> Option<(u32, u32)> {
        if let Source::Member(a, i) = s
            && let Some(arc) = self.assets.archives.get(*a)
            && let Ok(entry) = arc.entry(*i)
            && let Ok(Some(b)) = workplace::localized(&self.work, &crate::game::stem(&arc.path), entry.path())
        {
            return images::size(&b);
        }
        let head = match s {
            Source::Member(a, i) => self.assets.archives.get(*a)?.head(*i, 4096).ok(),
            Source::File(p) => {
                use std::io::Read as _;
                let mut buf = Vec::with_capacity(4096);
                std::fs::File::open(p).ok()?.take(4096).read_to_end(&mut buf).ok()?;
                Some(buf)
            }
        };
        if let Some(sz) = head.as_deref().and_then(images::size) {
            return Some(sz);
        }
        images::size(&self.assets.read_source(s).ok()?)
    }

    fn frame(&self, p: &Picture) -> Result<Frame> {
        let decoded = if let Some(nested) = &p.nested { images::decode(&nested.data) } else { images::decode(&self.bytes(p.found()?)?) };
        let i = decoded.with_context(|| p.path.clone())?;
        Ok(Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 })
    }
}

impl Gallery for Viewer {
    fn index(&self) -> Vec<GalleryGroup> {
        self.groups
            .iter()
            .enumerate()
            .map(|(g, group)| {
                let items =
                    group.items.iter().enumerate().map(|(i, it)| GalleryItem::new(format!("{g}/{i}"), it.title.clone(), Some(it.pictures.len()))).collect();
                GalleryGroup { name: vnab_kit::gallery::group_name(group.kind.title(), &group.title, group.shelf), shelf: group.shelf, items }
            })
            .collect()
    }

    /// 缓存签名：插件版本、`originals_only`、各封包、图库涉及的散图以及（未只看原图时的）`pic\new` 汉化图。
    fn stamp(&self) -> Option<String> {
        use std::fmt::Write as _;
        let orig = workplace::originals_only();
        let mut s = format!("yuris {}\nlayout=2\norig={}", env!("CARGO_PKG_VERSION"), usize::from(orig));
        for a in &self.assets.archives {
            let (len, t) = file_sig(&a.path)?;
            let _ = write!(s, "\na\t{}\t{len}\t{t}", a.path.display());
        }
        let loose: BTreeSet<&Path> = self
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .flat_map(|i| &i.pictures)
            .filter_map(|p| match &p.source {
                Some(Source::File(path)) => Some(path.as_path()),
                _ => None,
            })
            .collect();
        for p in loose {
            let (len, t) = file_sig(p)?;
            let _ = write!(s, "\nf\t{}\t{len}\t{t}", p.display());
        }
        if !orig {
            let root = workplace::PIC_NEW.under(&self.work);
            for rel in workplace::files_under(&root).ok()? {
                let (len, t) = file_sig(&root.join(&rel))?;
                let _ = write!(s, "\nn\t{}\t{len}\t{t}", rel.display());
            }
        }
        Some(s)
    }

    fn variants(&self, item: &str) -> Vec<(String, String)> {
        let list = self.item(item).map(|(_, i)| i.pictures.as_slice()).unwrap_or_default();
        list.iter().enumerate().map(|(i, p)| (i.to_string(), p.name.clone())).collect()
    }

    fn render(&self, item: &str, variant: &str, task: &Task) -> Result<Vec<Frame>> {
        task.check()?;
        let p = self.picture(item, variant)?.2;
        let ext = crate::game::ext_of(&p.path);
        if ext == "ymv" {
            let bytes = self.bytes(p.found()?)?;
            let m = crate::movies::Movie::parse(&bytes)?;
            return Ok(m.preview(&bytes, task)?.0);
        }
        if is_video(&p.path) {
            let src = self.movie_source(p.found()?)?;
            return Ok(vec![vnab_core::media::video_frame(&src, 0)?]);
        }
        Ok(vec![self.frame(p)?])
    }

    fn media(&self, item: &str, variant: &str, task: &Task) -> Result<Option<GalleryMedia>> {
        task.check()?;
        let p = self.picture(item, variant)?.2;
        let ext = crate::game::ext_of(&p.path);
        if ext == "ymv" {
            let bytes = self.bytes(p.found()?)?;
            let m = crate::movies::Movie::parse(&bytes)?;
            let (frames, anim) = m.preview(&bytes, task)?;
            return Ok(Some(GalleryMedia::Animation { frames, anim }));
        }
        if is_video(&p.path) {
            return Ok(Some(GalleryMedia::Video(self.movie_source(p.found()?)?)));
        }
        Ok(None)
    }

    fn thumb(&self, item: &str, variant: &str, max_px: u32) -> Result<Option<Frame>> {
        let p = self.picture(item, variant)?.2;
        let ext = crate::game::ext_of(&p.path);
        if ext == "ymv" {
            let bytes = self.bytes(p.found()?)?;
            let m = crate::movies::Movie::parse(&bytes)?;
            return Ok(Some(m.frame(&bytes, 0)?));
        }
        if is_video(&p.path) {
            let src = self.movie_source(p.found()?)?;
            return Ok(Some(vnab_core::media::video_frame(&src, max_px)?));
        }
        Ok(None)
    }

    fn backgrounds(&self) -> Vec<(String, String)> {
        let list = self.groups.iter().filter(|g| g.kind == Kind::Background).flat_map(|g| &g.items).flat_map(|i| &i.pictures);
        list.map(|p| (p.path.clone(), p.name.clone())).collect()
    }

    fn background(&self, key: &str) -> Result<Option<Frame>> {
        let Some(source) = self.assets.find(key) else { return Ok(None) };
        Ok(Some(self.frame(&Picture { name: String::new(), path: key.to_owned(), source: Some(source), nested: None })?))
    }

    fn info(&self, item: &str, variant: &str) -> Option<GalleryInfo> {
        let (g, i, p) = self.picture(item, variant).ok()?;
        let source = p.source.as_ref()?;
        let mut source_name = self.assets.describe(source);
        let size = if let Some(nested) = &p.nested {
            source_name.push('\\');
            source_name.push_str(&nested.filename);
            images::size(&nested.data)?
        } else {
            self.size_of(source)?
        };
        Some(GalleryInfo {
            group: format!("{} · {}", Self::group_title(g), i.title),
            kind: g.kind.title().to_owned(),
            canvas: size,
            frames: 1,
            layers: vec![GalleryLayer { name: p.name.clone(), offset: (0, 0), size, source: source_name, ..Default::default() }],
            problem: None,
        })
    }

    fn layer_image(&self, item: &str, variant: &str, layer: usize) -> Result<Option<Frame>> {
        if layer > 0 {
            return Ok(None);
        }
        Ok(Some(self.frame(self.picture(item, variant)?.2)?))
    }

    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> Result<usize> {
        self.export_with(items, out, &GalleryExport::default(), task)
    }

    fn export_with(&self, items: &[(String, String)], out: &Path, options: &GalleryExport, task: &Task) -> Result<usize> {
        task.stage(tr!("导出", "Export"), items.len() as u64);
        // 先串行解析目标路径并去重（写到同一个文件的第二次报错，不互相覆盖），再并行解码、合成并写盘。
        let mut written: BTreeSet<String> = BTreeSet::new();
        let mut jobs: Vec<(String, &Picture, PathBuf)> = Vec::with_capacity(items.len());
        for (item, variant) in items {
            let label = format!("{item} {variant}");
            let planned = task.each(label.clone(), || -> Result<(&Picture, PathBuf)> {
                let (g, i, p) = self.picture(item, variant)?;
                let _ = p.found()?;
                let mut dir = out.to_path_buf();
                for part in std::iter::once(g.kind.title()).chain(g.title.split(['\\', '/'])).chain(i.title.split(['\\', '/'])).filter(|s| !s.is_empty()) {
                    dir.push(safe_part(part));
                }
                let file = dir.join(format!("{}.png", safe_part(&p.name)));
                anyhow::ensure!(
                    written.insert(file.to_string_lossy().to_lowercase()),
                    "{}",
                    trf!("{} 已经写过另一张（{}）", "another picture was already written to {} ({})", file.display(), p.path)
                );
                Ok((p, file))
            })?;
            match planned {
                Some((p, file)) => jobs.push((label, p, file)),
                None => task.advance(1),
            }
        }
        let results: Vec<Result<bool>> = jobs
            .into_par_iter()
            .map(|(label, p, file)| {
                let done = task.each(label, || -> Result<()> {
                    let f = self.frame(p)?;
                    let f = match &options.background {
                        Some(bg) => over_background(&f, bg)?,
                        None if options.trim => trimmed(&f)?,
                        None => f,
                    };
                    let png = images::to_png(&images::Image { width: f.width, height: f.height, rgba: f.pixels })?;
                    fsx::write(&file, &png)
                })?;
                task.advance(1);
                Ok(done.is_some())
            })
            .collect();
        let mut n = 0usize;
        for res in results {
            if res? {
                n += 1;
            }
        }
        task.end_quiet();
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;

    #[test]
    fn euphoria_form_preserves_person_and_suffix_boundaries() {
        assert_eq!(sprite_form("01_nem", "st_nem03x_1001bn.png").as_deref(), Some("nem03x"));
        assert_eq!(sprite_form("12_mb1", "st_mb101_1001an.png").as_deref(), Some("mb101"));
        assert!(sprite_form("13_mb2", "st_mb101_1001an.png").is_none());
        assert!(sprite_form("01_nem", "st_nem03x.png").is_none());
    }

    #[test]
    fn groups_from_game_definitions() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let was = crate::i18n::zh();
        crate::i18n::set_zh(true);
        let t = make("viewer");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let v = Viewer::load(&g, None).unwrap();
        let index = v.index();
        type Row<'a> = (&'a str, Vec<(&'a str, Option<usize>)>);
        let shown: Vec<Row> = index.iter().map(|g| (g.name.as_str(), g.items.iter().map(|x| (x.label.as_str(), x.count)).collect())).collect();
        // 鉴赏里有一张封包里没有：照样列出来，打开时报错。
        // 框架的分类之外的图在最后的“其他”里。页名（立绘）不再写进类名。
        assert_eq!(shown[..3], [("CG 鉴赏", vec![("ev1a", Some(3))]), ("l", vec![("ch_a", Some(2))]), ("背景", vec![("room", Some(1))])]);
        assert_eq!(index[1].shelf, Shelf::Sprite);
        assert!(index[3..].iter().all(|g| g.shelf == Shelf::Other) && shown.len() > 3);
        assert!(v.render(&index[0].items[0].key, "2", &Task::silent()).is_err() && v.info(&index[0].items[0].key, "2").is_none());
        let key = &index[1].items[0].key;
        assert_eq!(v.variants(key).len(), 2);
        assert_eq!(v.render(key, "0", &Task::silent()).unwrap()[0].width, 3);
        let info = v.info(key, "0").unwrap();
        assert_eq!((info.canvas, info.layers[0].source.as_str()), ((3, 4), "cg.ypf\\cg\\st\\L\\ch_a\\A_L_b_01_a.png"));
        assert_eq!(v.backgrounds().len(), 1);
        assert!(v.background("cg\\bg\\room.png").unwrap().is_some() && v.background("nope").unwrap().is_none());
        // 切换界面语言后背景列表和索引标题动态生效，不会失效。
        crate::i18n::set_zh(false);
        assert_eq!(v.backgrounds().len(), 1);
        assert_eq!(v.index()[0].name, "CG gallery");
        crate::i18n::set_zh(true);
        // stamp() 纳入封包与 pic\new 变更。
        let s1 = v.stamp().unwrap();
        let new_pic = workplace::PIC_NEW.under(&g.work).join("cg").join("cg").join("bg").join("room.png");
        fsx::write(&new_pic, b"stub").unwrap();
        let s2 = v.stamp().unwrap();
        assert_ne!(s1, s2);
        std::fs::remove_file(&new_pic).unwrap();
        // safe_part 消毒 Windows 非法字符、尾点空格、路径穿越和设备名。
        for bad in ["..", ".", "CON", "nul.txt", "a?b*c:d", "foo.", "bar ", "x/..\\y"] {
            let clean = safe_part(bad);
            assert!(vnab_core::fsx::check_path_part(&clean).is_ok(), "{bad} -> {clean}");
            assert!(!clean.contains(['/', '\\']), "{bad} -> {clean}");
        }
        assert_eq!(safe_part("a_l_b_01_a.ycg"), "a_l_b_01_a.ycg");
        let out = workplace::gallery(Shelf::Sprite).under(&g.work);
        assert_eq!(v.export(&[(key.clone(), "1".into())], &out, &Task::silent()).unwrap(), 1);
        assert!(out.join("立绘").join("l").join("ch_a").join("a_l_b_01_a.ycg.png").is_file());
        // 写到同一个文件的：第二次报错，不盖第一次。
        let both = [(key.clone(), "0".to_owned()), (key.clone(), "1".to_owned()), (key.clone(), "1".to_owned())];
        let task = Task::silent();
        assert_eq!((v.export(&both, &out, &task).unwrap(), task.errors().len()), (2, 1));
        crate::i18n::set_zh(was);
    }
}
