//! 浏览用的位置：封包里的目录（成员名里的 `/`）、成员，和合并后的虚拟路径。

use std::any::Any;
use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::browse::{EngineLoc, Item, ItemKind, Loc, Media, Origin, Tag};

use crate::game::{self, Game};
use crate::live2d::{self, Package};
use crate::names::Source;
use crate::xp3::{Archive, Hashed};

/// 一个封包。游戏自己的一直开着（内存映射）；别处的（如 archive_out 里回封出来的）每次用到才打开，
/// 免得占着文件、之后回封时替换不了。
#[derive(Clone)]
pub struct ArcRef {
    pub path: PathBuf,
    pub game: Arc<Game>,
    pub kept: Option<Arc<Archive>>,
}

impl ArcRef {
    pub fn new(game: &Arc<Game>, path: &std::path::Path) -> Self {
        let kept = game.index_of(path).and_then(|i| game.archives.get(i).cloned());
        Self { path: path.to_path_buf(), game: game.clone(), kept }
    }

    pub fn open(&self) -> Result<Arc<Archive>> {
        if let Some(a) = &self.kept {
            return Ok(a.clone());
        }
        let mut a = Archive::open(&self.path, &self.game.filters)?;
        a.rename(&self.game.names);
        Ok(Arc::new(a))
    }

    pub fn name(&self) -> String {
        game::file_name(&self.path)
    }
}

/// 引擎自己的位置。
pub enum KrkrLoc {
    /// 封包里的目录（`dir` 以 `/` 分隔，不带结尾的 `/`）。
    Dir { arc: ArcRef, dir: String },
    /// 封包成员。`member` 是封包里真实的成员名，`shown` 是虚拟路径下的展示路径（在封包视图里与 `member` 相同）。
    Entry { arc: ArcRef, index: usize, member: String, shown: String },
    /// 成员是个包（`.l2d`）：当文件夹看。`dir` 是包里的目录。
    Package { arc: ArcRef, index: usize, member: String, shown: String, dir: String },
    /// 包里的文件。
    Inner { arc: ArcRef, index: usize, member: String, inner: String },
    /// 成员是 `.dpak`（装着图片资源的 PSB 包）：当文件夹展开看里面的每张图。
    Dpak { arc: ArcRef, index: usize, member: String, shown: String },
    /// `.dpak` 包里的单个资源（根字典键 `key` 对应 `res(res_index)`）。
    DpakRes { arc: ArcRef, index: usize, member: String, key: String, res_index: usize },
    /// 虚拟路径里的目录（空 = 根）。
    Vfs { game: Arc<Game>, dir: String },
    /// 引擎 exe / 插件 dll 本体内的内嵌文件组（虚拟路径根下的 `<exe/dll名>>`）。
    EmbeddedDir { game: Arc<Game>, exe: PathBuf, storage: String },
    /// 编译/内嵌在引擎 exe 或插件 dll 本体的真实文件（PE 资源 `bres://`、内嵌 `.cf` / `optiondesc.json` / `license.txt`、内置模块等）。
    EmbeddedFile { game: Arc<Game>, file: Arc<crate::embedded::EmbeddedFile> },
}

impl EngineLoc for KrkrLoc {
    fn key(&self) -> String {
        match self {
            KrkrLoc::Dir { arc, dir } => format!("{}|{dir}/", arc.path.display()),
            KrkrLoc::Entry { arc, index, member, .. } => format!("{}|{index}|{member}", arc.path.display()),
            KrkrLoc::Package { arc, index, member, dir, .. } => format!("{}|{index}|{member}|{dir}/", arc.path.display()),
            KrkrLoc::Inner { arc, index, member, inner } => format!("{}|{index}|{member}|{inner}", arc.path.display()),
            KrkrLoc::Dpak { arc, index, member, .. } => format!("{}|{index}|{member}|dpak/", arc.path.display()),
            KrkrLoc::DpakRes { arc, index, member, key, .. } => format!("{}|{index}|{member}|dpak/{key}", arc.path.display()),
            KrkrLoc::Vfs { game, dir } => format!("{}|vfs|{dir}", game.root.display()),
            KrkrLoc::EmbeddedDir { exe, .. } => format!("{}|embedded/", exe.display()),
            KrkrLoc::EmbeddedFile { file, .. } => format!("{}|embedded|{}", file.exe.display(), file.name),
        }
    }

    fn cache_key(&self) -> String {
        fn stamp(p: &std::path::Path) -> (u128, u64) {
            std::fs::metadata(p).ok().map_or((0, 0), |m| {
                let t = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
                (t, m.len())
            })
        }
        match self {
            KrkrLoc::Entry { arc, index, .. } | KrkrLoc::Inner { arc, index, .. } | KrkrLoc::DpakRes { arc, index, .. } => {
                let (t, _) = stamp(&arc.path);
                let pic = arc.game.index_of(&arc.path).map(|a| arc.game.picture_tag(a, *index));
                match pic {
                    Some((true, _)) => format!("{}@{t}#orig", self.key()),
                    Some((false, Some((mt, len)))) => format!("{}@{t}#new:{mt}:{len}", self.key()),
                    _ => format!("{}@{t}", self.key()),
                }
            }
            KrkrLoc::EmbeddedDir { exe, .. } => {
                let (t, len) = stamp(exe);
                let (ct, clen) = vnab_core::unpack::sibling_crack_path(exe).map_or((0, 0), |c| stamp(&c));
                format!("{}@{t}:{len}|c:{ct}:{clen}", self.key())
            }
            KrkrLoc::EmbeddedFile { game, file } => {
                let (t, len) = stamp(&file.exe);
                let (ct, clen) = vnab_core::unpack::sibling_crack_path(&file.exe).map_or((0, 0), |c| stamp(&c));
                let (pt, plen) = crate::embedded::out_exe_path(&game.work, &game.root, file).ok().map_or((0, 0), |p| stamp(&p));
                format!("{}@{t}:{len}|c:{ct}:{clen}|p:{pt}:{plen}", self.key())
            }
            _ => self.key(),
        }
    }

