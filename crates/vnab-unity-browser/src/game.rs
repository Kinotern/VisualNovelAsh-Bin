//! Filesystem -> Unity -> UnityFS nodes -> SerializedFile classes -> objects.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, EngineLoc, EngineSettings, Frame, Item, ItemKind, Loc, Media, MovieSource, Tag, Tool, prop};
use vnab_core::engine::{Engine, Game};
use vnab_unity as unity;

use crate::{bundle::Bundle, cri};

#[path = "pathid.rs"]
mod pathid;

#[derive(Debug, Clone, Copy)]
enum Place {
    Node(usize),
    Class { node: usize, id: i32 },
    PathIds(usize),
    CriWave(cri::Wave),
    Object { node: usize, index: usize },
}

fn location_key(engine: &str, path: &Path, place: Place) -> String {
    format!("{engine}:{}:{place:?}", path.display())
}

type ParsedSlot = Arc<Mutex<Option<(PathBuf, usize, Arc<Parsed>)>>>;

#[derive(Debug)]
struct UnityLoc {
    root: PathBuf,
    path: PathBuf,
    place: Place,
    label: String,
    file_name: String,
    container: bool,
    cache: ParsedSlot,
    adapter: &'static crate::Adapter,
}

pub fn is_bundle(path: &Path, profiles: &[crate::bundle::CryptoProfile]) -> bool {
    if profiles.iter().any(|p| p.header.is_some()) && path.extension().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("nvldata")) {
        return true;
    }
    use std::io::Read;
    std::fs::File::open(path)
        .ok()
        .and_then(|mut f| {
            let mut magic = [0; 8];
            f.read_exact(&mut magic).ok().map(|_| magic)
        })
        .is_some_and(|magic| {
            &magic == b"UnityFS\0"
                || profiles.iter().any(|p| p.header.is_none() && magic.iter().zip(b"UnityFS\0").enumerate().all(|(i, (&a, &b))| a ^ p.key[i % 12] == b))
        })
}

pub fn is_serialized(path: &Path) -> bool {
    if crate::streams::is_stream(path) {
        return false;
    }
    path.extension().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("assets"))
        || path.file_name().is_some_and(|s| {
            let name = s.to_string_lossy().to_ascii_lowercase();
            name == "globalgamemanagers" || name.strip_prefix("level").is_some_and(|tail| !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()))
        })
        || serialized_header(path)
}

fn serialized_header(path: &Path) -> bool {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open(path) else { return false };
    let Ok(meta) = file.metadata() else { return false };
    let mut header = [0u8; 48];
    let Ok(n) = file.read(&mut header) else { return false };
    if n < 20 {
        return false;
    }
    let u32_at = |p| u32::from_be_bytes([header[p], header[p + 1], header[p + 2], header[p + 3]]);
    let version = u32_at(8);
    if !(14..=22).contains(&version) || header[16] != 0 || header[17..20] != [0; 3] {
        return false;
    }
    let (head, metadata, size, offset) = if version == 22 {
        if n < 48 {
            return false;
        }
        (
            48,
            u64::from(u32_at(20)),
            u64::from_be_bytes(header[24..32].try_into().unwrap_or_default()),
            u64::from_be_bytes(header[32..40].try_into().unwrap_or_default()),
        )
    } else {
        (20, u64::from(u32_at(0)), u64::from(u32_at(4)), u64::from(u32_at(12)))
    };
    metadata > 0 && size == meta.len() && head + metadata <= offset && offset <= size
}

fn source_data(path: &Path, node: usize, profiles: &'static [crate::bundle::CryptoProfile]) -> Result<Vec<u8>> {
    if is_bundle(path, profiles) {
        Bundle::open(path, profiles)?.read_node(node)
    } else if node == 0 {
        Ok(std::fs::read(path)?)
    } else {
        bail!("普通 Unity 文件只有一个节点")
    }
}

impl EngineLoc for UnityLoc {
    fn key(&self) -> String {
        location_key(self.adapter.engine.id(), &self.path, self.place)
    }
    fn cache_key(&self) -> String {
        let stamp = std::fs::metadata(&self.path)
            .ok()
            .and_then(|m| m.modified().ok())
            .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        format!("{}@{stamp}", self.key())
    }
    fn name(&self) -> String {
        self.label.clone()
    }
    fn file_name(&self) -> String {
        self.file_name.clone()
    }
    fn is_container(&self) -> bool {
        self.container
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        match self.place {
            Place::CriWave(wave) => wave.read(&self.path),
            Place::Node(node) => source_data(&self.path, node, self.adapter.crypto),
            Place::Class { .. } | Place::PathIds(_) => bail!("虚拟分类没有原始字节"),
            Place::Object { node, index } => {
                let parsed = parsed_at(&self.cache, &self.path, node, self.adapter.crypto)?;
                let object = parsed.ser.objects.get(index).context("Unity 对象索引越界")?;
                let raw = parsed.ser.object_bytes(&parsed.data, object)?;
                if parsed.ser.type_of(object).is_some_and(|t| t.class_id == unity::class_id::TEXT_ASSET && t.node.is_none()) {
                    return text_asset_payload(raw);
                }

                if let Some(ty) = parsed.ser.type_of(object)
                    && let Some(tree) = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id))
                {
                    let value = unity::read_object(tree, raw)?;
                    if ty.class_id == unity::class_id::TEXT_ASSET
                        && let Some(script) = value.get("m_Script").and_then(unity::Value::as_bytes)
                    {
                        return Ok(script.to_vec());
                    }
                    if ty.class_id == unity::class_id::AUDIO_CLIP {
                        let payload = media_payload(&parsed, node, &value, "m_AudioData")?;
                        return if payload.starts_with(b"FSB5") { unity::fsb::to_audio(&payload) } else { Ok(payload) };
                    }
                    if ty.class_id == unity::class_id::VIDEO_CLIP {
                        return media_payload(&parsed, node, &value, "m_VideoData");
                    }
                }
                Ok(raw.to_vec())
            }
        }
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[derive(Debug)]
pub struct Parsed {
    pub path: PathBuf,
    bundle: Option<Bundle>,
    pub data: Vec<u8>,
    pub ser: unity::Serialized,
    externals: Mutex<BTreeMap<i64, (Arc<Parsed>, usize)>>,
    profiles: &'static [crate::bundle::CryptoProfile],
}

