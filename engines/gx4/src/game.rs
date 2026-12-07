//! 打开游戏、列出封包与成员、组装预览内容。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::{
    Body, Content, Edit, EngineLoc, EngineSettings, Frame, Item, ItemKind, Loc, Media, MovieSource, Origin, Refs, Table, Tag,
    prop, prop_hint,
};
use vnab_core::engine::{Engine, Game};
use vnab_core::log::Cat;

use crate::pac::{self, PacArchive, Payload};
use crate::{qlz, spm, unity};

/// 基础包（作品差异时目录里的其它 `.pac` 也会一并索引）。
const BASE_PACS: [&str; 5] = ["SPM.pac", "Thumbnail.pac", "Visual.pac", "Stand_c.pac", "Voice.pac"];

struct Archive {
    path: PathBuf,
    /// 显示名（`Visual.pac` / `Update\VisualUpdate1.pac`）。
    label: String,
    stem: String,
    is_update: bool,
    pac: Arc<PacArchive>,
    index: HashMap<String, usize>,
}

/// 封包摘要（对命令行暴露）。
#[derive(Debug, Clone)]
pub struct ArchiveInfo {
    pub label: String,
    pub stem: String,
    pub path: PathBuf,
    pub entries: usize,
    pub size: u64,
    pub chain_ok: bool,
    pub is_update: bool,
}

/// 打开的游戏实例。
pub struct Gx4Game {
    root: PathBuf,
    archives: Vec<Archive>,
    /// 查询顺序：Update（倒序）在前，基础包在后。
    order: Vec<usize>,
    assets: OnceLock<Option<crate::assets::Assets>>,
}

/// 引擎内位置。
#[derive(Debug)]
pub struct Gx4Loc {
    root: PathBuf,
    path: PathBuf,
    /// `Some(name)` = 封包成员；`None` = 封包文件 / 普通文件。
    member: Option<String>,
    page: Option<usize>,
    label: String,
}

impl Gx4Loc {
    /// 构造一个封包成员位置。
    #[must_use]
    pub fn member(path: PathBuf, root: PathBuf, label: String, name: String) -> Self {
        Self { root, path, member: Some(name), page: None, label }
    }

    fn make_key(&self) -> String {
        match &self.member {
            Some(m) => format!("gx4:{}::{m}{}", self.path.display(), self.page.map_or_else(String::new, |i| format!("::page:{i}"))),
            None => format!("gx4:{}", self.path.display()),
        }
    }
}

impl EngineLoc for Gx4Loc {
    fn key(&self) -> String {
        self.make_key()
    }

    fn cache_key(&self) -> String {
        let meta = std::fs::metadata(&self.path).ok();
        let len = meta.as_ref().map_or(0, std::fs::Metadata::len);
        let t = meta
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        format!("{}@{len}@{t}", self.make_key())
    }

    fn name(&self) -> String {
        match &self.member {
            Some(m) => format!("{}\\{m}{}", self.label, self.page.map_or_else(String::new, |i| format!("\\page:{i}"))),
            None => self.label.clone(),
        }
    }

    fn file_name(&self) -> String {
        match &self.member {
            Some(m) => self.page.map_or_else(|| m.clone(), |i| trf!("{m} · 第 {i} 页", "{m} · page {i}")),
            None => self.label.rsplit('\\').next().unwrap_or(&self.label).to_owned(),
        }
    }

