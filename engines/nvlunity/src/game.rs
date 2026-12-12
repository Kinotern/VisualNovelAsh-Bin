//! Filesystem -> NVLUnity -> UnityFS nodes -> SerializedFile classes -> objects.
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, EngineLoc, EngineSettings, Frame, Item, ItemKind, Loc, Media, MovieSource, Tag, Tool, prop};
use vnab_core::engine::{Engine, Game};
use vnab_unity as unity;

use crate::bundle::Bundle;

#[derive(Debug, Clone, Copy)]
enum Place {
    Node(usize),
    Class { node: usize, id: i32 },
    Object { node: usize, index: usize },
}

type ParsedSlot = Arc<Mutex<Option<(PathBuf, usize, Arc<Parsed>)>>>;

#[derive(Debug)]
struct NvlLoc {
    root: PathBuf,
    path: PathBuf,
    place: Place,
    label: String,
    container: bool,
    cache: ParsedSlot,
}

fn is_bundle(path: &Path) -> bool {
    path.extension().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("nvldata"))
}

fn is_serialized(path: &Path) -> bool {
    path.extension().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("assets"))
        || path.file_name().is_some_and(|s| s.to_string_lossy() == "globalgamemanagers" || s.to_string_lossy() == "level0")
}

fn source_data(path: &Path, node: usize) -> Result<Vec<u8>> {
    if is_bundle(path) {
        Bundle::open(path)?.read_node(node)
    } else if node == 0 {
        Ok(std::fs::read(path)?)
    } else {
        bail!("普通 Unity 文件只有一个节点")
    }
}