impl Parsed {
    pub fn external(&self, pointer: &unity::Value) -> Result<Option<(Arc<Parsed>, usize)>> {
        let file = pointer.get("m_FileID").and_then(unity::Value::as_i64).unwrap_or(0);
        self.external_file(file)
    }

    fn external_file(&self, file: i64) -> Result<Option<(Arc<Parsed>, usize)>> {
        if file == 0 {
            return Ok(None);
        }
        if let Some(value) = self.externals.lock().unwrap_or_else(|e| e.into_inner()).get(&file) {
            return Ok(Some(value.clone()));
        }
        ensure!(file > 0, "Unity external FileID must be positive: {file}");
        let name = self.ser.externals.get(usize::try_from(file - 1)?).context("Unity external file ID out of bounds")?;
        let leaf = name.rsplit(['/', '\\']).next().context("external path missing")?;
        let parent = self.path.parent().context("asset directory missing")?;
        // FileID belongs to this SerializedFile. Prefer nodes in its own UnityFS,
        // then a sibling SerializedFile, and reject ambiguous bundle matches.
        let mut found = if let Some(bundle) = &self.bundle {
            pathid::external_node(bundle.nodes.iter().enumerate().map(|(i, n)| (i, n.name.as_str())), name)?.map(|node| (self.path.clone(), node))
        } else {
            None
        };
        if found.is_none() && parent.join(leaf).is_file() {
            found = Some((parent.join(leaf), 0));
        } else if found.is_none() {
            for entry in std::fs::read_dir(parent)? {
                let path = entry?.path();
                if path == self.path || !is_bundle(&path, self.profiles) {
                    continue;
                }
                let bundle = Bundle::open(&path, self.profiles)?;
                if let Some(node) = pathid::external_node(bundle.nodes.iter().enumerate().map(|(i, n)| (i, n.name.as_str())), name)? {
                    ensure!(found.is_none(), "Unity external asset is ambiguous: {name}");
                    found = Some((path, node));
                }
            }
        }
        let (path, node) = found.with_context(|| format!("Unity external asset not found: {name}"))?;
        let parsed = parsed_at(&Arc::new(Mutex::new(None)), &path, node, self.profiles)?;
        self.externals.lock().unwrap_or_else(|e| e.into_inner()).insert(file, (parsed.clone(), node));
        Ok(Some((parsed, node)))
    }

    fn stream(&self, _node: usize, path: &str, offset: u64, size: u64) -> Result<Vec<u8>> {
        ensure!(size <= 256 * 1024 * 1024, "单个资源超过 256 MB，当前预览不加载");
        if let Some(bundle) = &self.bundle {
            let wanted = Path::new(path).file_name().context("Unity 流路径为空")?.to_string_lossy();
            let stream = bundle
                .nodes
                .iter()
                .enumerate()
                .find(|(_, n)| {
                    (n.name.ends_with(".resS") || n.name.ends_with(".resource"))
                        && Path::new(&n.name).file_name().is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(&wanted))
                })
                .map(|(i, _)| i)
                .or_else(|| {
                    // Unity bundles may store the single declared stream under a relative path.
                    bundle
                        .nodes
                        .iter()
                        .enumerate()
                        .find(|(_, n)| {
                            (n.name.ends_with(".resS") || n.name.ends_with(".resource"))
                                && n.name.replace('\\', "/").eq_ignore_ascii_case(path.trim_start_matches("archive:/"))
                        })
                        .map(|(i, _)| i)
                })
                .context("UnityFS 未找到与对象声明路径匹配的流节点")?;
            let base = bundle.nodes[stream].offset;
            ensure!(offset.checked_add(size).is_some_and(|end| end <= bundle.nodes[stream].size), "Unity 流资源越界");
            bundle.read_range(base + offset, size)
        } else {
            let parent = self.path.parent().context("Unity 文件无目录")?;
            let named = Path::new(path).file_name().map(|name| parent.join(name));
            let paired = PathBuf::from(format!("{}.resS", self.path.display()));
            let file = named
                .filter(|candidate| candidate.is_file())
                .or_else(|| (path.is_empty() && paired.is_file()).then_some(paired))
                .or_else(|| {
                    let candidate = parent.join("resources.resource");
                    (path.is_empty() && candidate.is_file()).then_some(candidate)
                })
                .context("Unity 外部流文件不存在")?;
            use std::io::{Read, Seek, SeekFrom};
            let mut reader = std::fs::File::open(&file).with_context(|| file.display().to_string())?;
            ensure!(offset.checked_add(size).is_some_and(|end| reader.metadata().is_ok_and(|m| end <= m.len())), "Unity 外部流越界");
            reader.seek(SeekFrom::Start(offset))?;
            let mut bytes = vec![0; size as usize];
            reader.read_exact(&mut bytes)?;
            Ok(bytes)
        }
    }
}

fn parsed_at(cache: &ParsedSlot, path: &Path, node: usize, profiles: &'static [crate::bundle::CryptoProfile]) -> Result<Arc<Parsed>> {
    let mut slot = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((old_path, old_node, parsed)) = slot.as_ref()
        && old_path == path
        && *old_node == node
    {
        return Ok(parsed.clone());
    }
    let bundle = if is_bundle(path, profiles) { Some(Bundle::open(path, profiles)?) } else { None };
    let data = if let Some(b) = &bundle { b.read_node(node)? } else { source_data(path, node, profiles)? };
    let ser = unity::Serialized::parse(&data).with_context(|| format!("解析 SerializedFile {} 失败", path.display()))?;
    let parsed = Arc::new(Parsed { path: path.to_path_buf(), bundle, data, ser, externals: Mutex::new(BTreeMap::new()), profiles });
    *slot = Some((path.to_path_buf(), node, parsed.clone()));
    Ok(parsed)
}

pub struct UnityGame {
    root: PathBuf,
    last: ParsedSlot,
    pub adapter: &'static crate::Adapter,
}

impl UnityGame {
    pub fn new(root: &Path, adapter: &'static crate::Adapter) -> Self {
        Self { adapter, root: root.to_path_buf(), last: Arc::new(Mutex::new(None)) }
    }

    pub fn parsed(&self, path: &Path, node: usize) -> Result<Arc<Parsed>> {
        parsed_at(&self.last, path, node, self.adapter.crypto)
    }