    fn is_container(&self) -> bool {
        (self.member.is_none() && self.path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pac")))
            || (self.member.is_some() && self.page.is_none() && self.label.to_ascii_lowercase().contains("spm"))
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        match &self.member {
            None => crate::fsread(&self.path),
            Some(name) => {
                let arc = PacArchive::open(&self.path)?;
                let i = arc.index_of(name).with_context(|| trf!("{} 里没有 {name}", "{} has no member {name}", self.label))?;
                let raw = arc.payload(i)?;
                if qlz::is_qlz(raw) { qlz::decompress(raw) } else { Ok(raw.to_vec()) }
            }
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

fn kind_rank(k: ItemKind) -> u8 {
    match k {
        ItemKind::Dir => 3,
        ItemKind::Group => 2,
        ItemKind::Archive => 1,
        ItemKind::File => 0,
    }
}

/// `AudioClip` 的码流 [offset, len)（流式 `m_Resource` 优先，其次内联 `m_AudioData`）。
fn audio_stream_range(v: &unity::Value) -> Option<(usize, usize)> {
    let res = v.get("m_Resource")?;
    let off = res.get("m_Offset").or_else(|| res.get("offset")).and_then(unity::Value::as_i64)?;
    let size = res.get("m_Size").or_else(|| res.get("size")).and_then(unity::Value::as_i64)?;
    Some((usize::try_from(off).ok()?, usize::try_from(size).ok()?))
}

fn as_f64(v: &unity::Value) -> Option<f64> {
    match v {
        unity::Value::Float(f) => Some(f64::from(*f)),
        unity::Value::Double(d) => Some(*d),
        other => other.as_i64().map(|i| i as f64),
    }
}

impl Gx4Game {
    /// 打开游戏目录。
    pub fn open(root: &Path) -> Result<Self> {
        Self::build(root, &Task::silent())
    }

    /// 打开游戏目录（带进度）。
    pub fn open_task(root: &Path, task: &Task) -> Result<Self> {
        Self::build(root, task)
    }

    fn build(root: &Path, task: &Task) -> Result<Self> {
        let root = root.to_path_buf();
        let mut candidates: Vec<(PathBuf, String, bool)> = Vec::new();

        for name in BASE_PACS {
            let p = root.join(name);
            if p.is_file() {
                candidates.push((p, name.to_owned(), false));
            }
        }
        if let Ok(rd) = std::fs::read_dir(&root) {
            let mut extra: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac"))
                        && !BASE_PACS.iter().any(|b| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case(b)))
                })
                .collect();
            extra.sort();
            for p in extra {
                let label = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                candidates.push((p, label, false));
            }
        }
        let upd = root.join("Update");
        if upd.is_dir()
            && let Ok(rd) = std::fs::read_dir(&upd)
        {
            let mut list: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac")))
                .collect();
            list.sort();
            for p in list {
                let label = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                candidates.push((p, format!("Update\\{label}"), true));
            }
        }

        task.stage(tr!("索引 GX4 封包", "Indexing GX4 archives"), candidates.len() as u64);
        let mut archives = Vec::new();
        for (path, label, is_update) in candidates {
            task.check()?;
            task.detail(label.clone());
            let pac = match PacArchive::open(&path) {
                Ok(a) => Arc::new(a),
                Err(e) => {
                    task.warn(Cat::Read, trf!("{label}：跳过（{e}）", "{label}: skipped ({e})"));
                    task.advance(1);
                    continue;
                }
            };
            let stem = Path::new(&label).file_stem().map_or_else(String::new, |s| s.to_string_lossy().into_owned());
            let index = pac
                .entries()
                .iter()
                .enumerate()
                .map(|(i, e)| (e.name.to_ascii_lowercase(), i))
                .collect();
            archives.push(Archive { path, label, stem, is_update, pac, index });
            task.advance(1);
        }
        task.end_quiet();

        let mut order: Vec<usize> = Vec::with_capacity(archives.len());
        let mut updates: Vec<usize> = (0..archives.len()).filter(|&i| archives[i].is_update).collect();
        updates.sort_by(|&a, &b| archives[b].label.cmp(&archives[a].label));
        order.extend(updates);
        order.extend((0..archives.len()).filter(|&i| !archives[i].is_update));

        Ok(Self { root, archives, order, assets: OnceLock::new() })
    }

    fn archive_by_path(&self, path: &Path) -> Option<&Archive> {
        self.archives.iter().find(|a| a.path == path)
    }

    /// 已索引封包摘要（基础包在前，Update 在后）。
    #[must_use]
    pub fn archives(&self) -> Vec<ArchiveInfo> {
        self.archives
            .iter()
            .map(|a| ArchiveInfo {
                label: a.label.clone(),
                stem: a.stem.clone(),
                path: a.path.clone(),
                entries: a.pac.len(),
                size: a.pac.file_size(),
                chain_ok: a.pac.chain_ok(),
                is_update: a.is_update,
            })
            .collect()
    }

    /// 按封包名 / stem 找摘要。
    #[must_use]
    pub fn archive(&self, name: &str) -> Option<ArchiveInfo> {
        let want = name.to_ascii_lowercase().replace('\\', "/");
        let want_stem = want.trim_end_matches(".pac").to_owned();
        self.archives().into_iter().find(|a| {
            let label = a.label.to_ascii_lowercase().replace('\\', "/");
            label == want || a.stem.to_ascii_lowercase() == want_stem
        })
    }

    /// 概览行（`vnab gx4 info`）。
    #[must_use]
    pub fn describe(&self) -> Vec<String> {
        let mut out = vec![format!("{}: {}", tr!("游戏目录", "Game directory"), self.root.display())];
        let base = self.archives.iter().filter(|a| !a.is_update).count();
        let upd = self.archives.iter().filter(|a| a.is_update).count();
        let total: usize = self.archives.iter().map(|a| a.pac.len()).sum();
        out.push(trf!("{}: {base} + {upd} 个补丁包", "{}: {base} + {upd} update archives", tr!("封包", "Archives")));
        out.push(format!("{}: {total}", tr!("条目合计", "Entries")));
        for a in &self.archives {
            out.push(trf!(
                "  {:<26} {:>6} 条  {:>10}  {}{}", "  {:<26} {:>6} entries  {:>10}  {}{}",
                a.label,
                a.pac.len(),
                vnab_core::log::size(a.pac.file_size()),
                if a.pac.chain_ok() { "" } else { tr!("链异常 ", "invalid chain ") },
                if a.is_update { tr!("（update 优先）", " (update takes priority)") } else { "" }
            ));
        }
        out
    }

    fn member_media(&self, ai: usize, _ei: usize) -> Media {
        let stem = self.archives[ai].stem.to_ascii_lowercase();
        if stem.contains("voice") || stem.contains("bgm") || stem.contains("se") {
            Media::Audio
        } else if stem.contains("visual") || stem.contains("stand") || stem.contains("thumb") || stem.contains("system") {
            Media::Image
        } else if stem.contains("spm") {
            Media::Data
        } else {
            Media::Unknown
        }
    }

    fn member_item(&self, ai: usize, ei: usize) -> Option<Item> {
        let a = self.archives.get(ai)?;
        let e = a.pac.entries().get(ei)?;
        let mut tag = Tag::media(self.member_media(ai, ei));
        if a.is_update {
            tag.origin = Some(Origin::update(a.label.clone(), false));
        } else if self.is_overridden(&e.name) {
            tag.refs = Refs::Unused;
            tag.origin = Some(Origin::update(tr!("被 Update 覆盖", "overridden by Update"), false));
        }
        Some(Item {
            name: e.name.clone(),
            kind: ItemKind::File,
            size: e.length,
            count: None,
            time: 0,
            loc: Loc::Engine(Arc::new(Gx4Loc {
                root: self.root.clone(),
                path: a.path.clone(),
                member: Some(e.name.clone()),
                page: None,
                label: a.label.clone(),
            })),
            tag,
        })
    }

    fn archive_items(&self, path: &Path) -> Result<Vec<Item>> {
        let ai = self.archives.iter().position(|a| a.path == path)
            .with_context(|| trf!("封包未索引：{}", "archive not indexed: {}", path.display()))?;
        let mut items = Vec::with_capacity(self.archives[ai].pac.len());
        for ei in 0..self.archives[ai].pac.len() {
            if let Some(item) = self.member_item(ai, ei) {
                items.push(item);
            }
        }
        items.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(items)
    }

    fn archive_content(&self, arc: &Archive, key: String, name: String) -> Content {
        let mut lines = vec![
            trf!("{}（{}）", "{} ({})", arc.label, tr!("GX4 封包", "GX4 archive")),
            format!("{}: {}", tr!("条目", "Entries"), arc.pac.len()),
            format!("{}: {:?}", tr!("条目域", "Entry layout"), arc.pac.variant()),
            format!("{}: {}", tr!("链自检", "Chain check"), if arc.pac.chain_ok() { "OK" } else { "FAIL" }),
            format!("{}: {}", tr!("文件大小", "File size"), vnab_core::log::size(arc.pac.file_size())),
        ];
        if arc.is_update {
            lines.push(tr!("来源：Update 覆盖包（优先于基础包）", "Origin: Update overlay").to_owned());
        }
        Content {
            key,
            name,
            bytes: Arc::new(Vec::new()),
            info: trf!("GX4 PAC · {} 条", "GX4 PAC · {} entries", arc.pac.len()),
            notes: vec![prop(tr!("变体", "Variant"), format!("{:?}", arc.pac.variant()))],
            body: Body::Info(lines),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        }
    }

    /// 按覆盖优先级找出最终生效的封包下标（Update 倒序优先）。
    fn winning_archive(&self, key: &str) -> Option<usize> {
        self.order.iter().copied().find(|&ai| self.archives[ai].index.contains_key(key))
    }

    fn atlas_frame(&self, name: &str) -> Result<Frame> {
        if let Some(assets) = self.assets.get_or_init(|| crate::assets::Assets::open(&self.root).ok())
            && assets.has(name)
        {
            return assets.frame(name);
        }
        let stem = name.rsplit(['/', '\\']).next().unwrap_or(name).trim_end_matches(".png");
        let key = stem.to_ascii_lowercase();
        let ai = self.order.iter().copied().find(|&i| {
            let archive = &self.archives[i];
            let kind = archive.stem.to_ascii_lowercase();
            !kind.contains("spm") && !kind.contains("voice") && archive.index.contains_key(&key)
        }).with_context(|| trf!("图集 {name} 不在 resources.assets 或图像 PAC 中", "atlas {name} not found in resources.assets or image PAC"))?;
        let a = &self.archives[ai];
        render_member_frame(&self.root, &a.label, stem)
    }

    /// 基础包成员是否被某个 Update 包顶掉。
    fn is_overridden(&self, name: &str) -> bool {
        let key = name.to_ascii_lowercase();
        match self.winning_archive(&key) {
            Some(ai) => self.archives[ai].is_update,
            None => false,
        }
    }

    fn list_dir(&self, dir: &Path) -> Result<Vec<Item>> {
        let rd = std::fs::read_dir(dir).with_context(|| dir.display().to_string())?;
        let mut items = Vec::new();
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().into_owned();
            if p.is_dir() {
                items.push(Item {
                    name,
                    kind: ItemKind::Dir,
                    size: 0,
                    count: None,
                    time: 0,
                    loc: Loc::Path(p),
                    tag: Tag::default(),
                });
                continue;
            }
            let size = e.metadata().map_or(0, |m| m.len());
            let is_pac = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac"));
            if is_pac && crate::head16(&p).is_some_and(|h| pac::probe_head(&h)) {
                let count = PacArchive::open(&p).ok().map(|a| a.len());
                items.push(Item {
                    name,
                    kind: ItemKind::Archive,
                    size,
                    count,
                    time: 0,
                    loc: Loc::Path(p),
                    tag: Tag::default(),
                });
                continue;
            }
            let video = crate::head16(&p).is_some_and(|h| h.starts_with(unity::BUNDLE_MAGIC));
            items.push(Item {
                name,
                kind: ItemKind::File,
                size,
                count: None,
                time: 0,
                loc: Loc::Path(p),
                tag: Tag::media(if video { Media::Video } else { Media::Binary }),
            });
        }
        items.sort_by(|a, b| kind_rank(b.kind).cmp(&kind_rank(a.kind)).then_with(|| a.name.cmp(&b.name)));
        Ok(items)
    }