impl EngineLoc for NvlLoc {
    fn key(&self) -> String {
        format!("nvlunity:{}:{:?}", self.path.display(), self.place)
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
        self.label.clone()
    }
    fn is_container(&self) -> bool {
        self.container
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        match self.place {
            Place::Node(node) => source_data(&self.path, node),
            Place::Class { .. } => bail!("虚拟分类没有原始字节"),
            Place::Object { node, index } => {
                let parsed = parsed_at(&self.cache, &self.path, node)?;
                let object = parsed.ser.objects.get(index).context("Unity 对象索引越界")?;
                let raw = parsed.ser.object_bytes(&parsed.data, object)?;
                if let Some(ty) = parsed.ser.type_of(object)
                    && ty.class_id == unity::class_id::TEXT_ASSET
                    && let Some(tree) = ty.node.as_ref()
                {
                    let value = unity::read_object(tree, raw)?;
                    if let Some(script) = value.get("m_Script").and_then(unity::Value::as_bytes) {
                        return Ok(script.to_vec());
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
pub(crate) struct Parsed {
    path: PathBuf,
    bundle: Option<Bundle>,
    pub(crate) data: Vec<u8>,
    pub(crate) ser: unity::Serialized,
}

impl Parsed {
    fn stream(&self, node: usize, path: &str, offset: u64, size: u64) -> Result<Vec<u8>> {
        ensure!(size <= 256 * 1024 * 1024, "单个资源超过 256 MB，当前预览不加载");
        if let Some(bundle) = &self.bundle {
            let stream = bundle.stream_for(node).context("UnityFS 未找到 .resS/.resource 流节点")?;
            let base = bundle.nodes[stream].offset;
            ensure!(offset.checked_add(size).is_some_and(|end| end <= bundle.nodes[stream].size), "Unity 流资源越界");
            bundle.read_range(base + offset, size)
        } else {
            let parent = self.path.parent().context("Unity 文件无目录")?;
            let named = Path::new(path).file_name().map(|name| parent.join(name));
            let paired = PathBuf::from(format!("{}.resS", self.path.display()));
            let file = named
                .filter(|candidate| candidate.is_file())
                .or_else(|| paired.is_file().then_some(paired))
                .or_else(|| {
                    let candidate = parent.join("resources.resource");
                    candidate.is_file().then_some(candidate)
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

fn parsed_at(cache: &ParsedSlot, path: &Path, node: usize) -> Result<Arc<Parsed>> {
    let mut slot = cache.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((old_path, old_node, parsed)) = slot.as_ref()
        && old_path == path
        && *old_node == node
    {
        return Ok(parsed.clone());
    }
    let bundle = if is_bundle(path) { Some(Bundle::open(path)?) } else { None };
    let data = if let Some(b) = &bundle { b.read_node(node)? } else { source_data(path, node)? };
    let ser = unity::Serialized::parse(&data).with_context(|| format!("解析 SerializedFile {} 失败", path.display()))?;
    let parsed = Arc::new(Parsed { path: path.to_path_buf(), bundle, data, ser });
    *slot = Some((path.to_path_buf(), node, parsed.clone()));
    Ok(parsed)
}

pub struct NvlUnityGame {
    root: PathBuf,
    last: ParsedSlot,
}

impl NvlUnityGame {
    pub fn new(root: &Path) -> Self {
        Self { root: root.to_path_buf(), last: Arc::new(Mutex::new(None)) }
    }

    pub(crate) fn parsed(&self, path: &Path, node: usize) -> Result<Arc<Parsed>> {
        parsed_at(&self.last, path, node)
    }

    fn loc(&self, path: &Path, place: Place, label: String, container: bool) -> Loc {
        Loc::Engine(Arc::new(NvlLoc { root: self.root.clone(), path: path.to_path_buf(), place, label, container, cache: self.last.clone() }))
    }

    fn item(&self, path: &Path, place: Place, label: String, kind: ItemKind, size: u64, count: Option<usize>, media: Media) -> Item {
        let container = matches!(kind, ItemKind::Archive | ItemKind::Group | ItemKind::Dir);
        Item { name: label.clone(), kind, size, count, time: 0, loc: self.loc(path, place, label, container), tag: Tag::media(media) }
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

    fn node_items(&self, path: &Path) -> Result<Vec<Item>> {
        let bundle = Bundle::open(path)?;
        Ok(bundle
            .nodes
            .iter()
            .enumerate()
            .map(|(node, n)| {
                let stream = n.name.ends_with(".resS") || n.name.ends_with(".resource");
                self.item(path, Place::Node(node), n.name.clone(), if stream { ItemKind::File } else { ItemKind::Archive }, n.size, None, Media::Binary)
            })
            .collect())
    }

    fn class_items(&self, path: &Path, node: usize) -> Result<Vec<Item>> {
        let parsed = self.parsed(path, node)?;
        let mut counts = BTreeMap::<i32, usize>::new();
        for obj in &parsed.ser.objects {
            *counts.entry(parsed.ser.type_of(obj).map_or(-1, |t| t.class_id)).or_default() += 1;
        }
        Ok(counts
            .into_iter()
            .map(|(id, count)| {
                self.item(path, Place::Class { node, id }, format!("{} ({id})", unity::class_id::label(id)), ItemKind::Group, 0, Some(count), Media::Unknown)
            })
            .collect())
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
                let name = quick_name(parsed.ser.object_bytes(&parsed.data, obj).unwrap_or(&[])).unwrap_or_else(|| format!("PathID {}", obj.path_id));
                self.item(path, Place::Object { node, index }, name, ItemKind::File, obj.size as u64, None, class_media(id))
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
            prop(tr!("类型", "Type"), format!("{} ({})", unity::class_id::label(ty.class_id), ty.class_id)),
            prop(tr!("长度", "Length"), bytes.len()),
        ];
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
        if ty.class_id == unity::class_id::TEXT_ASSET {
            if let Some(script) = value.get("m_Script").and_then(unity::Value::as_bytes) {
                let body = if let Some(lines) = crate::script::reader_lines(script) {
                    notes.push(prop(tr!("格式", "Format"), "NVLMaker compiled AST"));
                    Body::text(lines, None)
                } else if let Some(text) = crate::script::plain_text(script) {
                    Body::text(text.lines().map(str::to_owned).collect(), None)
                } else {
                    Body::Info(vec![tr!("二进制脚本；可查看结构或导出原始字节。", "Binary script; inspect its structure or export raw bytes.").into()])
                };
                return Ok(self.content(loc, script.to_vec(), format!("TextAsset · {} bytes", script.len()), notes, body));
            }
        }
        if ty.class_id == unity::class_id::AUDIO_CLIP {
            match media_payload(&parsed, node, &value, "m_AudioData") {
                Ok(payload) => {
                    let decoded = if payload.starts_with(b"FSB5") {
                        match unity::fsb::parse(&payload) {
                            Ok(header) => notes.push(prop("FSB5", header.summary())),
                            Err(error) => notes.push(prop("FSB5", format!("{error:#}"))),
                        }
                        unity::fsb::to_ogg(&payload).and_then(|ogg| vnab_media::audio::decode_any(&ogg))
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
        Ok(self.content(loc, bytes, unity::class_id::label(ty.class_id).into(), notes, Body::text(lines, None)))
    }
}

pub(crate) fn quick_name(bytes: &[u8]) -> Option<String> {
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

fn external_range(value: &unity::Value) -> Result<(String, u64, u64)> {
    let source = value.get("path").or_else(|| value.get("m_Source")).or_else(|| value.get("m_Path")).and_then(unity::Value::as_str).unwrap_or("").to_owned();
    let offset = value.get("offset").or_else(|| value.get("m_Offset")).and_then(unity::Value::as_u64).context("Unity 流偏移缺失")?;
    let size = value.get("size").or_else(|| value.get("m_Size")).and_then(unity::Value::as_u64).context("Unity 流长度缺失")?;
    Ok((source, offset, size))
}

fn texture_from_value(parsed: &Parsed, node: usize, value: &unity::Value) -> Result<unity::Texture> {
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

fn media_payload(parsed: &Parsed, node: usize, value: &unity::Value, inline: &str) -> Result<Vec<u8>> {
    if let Some(data) = value.get(inline).and_then(unity::Value::as_bytes)
        && !data.is_empty()
    {
        return Ok(data.to_vec());
    }
    let stream = value.get("m_Resource").unwrap_or(value);
    let (path, offset, size) = external_range(stream)?;
    parsed.stream(node, &path, offset, size)
}

pub(crate) fn sprite_frame(parsed: &Parsed, node: usize, value: &unity::Value) -> Result<Frame> {
    let rd = value.get("m_RD").context("Sprite 缺少渲染数据")?;
    if rd.get("texture").and_then(pointer_id).unwrap_or(0) == 0 {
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
        return sprite_frame_with_render(parsed, node, entry.get("second").context("SpriteAtlas 渲染数据缺失")?);
    }
    sprite_frame_with_render(parsed, node, rd)
}

fn pointer_id(value: &unity::Value) -> Option<i64> {
    (value.get("m_FileID")?.as_i64()? == 0).then(|| value.get("m_PathID")?.as_i64()).flatten()
}

fn sprite_frame_with_render(parsed: &Parsed, node: usize, rd: &unity::Value) -> Result<Frame> {
    let ptr = rd.get("texture").context("Sprite 渲染数据没有纹理引用")?;
    ensure!(ptr.get("m_FileID").and_then(unity::Value::as_i64) == Some(0), "Sprite 纹理位于其他文件");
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
    ensure!((settings >> 2) & 0xF == 0, "Sprite 图集区域被旋转（settingsRaw={settings}），暂不支持预览");
    let mut pixels = vec![0; w * h * 4];
    for row in 0..h {
        let src_y = tex.height as usize - y - h + row;
        let begin = (src_y * tex.width as usize + x) * 4;
        pixels[row * w * 4..(row + 1) * w * 4].copy_from_slice(&rgba[begin..begin + w * 4]);
    }
    Ok(Frame { width: w as u32, height: h as u32, channels: 4, pixels, delay_ms: 0 })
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

impl Game for NvlUnityGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::NvlUnityEngine
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn children(&self, loc: &Loc, _settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            Loc::Path(path) if path.is_dir() => self.disk_items(path),
            Loc::Path(path) if is_bundle(path) => self.node_items(path),
            Loc::Path(path) if is_serialized(path) => self.class_items(path, 0),
            Loc::Engine(entry) => {
                let n = entry.as_any().downcast_ref::<NvlLoc>().context("NVLUnity 位置类型错误")?;
                match n.place {
                    Place::Node(node) => self.class_items(&n.path, node),
                    Place::Class { node, id } => self.object_items(&n.path, node, id),
                    Place::Object { .. } => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }
    fn is_archive(&self, path: &Path) -> bool {
        is_bundle(path) || is_serialized(path)
    }
    fn load(&self, loc: &Loc, _settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        match loc {
            Loc::Path(path) if path.is_dir() => Ok(self.content(loc, Vec::new(), "Directory".into(), Vec::new(), Body::Info(Vec::new()))),
            Loc::Path(path) if is_bundle(path) => {
                let bundle = Bundle::open(path)?;
                let lines = bundle.nodes.iter().map(|n| format!("{} · {} 字节", n.name, n.size)).collect();
                Ok(self.content(
                    loc,
                    Vec::new(),
                    format!("UnityFS v{} · {} nodes", bundle.version, bundle.nodes.len()),
                    vec![prop("Unity", bundle.unity_version), prop(tr!("节点", "Nodes"), bundle.nodes.len())],
                    Body::Info(lines),
                ))
            }
            Loc::Path(path) if is_serialized(path) => {
                let parsed = self.parsed(path, 0)?;
                Ok(self.content(
                    loc,
                    Vec::new(),
                    format!("SerializedFile · {} objects", parsed.ser.objects.len()),
                    vec![prop("Unity", &parsed.ser.unity_version), prop(tr!("对象", "Objects"), parsed.ser.objects.len())],
                    Body::Info(Vec::new()),
                ))
            }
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
                let n = entry.as_any().downcast_ref::<NvlLoc>().context("NVLUnity 位置类型错误")?;
                match n.place {
                    Place::Node(node) => {
                        let bundle = Bundle::open(&n.path)?;
                        let item = bundle.nodes.get(node).context("UnityFS 节点索引越界")?;
                        if item.name.ends_with(".resS") || item.name.ends_with(".resource") {
                            return Ok(self.content(
                                loc,
                                Vec::new(),
                                "Unity resource stream".into(),
                                vec![prop(tr!("长度", "Length"), item.size)],
                                Body::Info(Vec::new()),
                            ));
                        }
                        let parsed = self.parsed(&n.path, node)?;
                        Ok(self.content(
                            loc,
                            Vec::new(),
                            format!("SerializedFile · {} objects", parsed.ser.objects.len()),
                            vec![prop("Unity", &parsed.ser.unity_version)],
                            Body::Info(Vec::new()),
                        ))
                    }
                    Place::Class { node, id } => Ok(self.content(
                        loc,
                        Vec::new(),
                        "Unity class".into(),
                        vec![prop("ClassID", id)],
                        Body::Info(vec![format!("{} objects", self.object_items(&n.path, node, id)?.len())]),
                    )),
                    Place::Object { node, index } => self.load_object(loc, &n.path, node, index, task),
                }
            }
        }
    }
    fn tools(&self, _settings: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn gallery(&self, _settings: &EngineSettings, task: &Task) -> Result<Option<Arc<dyn vnab_core::engine::Gallery>>> {
        Ok(Some(crate::gallery::create(self, task)?))
    }
    fn rebuild(&self, _edit: &Edit, _text: &str, _settings: &EngineSettings, _task: &Task) -> Result<String> {
        bail!("NVLUnity 资源当前只读")
    }
}