    fn named_loc(&self, path: &Path, place: Place, names: pathid::Names, container: bool) -> Loc {
        Loc::Engine(Arc::new(UnityLoc {
            root: self.root.clone(),
            path: path.to_path_buf(),
            place,
            label: names.display,
            file_name: names.original,
            container,
            cache: self.last.clone(),
            adapter: self.adapter,
        }))
    }

    pub fn object_loc(&self, path: &Path, node: usize, index: usize) -> Loc {
        // Gallery callers already hold parsed metadata. Use it when cached, but do
        // not read or decode a resource merely to construct its location.
        let names = self
            .last
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .filter(|(cached_path, cached_node, _)| cached_path == path && *cached_node == node)
            .and_then(|(_, _, parsed)| parsed.ser.objects.get(index).map(|obj| pathid::Names::object(object_name(parsed, obj).as_deref(), obj.path_id)))
            .unwrap_or_else(|| pathid::Names::plain("object".into()));
        self.named_loc(path, Place::Object { node, index }, names, false)
    }
    fn item(&self, path: &Path, place: Place, label: String, kind: ItemKind, extent: (u64, Option<usize>), media: Media) -> Item {
        self.named_item(path, place, pathid::Names::plain(label), kind, extent, media)
    }
    fn named_item(&self, path: &Path, place: Place, names: pathid::Names, kind: ItemKind, extent: (u64, Option<usize>), media: Media) -> Item {
        let (size, count) = extent;
        let container = matches!(kind, ItemKind::Archive | ItemKind::Group | ItemKind::Dir);
        Item { name: names.display.clone(), kind, size, count, time: 0, loc: self.named_loc(path, place, names, container), tag: Tag::media(media) }
    }

    fn disk_items(&self, path: &Path) -> Result<Vec<Item>> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            let file = entry.path();
            let meta = entry.metadata()?;
            let kind = if meta.is_dir() {
                ItemKind::Dir
            } else if self.is_archive(&file) {
                ItemKind::Archive
            } else {
                ItemKind::File
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            let media = path_media(&file);
            out.push(Item { name, kind, size: meta.len(), count: None, time: 0, loc: Loc::Path(file), tag: Tag::media(media) });
        }
        out.sort_by(|a, b| b.kind.eq(&ItemKind::Dir).cmp(&a.kind.eq(&ItemKind::Dir)).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
        Ok(out)
    }

    fn wave_items(&self, path: &Path, waves: Vec<cri::Wave>) -> Vec<Item> {
        waves
            .into_iter()
            .map(|w| self.item(path, Place::CriWave(w), w.name(), ItemKind::File, (w.size, None), if w.hca { Media::Audio } else { Media::Binary }))
            .collect()
    }

    fn cri_data(path: &Path) -> Result<Vec<u8>> {
        ensure!(std::fs::metadata(path)?.len() <= 64 << 20, "ACB exceeds preview limit");
        Ok(std::fs::read(path)?)
    }

    fn node_items(&self, path: &Path) -> Result<Vec<Item>> {
        let bundle = Bundle::open(path, self.adapter.crypto)?;
        Ok(bundle
            .nodes
            .iter()
            .enumerate()
            .map(|(node, n)| self.item(path, Place::Node(node), n.name.clone(), ItemKind::Archive, (n.size, None), Media::Binary))
            .collect())
    }

    fn stream_items(&self, path: &Path, node: Option<usize>) -> Result<Vec<Item>> {
        crate::streams::entries(self, path, node)?.into_iter().map(|entry| self.stream_item(entry)).collect()
    }
    fn stream_item(&self, entry: crate::streams::Entry) -> Result<Item> {
        let parsed = self.parsed(&entry.path, entry.node)?;
        let object = parsed.ser.objects.get(entry.index).context("Unity stream object index out of bounds")?;
        let mut names = pathid::Names::object(Some(&entry.name), object.path_id);
        names.display.push_str(&format!(" · {}", unity::class_id::label(entry.class_id)));
        Ok(self.named_item(
            &entry.path,
            Place::Object { node: entry.node, index: entry.index },
            names,
            ItemKind::File,
            (entry.size, None),
            class_media(entry.class_id),
        ))
    }
    fn stream_content(&self, loc: &Loc, path: &Path, node: Option<usize>) -> Result<Content> {
        let items = self.stream_items(path, node)?;
        let count = items.len();
        let lines = if count == 0 {
            vec![tr!("没有找到关联对象；可导出原始内容。", "No associated objects found; raw content can be exported.").into()]
        } else {
            items.into_iter().take(200).map(|v| v.name).collect()
        };
        Ok(self.content(loc, Vec::new(), format!("Unity resource stream · {count} objects"), vec![prop(tr!("对象", "Objects"), count)], Body::Info(lines)))
    }
    fn serialized_content(&self, loc: &Loc, path: &Path, node: usize) -> Result<Content> {
        let parsed = self.parsed(path, node)?;
        let lines = self.class_items(path, node)?.into_iter().map(|v| format!("{} · {}", v.name, v.count.unwrap_or(0))).collect();
        let mut notes = vec![
            prop("Unity", &parsed.ser.unity_version),
            prop("SerializedFile", parsed.serialized_name(node)),
            prop(tr!("来源", "Source"), path.display()),
            prop(tr!("对象", "Objects"), parsed.ser.objects.len()),
            prop(tr!("外部文件", "External files"), parsed.ser.externals.len()),
        ];
        for (i, name) in parsed.ser.externals.iter().take(256).enumerate() {
            notes.push(prop(&format!("FileID {}", i + 1), name));
        }
        if parsed.ser.externals.len() > 256 {
            notes.push(tr!("外部文件列表仅显示前 256 项。", "External file list shows the first 256 entries.").into());
        }
        Ok(self.content(loc, Vec::new(), format!("SerializedFile · {} objects", parsed.ser.objects.len()), notes, Body::Info(lines)))
    }