    fn load_member(&self, arc: &Archive, name: &str, page_override: Option<usize>, task: &Task) -> Result<Content> {
        let ei = arc
            .index
            .get(&name.to_ascii_lowercase())
            .copied()
            .with_context(|| trf!("{} 里没有 {name}", "{} has no member {name}", arc.label))?;
        let entry = &arc.pac.entries()[ei];
        let raw = arc.pac.payload(ei)?;
        let (bytes, container) = if qlz::is_qlz(raw) {
            (qlz::decompress(raw)?, "QuickLZ")
        } else {
            (raw.to_vec(), "")
        };
        task.check()?;

        let key = format!("gx4:{}::{name}{}", arc.path.display(), page_override.map_or_else(String::new, |i| format!("::page:{i}")));
        let mut notes = vec![
            prop(tr!("封包", "Archive"), arc.label.clone()),
            prop(tr!("偏移", "Offset"), format!("0x{:X}", entry.offset)),
            prop(tr!("长度", "Length"), vnab_core::log::size(entry.length)),
        ];
        if !container.is_empty() {
            notes.push(prop_hint(tr!("容器", "Container"), container, tr!("GX4 QLZ 9 字节头（0x5F = QuickLZ level 1）", "GX4 QLZ 9-byte header (0x5F = QuickLZ level 1)")));
        }
        if arc.is_update {
            notes.push(prop(tr!("来源", "Origin"), tr!("Update 覆盖包", "Update overlay")));
        }
        if arc.label.eq_ignore_ascii_case("Thumbnail.pac")
            && let Some(original) = name.strip_prefix("T_")
            && let Some(visual) = self.archives.iter().find(|a| a.label.eq_ignore_ascii_case("Visual.pac"))
        {
            let sources: Vec<String> = [original.to_owned(), format!("Z{original}")]
                .into_iter()
                .filter(|candidate| visual.index.contains_key(&candidate.to_ascii_lowercase()))
                .collect();
            if !sources.is_empty() {
                notes.push(prop(
                    tr!("高清原图", "Full-resolution source"),
                    format!("Visual.pac → {}", sources.join(" / ")),
                ));
            }
        }

        match pac::sniff(&bytes) {
            Payload::Bundle => self.load_bundle(&bytes, name, key, notes, task),
            Payload::Spm => {
                let s = spm::parse(&bytes).context(tr!("SPM 解析失败", "SPM parse failed"))?;
                notes.push(prop("SPM", s.version.clone()));
                let chips: i32 = s.pages.iter().map(|p| p.chips.max(0)).sum();
                notes.push(prop(
                    tr!("页 / 切片 / 动画", "Pages / chips / anims"),
                    format!("{} / {chips} / {}", s.pages.len(), s.anims.len()),
                ));
                let lines = s.summary();
                let rows: Vec<(usize, Vec<String>)> = s.rows().into_iter().enumerate().collect();
                let table = Table::grid(
                    vec![
                        tr!("类型", "Kind").to_owned(),
                        tr!("名字 / 下标", "Name / index").to_owned(),
                        tr!("尺寸", "Size").to_owned(),
                        tr!("细节", "Detail").to_owned(),
                    ],
                    rows,
                );
                let page = page_override.or_else(|| s.pages.iter().position(|p| !p.chip_rows.is_empty()));
                let layered = page.map(|i| crate::spm_view::build(&s, i, |image| self.atlas_frame(image).map(Arc::new)));
                let body = match layered {
                    Some(Ok(l)) => {
                        notes.push(prop(tr!("预览页", "Preview page"), page.unwrap_or_default()));
                        Body::Layered(l)
                    }
                    Some(Err(err)) => {
                        notes.push(prop(tr!("图集合成", "Atlas composition"), format!("{err:#}")));
                        Body::text(lines, Some(table))
                    }
                    None => Body::text(lines, Some(table)),
                };
                Ok(Content {
                    key,
                    name: page_override.map_or_else(|| name.to_owned(), |i| trf!("{name} · 第 {i} 页", "{name} · page {i}")),
                    bytes: Arc::new(bytes),
                    info: trf!("{} · {} 页 · {} 动画", "{} · {} pages · {} animations", s.version, s.pages.len(), s.anims.len()),
                    notes,
                    body,
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: None,
                })
            }
            other => {
                notes.push(prop(tr!("负载", "Payload"), format!("{other:?}")));
                Ok(Content {
                    key,
                    name: name.to_owned(),
                    bytes: Arc::new(bytes),
                    info: format!("{} · {}", tr!("未知负载", "Unknown payload"), vnab_core::log::size(entry.length)),
                    notes,
                    body: Body::Info(Vec::new()),
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: None,
                })
            }
        }
    }