    fn name(&self) -> String {
        match self {
            KrkrLoc::Dir { arc, dir } => format!("{}\\{}", arc.name(), dir.replace('/', "\\")),
            KrkrLoc::Entry { arc, member, .. } => format!("{}\\{}", arc.name(), member.replace('/', "\\")),
            KrkrLoc::Package { arc, member, dir, .. } => format!("{}\\{}", arc.name(), format!("{member}/{dir}").trim_end_matches('/').replace('/', "\\")),
            KrkrLoc::Inner { arc, member, inner, .. } => format!("{}\\{}", arc.name(), format!("{member}/{inner}").replace('/', "\\")),
            KrkrLoc::Dpak { arc, member, .. } => format!("{}\\{}", arc.name(), member.replace('/', "\\")),
            KrkrLoc::DpakRes { arc, member, key, .. } => format!("{}\\{}", arc.name(), format!("{member}/{key}").replace('/', "\\")),
            KrkrLoc::Vfs { dir, .. } => dir.replace('/', "\\"),
            KrkrLoc::EmbeddedDir { storage, .. } => storage.clone(),
            KrkrLoc::EmbeddedFile { file, .. } => format!("{}\\{}", file.exe_name, file.name),
        }
    }

    fn file_name(&self) -> String {
        let full = match self {
            KrkrLoc::Dir { dir, .. } | KrkrLoc::Vfs { dir, .. } => dir,
            KrkrLoc::EmbeddedDir { storage, .. } => storage,
            KrkrLoc::EmbeddedFile { file, .. } => &file.name,
            KrkrLoc::Entry { shown, .. } | KrkrLoc::Dpak { shown, .. } => shown,
            KrkrLoc::Package { shown, dir, .. } => {
                if dir.is_empty() {
                    shown
                } else {
                    dir
                }
            }
            KrkrLoc::Inner { inner, .. } => inner,
            KrkrLoc::DpakRes { key, .. } => key,
        };
        full.rsplit('/').next().unwrap_or(full).to_owned()
    }