    fn class_items(&self, path: &Path, node: usize) -> Result<Vec<Item>> {
        let parsed = self.parsed(path, node)?;
        let mut counts = BTreeMap::<i32, usize>::new();
        for obj in &parsed.ser.objects {
            *counts.entry(parsed.ser.type_of(obj).map_or(-1, |t| t.class_id)).or_default() += 1;
        }
        let mut items = vec![self.item(
            path,
            Place::PathIds(node),
            tr!("全部对象 · PathID", "All objects · PathID").into(),
            ItemKind::Group,
            (0, Some(parsed.ser.objects.len())),
            Media::Unknown,
        )];
        items.extend(
            counts
                .into_iter()
                .map(|(id, count)| {
                    self.item(
                        path,
                        Place::Class { node, id },
                        format!("{} ({id})", unity::class_id::label(id)),
                        ItemKind::Group,
                        (0, Some(count)),
                        Media::Unknown,
                    )
                })
                .collect::<Vec<_>>(),
        );
        Ok(items)
    }

    fn object_items(&self, path: &Path, node: usize, id: i32) -> Result<Vec<Item>> {
        let parsed = self.parsed(path, node)?;
        Ok(parsed
            .ser
            .objects
            .iter()
            .enumerate()
            .filter(|(_, obj)| parsed.ser.type_of(obj).is_some_and(|t| t.class_id == id))
            .map(|(index, obj)| {
                let names = pathid::Names::object(object_name(&parsed, obj).as_deref(), obj.path_id);
                self.named_item(path, Place::Object { node, index }, names, ItemKind::File, (obj.size as u64, None), class_media(id))
            })
            .collect())
    }

    fn content(&self, loc: &Loc, bytes: Vec<u8>, info: String, notes: Vec<String>, body: Body) -> Content {
        Content { key: loc.key(), name: loc.file_name(), bytes: Arc::new(bytes), info, notes, body, edit: None, merged: None, diff: None, inspect: None }
    }

    fn load_object(&self, loc: &Loc, path: &Path, node: usize, index: usize, task: &Task) -> Result<Content> {
        let parsed = self.parsed(path, node)?;
        let obj = parsed.ser.objects.get(index).context("Unity 对象索引越界")?;
        let ty = parsed.ser.type_of(obj).context("Unity 对象类型缺失")?;
        let bytes = parsed.ser.object_bytes(&parsed.data, obj)?.to_vec();
        let mut notes = vec![
            prop("PathID", obj.path_id),
            prop("SerializedFile", parsed.serialized_name(node)),
            prop(tr!("来源", "Source"), path.display()),
            prop(tr!("数据段内偏移", "Data-relative offset"), format!("0x{:X}", obj.start)),
            prop(tr!("类型", "Type"), format!("{} ({})", unity::class_id::label(ty.class_id), ty.class_id)),
            prop(tr!("长度", "Length"), bytes.len()),
        ];
        if ty.class_id == unity::class_id::RESOURCE_MANAGER {
            let entries = crate::containers::entries(&parsed)?;
            let lines = entries.into_iter().map(|v| format!("{} → FileID {} / PathID {}", v.path, v.file_id, v.path_id)).collect();
            return Ok(self.content(loc, bytes, "ResourceManager".into(), notes, Body::text(lines, None)));
        }
        if ty.class_id == unity::class_id::SPRITE && ty.node.is_none() && parsed.ser.unity_version == "2018.4.19f1" {
            let value = crate::sprite2018::parse(&bytes)?;
            pathid::reference_notes(&parsed, node, &pathid::collect(&value), &mut notes);
            let frame = sprite_frame(&parsed, node, &value)?;
            return Ok(self.content(loc, bytes, "Unity Sprite".into(), notes, Body::Image(vec![frame])));
        }
        if ty.class_id == unity::class_id::TEXT_ASSET && ty.node.is_none() {
            let script = text_asset_payload(&bytes)?;
            let body = crate::plain_text(&script)
                .map(|text| Body::text(text.lines().map(str::to_owned).collect(), None))
                .unwrap_or_else(|| Body::Info(vec!["Binary TextAsset; export payload to inspect".into()]));
            return Ok(self.content(loc, script, "TextAsset".into(), notes, body));
        }
        let Some(tree) = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)) else {
            return Ok(self.content(
                loc,
                bytes,
                "Unity object".into(),
                notes,
                Body::Info(vec![tr!("此对象没有类型树，可导出原始字节。", "This object has no type tree; raw bytes can be exported.").into()]),
            ));
        };
        task.check()?;
        let value = unity::read_object(tree, &bytes)?;
        let references = pathid::collect(&value);
        pathid::reference_notes(&parsed, node, &references, &mut notes);
        if ty.class_id == 114
            && let Some(lines) = crate::tables::preview(&value)
        {
            return Ok(self.content(loc, bytes, "Unity spreadsheet".into(), notes, Body::text(lines, None)));
        }

        if let Some(name) = value.get("m_Name").and_then(unity::Value::as_str) {
            notes.push(prop(tr!("名称", "Name"), name));
        }
        if ty.class_id == unity::class_id::TEXTURE2D {
            match texture_from_value(&parsed, node, &value).and_then(|tex| {
                let pixels = unity::decode_rgba(&tex)?;
                Ok(Frame { width: tex.width, height: tex.height, channels: 4, pixels, delay_ms: 0 })
            }) {
                Ok(frame) => return Ok(self.content(loc, bytes, format!("Texture2D {}×{}", frame.width, frame.height), notes, Body::Image(vec![frame]))),
                Err(e) => notes.push(prop(tr!("图片预览", "Image preview"), format!("{e:#}"))),
            }
        }
        if ty.class_id == unity::class_id::SPRITE {
            match sprite_frame(&parsed, node, &value) {
                Ok(frame) => return Ok(self.content(loc, bytes, format!("Sprite {}×{}", frame.width, frame.height), notes, Body::Image(vec![frame]))),
                Err(e) => notes.push(prop(tr!("精灵预览", "Sprite preview"), format!("{e:#}"))),
            }
        }
        if ty.class_id == unity::class_id::TEXT_ASSET
            && let Some(script) = value.get("m_Script").and_then(unity::Value::as_bytes)
        {
            let body = if let Some(lines) = self.adapter.compiled_text.and_then(|read| read(script)) {
                notes.push(prop(tr!("格式", "Format"), "Compiled script"));
                Body::text(lines, None)
            } else if let Some(text) = crate::plain_text(script) {
                Body::text(text.lines().map(str::to_owned).collect(), None)
            } else {
                Body::Info(vec![tr!("二进制脚本；可查看结构或导出原始字节。", "Binary script; inspect its structure or export raw bytes.").into()])
            };
            return Ok(self.content(loc, script.to_vec(), format!("TextAsset · {} bytes", script.len()), notes, body));
        }
        if ty.class_id == unity::class_id::AUDIO_CLIP {
            match media_payload(&parsed, node, &value, "m_AudioData") {
                Ok(payload) => {
                    let decoded = if payload.starts_with(b"FSB5") {
                        match unity::fsb::parse(&payload) {
                            Ok(header) => notes.push(prop("FSB5", header.summary())),
                            Err(error) => notes.push(prop("FSB5", format!("{error:#}"))),
                        }
                        unity::fsb::to_audio(&payload).and_then(|ogg| vnab_media::audio::decode_any(&ogg))
                    } else {
                        vnab_media::audio::decode_any(&payload)
                    };
                    match decoded {
                        Ok((audio, format)) => return Ok(self.content(loc, payload, format!("AudioClip · {format}"), notes, Body::Audio(Arc::new(audio)))),
                        Err(error) => notes.push(prop(tr!("音频解码", "Audio decode"), format!("{error:#}"))),
                    }
                }
                Err(e) => notes.push(prop(tr!("音频数据", "Audio data"), format!("{e:#}"))),
            }
        }
        if ty.class_id == unity::class_id::VIDEO_CLIP {
            match media_payload(&parsed, node, &value, "m_VideoData") {
                Ok(payload) if !payload.is_empty() => {
                    return Ok(self.content(loc, payload.clone(), "VideoClip".into(), notes, Body::Video(MovieSource::Bytes(Arc::new(payload)))));
                }
                Ok(_) => {}
                Err(e) => notes.push(prop(tr!("视频数据", "Video data"), format!("{e:#}"))),
            }
        }
        let mut lines = Vec::new();
        describe(&value, "", 0, &mut lines);
        if !references.entries.is_empty() || references.truncated {
            lines.push(String::new());
            lines.push(tr!("对象引用（PPtr）", "Object references (PPtr)").into());
            lines.extend(pathid::reference_lines(&parsed, node, &references));
        }
        Ok(self.content(loc, bytes, unity::class_id::label(ty.class_id).into(), notes, Body::text(lines, None)))
    }
}