    fn load_bundle(&self, bytes: &[u8], name: &str, key: String, mut notes: Vec<String>, task: &Task) -> Result<Content> {
        let bundle = unity::Bundle::parse(bytes)?;
        notes.push(prop(
            tr!("束", "Bundle"),
            trf!(
                "UnityFS v{} · {} · {} 块 · {} 节点", "UnityFS v{} · {} · {} blocks · {} nodes",
                bundle.version,
                bundle.revision,
                bundle.blocks.len(),
                bundle.nodes.len()
            ),
        ));
        let ser_bytes = bundle.serialized()?;
        let ser = unity::Serialized::parse(ser_bytes)?;
        task.check()?;
        let inspect = Some(Box::new(unity::inspect(&bundle, &ser)));

        let pick = |want: i32| ser.objects.iter().find(|o| ser.type_of(o).is_some_and(|t| t.class_id == want));
        let chosen = pick(unity::class_id::TEXTURE2D)
            .or_else(|| pick(unity::class_id::SPRITE))
            .or_else(|| pick(unity::class_id::AUDIO_CLIP))
            .or_else(|| pick(unity::class_id::VIDEO_CLIP))
            .or_else(|| {
                ser.objects
                    .iter()
                    .find(|o| ser.type_of(o).is_some_and(|t| t.class_id != unity::class_id::ASSET_BUNDLE))
            });

        let Some(obj) = chosen else {
            notes.push(prop(tr!("对象", "Objects"), ser.objects.len()));
            return Ok(Content {
                key,
                name: name.to_owned(),
                bytes: Arc::new(bytes.to_vec()),
                info: tr!("空资产束", "Empty bundle").to_owned(),
                notes,
                body: Body::Info(Vec::new()),
                edit: None,
                merged: None,
                diff: None,
                inspect: inspect.clone(),
            });
        };
        let ser_type = ser.type_of(obj).context(tr!("对象类型缺失", "object type missing"))?;
        notes.push(prop(
            tr!("对象", "Object"),
            format!("{} #{}", unity::class_id::label(ser_type.class_id), obj.path_id),
        ));
        let Some(node) = &ser_type.node else {
            notes.push(prop(tr!("类型树", "Type tree"), tr!("缺失（只列对象）", "missing (listing only)")));
            return Ok(Content {
                key,
                name: name.to_owned(),
                bytes: Arc::new(bytes.to_vec()),
                info: format!("{} · {}", unity::class_id::label(ser_type.class_id), vnab_core::log::size(u64::from(obj.size))),
                notes,
                body: Body::Info(Vec::new()),
                edit: None,
                merged: None,
                diff: None,
                inspect: inspect.clone(),
            });
        };
        let value = unity::read_object(node, ser.object_bytes(ser_bytes, obj)?)?;
        let stream = bundle.stream().map(|(_, d)| d);

        match ser_type.class_id {
            unity::class_id::TEXTURE2D | unity::class_id::SPRITE => {
                let tex = unity::texture(&value, stream)?;
                notes.push(prop(tr!("尺寸", "Size"), format!("{}×{}", tex.width, tex.height)));
                notes.push(prop(tr!("格式", "Format"), unity::format_label(tex.format)));
                if tex.mips > 1 {
                    notes.push(prop("Mip", tex.mips));
                }
                let pixels = unity::decode_rgba(&tex)?;
                let frame = Frame { width: tex.width, height: tex.height, channels: 4, pixels, delay_ms: 0 };
                Ok(Content {
                    key,
                    name: name.to_owned(),
                    bytes: Arc::new(bytes.to_vec()),
                    info: format!("{} · {}×{}", unity::format_label(tex.format), tex.width, tex.height),
                    notes,
                    body: Body::Image(vec![frame]),
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: inspect.clone(),
                })
            }
            unity::class_id::AUDIO_CLIP => {
                let freq = value.get("m_Frequency").and_then(unity::Value::as_i64).unwrap_or(0);
                let ch = value.get("m_Channels").and_then(unity::Value::as_i64).unwrap_or(0);
                let len = value.get("m_Length").and_then(as_f64);
                notes.push(prop(tr!("采样", "Sample"), format!("{freq} Hz · {ch} ch")));
                if let Some(l) = len {
                    notes.push(prop(tr!("时长", "Length"), format!("{l:.2} s")));
                }
                let fsb_bytes = stream
                    .and_then(|data| audio_stream_range(&value).and_then(|(off, size)| data.get(off..off.checked_add(size)?)))
                    .or_else(|| value.get("m_AudioData").and_then(unity::Value::as_bytes));
                let body = if let Some(fsb_bytes) = fsb_bytes {
                    match crate::fsb::parse(fsb_bytes).and_then(|h| {
                        notes.push(prop("FSB5", h.summary()));
                        let ogg = crate::fsb::to_ogg(fsb_bytes)?;
                        let (audio, format) = vnab_core::media::decode_audio(&ogg)?;
                        notes.push(prop(tr!("编解码", "Codec"), format));
                        Ok(audio)
                    }) {
                        Ok(audio) => Body::Audio(Arc::new(audio)),
                        Err(err) => Body::Info(vec![format!("{}: {err:#}", tr!("音频解码失败", "Audio decoding failed"))]),
                    }
                } else {
                    Body::Info(vec![tr!("AudioClip 没有可读码流", "AudioClip has no readable stream").to_owned()])
                };
                Ok(Content {
                    key,
                    name: name.to_owned(),
                    bytes: Arc::new(bytes.to_vec()),
                    info: format!("AudioClip · {freq} Hz · {ch} ch"),
                    notes,
                    body,
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: inspect.clone(),
                })
            }
            unity::class_id::VIDEO_CLIP => {
                let res = value.get("m_ExternalResources");
                let off = res.and_then(|r| r.get("m_Offset")).and_then(unity::Value::as_i64).unwrap_or(0);
                let size = res.and_then(|r| r.get("m_Size")).and_then(unity::Value::as_i64).unwrap_or(0);
                let frames = value.get("m_FrameCount").and_then(unity::Value::as_i64).unwrap_or(0);
                let fps = value.get("m_FrameRate").and_then(as_f64).unwrap_or(0.0);
                notes.push(prop(tr!("帧", "Frames"), format!("{frames} @ {fps:.0} fps")));
                if let Some(stream) = stream {
                    let s = usize::try_from(off).unwrap_or(0);
                    let l = usize::try_from(size).unwrap_or(0);
                    if let Some(slice) = stream.get(s..s.saturating_add(l)) {
                        let kind = if slice.get(4..8) == Some(b"ftyp") { "mp4" } else { "raw" };
                        notes.push(prop(tr!("码流", "Stream"), trf!("{}（{kind}）", "{} ({kind})", vnab_core::log::size(l as u64))));
                        return Ok(Content {
                            key,
                            name: name.to_owned(),
                            bytes: Arc::new(bytes.to_vec()),
                            info: trf!("VideoClip · {frames} 帧", "VideoClip · {frames} frames"),
                            notes,
                            body: Body::Video(MovieSource::Bytes(Arc::new(slice.to_vec()))),
                            edit: None,
                            merged: None,
                            diff: None,
                            inspect: inspect.clone(),
                        });
                    }
                }
                notes.push(prop(tr!("码流", "Stream"), tr!("缺失", "missing")));
                Ok(Content {
                    key,
                    name: name.to_owned(),
                    bytes: Arc::new(bytes.to_vec()),
                    info: "VideoClip".to_owned(),
                    notes,
                    body: Body::Info(Vec::new()),
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: inspect.clone(),
                })
            }
            other => Ok(Content {
                key,
                name: name.to_owned(),
                bytes: Arc::new(bytes.to_vec()),
                info: format!("{} · {}", unity::class_id::label(other), vnab_core::log::size(u64::from(obj.size))),
                notes,
                body: Body::Info(Vec::new()),
                edit: None,
                merged: None,
                diff: None,
                inspect,
            }),
        }
    }
}