    fn is_container(&self) -> bool {
        !matches!(self, KrkrLoc::Entry { .. } | KrkrLoc::Inner { .. } | KrkrLoc::DpakRes { .. } | KrkrLoc::EmbeddedFile { .. })
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(match self {
            KrkrLoc::Dir { arc, .. }
            | KrkrLoc::Entry { arc, .. }
            | KrkrLoc::Package { arc, .. }
            | KrkrLoc::Inner { arc, .. }
            | KrkrLoc::Dpak { arc, .. }
            | KrkrLoc::DpakRes { arc, .. } => arc.game.root.clone(),
            KrkrLoc::Vfs { game, .. } | KrkrLoc::EmbeddedDir { game, .. } | KrkrLoc::EmbeddedFile { game, .. } => game.root.clone(),
        })
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            KrkrLoc::Entry { arc, index, member, .. } => arc.open()?.read(*index).with_context(|| member.clone()),
            KrkrLoc::Inner { arc, index, member, inner } => package(arc, *index, member)?.read(inner),
            KrkrLoc::DpakRes { arc, index, member, key, res_index } => {
                let bytes = match arc.game.index_of(&arc.path) {
                    Some(a) => arc.game.picture(a, *index).with_context(|| member.clone())?,
                    None => arc.open()?.read(*index).with_context(|| member.clone())?,
                };
                let psb = crate::psb::Psb::parse(&bytes).with_context(|| member.clone())?;
                psb.resources
                    .get(*res_index)
                    .cloned()
                    .with_context(|| trf!("{member} 里没有资源 {key}（res({res_index})）", "{member} has no resource {key} (res({res_index}))"))
            }
            KrkrLoc::EmbeddedDir { exe, .. } => crate::fsx::read(exe),
            KrkrLoc::EmbeddedFile { file, .. } => Ok((*file.bytes).clone()),
            _ => anyhow::bail!("{}", tr!("这是目录，不是文件", "this is a folder, not a file")),
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 成员里的包（最近的一个留着；游戏封包里的优先读 `pic\new`）。
pub fn package(arc: &ArcRef, index: usize, member: &str) -> Result<Arc<Package>> {
    let key = KrkrLoc::Entry { arc: arc.clone(), index, member: member.to_owned(), shown: member.to_owned() }.cache_key();
    live2d::cached(&key, || match arc.game.index_of(&arc.path) {
        Some(a) => arc.game.picture(a, index).with_context(|| member.to_owned()),
        None => arc.open()?.read(index).with_context(|| member.to_owned()),
    })
}

/// 包里一个目录的内容；最上面一层先列包自己（预览是模型的画面）。
/// 未压缩且未覆写到 `pic\new` 的封包成员优先仅读取末尾中央目录，避免展开目录时读入整个几十 MB 的 `.l2d`。
pub fn package_items(arc: &ArcRef, index: usize, member: &str, shown: &str, dir: &str) -> Result<Vec<Item>> {
    let key = KrkrLoc::Entry { arc: arc.clone(), index, member: member.to_owned(), shown: member.to_owned() }.cache_key();
    let tail_zip = if live2d::peek_cached(&key).is_none() {
        let localized = arc.game.index_of(&arc.path).is_some_and(|a| {
            let (orig, stamp) = arc.game.picture_tag(a, index);
            !orig && stamp.is_some()
        });
        if !localized
            && let Ok(a) = arc.open()
            && a.scheme.is_some()
            && let Ok(e) = a.entry(index)
            && !e.packed()
            && e.size > 0
            && let Ok(total_len) = usize::try_from(e.size)
        {
            let tail_len = total_len.min(128 * 1024);
            let start = e.size - tail_len as u64;
            a.peek_at(index, start, tail_len, &mut None).ok().and_then(|tail| vnab_model::zip::Zip::parse_tail(&tail, total_len).ok())
        } else {
            None
        }
    } else {
        None
    };
    let cached_pkg = if tail_zip.is_none() { Some(package(arc, index, member)?) } else { None };
    let zip = match (&tail_zip, &cached_pkg) {
        (Some(z), _) => z,
        (_, Some(p)) => &p.zip,
        _ => anyhow::bail!("{}", tr!("无法读取包目录", "cannot read the package directory")),
    };
    let dir_low = dir.to_lowercase();
    let mut level = Level::default();
    for (i, e) in zip.entries.iter().enumerate() {
        if let Some(rest) = below(&e.name, dir, &dir_low) {
            level.add(&Member { rest, id: i, size: e.size, hashed: Hashed::default(), named: None, top: false });
        }
    }
    let file = |i: usize| Some(KrkrLoc::Inner { arc: arc.clone(), index, member: member.to_owned(), inner: zip.entries.get(i)?.name.clone() });
    let mut out = level.items(dir, |dir| KrkrLoc::Package { arc: arc.clone(), index, member: member.to_owned(), shown: shown.to_owned(), dir }, file);
    if dir.is_empty() {
        let loc = Loc::Engine(Arc::new(KrkrLoc::Entry { arc: arc.clone(), index, member: member.to_owned(), shown: shown.to_owned() }));
        let size = zip.entries.iter().map(|e| e.size).sum();
        let label = shown.rsplit('/').next().unwrap_or(shown).to_owned();
        out.insert(0, Item { name: label, kind: ItemKind::File, size, count: None, time: 0, loc, tag: Tag::media(Media::Image) });
    }
    Ok(out)
}

/// `.dpak`（装着图片资源的 PSB 包）展开后的列表：第一项是 `.dpak` 本身（看 PSB 索引文本），后面是包内每张资源图（直接预览与导出，并标出 `.dref` 引用）。
pub fn dpak_items(arc: &ArcRef, index: usize, member: &str, shown: &str, cache: &crate::compose::Cache) -> Result<Vec<Item>> {
    let psb = match arc.game.index_of(&arc.path) {
        Some(a) => cache.psb(&arc.game, a, index).with_context(|| member.to_owned())?,
        None => Arc::new(crate::psb::Psb::parse(&arc.open()?.read(index).with_context(|| member.to_owned())?)?),
    };
    let pack_size = arc.open().ok().and_then(|a| a.entries.get(index).map(|e| e.size)).unwrap_or(0);
    let label = shown.rsplit('/').next().unwrap_or(shown).to_owned();
    let self_loc = Loc::Engine(Arc::new(KrkrLoc::Entry { arc: arc.clone(), index, member: member.to_owned(), shown: shown.to_owned() }));
    let mut out = vec![Item { name: label, kind: ItemKind::File, size: pack_size, count: None, time: 0, loc: self_loc, tag: Tag::media(Media::Data) }];
    let leaf = crate::xp3::normal(game::leaf_of(shown));
    let refs = arc.game.dpak_refs().ok();
    let mut entries: Vec<(&str, usize)> = match &psb.root {
        crate::psb::Value::Dict(d) => d
            .iter()
            .filter_map(|(k, v)| match v {
                crate::psb::Value::Res(r) => Some((k.as_str(), *r as usize)),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    entries.sort_by_cached_key(|(k, _)| k.to_lowercase());
    for (key, res_index) in entries {
        let size = psb.resources.get(res_index).map_or(0, |b| b.len() as u64);
        let mut tag = Tag::media(media_of(key));
        if let Some(list) = refs.and_then(|r| r.get(&(leaf.clone(), crate::xp3::normal(key))))
            && let Some((first_dref, _)) = list.first()
        {
            let first_name = game::leaf_of(first_dref);
            let badge = if list.len() > 1 { format!("{first_name} +{}", list.len() - 1) } else { first_name.to_owned() };
            let who: Vec<String> = list
                .iter()
                .map(|(d, n)| {
                    let role = if *n == 0 { tr!("底图", "base") } else { tr!("差分", "diff") };
                    trf!("{} 第 {} 行（{role}）", "{} line {} ({role})", game::leaf_of(d), n + 1)
                })
                .collect();
            tag.origin = Some(Origin {
                label: badge,
                detail: trf!(
                    "被 .dref 引用：{}（psb://{leaf}/{key}，res({res_index})）",
                    "Referenced by .dref: {} (psb://{leaf}/{key}, res({res_index}))",
                    who.join(tr!("、", ", "))
                ),
                missing: false,
            });
        }
        let loc = Loc::Engine(Arc::new(KrkrLoc::DpakRes { arc: arc.clone(), index, member: member.to_owned(), key: key.to_owned(), res_index }));
        out.push(Item { name: key.to_owned(), kind: ItemKind::File, size, count: None, time: 0, loc, tag });
    }
    Ok(out)
}

/// 名字在目录 `dir` 下的剩余部分（`dir_low` 为调用方预计算的小写 `dir`）。
fn below<'a>(name: &'a str, dir: &str, dir_low: &str) -> Option<&'a str> {
    if dir.is_empty() {
        return Some(name);
    }
    let head = name.get(..dir.len())?;
    let matched = if head.is_ascii() && dir.is_ascii() { head.eq_ignore_ascii_case(dir) } else { head.to_lowercase() == dir_low };
    matched.then(|| name.get(dir.len()..)?.strip_prefix('/'))?
}

/// 一层里的东西：子目录（按不分大小写的名字合并）→（显示名, 大小合计, 个数, 名字是哈希），和直接的成员（名字, 编号, 大小, 名字是哈希, 名字从哪来）。
#[derive(Default)]
struct Level {
    dirs: BTreeMap<String, (String, u64, usize, bool)>,
    files: Vec<(String, usize, u64, bool, Option<Source>)>,
}

/// 一层里的一个成员：`rest` 是它在这一层之下的名字；`hashed` 是它名字里哪部分还是哈希，`top` = 这一层是封包 / 虚拟路径的根
/// （Hxv4 没恢复的目录名是整段一个哈希，只会出现在最上面一层）。
struct Member<'a> {
    rest: &'a str,
    id: usize,
    size: u64,
    hashed: Hashed,
    /// Hxv4 认出的文件名从哪来。
    named: Option<Source>,
    top: bool,
}

impl Level {
    fn add(&mut self, m: &Member<'_>) {
        match m.rest.split_once('/') {
            Some((d, _)) => {
                let e = self.dirs.entry(d.to_lowercase()).or_insert_with(|| (d.to_owned(), 0, 0, m.hashed.dir && m.top));
                if d < e.0.as_str() {
                    e.0.clear();
                    e.0.push_str(d);
                }
                e.1 += m.size;
                e.2 += 1;
            }
            None => self.files.push((m.rest.to_owned(), m.id, m.size, m.hashed.file, m.named)),
        }
    }

    /// 子目录在前，成员按名字排序。
    fn items(mut self, dir: &str, sub: impl Fn(String) -> KrkrLoc, file: impl Fn(usize) -> Option<KrkrLoc>) -> Vec<Item> {
        self.files.sort_by_cached_key(|f| f.0.to_lowercase());
        let dirs = self.dirs.into_values().map(|(name, size, count, hashed)| {
            let full = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
            Item { name, kind: ItemKind::Group, size, count: Some(count), time: 0, loc: Loc::Engine(Arc::new(sub(full))), tag: Tag::default().hashed(hashed) }
        });
        let files = self.files.into_iter().filter_map(|(name, id, size, hashed, named)| {
            // 包当文件夹列（`.l2d` 与 `.dpak`）。
            let (loc, kind) = match file(id)? {
                KrkrLoc::Entry { arc, index, member, shown } if game::ext_of(&member) == "l2d" => {
                    (KrkrLoc::Package { arc, index, member, shown, dir: String::new() }, ItemKind::Group)
                }
                KrkrLoc::Entry { arc, index, member, shown } if game::ext_of(&member) == "dpak" => {
                    (KrkrLoc::Dpak { arc, index, member, shown }, ItemKind::Group)
                }
                loc => (loc, ItemKind::File),
            };
            // 名字是哈希的，没有扩展名可看，内容种类不说。
            let tag = if kind == ItemKind::File && !hashed { Tag::media(media_of(&name)) } else { Tag::default() };
            // 非脚本直接引用而是推断 / 词池 / 分段 / 名单恢复的名字：保留来源说明并标记为未引用（界面淡化显示）。
            let tag = match named {
                Some(s) if s != Source::Script => {
                    let detail = format!("{}{}", s.detail(), tr!("；未在脚本中找到直接引用", "; no direct reference found in scripts"));
                    Tag { refs: vnab_core::browse::Refs::Unused, origin: Some(Origin { label: s.label().to_owned(), detail, missing: false }), ..tag }
                }
                _ => tag,
            };
            Some(Item { name, kind, size, count: None, time: 0, loc: Loc::Engine(Arc::new(loc)), tag: tag.hashed(hashed) })
        });
        dirs.chain(files).collect()
    }
}

/// 封包里一个目录的内容。
pub fn archive_items(arc: &ArcRef, dir: &str) -> Result<Vec<Item>> {
    let a = arc.open()?;
    let dir_low = dir.to_lowercase();
    let mut level = Level::default();
    for (i, e) in a.entries.iter().enumerate().filter(|(_, e)| !e.notice) {
        if let Some(rest) = below(&e.name, dir, &dir_low) {
            level.add(&Member { rest, id: i, size: e.size, hashed: e.hashed, named: e.named, top: dir.is_empty() });
        }
    }
    let file = |index: usize| {
        let member = a.entries.get(index)?.name.clone();
        Some(KrkrLoc::Entry { arc: arc.clone(), index, shown: member.clone(), member })
    };
    Ok(level.items(dir, |dir| KrkrLoc::Dir { arc: arc.clone(), dir }, file))
}

/// 文件按扩展名的内容种类（引擎自己按扩展名决定怎么读：[`crate::text::TEXT_EXTENSIONS`] 是文本，图、声音、影片照
/// 引擎的插件认的扩展名；`.tjs` 可能是 TJS2 字节码，它的文字形式是反汇编，也给 Text；`.dref` 是纯文本叠图定义，归入 Text 避免误当图片）。
pub fn media_of(name: &str) -> Media {
    match game::ext_of(name).as_str() {
        "tlg" | "png" | "jpg" | "jpeg" | "bmp" | "gif" | "webp" | "ico" | "cur" | "pimg" | "ktx" | "l2d" | "tft" => Media::Image,
        "ogg" | "opus" | "wav" => Media::Audio,
        "amv" | "mpg" | "mpeg" | "wmv" | "avi" | "mp4" | "webm" | "mkv" | "ogv" => Media::Video,
        "scn" => Media::Script,
        "psb" | "pbd" | "mtn" => Media::Data,
        "exe" | "dll" | "tpm" => Media::Binary,
        e if crate::text::TEXT_EXTENSIONS.contains(&e) => Media::Text,
        _ => Media::Unknown,
    }
}

/// 把一个带内嵌文件的 `.exe` / `.dll` / `.tpm` 构造成普通文件样式的可双击展开项（不再做成文件夹和 `>` 后缀）。
pub fn embedded_dir_item(game: &Arc<Game>, grp: &crate::embedded::EmbeddedGroup, display_name: String, time: i64) -> Item {
    let meta_size = std::fs::metadata(&grp.exe).map_or_else(|_| grp.files.iter().map(|f| f.bytes.len() as u64).sum(), |m| m.len());
    let names_preview: Vec<&str> = grp.files.iter().take(6).map(|f| f.name.as_str()).collect();
    let names_str = if grp.files.len() > 6 { format!("{} …", names_preview.join(tr!("、", ", "))) } else { names_preview.join(tr!("、", ", ")) };
    let loc = Loc::Engine(Arc::new(KrkrLoc::EmbeddedDir { game: game.clone(), exe: grp.exe.clone(), storage: grp.exe_name.clone() }));
    let mut tag = Tag::media(Media::Binary);
    tag.refs = vnab_core::browse::Refs::Used;
    tag.origin = Some(Origin {
        label: format!("{} · {}", grp.origin_label(), grp.files.len()),
        detail: trf!(
            "含 {} 个内嵌文件（双击打开查看与修改）：{names_str}",
            "Contains {} embedded files (double-click to open & edit): {names_str}",
            grp.files.len()
        ),
        missing: false,
    });
    Item { name: display_name, kind: ItemKind::File, size: meta_size, count: None, time, loc, tag }
}

/// 单个引擎 exe 内嵌文件组的子项列表（`startup.tjs`、`bootstrap.dll`、`embedded.cf`、`optiondesc.json`、`license.txt` 等）。
pub fn embedded_items(game: &Arc<Game>, group: &crate::embedded::EmbeddedGroup) -> Vec<Item> {
    group
        .files
        .iter()
        .map(|f| {
            let loc = Loc::Engine(Arc::new(KrkrLoc::EmbeddedFile { game: game.clone(), file: Arc::new(f.clone()) }));
            let mut tag = Tag::media(media_of(&f.name));
            tag.refs = vnab_core::browse::Refs::Used;
            tag.origin =
                Some(Origin { label: f.origin_label().to_owned(), detail: format!("{} · {} — {}", f.exe_name, f.source, f.detail), missing: false });
            Item { name: f.name.clone(), kind: ItemKind::File, size: f.bytes.len() as u64, count: None, time: 0, loc, tag }
        })
        .collect()
}

/// 虚拟路径里一个目录的内容：
/// - 所有含生效成员的封包（含 `data.xp3`）保持封包节点与封包图标（[`ItemKind::Archive`]），不拆平 `data.xp3`、不加 `>` 与“独立存储”标签；
/// - 经自动搜索路径替换别处同名成员的项合入目标封包对应目录并标 `update`，已被完全取代/吸收的纯补丁包自动隐藏；
/// - 封包之外的正常磁盘文件与目录（含 exe / dll / ini / 存档目录等）按原有目录层级完整保留，不做扩展名屏蔽；带内嵌资源的 PE 以可展开项替代同路径普通文件。
pub fn vfs_items(game: &Arc<Game>, dir: &str, embedded: &[crate::embedded::EmbeddedGroup]) -> Vec<Item> {
    let entry = |a: usize, i: usize| game.archives.get(a).and_then(|x| x.entries.get(i));
    let dir_low = dir.to_lowercase();
    let inside_archive = game.vfs_archive_of(dir);
    let is_arc_root = inside_archive.is_some_and(|(_, sub)| sub.is_empty());
    let mut list: Vec<(usize, usize, String)> = Vec::new();
    let mut level = Level::default();
    for (a, i) in game.member_locs() {
        if let Some(e) = entry(a, i)
            && let Some(p) = game.vfs_display_path(a, i)
            && let Some(rest) = below(&p, dir, &dir_low)
        {
            let id = list.len();
            // 封包内的展示路径（去掉前面的 `<封包相对路径>/`）。
            let shown = game.vfs_archive_of(&p).map_or_else(|| e.name.clone(), |(_, inner)| inner.to_owned());
            list.push((a, i, shown));
            level.add(&Member { rest, id, size: e.size, hashed: e.hashed, named: e.named, top: is_arc_root });
        }
    }
    let arc_refs: Vec<ArcRef> = game.archives.iter().map(|a| ArcRef { path: a.path.clone(), game: game.clone(), kept: Some(a.clone()) }).collect();
    let file = |k: usize| {
        let (a, index, shown) = list.get(k)?;
        let arc = arc_refs.get(*a)?.clone();
        let member = entry(*a, *index)?.name.clone();
        Some(KrkrLoc::Entry { arc, index: *index, member, shown: shown.clone() })
    };
    let mut items = level.items(dir, |dir| KrkrLoc::Vfs { game: game.clone(), dir }, file);
    let archive_map: HashMap<String, usize> =
        game.archives.iter().enumerate().map(|(a, arc)| (game::rel_slash(&game.root, &arc.path).to_lowercase(), a)).collect();
    let mut archive_parents: std::collections::HashSet<String> = std::collections::HashSet::new();
    for rel in archive_map.keys() {
        let mut cur = rel.as_str();
        while let Some((parent, _)) = cur.rsplit_once('/') {
            archive_parents.insert(parent.to_owned());
            cur = parent;
        }
    }
    // 预先批量并行计算当前目录下全部 update 候选与原版的逐字节一致性，避免逐项串行解压比对。
    let mut update_pairs: Vec<(usize, usize)> = Vec::new();
    for it in &items {
        if let Some(KrkrLoc::Entry { arc, index, .. } | KrkrLoc::Package { arc, index, .. } | KrkrLoc::Dpak { arc, index, .. }) = it.loc.engine::<KrkrLoc>()
            && let Some(a) = game.index_of(&arc.path)
            && (game.placed(a, *index).is_some() || game.overridden_base(a, *index).is_some())
        {
            update_pairs.push((a, *index));
        }
    }
    game.warm_update_same_as_base(&update_pairs);

    for it in &mut items {
        if let Some(KrkrLoc::Vfs { dir: sub_dir, .. }) = it.loc.engine::<KrkrLoc>() {
            let low = sub_dir.to_lowercase();
            if let Some(&a) = archive_map.get(&low) {
                it.kind = ItemKind::Archive;
                if let Ok(meta) = std::fs::metadata(&game.archives[a].path) {
                    it.size = meta.len();
                    it.time = super::mtime(&meta);
                }
                continue;
            }
            if archive_parents.contains(&low) {
                it.kind = ItemKind::Dir;
                continue;
            }
        }
        let Some(KrkrLoc::Entry { arc, index, .. } | KrkrLoc::Package { arc, index, .. } | KrkrLoc::Dpak { arc, index, .. }) = it.loc.engine::<KrkrLoc>()
        else {
            continue;
        };
        let at = game.index_of(&arc.path).map(|a| (a, *index));
        let update_info = at.and_then(|(a, i)| {
            let detail = if let Some(reason) = game.override_reason(a, i) {
                reason.describe_winner(&game.engine_path(a, i).unwrap_or_default())
            } else if game.placed(a, i).is_some() {
                crate::override_rules::OverrideReason::AutoPath.describe_winner(&game.engine_path(a, i).unwrap_or_default())
            } else if let Some((_, _, base_name)) = game.overridden_base(a, i) {
                trf!("来自 {}（覆盖 {} 中的同名成员）", "from {} (overrides same-name member in {})", game.engine_path(a, i).unwrap_or_default(), base_name)
            } else {
                return None;
            };
            let same = game.update_same_as_base(a, i).unwrap_or(false);
            Some((detail, same))
        });
        if let Some((upd, same)) = update_info {
            // 若此前因非脚本恢复名已有来源标记，保留暗色引用状态并合并标注 update。
            if let Some(prev) = it.tag.origin.take() {
                it.tag.origin = Some(Origin::merge_update(prev, upd, same));
            } else {
                it.tag.origin = Some(Origin::update(upd, same));
            }
        }
    }

    // 封包之外的正常磁盘文件与目录：按磁盘原有目录层级完整保留（不屏蔽 PE / 配置 / 存档等文件），
    // 仅跳过工作目录 workplace、.bk、已纳入虚拟树的 XP3 封包，以及已由内嵌 PE 组表示的同路径文件。
    if inside_archive.is_none() {
        let mut seen_paths: std::collections::HashSet<PathBuf> = std::collections::HashSet::new();
        let mut extra_dirs: BTreeMap<String, (String, usize)> = BTreeMap::new();
        let mut extra_files: Vec<Item> = Vec::new();
        let mtime_of = |p: &std::path::Path| std::fs::metadata(p).ok().map_or(0, |m| super::mtime(&m));
        for grp in embedded {
            let rel_dir = grp.exe.parent().and_then(|p| p.strip_prefix(&game.root).ok()).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
            if rel_dir.eq_ignore_ascii_case(dir) {
                seen_paths.insert(grp.exe.clone());
                extra_files.push(embedded_dir_item(game, grp, game::file_name(&grp.exe), mtime_of(&grp.exe)));
            } else if let Some(sub) = below(&rel_dir, dir, &dir_low) {
                let first = sub.split('/').next().unwrap_or(sub);
                if !first.is_empty() {
                    let entry = extra_dirs.entry(first.to_lowercase()).or_insert_with(|| (first.to_owned(), 0));
                    entry.1 += 1;
                }
            }
        }
        let disk_dir = if dir.is_empty() { game.root.clone() } else { game.root.join(dir) };
        let existing_dirs: std::collections::HashSet<String> =
            items.iter().filter(|i| matches!(i.kind, ItemKind::Dir | ItemKind::Group)).map(|i| i.name.to_lowercase()).collect();
        if let Ok(rd) = std::fs::read_dir(&disk_dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p == game.work {
                    continue;
                }
                let Ok(meta) = e.metadata() else { continue };
                let name = e.file_name().to_string_lossy().into_owned();
                let low = name.to_lowercase();
                if low == ".bk" {
                    continue;
                }
                if meta.is_dir() {
                    if extra_dirs.contains_key(&low) || existing_dirs.contains(&low) {
                        // 若该磁盘目录同时含内嵌 PE（如 plugin/），把目录里其余散文件数量一并计入。
                        if let Some(entry) = extra_dirs.get_mut(&low)
                            && let Ok(sub_rd) = std::fs::read_dir(&p)
                        {
                            let loose_n = sub_rd
                                .flatten()
                                .filter(|se| {
                                    let sp = se.path();
                                    !seen_paths.contains(&sp) && !embedded.iter().any(|g| g.exe == sp) && !crate::xp3::is_xp3(&sp)
                                })
                                .count();
                            entry.1 += loose_n;
                        }
                        continue;
                    }
                    // 普通磁盘目录（如 savedata、license、video、不含内嵌 PE 的 plugin 等）直接按磁盘目录保留。
                    let time = super::mtime(&meta);
                    extra_files.push(Item { name, kind: ItemKind::Dir, size: 0, count: None, time, loc: Loc::Path(p), tag: Tag::default() });
                    continue;
                }
                if seen_paths.contains(&p) || crate::xp3::is_xp3(&p) {
                    continue;
                }
                let time = super::mtime(&meta);
                extra_files.push(Item {
                    name: name.clone(),
                    kind: ItemKind::File,
                    size: meta.len(),
                    count: None,
                    time,
                    loc: Loc::Path(p),
                    tag: Tag::media(media_of(&name)),
                });
            }
        }
        for (low, (name, count)) in extra_dirs {
            if let Some(existing) = items.iter_mut().find(|i| matches!(i.kind, ItemKind::Dir | ItemKind::Group) && i.name.to_lowercase() == low) {
                existing.kind = ItemKind::Dir;
                existing.count = Some(existing.count.unwrap_or(0) + count);
            } else {
                let full = if dir.is_empty() { name.clone() } else { format!("{dir}/{name}") };
                items.push(Item {
                    name,
                    kind: ItemKind::Dir,
                    size: 0,
                    count: Some(count),
                    time: 0,
                    loc: Loc::Engine(Arc::new(KrkrLoc::Vfs { game: game.clone(), dir: full })),
                    tag: Tag::default(),
                });
            }
        }
        items.extend(extra_files);
        items.sort_by(|a, b| {
            let rank = |k: ItemKind| match k {
                ItemKind::Dir | ItemKind::Group => 0u8,
                ItemKind::Archive => 1,
                ItemKind::File => 2,
            };
            rank(a.kind).cmp(&rank(b.kind)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hxv4 没恢复出来的名字：目录名（整段一个哈希，只在最上面一层）、文件名标成哈希；恢复了的照常。
    #[test]
    fn hashed_names_are_marked() {
        let t = crate::samples::TempDir::new("hashed");
        let (dir, file) = ("0BDA8829D2C467B4", "A".repeat(64));
        let (in_dir, in_named) = (format!("{dir}/{file}"), format!("image/{file}"));
        let files: [(&str, &[u8], bool); 3] = [(&in_dir, b"1", false), (&in_named, b"2", false), ("image/bg.png", b"3", false)];
        crate::xp3::tests::create(&files, &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));
        let mut g = Game::open(Some(t.0.clone()), None).unwrap();
        let a = Arc::get_mut(&mut g.archives[0]).unwrap();
        for e in &mut a.entries {
            e.hashed = Hashed { dir: e.name.starts_with(dir), file: e.name.ends_with(&file) };
        }
        let g = Arc::new(g);
        let root = vfs_items(&g, "", &[]);
        assert_eq!(root.len(), 1);
        assert_eq!((root[0].name.as_str(), root[0].kind), ("data.xp3", ItemKind::Archive));
        let top = vfs_items(&g, "data.xp3", &[]);
        let tag = |list: &[Item], n: &str| list.iter().find(|i| i.name == n).unwrap().tag.clone();
        assert!(tag(&top, dir).hashed && !tag(&top, "image").hashed);
        let inside = vfs_items(&g, &format!("data.xp3/{dir}"), &[]);
        assert!(tag(&inside, &file).hashed && tag(&inside, &file).media == Media::Unknown);
        let image = vfs_items(&g, "data.xp3/image", &[]);
        assert!(tag(&image, &file).hashed && !tag(&image, "bg.png").hashed && tag(&image, "bg.png").media == Media::Image);
        // 封包视图一样。
        let arc = ArcRef::new(&g, &t.0.join("data.xp3"));
        assert!(tag(&archive_items(&arc, "").unwrap(), dir).hashed && tag(&archive_items(&arc, "image").unwrap(), &file).hashed);
        let _ = std::fs::remove_dir_all(&t.0);
    }

    /// `.dpak` 在目录里列为可展开组（`ItemKind::Group`），展开后包含自身与每张资源图（带 `.dref` 引用标注）且可直接解码为图片预览。
    #[test]
    fn dpak_expands_and_loads_embedded_images() {
        let t = crate::game::tests::make("dpak_group");
        let g = Arc::new(Game::open(Some(t.0.clone()), None).unwrap());
        let arc = ArcRef::new(&g, &t.0.join("data.xp3"));
        let ev = archive_items(&arc, "evimage").unwrap();
        let pack = ev.iter().find(|i| i.name == "ev01.dpak").unwrap();
        assert_eq!(pack.kind, ItemKind::Group);
        let cache = crate::compose::Cache::default();
        let Some(KrkrLoc::Dpak { arc, index, member, shown }) = pack.loc.engine::<KrkrLoc>() else {
            panic!("expected KrkrLoc::Dpak");
        };
        let kids = dpak_items(arc, *index, member, shown, &cache).unwrap();
        assert_eq!(kids.iter().map(|i| i.name.as_str()).collect::<Vec<_>>(), ["ev01.dpak", "a.png", "b.png"]);
        assert_eq!(kids[1].tag.media, Media::Image);
        assert_eq!(kids[1].tag.origin.as_ref().map(|o| o.label.as_str()), Some("ev01.dref"));
        let c = crate::browse::content::load(&g, &cache, &kids[1].loc, None, &vnab_core::Task::silent()).unwrap();
        match &c.body {
            vnab_core::browse::Body::Image(frames) => assert_eq!((frames.len(), frames[0].width, frames[0].height), (1, 2, 2)),
            other => panic!("expected Body::Image, got {other:?}"),
        }
        assert!(c.notes.iter().any(|n| n.contains("ev01.dpak")));
        assert!(c.notes.iter().any(|n| n.contains("ev01.dref")));
    }

    /// Hxv4 经非脚本途径（编号变体、名字池、分段、名单）恢复的名字标记为 `Refs::Unused` 且带来源说明；脚本直接引用与 exe 硬编码保持高亮。
    #[test]
    fn non_script_recovered_names_are_dimmed() {
        use vnab_core::browse::Refs;
        let t = crate::samples::TempDir::new("hxv4_dim");
        let files: [(&str, &[u8], bool); 6] = [
            ("image/from_script.png", b"1", false),
            ("image/from_num.png", b"2", false),
            ("image/from_pool.png", b"3", false),
            ("image/from_seg.png", b"4", false),
            ("image/from_list.png", b"5", false),
            ("image/hard_pool.png", b"6", false),
        ];
        crate::xp3::tests::create(&files, &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));
        let mut g = Game::open(Some(t.0.clone()), None).unwrap();
        let a = Arc::get_mut(&mut g.archives[0]).unwrap();
        let sources = [
            ("image/from_script.png", Some(Source::Script)),
            ("image/from_num.png", Some(Source::Numbered)),
            ("image/from_pool.png", Some(Source::Pool)),
            ("image/from_seg.png", Some(Source::Segments)),
            ("image/from_list.png", Some(Source::List)),
            ("image/hard_pool.png", Some(Source::Pool)),
        ];
        for e in &mut a.entries {
            if let Some((_, src)) = sources.iter().find(|(n, _)| *n == e.name) {
                e.named = *src;
            }
        }
        let g = Arc::new(g);
        let items = vfs_items(&g, "data.xp3/image", &[]);
        let get = |name: &str| items.iter().find(|i| i.name == name).unwrap().tag.clone();

        // Source::Script 保持亮色（Unknown，不附加非脚本来源标签）。
        assert_eq!(get("from_script.png").refs, Refs::Unknown);
        assert!(get("from_script.png").origin.is_none());

        // Numbered / Pool / Segments / List 均标为 Unused 并带来源标签与“未在脚本中找到直接引用”说明。
        for (name, src) in
            [("from_num.png", Source::Numbered), ("from_pool.png", Source::Pool), ("from_seg.png", Source::Segments), ("from_list.png", Source::List)]
        {
            let tag = get(name);
            assert_eq!(tag.refs, Refs::Unused, "{name}");
            let origin = tag.origin.expect(name);
            assert_eq!(origin.label, src.label());
            assert!(origin.detail.contains("未在脚本中找到直接引用") || origin.detail.contains("no direct reference found in scripts"), "{}", origin.detail);
        }

        // 封包视图同样对非脚本来源标 Unused。
        let arc = ArcRef::new(&g, &t.0.join("data.xp3"));
        let arc_items = archive_items(&arc, "image").unwrap();
        let arc_pool = arc_items.iter().find(|i| i.name == "from_pool.png").unwrap();
        assert_eq!(arc_pool.tag.refs, Refs::Unused);
        let arc_script = arc_items.iter().find(|i| i.name == "from_script.png").unwrap();
        assert_eq!(arc_script.tag.refs, Refs::Unknown);
    }

    /// 虚拟路径列表中：内容改动的 update 标 `update`，与原版逐字节一致的 update 标 `update · 同原版`（含同包重名）。
    #[test]
    fn vfs_update_same_as_base_badge() {
        let t = crate::samples::TempDir::new("vfs_upd_same");
        let startup = b"Storages.addAutoPath(\"scenario/\");\nStorages.addAutoPath(\"patch.xp3>\");\n";
        let d_files: [(&str, &[u8], bool); 5] = [
            ("startup.tjs", startup, false),
            ("scenario/changed.ks", b"old-line\r\n", false),
            ("scenario/same.ks", b"identical-line\r\n", false),
            ("scenario/dup_same.ks", b"same-in-arc\r\n", false),
            ("scenario/dup_same.ks", b"same-in-arc\r\n", false),
        ];
        let p_files: [(&str, &[u8], bool); 2] = [("changed.ks", b"new-line\r\n", false), ("same.ks", b"identical-line\r\n", false)];
        crate::xp3::tests::create(&d_files, &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));
        crate::xp3::tests::create(&p_files, &crate::keys::Scheme::Plain, &t.0.join("patch.xp3"));

        let g = Arc::new(Game::open(Some(t.0.clone()), None).unwrap());
        let items = vfs_items(&g, "data.xp3/scenario", &[]);
        let origin_of = |name: &str| items.iter().find(|i| i.name == name).unwrap().tag.origin.clone().expect(name);

        let changed = origin_of("changed.ks");
        assert_eq!(changed.label, "update");
        assert!(!changed.is_update_same());

        let same = origin_of("same.ks");
        assert!(same.is_update_same());
        assert_eq!(same.label, tr!("update · 同原版", "update · same"));

        let dup_same = origin_of("dup_same.ks");
        assert!(dup_same.is_update_same());
        assert_eq!(dup_same.label, tr!("update · 同原版", "update · same"));

        let (a_same, i_same) = g.find("scenario/same.ks").unwrap();
        assert_eq!(g.update_same_as_base(a_same, i_same), Some(true));
        let (a_chg, i_chg) = g.find("scenario/changed.ks").unwrap();
        assert_eq!(g.update_same_as_base(a_chg, i_chg), Some(false));
    }

    /// 虚拟路径中：内嵌 PE 保持原有磁盘目录层级（`plugin/krmovie.dll` 留在 `plugin` 文件夹，不平铺到根），封包统一使用 `ItemKind::Archive`。
    #[test]
    fn vfs_keeps_pe_in_folders_and_archives_as_archive_kind() {
        let t = crate::samples::TempDir::new("vfs_pe_dir");
        std::fs::create_dir_all(t.0.join("plugin")).unwrap();
        std::fs::write(t.0.join("AppConfig.tjs"), b"// cfg").unwrap();
        let exe_path = t.0.join("game.exe");
        let dll_path = t.0.join("plugin").join("krmovie.dll");
        std::fs::write(&exe_path, b"MZ").unwrap();
        std::fs::write(&dll_path, b"MZ").unwrap();
        crate::xp3::tests::create(&[("startup.tjs", b"1", false)], &crate::keys::Scheme::Plain, &t.0.join("data.xp3"));

        let g = Arc::new(Game::open(Some(t.0.clone()), None).unwrap());
        let mk_group = |p: &std::path::Path, rel: &str| crate::embedded::EmbeddedGroup {
            exe: p.to_path_buf(),
            exe_name: rel.to_owned(),
            storage: rel.to_owned(),
            files: vec![crate::embedded::EmbeddedFile {
                exe: p.to_path_buf(),
                exe_name: rel.to_owned(),
                name: "startup.tjs".to_owned(),
                source: "RCDATA".to_owned(),
                detail: "test".to_owned(),
                bytes: Arc::new(b"1".to_vec()),
                read_encoding: None,
                patch: crate::embedded::PatchTarget::ReadOnly,
                patch_note: None,
            }],
        };
        let embedded = vec![mk_group(&exe_path, "game.exe"), mk_group(&dll_path, "plugin\\krmovie.dll")];

        let root = vfs_items(&g, "", &embedded);
        let root_names: Vec<(&str, ItemKind)> = root.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert_eq!(root_names, [("plugin", ItemKind::Dir), ("data.xp3", ItemKind::Archive), ("AppConfig.tjs", ItemKind::File), ("game.exe", ItemKind::File)]);
        assert!(root.iter().all(|i| !i.name.contains('\\')));

        let plugin_dir = vfs_items(&g, "plugin", &embedded);
        let plugin_names: Vec<(&str, ItemKind)> = plugin_dir.iter().map(|i| (i.name.as_str(), i.kind)).collect();
        assert_eq!(plugin_names, [("krmovie.dll", ItemKind::File)]);
    }
}