fn object_name(parsed: &Parsed, object: &unity::ObjectInfo) -> Option<String> {
    let raw = parsed.ser.object_bytes(&parsed.data, object).ok()?;
    let ty = parsed.ser.type_of(object)?;
    if ty.class_id != 114 {
        return quick_name(raw);
    }
    // MonoBehaviour starts with pointers. Read its declared name field,
    // without materializing the scenario grid just to label a row.
    let tree = ty.node.as_ref()?;
    let i = tree.children.iter().position(|n| n.name == "m_Name")?;
    let mut prefix = tree.clone();
    prefix.children.truncate(i + 1);
    unity::read_object(&prefix, &raw[..raw.len().min(4096)]).ok()?.get("m_Name")?.as_str().filter(|s| !s.is_empty()).map(str::to_owned)
}

pub fn quick_name(bytes: &[u8]) -> Option<String> {
    let len = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
    if !(1..=256).contains(&len) {
        return None;
    }
    let name = std::str::from_utf8(bytes.get(4..4 + len)?).ok()?;
    if name.chars().all(|c| !c.is_control()) { Some(name.to_owned()) } else { None }
}

fn class_media(id: i32) -> Media {
    match id {
        unity::class_id::TEXTURE2D | unity::class_id::SPRITE => Media::Image,
        unity::class_id::AUDIO_CLIP => Media::Audio,
        unity::class_id::VIDEO_CLIP => Media::Video,
        unity::class_id::TEXT_ASSET => Media::Text,
        _ => Media::Data,
    }
}

fn path_media(path: &Path) -> Media {
    let ext = path.extension().map(|s| s.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mp4" | "webm" | "wmv" => Media::Video,
        "wav" | "ogg" | "mp3" => Media::Audio,
        "png" | "jpg" | "jpeg" | "dds" => Media::Image,
        "txt" | "json" | "xml" | "ini" | "info" | "config" => Media::Text,
        _ => Media::Binary,
    }
}

pub(crate) fn external_range(value: &unity::Value) -> Result<(String, u64, u64)> {
    let source = value.get("path").or_else(|| value.get("m_Source")).or_else(|| value.get("m_Path")).and_then(unity::Value::as_str).unwrap_or("").to_owned();
    let offset = value.get("offset").or_else(|| value.get("m_Offset")).and_then(unity::Value::as_u64).context("Unity 流偏移缺失")?;
    let size = value.get("size").or_else(|| value.get("m_Size")).and_then(unity::Value::as_u64).context("Unity 流长度缺失")?;
    Ok((source, offset, size))
}

pub fn texture_from_value(parsed: &Parsed, node: usize, value: &unity::Value) -> Result<unity::Texture> {
    if let Ok(texture) = unity::texture(value, None) {
        return Ok(texture);
    }
    let stream = value.get("m_StreamData").context("Texture2D 缺少流描述")?;
    let (path, offset, size) = external_range(stream)?;
    let data = parsed.stream(node, &path, offset, size)?;
    let name = value.get("m_Name").and_then(unity::Value::as_str).unwrap_or("<unnamed>").to_owned();
    let width = value.get("m_Width").and_then(unity::Value::as_u64).context("纹理宽度缺失")?;
    let height = value.get("m_Height").and_then(unity::Value::as_u64).context("纹理高度缺失")?;
    let format = value.get("m_TextureFormat").and_then(unity::Value::as_i64).context("纹理格式缺失")? as i32;
    ensure!(width > 0 && height > 0 && width <= 16384 && height <= 16384, "纹理尺寸异常");
    Ok(unity::Texture {
        name,
        width: width as u32,
        height: height as u32,
        format,
        mips: value.get("m_MipCount").and_then(unity::Value::as_u64).unwrap_or(1) as u32,
        data,
    })
}

pub fn media_payload(parsed: &Parsed, node: usize, value: &unity::Value, inline: &str) -> Result<Vec<u8>> {
    if let Some(data) = value.get(inline).and_then(unity::Value::as_bytes)
        && !data.is_empty()
    {
        return Ok(data.to_vec());
    }
    let stream = value.get("m_Resource").unwrap_or(value);
    let (path, offset, size) = external_range(stream)?;
    parsed.stream(node, &path, offset, size)
}