/// 只解码一个成员的贴图（图库用；不构造 `Content`）。
pub fn render_member_frame(root: &Path, label: &str, name: &str) -> Result<Frame> {
    let path = root.join(label.replace('\\', "/"));
    let arc = PacArchive::open(&path)?;
    render_pac_member_frame(&arc, name)
}

/// Decode from an already indexed PAC, so a gallery page can reuse its mmap and member table.
pub(crate) fn render_pac_member_frame(arc: &PacArchive, name: &str) -> Result<Frame> {
    let i = arc.index_of(name).with_context(|| trf!("封包里没有 {name}", "archive has no member {name}"))?;
    let raw = arc.payload(i)?;
    let data = if qlz::is_qlz(raw) { qlz::decompress(raw)? } else { raw.to_vec() };
    let bundle = unity::Bundle::parse(&data)?;
    let ser_bytes = bundle.serialized()?;
    let ser = unity::Serialized::parse(ser_bytes)?;
    let stream = bundle.stream().map(|(_, d)| d);
    let pick = |want: i32| {
        ser.objects
            .iter()
            .find(|o| ser.type_of(o).is_some_and(|t| t.class_id == want))
    };
    // 优先 Texture2D：Sprite 只有名字与矩形，没有像素尺寸
    let obj = pick(unity::class_id::TEXTURE2D)
        .or_else(|| pick(unity::class_id::SPRITE))
        .context(tr!("束里没有贴图对象", "bundle has no texture object"))?;
    let node = ser.type_of(obj).and_then(|t| t.node.as_ref()).context(tr!("类型树缺失", "type tree missing"))?;
    let value = unity::read_object(node, ser.object_bytes(ser_bytes, obj)?)?;
    let tex = unity::texture(&value, stream)?;
    let pixels = unity::decode_rgba(&tex)?;
    Ok(Frame { width: tex.width, height: tex.height, channels: 4, pixels, delay_ms: 0 })
}