pub fn sprite_frame(parsed: &Parsed, node: usize, value: &unity::Value) -> Result<Frame> {
    if parsed.ser.unity_version == "2019.4.20f1" { sprite_frame_full(parsed, node, value) } else { sprite_frame_impl(parsed, node, value, false) }
}
pub fn sprite_frame_full(parsed: &Parsed, node: usize, value: &unity::Value) -> Result<Frame> {
    crate::sprite_mesh::clip(sprite_frame_impl(parsed, node, value, true)?, value)
}
fn sprite_frame_impl(parsed: &Parsed, node: usize, value: &unity::Value, full: bool) -> Result<Frame> {
    let rd = value.get("m_RD").context("Sprite 缺少渲染数据")?;
    if rd.get("texture").and_then(pointer_id).unwrap_or(0) == 0 {
        let atlas_ptr = value.get("m_SpriteAtlas").context("Sprite atlas pointer missing")?;
        let external = parsed.external(atlas_ptr)?;
        let (parsed, node) = external.as_ref().map_or((parsed, node), |(p, n)| (p.as_ref(), *n));
        let atlas_id = value.get("m_SpriteAtlas").and_then(pointer_id).filter(|&id| id != 0).context("Sprite 没有直接纹理或本地图集引用")?;
        let atlas_obj = parsed.ser.objects.iter().find(|obj| obj.path_id == atlas_id).context("SpriteAtlas 对象未找到")?;
        let atlas_type = parsed.ser.type_of(atlas_obj).context("SpriteAtlas 类型缺失")?;
        let atlas_tree =
            atlas_type.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, atlas_type.class_id)).context("SpriteAtlas 类型树缺失")?;
        let atlas = unity::read_object(atlas_tree, parsed.ser.object_bytes(&parsed.data, atlas_obj)?)?;
        let key = value.get("m_RenderDataKey").context("Sprite 图集键缺失")?;
        let map = match atlas.get("m_RenderDataMap") {
            Some(unity::Value::Arr(entries)) => entries,
            _ => bail!("SpriteAtlas 渲染表缺失"),
        };
        let entry = map.iter().find(|entry| entry.get("first") == Some(key)).context("Sprite 图集键未命中")?;
        return sprite_frame_with_render(parsed, node, entry.get("second").context("SpriteAtlas 渲染数据缺失")?, if full { value.get("m_Rect") } else { None });
    }
    sprite_frame_with_render(parsed, node, rd, if full { value.get("m_Rect") } else { None })
}

fn pointer_id(value: &unity::Value) -> Option<i64> {
    value.get("m_PathID")?.as_i64()
}

fn sprite_frame_with_render(parsed: &Parsed, node: usize, rd: &unity::Value, original: Option<&unity::Value>) -> Result<Frame> {
    let ptr = rd.get("texture").context("Sprite 渲染数据没有纹理引用")?;
    let external = parsed.external(ptr)?;
    let (parsed, node) = external.as_ref().map_or((parsed, node), |(p, n)| (p.as_ref(), *n));
    let id = ptr.get("m_PathID").and_then(unity::Value::as_i64).context("Sprite 纹理 PathID 缺失")?;
    let obj = parsed.ser.objects.iter().find(|o| o.path_id == id).context("Sprite 纹理对象未找到")?;
    let tree = parsed
        .ser
        .type_of(obj)
        .and_then(|t| t.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, t.class_id)))
        .context("Sprite 纹理类型树缺失")?;
    let texture_value = unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, obj)?)?;
    let tex = texture_from_value(parsed, node, &texture_value)?;
    let rgba = unity::decode_rgba(&tex)?;
    let rect = rd.get("textureRect").context("Sprite 纹理区域缺失")?;
    let number = |key| -> Result<usize> {
        let value = rect.get(key).context("Sprite 区域属性缺失")?;
        let n = match value {
            unity::Value::Float(f) => *f as f64,
            unity::Value::Double(f) => *f,
            _ => value.as_i64().unwrap_or(-1) as f64,
        };
        ensure!(n.is_finite() && n >= 0.0, "Sprite 区域无效");
        Ok(n.round() as usize)
    };
    let (x, y, w, h) = (number("x")?, number("y")?, number("width")?, number("height")?);
    ensure!(w > 0 && h > 0 && x + w <= tex.width as usize && y + h <= tex.height as usize, "Sprite 区域越界");
    let settings = rd.get("settingsRaw").and_then(unity::Value::as_i64).unwrap_or(0);
    let rotation = (settings >> 2) & 0xF;
    ensure!(rotation <= 4, "unknown Sprite packing rotation {rotation}");
    let mut pixels = vec![0; w * h * 4];
    for row in 0..h {
        let src_y = tex.height as usize - y - h + row;
        let begin = (src_y * tex.width as usize + x) * 4;
        pixels[row * w * 4..(row + 1) * w * 4].copy_from_slice(&rgba[begin..begin + w * 4]);
    }
    let frame = orient_sprite(Frame { width: w as u32, height: h as u32, channels: 4, pixels, delay_ms: 0 }, rotation)?;
    let Some(rect) = original else { return Ok(frame) };
    let width = rect.get("width").and_then(unity::Value::as_u64).context("Sprite original width missing")? as u32;
    let height = rect.get("height").and_then(unity::Value::as_u64).context("Sprite original height missing")? as u32;
    ensure!(width > 0 && height > 0 && width <= 8192 && height <= 8192, "Sprite original canvas out of bounds");
    let offset = rd.get("textureRectOffset").context("Sprite trim offset missing")?;
    let x = offset.get("x").and_then(unity::Value::as_i64).context("Sprite trim x missing")?;
    let y = i64::from(height) - offset.get("y").and_then(unity::Value::as_i64).context("Sprite trim y missing")? - i64::from(frame.height);
    let mut pixels = vec![0; width as usize * height as usize * 4];
    for row in 0..frame.height as i64 {
        for col in 0..frame.width as i64 {
            let (dx, dy) = (x + col, y + row);
            if dx < 0 || dy < 0 || dx >= width as i64 || dy >= height as i64 {
                continue;
            }
            let a = (row as usize * frame.width as usize + col as usize) * 4;
            let b = (dy as usize * width as usize + dx as usize) * 4;
            pixels[b..b + 4].copy_from_slice(&frame.pixels[a..a + 4]);
        }
    }
    Ok(Frame { width, height, pixels, ..frame })
}

fn describe(value: &unity::Value, prefix: &str, depth: usize, out: &mut Vec<String>) {
    if out.len() >= 1000 || depth > 5 {
        return;
    }
    match value {
        unity::Value::Obj(fields) => {
            for (name, field) in fields {
                describe(field, &format!("{prefix}{name}."), depth + 1, out);
            }
        }
        unity::Value::Arr(items) => {
            out.push(format!("{}: {} 项", prefix.trim_end_matches('.'), items.len()));
            for (i, field) in items.iter().take(12).enumerate() {
                describe(field, &format!("{prefix}[{i}]."), depth + 1, out);
            }
        }
        unity::Value::Bytes(bytes) => out.push(format!("{}: <{} 字节>", prefix.trim_end_matches('.'), bytes.len())),
        _ => out.push(format!("{}: {value:?}", prefix.trim_end_matches('.'))),
    }
}

impl Game for UnityGame {
    fn engine(&self) -> &'static dyn Engine {
        self.adapter.engine
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn children(&self, loc: &Loc, _settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            Loc::Path(path) if path.is_dir() => self.disk_items(path),
            Loc::Path(path) if cri::awb(path) => Ok(self.wave_items(path, cri::bank(path)?)),
            Loc::Path(path) if cri::acb(path) => {
                let data = Self::cri_data(path)?;
                let mut items = self.wave_items(path, cri::embedded(&data)?);
                let awb = path.with_extension("awb");
                if cri::awb(&awb) {
                    let name = awb.file_name().unwrap_or_default().to_string_lossy().into_owned();
                    items.push(Item {
                        name,
                        kind: ItemKind::Archive,
                        size: std::fs::metadata(&awb)?.len(),
                        count: None,
                        time: 0,
                        loc: Loc::Path(awb),
                        tag: Tag::media(Media::Binary),
                    });
                }
                Ok(items)
            }
            Loc::Path(path) if is_bundle(path, self.adapter.crypto) => self.node_items(path),
            Loc::Path(path) if is_serialized(path) => self.class_items(path, 0),
            Loc::Path(path) if crate::streams::is_stream(path) => self.stream_items(path, None),
            Loc::Engine(entry) => {
                let n = entry.as_any().downcast_ref::<UnityLoc>().context("Unity 位置类型错误")?;
                match n.place {
                    Place::Node(node) => {
                        let bundle = Bundle::open(&n.path, self.adapter.crypto)?;
                        let info = bundle.nodes.get(node).context("Unity node missing")?;
                        if crate::streams::is_stream(Path::new(&info.name)) { self.stream_items(&n.path, Some(node)) } else { self.class_items(&n.path, node) }
                    }
                    Place::Class { node, id } => self.object_items(&n.path, node, id),
                    Place::PathIds(node) => self.pathid_items(&n.path, node),
                    Place::Object { .. } | Place::CriWave(_) => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }
    fn is_archive(&self, path: &Path) -> bool {
        cri::awb(path) || cri::acb(path) || is_bundle(path, self.adapter.crypto) || is_serialized(path) || crate::streams::owner(path).is_some()
    }
    fn load(&self, loc: &Loc, _settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        match loc {
            Loc::Path(path) if path.is_dir() => Ok(self.content(loc, Vec::new(), "Directory".into(), Vec::new(), Body::Info(Vec::new()))),
            Loc::Path(path) if cri::acb(path) => {
                let bytes = Self::cri_data(path)?;
                let lines = cri::cue_lines(&bytes).unwrap_or_else(|e| vec![format!("CRI @UTF · {e:#}")]);
                Ok(self.content(loc, bytes, "CRI ACB".into(), vec![], Body::text(lines, None)))
            }
            Loc::Path(path) if cri::awb(path) => {
                let waves = cri::bank(path)?;
                let lines = waves.iter().map(|w| format!("{} · 0x{:X} · {} B", w.name(), w.offset, w.size)).collect();
                Ok(self.content(loc, vec![], format!("CRI AFS2 · {}", waves.len()), vec![], Body::text(lines, None)))
            }
            Loc::Path(path) if is_bundle(path, self.adapter.crypto) => {
                let bundle = Bundle::open(path, self.adapter.crypto)?;
                let lines = bundle.nodes.iter().map(|n| format!("{} · {} 字节", n.name, n.size)).collect();
                Ok(self.content(
                    loc,
                    Vec::new(),
                    format!("UnityFS v{} · {} nodes", bundle.version, bundle.nodes.len()),
                    vec![prop("Unity", bundle.unity_version), prop(tr!("节点", "Nodes"), bundle.nodes.len())],
                    Body::Info(lines),
                ))
            }
            Loc::Path(path) if is_serialized(path) => self.serialized_content(loc, path, 0),
            Loc::Path(path) if crate::streams::is_stream(path) => self.stream_content(loc, path, None),
            Loc::Path(path) => {
                let media = path_media(path);
                let size = std::fs::metadata(path)?.len();
                if media == Media::Video {
                    return Ok(self.content(loc, Vec::new(), format!("Video · {size} bytes"), Vec::new(), Body::Video(MovieSource::File(path.clone()))));
                }
                if size > 64 * 1024 * 1024 {
                    return Ok(self.content(
                        loc,
                        Vec::new(),
                        format!("{} bytes", size),
                        Vec::new(),
                        Body::Info(vec![tr!("大文件可导出原始内容。", "Large file can be exported as raw content.").into()]),
                    ));
                }
                let bytes = std::fs::read(path)?;
                let body = if media == Media::Text {
                    match std::str::from_utf8(&bytes) {
                        Ok(s) => Body::text(s.lines().map(str::to_owned).collect(), None),
                        Err(_) => Body::Info(vec!["Binary text".into()]),
                    }
                } else if media == Media::Image {
                    let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()?;
                    let mut limits = image::Limits::default();
                    limits.max_image_width = Some(16384);
                    limits.max_image_height = Some(16384);
                    limits.max_alloc = Some(256 * 1024 * 1024);
                    reader.limits(limits);
                    let (width, height) = image::ImageReader::new(std::io::Cursor::new(&bytes)).with_guessed_format()?.into_dimensions()?;
                    ensure!(u64::from(width) * u64::from(height) <= 64 * 1024 * 1024, "Image exceeds 256 MB RGBA preview limit");
                    let rgba = reader.decode()?.to_rgba8();
                    Body::Image(vec![Frame { width: rgba.width(), height: rgba.height(), channels: 4, pixels: rgba.into_raw(), delay_ms: 0 }])
                } else if media == Media::Audio {
                    match vnab_media::audio::decode_any(&bytes) {
                        Ok((audio, _)) => Body::Audio(Arc::new(audio)),
                        Err(e) => Body::Info(vec![format!("音频解码失败：{e:#}")]),
                    }
                } else {
                    Body::Info(vec![format!("{} bytes", bytes.len())])
                };
                Ok(self.content(loc, bytes, format!("{} bytes", size), Vec::new(), body))
            }
            Loc::Engine(entry) => {
                let n = entry.as_any().downcast_ref::<UnityLoc>().context("Unity 位置类型错误")?;
                match n.place {
                    Place::Node(node) => {
                        let bundle = Bundle::open(&n.path, self.adapter.crypto)?;
                        let item = bundle.nodes.get(node).context("UnityFS 节点索引越界")?;
                        if crate::streams::is_stream(Path::new(&item.name)) {
                            self.stream_content(loc, &n.path, Some(node))
                        } else {
                            self.serialized_content(loc, &n.path, node)
                        }
                    }
                    Place::Class { node, id } => Ok(self.content(
                        loc,
                        Vec::new(),
                        "Unity class".into(),
                        vec![prop("ClassID", id)],
                        Body::Info(vec![format!("{} objects", self.object_items(&n.path, node, id)?.len())]),
                    )),
                    Place::PathIds(node) => Ok(self.content(
                        loc,
                        Vec::new(),
                        "Unity PathID".into(),
                        vec![prop("SerializedFile", self.parsed(&n.path, node)?.serialized_name(node))],
                        Body::Info(vec![tr!("可在列表筛选框中输入名称或完整 PathID。", "Filter this list by name or full PathID.").into()]),
                    )),
                    Place::Object { node, index } => self.load_object(loc, &n.path, node, index, task),
                    Place::CriWave(wave) => {
                        let bytes = wave.read(&n.path)?;
                        let props =
                            vec![prop("Wave ID", wave.id), prop(tr!("偏移", "Offset"), format!("0x{:X}", wave.offset)), prop(tr!("长度", "Length"), wave.size)];
                        let (body, info) = match vnab_media::decode_plain_hca(&bytes, task) {
                            Ok((audio, format)) => {
                                let summary = format!("{format} · {} Hz · {:.2} s", audio.rate, audio.seconds());
                                (Body::Audio(Arc::new(audio)), summary)
                            }
                            Err(err) => {
                                task.check()?;
                                (Body::text(vec![format!("CRI · {err:#}")], None), "CRI".into())
                            }
                        };
                        Ok(self.content(loc, bytes, info, props, body))
                    }
                }
            }
        }
    }
    fn tools(&self, _settings: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn vnab_core::engine::Gallery>>> {
        Ok(Some((self.adapter.gallery)(self, task)?))
    }
    fn rebuild(&self, _edit: &Edit, _text: &str, _settings: &EngineSettings, _task: &Task) -> Result<String> {
        bail!("Unity 资源当前只读")
    }
}

pub fn text_asset_payload(raw: &[u8]) -> Result<Vec<u8>> {
    let length = |at: usize| -> Result<usize> {
        let n = i32::from_le_bytes(raw.get(at..at + 4).context("TextAsset length truncated")?.try_into()?);
        ensure!(n >= 0, "negative TextAsset length");
        Ok(n as usize)
    };
    let name = length(0)?;
    let at = (4usize.checked_add(name).context("TextAsset name overflow")? + 3) & !3;
    let count = length(at)?;
    let start = at + 4;
    Ok(raw.get(start..start.checked_add(count).context("TextAsset payload overflow")?).context("TextAsset payload truncated")?.to_vec())
}

fn orient_sprite(frame: Frame, rotation: i64) -> Result<Frame> {
    if rotation == 0 {
        return Ok(frame);
    }
    ensure!(rotation <= 4 && rotation > 0, "unsupported Sprite packing rotation");
    let (w, h) = (frame.width as usize, frame.height as usize);
    let (ow, oh) = if rotation == 4 { (h, w) } else { (w, h) };
    let mut pixels = vec![0; frame.pixels.len()];
    for y in 0..oh {
        for x in 0..ow {
            let (sx, sy) = match rotation {
                1 => (w - 1 - x, y),
                2 => (x, h - 1 - y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (w - 1 - y, x),
                _ => (x, y),
            };
            let from = (sy * w + sx) * 4;
            let to = (y * ow + x) * 4;
            pixels[to..to + 4].copy_from_slice(&frame.pixels[from..from + 4]);
        }
    }
    Ok(Frame { width: ow as u32, height: oh as u32, pixels, ..frame })
}
#[cfg(test)]
mod sprite_orientation_tests {
    #[test]
    fn restores_vertical_pack() {
        let frame = vnab_core::browse::Frame { width: 1, height: 2, channels: 4, pixels: vec![1, 2, 3, 255, 4, 5, 6, 255], delay_ms: 0 };
        let f = super::orient_sprite(frame, 2).unwrap();
        assert_eq!(f.pixels, [4, 5, 6, 255, 1, 2, 3, 255]);
    }
}

#[cfg(test)]
mod file_header_tests {
    #[test]
    fn recognizes_serialized_header_and_rejects_false_size_or_stream() -> anyhow::Result<()> {
        let dir = std::env::temp_dir().join(format!("vnab-unity-header-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("unknown.asset");
        let mut data = vec![0u8; 128];
        data[0..4].copy_from_slice(&20u32.to_be_bytes());
        data[4..8].copy_from_slice(&128u32.to_be_bytes());
        data[8..12].copy_from_slice(&17u32.to_be_bytes());
        data[12..16].copy_from_slice(&64u32.to_be_bytes());
        std::fs::write(&path, &data)?;
        assert!(super::is_serialized(&path));
        let stream = dir.join("unknown.resource");
        std::fs::write(&stream, &data)?;
        assert!(!super::is_serialized(&stream));
        data[4..8].copy_from_slice(&129u32.to_be_bytes());
        std::fs::write(&path, &data)?;
        assert!(!super::is_serialized(&path));
        std::fs::remove_file(path)?;
        std::fs::remove_file(stream)?;
        std::fs::remove_dir(dir)?;
        Ok(())
    }
}