impl Game for Gx4Game {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::Gx4Engine
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn children(&self, loc: &Loc, _settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            Loc::Path(p) => {
                if p.is_dir() {
                    return self.list_dir(p);
                }
                if self.is_archive(p) {
                    return self.archive_items(p);
                }
                Ok(Vec::new())
            }
            Loc::Engine(dyn_loc) => {
                let Some(gx) = dyn_loc.as_any().downcast_ref::<Gx4Loc>() else {
                    return Ok(Vec::new());
                };
                if let Some(name) = &gx.member {
                    if gx.page.is_some() || !gx.label.to_ascii_lowercase().contains("spm") {
                        return Ok(Vec::new());
                    }
                    let bytes = gx.read()?;
                    let spm = spm::parse(&bytes)?;
                    return Ok(spm.pages.iter().enumerate().map(|(i, page)| Item {
                        name: trf!("第 {i:03} 页 · {}×{} · {} 切片", "page {i:03} · {}×{} · {} chips", page.width, page.height, page.chip_rows.len()),
                        kind: ItemKind::File,
                        size: 0,
                        count: None,
                        time: 0,
                        loc: Loc::Engine(Arc::new(Gx4Loc {
                            root: self.root.clone(), path: gx.path.clone(), member: Some(name.clone()), page: Some(i), label: gx.label.clone(),
                        })),
                        tag: Tag::media(Media::Image),
                    }).collect());
                }
                self.archive_items(&gx.path)
            }
        }
    }

    fn children_task(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> Result<Vec<Item>> {
        task.check()?;
        let items = self.children(loc, settings)?;
        task.advance(items.len() as u64);
        Ok(items)
    }

    fn is_archive(&self, path: &Path) -> bool {
        path.extension().is_some_and(|x| x.eq_ignore_ascii_case("pac"))
            && crate::head16(path).is_some_and(|h| pac::probe_head(&h))
    }

    fn load(&self, loc: &Loc, _settings: &EngineSettings, task: &Task) -> Result<Content> {
        match loc {
            Loc::Engine(dyn_loc) => {
                let Some(gx) = dyn_loc.as_any().downcast_ref::<Gx4Loc>() else {
                    anyhow::bail!("{}", tr!("位置类型不符", "unexpected location type"));
                };
                match &gx.member {
                    Some(name) => {
                        let arc = self.archive_by_path(&gx.path).context(tr!("封包未索引", "archive not indexed"))?;
                        self.load_member(arc, name, gx.page, task)
                    }
                    None => {
                        let arc = self.archive_by_path(&gx.path).context(tr!("封包未索引", "archive not indexed"))?;
                        Ok(self.archive_content(arc, gx.make_key(), gx.file_name()))
                    }
                }
            }
            Loc::Path(p) => {
                if self.is_archive(p) {
                    let arc = self.archive_by_path(p).context(tr!("封包未索引", "archive not indexed"))?;
                    let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    return Ok(self.archive_content(arc, format!("gx4:{}", p.display()), name));
                }
                let bytes = crate::fsread(p)?;
                if unity::Bundle::parse(&bytes).is_ok() {
                    let name = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                    return self.load_bundle(&bytes, &name, format!("gx4:{}", p.display()), Vec::new(), task);
                }
                Ok(Content {
                    key: format!("gx4:{}", p.display()),
                    name: p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()),
                    bytes: Arc::new(bytes),
                    info: String::new(),
                    notes: Vec::new(),
                    body: Body::Info(Vec::new()),
                    edit: None,
                    merged: None,
                    diff: None,
                    inspect: None,
                })
            }
        }
    }

    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn vnab_core::engine::Gallery>>> {
        Ok(Some(crate::gallery::create(&self.root, &self.archives(), task)?))
    }

    fn analyze(&self) -> Vec<(String, String)> {
        let base = self.archives.iter().filter(|a| !a.is_update).count();
        let upd = self.archives.iter().filter(|a| a.is_update).count();
        let entries: usize = self.archives.iter().map(|a| a.pac.len()).sum();
        let overridden = self
            .archives
            .iter()
            .filter(|a| !a.is_update)
            .flat_map(|a| a.pac.entries().iter())
            .filter(|e| self.is_overridden(&e.name))
            .count();
        vec![
            (tr!("封包", "Archives").to_owned(), format!("{base} + {upd} update")),
            (tr!("条目", "Entries").to_owned(), entries.to_string()),
            (tr!("被 Update 覆盖", "Overridden by Update").to_owned(), overridden.to_string()),
            (
                tr!("索引顺序", "Lookup order").to_owned(),
                self.order
                    .iter()
                    .map(|&i| self.archives[i].label.as_str())
                    .collect::<Vec<_>>()
                    .join(" → "),
            ),
        ]
    }

    fn item_tools(&self, item: &Item, _settings: &EngineSettings) -> Vec<vnab_core::browse::Tool> {
        use vnab_core::browse::{Produces, Tool};
        if let Loc::Path(path) = &item.loc
            && matches!(item.tag.media, Media::Video)
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("dat"))
        {
            let relative = path.strip_prefix(&self.root).unwrap_or(path).to_string_lossy().replace('/', "\\");
            return vec![Tool::new(
                tr!("导出影片", "Export movie"), "→ workplace\\gx4\\movie",
                vec!["movie".into(), "--name".into(), relative],
            ).produces(Produces::Original)];
        }
        let Loc::Engine(dyn_loc) = &item.loc else { return Vec::new() };
        let Some(gx) = dyn_loc.as_any().downcast_ref::<Gx4Loc>() else {
            return Vec::new();
        };
        let Some(member) = &gx.member else { return Vec::new() };
        let mut base = vec![
            "extract".to_owned(),
            gx.label.clone(),
            "--name".to_owned(),
            member.clone(),
        ];
        let mut raw = base.clone();
        raw.push("--raw".into());
        let mut out = vec![
            Tool::new(tr!("导出原件", "Export raw member"), "→ workplace\\gx4", raw)
                .produces(Produces::Original),
        ];
        if matches!(item.tag.media, Media::Image) {
            base.push("--png".into());
            out.push(
                Tool::new(tr!("导出 PNG", "Export as PNG"), "→ workplace\\gx4", base)
                    .produces(Produces::Png),
            );
        }
        if matches!(item.tag.media, Media::Audio) {
            let mut args = vec!["extract".to_owned(), gx.label.clone(), "--name".to_owned(), member.clone()];
            args.push("--wav".into());
            out.push(Tool::new(tr!("导出 WAV", "Export as WAV"), "→ workplace\\gx4", args).produces(Produces::Wav));
        }
        out
    }

    fn tools(&self, _settings: &EngineSettings) -> Vec<vnab_core::browse::Tool> {
        use vnab_core::browse::{Produces, Tool};
        vec![
            Tool::new(
                tr!("导出全部成员（原件）", "Export all members (raw)"),
                "→ workplace\\gx4",
                vec!["extract".into(), "--raw".into()],
            )
            .group(tr!("导出", "Export"))
            .produces(Produces::Original),
            Tool::new(
                tr!("导出全部贴图（PNG）", "Export all textures (PNG)"),
                "→ workplace\\gx4",
                vec!["extract".into(), "--png".into()],
            )
            .group(tr!("导出", "Export"))
            .produces(Produces::Png),
            Tool::new(
                tr!("导出全部语音（WAV）", "Export all voices (WAV)"),
                "→ workplace\\gx4",
                vec!["extract".into(), "--wav".into()],
            )
            .group(tr!("导出", "Export"))
            .produces(Produces::Wav),
            Tool::new(
                tr!("自检封包", "Verify archives"),
                tr!("条目链、块表、对象表", "Entry chain, block & object tables"),
                vec!["verify".into()],
            )
            .group(tr!("信息", "Info"))
            .info(),
        ]
    }

    fn rebuild(&self, _edit: &Edit, _text: &str, _settings: &EngineSettings, _task: &Task) -> Result<String> {
        anyhow::bail!("{}", tr!("GX4 封包暂不支持回编", "GX4 archives do not support rebuilding yet"))
    }
}




