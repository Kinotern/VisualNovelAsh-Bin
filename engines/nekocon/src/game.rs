//! Lazy logical browse over the two catalogs and the main Unity data bundle.
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Edit, EngineLoc, EngineSettings, Frame, Item, ItemKind, Loc, Media, MovieSource, Tag, Tool, prop};
use vnab_core::engine::{Engine, Game};

use crate::{cri, dds, nekocore, unity};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Source {
    Catalog(usize),
    Main,
}

#[derive(Debug, Clone)]
enum Place {
    Folder { bundle: bool, prefix: String },
    Resource(Source),
    AwbTrack { source: Source, index: usize },
    UsmFragment(Source),
    Node { source: Source, node: usize },
    Class { source: Source, node: usize, id: i32 },
    Object { source: Source, node: usize, index: usize },
}

#[derive(Debug)]
struct NekoLoc {
    root: PathBuf,
    place: Place,
    label: String,
    raw_path: Option<PathBuf>,
    xor_name: Option<String>,
    container: bool,
}

impl NekoLoc {
    fn key_text(&self) -> String {
        format!("nekocon:{}:{:?}", self.root.display(), self.place)
    }
}

impl EngineLoc for NekoLoc {
    fn key(&self) -> String {
        self.key_text()
    }
    fn cache_key(&self) -> String {
        let meta = self.raw_path.as_ref().and_then(|p| std::fs::metadata(p).ok());
        let len = meta.as_ref().map_or(0, std::fs::Metadata::len);
        let modified = meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        format!("{}@{len}@{modified}", self.key_text())
    }
    fn name(&self) -> String {
        self.label.clone()
    }
    fn file_name(&self) -> String {
        self.label.rsplit('/').next().unwrap_or(&self.label).into()
    }
    fn is_container(&self) -> bool {
        self.container
    }
    fn game_root(&self) -> Option<PathBuf> {
        Some(self.root.clone())
    }
    fn read(&self) -> Result<Vec<u8>> {
        match &self.place {
            Place::Resource(_) | Place::AwbTrack { .. } | Place::UsmFragment(_) | Place::Node { .. } | Place::Object { .. } => {
                let path = self.raw_path.as_ref().context("resource path unavailable")?;
                let mut data = std::fs::read(path)?;
                if let Some(name) = &self.xor_name
                    && !data.starts_with(b"UnityFS")
                    && !data.starts_with(b"DDS ")
                {
                    nekocore::xor_in_place(&mut data, name);
                }
                if let Place::Object { node, index, .. } = self.place {
                    let bundle = unity::Bundle::parse(&data)?;
                    let ser_bytes = bundle.slice(bundle.nodes.get(node).context("node index out of range")?)?;
                    let ser = unity::Serialized::parse(ser_bytes)?;
                    let obj = ser.objects.get(index).context("object index out of range")?;
                    return Ok(ser.object_bytes(ser_bytes, obj)?.to_vec());
                }
                if let Place::Node { node, .. } = self.place {
                    let bundle = unity::Bundle::parse(&data)?;
                    return Ok(bundle.slice(bundle.nodes.get(node).context("node index out of range")?)?.to_vec());
                }
                if let Place::AwbTrack { index, .. } = self.place {
                    let span = *cri::awb_entries(&data)?.get(index).context("AWB track index out of range")?;
                    return Ok(span.bytes(&data)?.to_vec());
                }
                if let Place::UsmFragment(_) = self.place {
                    let usm = cri::parse_usm(&data)?;
                    return cri::ivf_fragment(&data, &usm);
                }
                Ok(data)
            }
            _ => bail!("虚拟目录没有原始字节 / virtual folder has no bytes"),
        }
    }
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

struct Parsed {
    raw: Arc<Vec<u8>>,
    bundle: unity::Bundle,
    serials: Mutex<HashMap<usize, Arc<unity::Serialized>>>,
}

impl Parsed {
    fn node_bytes(&self, node: usize) -> Result<&[u8]> {
        self.bundle.slice(self.bundle.nodes.get(node).context("node index out of range")?)
    }
    fn serial(&self, node: usize) -> Result<Arc<unity::Serialized>> {
        if let Some(s) = self.serials.lock().unwrap_or_else(|e| e.into_inner()).get(&node) {
            return Ok(s.clone());
        }
        let s = Arc::new(unity::Serialized::parse(self.node_bytes(node)?)?);
        self.serials.lock().unwrap_or_else(|e| e.into_inner()).insert(node, s.clone());
        Ok(s)
    }
    fn data_nodes(&self) -> Vec<usize> {
        self.bundle
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                let name = n.name.to_ascii_lowercase();
                !name.ends_with(".ress") && !name.ends_with(".resource")
            })
            .map(|(i, _)| i)
            .collect()
    }
    fn stream(&self, node: usize) -> Option<&[u8]> {
        let name = &self.bundle.nodes.get(node)?.name;
        self.bundle
            .nodes
            .iter()
            .find(|n| n.name.eq_ignore_ascii_case(&format!("{name}.resS")))
            .and_then(|n| self.bundle.slice(n).ok())
            .or_else(|| self.bundle.stream().map(|(_, b)| b))
    }
}

pub struct NekoConneGame {
    root: PathBuf,
    files: Vec<String>,
    bundles: Vec<String>,
    last: Mutex<Option<(Source, Arc<Parsed>)>>,
}

impl NekoConneGame {
    pub fn open(root: &Path) -> Result<Self> {
        let res = root.join("resources");
        let files = nekocore::load_catalog(&res, nekocore::CATALOG_FILE).map_err(anyhow::Error::msg)?;
        let bundles = nekocore::load_catalog(&res, nekocore::CATALOG_BUNDLE).map_err(anyhow::Error::msg)?;
        Ok(Self { root: root.to_path_buf(), files, bundles, last: Mutex::new(None) })
    }
    fn names(&self, bundle: bool) -> &[String] {
        if bundle { &self.bundles } else { &self.files }
    }
    fn entry(&self, source: Source) -> Result<(&str, bool)> {
        match source {
            Source::Catalog(i) if i < self.files.len() => Ok((&self.files[i], false)),
            Source::Catalog(i) => self.bundles.get(i - self.files.len()).map(|s| (s.as_str(), true)).context("catalog entry out of range"),
            Source::Main => Ok(("data.unity3d", true)),
        }
    }
    fn path(&self, source: Source) -> Result<PathBuf> {
        match source {
            Source::Main => Ok(self.root.join("NekoConne_Data/data.unity3d")),
            _ => {
                let (name, bundle) = self.entry(source)?;
                Ok(nekocore::local_path(&self.root.join("resources"), name, bundle))
            }
        }
    }
    fn raw(&self, source: Source) -> Result<Vec<u8>> {
        let path = self.path(source)?;
        let mut bytes = std::fs::read(&path).with_context(|| path.display().to_string())?;
        if source == Source::Main {
            return Ok(bytes);
        }
        let (name, bundle) = self.entry(source)?;
        if (bundle || name.to_ascii_lowercase().ends_with(".dds")) && !bytes.starts_with(b"UnityFS") && !bytes.starts_with(b"DDS ") {
            nekocore::xor_in_place(&mut bytes, name);
        }
        Ok(bytes)
    }
    fn parsed(&self, source: Source) -> Result<Arc<Parsed>> {
        if let Some((old, parsed)) = self.last.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            && *old == source
        {
            return Ok(parsed.clone());
        }
        let raw = Arc::new(self.raw(source)?);
        let bundle = unity::Bundle::parse(&raw)?;
        let parsed = Arc::new(Parsed { raw, bundle, serials: Mutex::new(HashMap::new()) });
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((source, parsed.clone()));
        Ok(parsed)
    }
    fn loc(&self, place: Place, label: impl Into<String>) -> Loc {
        let source = match place {
            Place::Resource(s)
            | Place::UsmFragment(s)
            | Place::AwbTrack { source: s, .. }
            | Place::Node { source: s, .. }
            | Place::Object { source: s, .. } => Some(s),
            _ => None,
        };
        let raw_path = source.and_then(|s| self.path(s).ok());
        let is_bundle = source.and_then(|s| self.entry(s).ok()).is_some_and(|(_, b)| b);
        let xor_name = source.and_then(|s| {
            self.entry(s).ok().and_then(|(name, bundle)| (bundle && s != Source::Main || name.to_ascii_lowercase().ends_with(".dds")).then(|| name.to_owned()))
        });
        let container = matches!(place, Place::Folder { .. } | Place::Class { .. } | Place::Node { .. })
            || matches!(place, Place::Resource(_))
                && (is_bundle || source.and_then(|s| self.entry(s).ok()).is_some_and(|(n, _)| n.ends_with(".awb") || n.ends_with(".usm")));
        Loc::Engine(Arc::new(NekoLoc { root: self.root.clone(), place, label: label.into(), raw_path, xor_name, container }))
    }
    fn item(&self, place: Place, name: String, kind: ItemKind, count: Option<usize>, media: Media) -> Item {
        Item { name: name.clone(), kind, size: 0, count, time: 0, loc: self.loc(place, name), tag: Tag::media(media) }
    }
    fn folder_items(&self, bundle: bool, prefix: &str) -> Vec<Item> {
        let mut folders: BTreeMap<String, usize> = BTreeMap::new();
        let mut result = Vec::new();
        for (local_i, name) in self.names(bundle).iter().enumerate() {
            let Some(rest) = name.strip_prefix(prefix) else { continue };
            if let Some((dir, _)) = rest.split_once('/') {
                *folders.entry(dir.to_owned()).or_default() += 1;
            } else if !rest.is_empty() {
                let i = if bundle { self.files.len() + local_i } else { local_i };
                let media = if rest.to_ascii_lowercase().ends_with(".dds") {
                    Media::Image
                } else if rest.to_ascii_lowercase().ends_with(".usm") {
                    Media::Video
                } else if rest.to_ascii_lowercase().ends_with(".awb") {
                    Media::Audio
                } else if rest.to_ascii_lowercase().ends_with(".acb") {
                    Media::Data
                } else if rest.to_ascii_lowercase().ends_with(".json") || rest.to_ascii_lowercase().ends_with(".txt") {
                    Media::Text
                } else {
                    Media::Binary
                };
                result.push(self.item(
                    Place::Resource(Source::Catalog(i)),
                    rest.to_owned(),
                    if bundle || rest.to_ascii_lowercase().ends_with(".awb") || rest.to_ascii_lowercase().ends_with(".usm") {
                        ItemKind::Archive
                    } else {
                        ItemKind::File
                    },
                    None,
                    media,
                ));
            }
        }
        let mut out = Vec::with_capacity(folders.len() + result.len());
        for (dir, count) in folders {
            out.push(self.item(Place::Folder { bundle, prefix: format!("{prefix}{dir}/") }, dir, ItemKind::Dir, Some(count), Media::Unknown));
        }
        result.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(result);
        out
    }
    fn node_items(&self, source: Source) -> Result<Vec<Item>> {
        let parsed = self.parsed(source)?;
        Ok(parsed
            .data_nodes()
            .into_iter()
            .map(|node| {
                let n = &parsed.bundle.nodes[node];
                let mut item = self.item(Place::Node { source, node }, n.name.clone(), ItemKind::Archive, None, Media::Binary);
                item.size = n.size;
                item
            })
            .collect())
    }
    fn class_items(&self, source: Source, node: usize) -> Result<Vec<Item>> {
        let parsed = self.parsed(source)?;
        let ser = parsed.serial(node)?;
        let mut counts = BTreeMap::<i32, usize>::new();
        for o in &ser.objects {
            *counts.entry(ser.type_of(o).map_or(-1, |t| t.class_id)).or_default() += 1;
        }
        Ok(counts
            .into_iter()
            .map(|(id, n)| {
                self.item(Place::Class { source, node, id }, format!("{} ({id})", unity::class_id::label(id)), ItemKind::Group, Some(n), Media::Unknown)
            })
            .collect())
    }
    fn object_items(&self, source: Source, node: usize, id: i32) -> Result<Vec<Item>> {
        let parsed = self.parsed(source)?;
        let ser = parsed.serial(node)?;
        let mut out = Vec::new();
        for (index, obj) in ser.objects.iter().enumerate() {
            if ser.type_of(obj).map_or(-1, |t| t.class_id) != id {
                continue;
            }
            let name = format!("{} · PathID {}", unity::class_id::label(id), obj.path_id);
            let media = if id == unity::class_id::TEXTURE2D {
                Media::Image
            } else if id == 49 {
                Media::Text
            } else {
                Media::Data
            };
            let mut item = self.item(Place::Object { source, node, index }, name, ItemKind::File, None, media);
            item.size = u64::from(obj.size);
            out.push(item);
        }
        Ok(out)
    }
    fn content(&self, loc: &Loc, bytes: Vec<u8>, info: String, notes: Vec<String>, body: Body) -> Content {
        Content { key: loc.key(), name: loc.file_name(), bytes: Arc::new(bytes), info, notes, body, edit: None, merged: None, diff: None, inspect: None }
    }
    fn load_object(&self, loc: &Loc, source: Source, node: usize, index: usize, task: &Task) -> Result<Content> {
        let parsed = self.parsed(source)?;
        let ser = parsed.serial(node)?;
        let obj = ser.objects.get(index).context("object index out of range")?;
        let ty = ser.type_of(obj).context("object type not found")?;
        let ser_bytes = parsed.node_bytes(node)?;
        let bytes = ser.object_bytes(ser_bytes, obj)?.to_vec();
        let mut notes = vec![
            prop("PathID", obj.path_id),
            prop(tr!("类", "Class"), format!("{} ({})", unity::class_id::label(ty.class_id), ty.class_id)),
            prop(tr!("长度", "Size"), obj.size),
        ];
        if ty.class_id == unity::class_id::TEXT_ASSET && ty.node.is_none() {
            let (name, script) = parse_text_asset(&bytes)?;
            notes.push(prop(tr!("名称", "Name"), name));
            let body = match std::str::from_utf8(script) {
                Ok(text) => Body::text(text.lines().map(str::to_owned).collect(), None),
                Err(_) => Body::Info(vec![tr!("二进制 TextAsset；可导出原始对象字节。", "Binary TextAsset; export the raw object bytes.").into()]),
            };
            return Ok(self.content(loc, bytes.clone(), format!("TextAsset · {} bytes", script.len()), notes, body));
        }
        let Some(tree) = ty.node.as_ref().or_else(|| unity::fallback_tree(&ser.unity_version, ty.class_id)) else {
            return Ok(self.content(
                loc,
                bytes,
                "SerializedFile object".into(),
                notes,
                Body::Info(vec![tr!("此对象无内嵌类型树，可导出原始字节。", "This object has no embedded type tree; raw bytes can be exported.").into()]),
            ));
        };
        task.check()?;
        let value = unity::read_object(tree, &bytes)?;
        if let Some(name) = value.get("m_Name").and_then(unity::Value::as_str) {
            notes.push(prop(tr!("名称", "Name"), name));
        }
        if ty.class_id == unity::class_id::TEXTURE2D {
            let tex = unity::texture(&value, parsed.stream(node))?;
            notes.push(prop(tr!("尺寸", "Size"), format!("{}×{}", tex.width, tex.height)));
            notes.push(prop(tr!("格式", "Format"), unity::format_label(tex.format)));
            let pixels = unity::decode_rgba(&tex)?;
            let frame = Frame { width: tex.width, height: tex.height, channels: 4, pixels, delay_ms: 0 };
            return Ok(self.content(loc, bytes, format!("Texture2D · {}×{}", tex.width, tex.height), notes, Body::Image(vec![frame])));
        }
        if ty.class_id == unity::class_id::SPRITE {
            match sprite_frame(&parsed, node, &ser, &value) {
                Ok(frame) => {
                    let info = format!("Sprite · {}×{}", frame.width, frame.height);
                    return Ok(self.content(loc, bytes, info, notes, Body::Image(vec![frame])));
                }
                Err(e) => {
                    notes.push(prop(tr!("预览", "Preview"), format!("{e:#}")));
                }
            }
        }
        if ty.class_id == 49 {
            let script = value
                .get("m_Script")
                .and_then(|v| match v {
                    unity::Value::Bytes(b) => Some(b.as_slice()),
                    unity::Value::Str(s) => Some(s.as_bytes()),
                    _ => None,
                })
                .unwrap_or(&[]);
            let body = match std::str::from_utf8(script) {
                Ok(text) => Body::text(text.lines().map(str::to_owned).collect(), None),
                Err(_) => Body::Info(vec![tr!("二进制 TextAsset；可导出原始对象字节。", "Binary TextAsset; export the raw object bytes.").into()]),
            };
            return Ok(self.content(loc, bytes, format!("TextAsset · {} bytes", script.len()), notes, body));
        }
        let mut lines = Vec::new();
        describe_value(&value, "", 0, &mut lines);
        Ok(self.content(loc, bytes, format!("{} · {} bytes", unity::class_id::label(ty.class_id), obj.size), notes, Body::text(lines, None)))
    }
}

fn value_number(v: &unity::Value) -> Option<f64> {
    match v {
        unity::Value::Float(f) => Some(f64::from(*f)),
        unity::Value::Double(f) => Some(*f),
        _ => v.as_i64().map(|i| i as f64),
    }
}

fn parse_text_asset(bytes: &[u8]) -> Result<(String, &[u8])> {
    let len_at = |at: usize| -> Result<usize> {
        let b = bytes.get(at..at.checked_add(4).context("TextAsset offset overflow")?).context("TextAsset length missing")?;
        Ok(u32::from_le_bytes(b.try_into().unwrap_or([0; 4])) as usize)
    };
    let name_len = len_at(0)?;
    anyhow::ensure!(name_len <= 4096, "TextAsset name too long");
    let name_end = 4usize.checked_add(name_len).context("TextAsset name size overflow")?;
    let name = std::str::from_utf8(bytes.get(4..name_end).context("TextAsset name truncated")?)?.to_owned();
    let script_at = name_end.checked_add(3).context("TextAsset alignment overflow")? & !3;
    let script_len = len_at(script_at)?;
    let start = script_at.checked_add(4).context("TextAsset script offset overflow")?;
    let end = start.checked_add(script_len).context("TextAsset script size overflow")?;
    Ok((name, bytes.get(start..end).context("TextAsset script truncated")?))
}

fn pointer_id(v: &unity::Value) -> Option<i64> {
    if v.get("m_FileID")?.as_i64()? != 0 {
        return None;
    }
    v.get("m_PathID")?.as_i64()
}

fn sprite_frame(parsed: &Parsed, node: usize, ser: &unity::Serialized, sprite: &unity::Value) -> Result<Frame> {
    let rd = sprite.get("m_RD").context("Sprite has no render data")?;
    let direct = rd.get("texture").and_then(pointer_id).unwrap_or(0);
    let render = if direct != 0 {
        rd
    } else {
        let atlas_id = sprite.get("m_SpriteAtlas").and_then(pointer_id).filter(|&i| i != 0).context("Sprite has no texture or local atlas")?;
        let atlas_obj = ser.objects.iter().find(|o| o.path_id == atlas_id).context("SpriteAtlas reference not found in this node")?;
        let atlas_type = ser.type_of(atlas_obj).context("SpriteAtlas type missing")?;
        let atlas_tree =
            atlas_type.node.as_ref().or_else(|| unity::fallback_tree(&ser.unity_version, atlas_type.class_id)).context("SpriteAtlas type tree missing")?;
        let atlas = unity::read_object(atlas_tree, ser.object_bytes(parsed.node_bytes(node)?, atlas_obj)?)?;
        let key = sprite.get("m_RenderDataKey").context("Sprite render key missing")?;
        let map = match atlas.get("m_RenderDataMap") {
            Some(unity::Value::Arr(v)) => v,
            _ => bail!("SpriteAtlas render map missing"),
        };
        let entry = map.iter().find(|e| e.get("first") == Some(key)).context("Sprite render key not in SpriteAtlas")?;
        // The owned atlas value lives until the crop is complete.
        return sprite_frame_with_render(parsed, node, ser, entry.get("second").context("SpriteAtlas render entry missing")?);
    };
    sprite_frame_with_render(parsed, node, ser, render)
}

fn sprite_frame_with_render(parsed: &Parsed, node: usize, ser: &unity::Serialized, render: &unity::Value) -> Result<Frame> {
    let texture_id = render.get("texture").and_then(pointer_id).filter(|&i| i != 0).context("Sprite render data has no local texture")?;
    let texture_obj = ser.objects.iter().find(|o| o.path_id == texture_id).context("Sprite texture reference not found")?;
    let texture_tree = ser
        .type_of(texture_obj)
        .and_then(|t| t.node.as_ref().or_else(|| unity::fallback_tree(&ser.unity_version, t.class_id)))
        .context("Sprite texture type tree missing")?;
    let val = unity::read_object(texture_tree, ser.object_bytes(parsed.node_bytes(node)?, texture_obj)?)?;
    let tex = unity::texture(&val, parsed.stream(node))?;
    let pixels = unity::decode_rgba(&tex)?;
    let rect = render.get("textureRect").context("Sprite texture rectangle missing")?;
    let get = |field: &str| -> Result<usize> {
        let n = rect.get(field).and_then(value_number).with_context(|| format!("Sprite rectangle has no {field}"))?;
        anyhow::ensure!(n.is_finite() && n >= 0.0, "invalid Sprite rectangle {field}={n}");
        Ok(n.round() as usize)
    };
    let (x, y, w, h) = (get("x")?, get("y")?, get("width")?, get("height")?);
    anyhow::ensure!(w > 0 && h > 0 && x + w <= tex.width as usize && y + h <= tex.height as usize, "Sprite rectangle outside atlas texture");
    let settings = render.get("settingsRaw").and_then(unity::Value::as_i64).unwrap_or(0);
    anyhow::ensure!((settings >> 2) & 0xF == 0, "rotated Sprite atlas rectangle ({settings}) requires rotation handling");
    let mut out = vec![0u8; w * h * 4];
    for row in 0..h {
        let src_y = tex.height as usize - y - h + row;
        let src_at = (src_y * tex.width as usize + x) * 4;
        out[row * w * 4..(row + 1) * w * 4].copy_from_slice(&pixels[src_at..src_at + w * 4]);
    }
    Ok(Frame { width: w as u32, height: h as u32, channels: 4, pixels: out, delay_ms: 0 })
}

fn describe_value(v: &unity::Value, prefix: &str, depth: usize, out: &mut Vec<String>) {
    if out.len() >= 2000 || depth > 5 {
        return;
    }
    match v {
        unity::Value::Obj(fields) => {
            for (key, v) in fields {
                describe_value(v, &format!("{prefix}{key}."), depth + 1, out);
            }
        }
        unity::Value::Arr(items) => {
            out.push(format!("{}[{} items]", prefix.trim_end_matches('.'), items.len()));
            for (i, v) in items.iter().take(20).enumerate() {
                describe_value(v, &format!("{prefix}[{i}]."), depth + 1, out);
            }
        }
        unity::Value::Bytes(b) => out.push(format!("{}: <{} bytes>", prefix.trim_end_matches('.'), b.len())),
        _ => out.push(format!("{}: {v:?}", prefix.trim_end_matches('.'))),
    }
}

impl Game for NekoConneGame {
    fn engine(&self) -> &'static dyn Engine {
        &crate::engine::NekoConneEngine
    }
    fn root(&self) -> &Path {
        &self.root
    }
    fn children(&self, loc: &Loc, _settings: &EngineSettings) -> Result<Vec<Item>> {
        match loc {
            Loc::Path(p) if p == &self.root => Ok(vec![
                self.item(
                    Place::Folder { bundle: false, prefix: String::new() },
                    tr!("普通资源", "Files").into(),
                    ItemKind::Dir,
                    Some(self.files.len()),
                    Media::Unknown,
                ),
                self.item(
                    Place::Folder { bundle: true, prefix: String::new() },
                    "AssetBundles".into(),
                    ItemKind::Dir,
                    Some(self.bundles.len()),
                    Media::Unknown,
                ),
                self.item(Place::Resource(Source::Main), "data.unity3d".into(), ItemKind::Archive, None, Media::Binary),
            ]),
            Loc::Path(p) if self.is_archive(p) => self.node_items(Source::Main),
            Loc::Engine(e) => {
                let n = e.as_any().downcast_ref::<NekoLoc>().context("unexpected location type")?;
                match &n.place {
                    Place::Folder { bundle, prefix } => Ok(self.folder_items(*bundle, prefix)),
                    Place::Resource(source) => {
                        let (name, is_bundle) = self.entry(*source)?;
                        if is_bundle {
                            let parsed = self.parsed(*source)?;
                            let nodes = parsed.data_nodes();
                            if nodes.len() == 1 { self.class_items(*source, nodes[0]) } else { self.node_items(*source) }
                        } else if name.ends_with(".awb") {
                            let bytes = self.raw(*source)?;
                            if bytes.starts_with(b"version https://git-lfs.github.com/spec/v1") {
                                return Ok(Vec::new());
                            }
                            Ok(cri::awb_entries(&bytes)?
                                .into_iter()
                                .enumerate()
                                .map(|(index, span)| {
                                    let mut item = self.item(
                                        Place::AwbTrack { source: *source, index },
                                        format!("音轨 {:03}.hca", index + 1),
                                        ItemKind::File,
                                        None,
                                        Media::Audio,
                                    );
                                    item.size = (span.end - span.start) as u64;
                                    item
                                })
                                .collect())
                        } else if name.ends_with(".usm") {
                            Ok(vec![self.item(
                                Place::UsmFragment(*source),
                                tr!("VP9 片段（实验性）.ivf", "VP9 fragment (experimental).ivf").into(),
                                ItemKind::File,
                                None,
                                Media::Video,
                            )])
                        } else {
                            Ok(Vec::new())
                        }
                    }
                    Place::AwbTrack { .. } | Place::UsmFragment(_) => Ok(Vec::new()),
                    Place::Node { source, node } => self.class_items(*source, *node),
                    Place::Class { source, node, id } => self.object_items(*source, *node, *id),
                    Place::Object { .. } => Ok(Vec::new()),
                }
            }
            _ => Ok(Vec::new()),
        }
    }
    fn is_archive(&self, path: &Path) -> bool {
        path == self.root.join("NekoConne_Data/data.unity3d")
    }
    fn load(&self, loc: &Loc, _settings: &EngineSettings, task: &Task) -> Result<Content> {
        task.check()?;
        let place = match loc {
            Loc::Path(p) if self.is_archive(p) => Place::Resource(Source::Main),
            Loc::Engine(e) => e.as_any().downcast_ref::<NekoLoc>().context("unexpected location type")?.place.clone(),
            _ => bail!("unsupported NekoConne location"),
        };
        match place {
            Place::Folder { bundle, prefix } => Ok(self.content(
                loc,
                Vec::new(),
                "Catalog directory".into(),
                vec![prop(tr!("条目", "Entries"), self.names(bundle).iter().filter(|n| n.starts_with(&prefix)).count())],
                Body::Info(Vec::new()),
            )),
            Place::Node { source, node } => {
                let parsed = self.parsed(source)?;
                let ser = parsed.serial(node)?;
                Ok(self.content(
                    loc,
                    parsed.node_bytes(node)?.to_vec(),
                    format!("SerializedFile · {} objects", ser.objects.len()),
                    vec![prop("Unity", &ser.unity_version), prop(tr!("对象", "Objects"), ser.objects.len())],
                    Body::Info(vec![format!("{} types", ser.types.len())]),
                ))
            }
            Place::Class { source, node, id } => Ok(self.content(
                loc,
                Vec::new(),
                "Unity class".into(),
                vec![prop("ClassID", id)],
                Body::Info(vec![format!("{} objects", self.object_items(source, node, id)?.len())]),
            )),
            Place::Object { source, node, index } => self.load_object(loc, source, node, index, task),
            Place::AwbTrack { source, index } => {
                let data = self.raw(source)?;
                let entries = cri::awb_entries(&data)?;
                let span = *entries.get(index).context("AWB track index out of range")?;
                let bytes = span.bytes(&data)?.to_vec();
                let mut notes = vec![
                    prop(tr!("音轨", "Track"), index + 1),
                    prop(tr!("偏移", "Offset"), format!("0x{:X}", span.start)),
                    prop(tr!("长度", "Length"), bytes.len()),
                ];
                match cri::decode_hca(&bytes).and_then(|wav| vnab_core::media::decode_audio(&wav).map(|(a, _)| a)) {
                    Ok(audio) => Ok(self.content(loc, bytes, format!("HCA · {:.2} s", audio.seconds()), notes, Body::Audio(Arc::new(audio)))),
                    Err(e) => {
                        notes.push(prop(tr!("预览", "Preview"), format!("{e:#}")));
                        Ok(self.content(
                            loc,
                            bytes,
                            "HCA audio".into(),
                            notes,
                            Body::Info(vec![
                                tr!("此音轨可导出原始 HCA；当前解码器无法播放。", "The raw HCA track can be exported; the current decoder could not play it.")
                                    .into(),
                            ]),
                        ))
                    }
                }
            }
            Place::UsmFragment(source) => {
                let path = self.path(source)?;
                let data = self.raw(source)?;
                let usm = cri::parse_usm(&data)?;
                let fragment = cri::ivf_fragment(&data, &usm)?;
                let notes = vec![prop(
                    tr!("状态", "Status"),
                    tr!("实验性片段；后段可能出现花屏或缺帧", "Experimental fragment; later frames may be corrupt or missing"),
                )];
                let body = match cri::fragment_mp4(&path, &fragment) {
                    Ok(mp4) => Body::Video(MovieSource::File(mp4)),
                    Err(e) => Body::Info(vec![
                        format!("{e:#}"),
                        tr!("可导出此 IVF 片段；原始完整 USM 请从父项导出。", "Export this IVF fragment; export the original USM from the parent item.").into(),
                    ]),
                };
                Ok(self.content(loc, fragment, tr!("USM VP9 片段预览，非完整影片", "USM VP9 fragment preview, not the full movie").into(), notes, body))
            }
            Place::Resource(source) => {
                let (name, is_bundle) = self.entry(source)?;
                let path = self.path(source)?;
                let mut notes = vec![prop(tr!("原始名称", "Original name"), name), prop(tr!("缓存路径", "Cache path"), path.display())];
                if source != Source::Main {
                    notes.push(prop(
                        tr!("存储", "Storage"),
                        if is_bundle || name.to_ascii_lowercase().ends_with(".dds") { "name-only XOR" } else { "plaintext" },
                    ));
                }
                if is_bundle {
                    let parsed = self.parsed(source)?;
                    notes.push(prop("Unity", &parsed.bundle.unity_version));
                    notes.push(prop(tr!("节点", "Nodes"), parsed.bundle.nodes.len()));
                    let nodes = parsed.data_nodes();
                    notes.push(prop(tr!("序列化节点", "Serialized nodes"), nodes.len()));
                    let lines = parsed.bundle.nodes.iter().map(|n| format!("{} · {} bytes", n.name, n.size)).collect();
                    return Ok(Content {
                        key: loc.key(),
                        name: loc.file_name(),
                        bytes: parsed.raw.clone(),
                        info: format!("UnityFS v{} · {} nodes", parsed.bundle.version, parsed.bundle.nodes.len()),
                        notes,
                        body: Body::Info(lines),
                        edit: None,
                        merged: None,
                        diff: None,
                        inspect: None,
                    });
                }
                let bytes = self.raw(source)?;
                if bytes.starts_with(b"DDS ") {
                    let frame = dds::decode(&bytes)?;
                    let info = format!("DDS BC7 · {}×{}", frame.width, frame.height);
                    return Ok(self.content(loc, bytes, info, notes, Body::Image(vec![frame])));
                }
                if bytes.starts_with(b"CRID") {
                    let usm = cri::parse_usm(&bytes)?;
                    let dims = usm.dimensions().map_or("?".into(), |(w, h)| format!("{w}×{h}"));
                    notes.push(prop(tr!("画面", "Video"), format!("VP9 · {dims} · {} packets", usm.video_packets)));
                    notes.push(prop(tr!("声明帧数", "Declared frames"), usm.declared_frames().map_or("?".into(), |n| n.to_string())));
                    notes.push(prop(tr!("音频包", "Audio packets"), usm.audio_packets));
                    notes.push(prop(tr!("字幕/统计包", "Subtitle/stat packets"), usm.subtitles));
                    notes.push(prop(
                        tr!("播放状态", "Playback status"),
                        tr!(
                            "完整 USM 播放尚未可靠；子项可查看实验性视频片段",
                            "Full USM playback is not yet reliable; child item shows an experimental video fragment"
                        ),
                    ));
                    let body = match cri::ivf_fragment(&bytes, &usm).and_then(|fragment| cri::first_usm_frame(&fragment)) {
                        Ok(frame) => Body::Image(vec![frame]),
                        Err(e) => Body::Info(vec![
                            format!("{e:#}"),
                            tr!("原始 USM 可导出，容器包结构已解析。", "The original USM can be exported; its packet structure was parsed.").into(),
                        ]),
                    };
                    return Ok(self.content(loc, bytes, format!("CRI USM · VP9 · {dims}"), notes, body));
                }
                if bytes.starts_with(b"AFS2") {
                    let entries = cri::awb_entries(&bytes)?;
                    notes.push(prop(tr!("音轨", "Tracks"), entries.len()));
                    return Ok(self.content(
                        loc,
                        bytes,
                        format!("CRI AFS2 · {} HCA tracks", entries.len()),
                        notes,
                        Body::Info(vec![
                            tr!(
                                "展开此容器并选择音轨播放；导出父项可保留完整 AWB。",
                                "Expand this archive and select a track to play; export the parent item to keep the complete AWB."
                            )
                            .into(),
                        ]),
                    ));
                }
                if bytes.starts_with(b"@UTF") {
                    let lines = cri::acb_lines(&bytes)?;
                    return Ok(self.content(loc, bytes, "CRI ACB cue sheet".into(), notes, Body::text(lines, None)));
                }
                if name.to_ascii_lowercase().ends_with(".json") || name.to_ascii_lowercase().ends_with(".txt") {
                    let text = String::from_utf8_lossy(&bytes).into_owned();
                    return Ok(self.content(loc, bytes, "Text".into(), notes, Body::text(text.lines().map(str::to_owned).collect(), None)));
                }
                if bytes.starts_with(b"version https://git-lfs.github.com/spec/v1") {
                    return Ok(self.content(
                        loc,
                        bytes,
                        tr!("Git LFS 指针", "Git LFS pointer").into(),
                        notes,
                        Body::Info(vec![
                            tr!(
                                "安装目录中只有 Git LFS 指针，实际媒体文件缺失。",
                                "The installation contains only a Git LFS pointer; the media payload is missing."
                            )
                            .into(),
                        ]),
                    ));
                }
                Ok(self.content(loc, bytes, "Binary resource".into(), notes, Body::Info(Vec::new())))
            }
        }
    }
    fn tools(&self, _settings: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, _edit: &Edit, _text: &str, _settings: &EngineSettings, _task: &Task) -> Result<String> {
        bail!("NekoConne resources are read-only")
    }
    fn analyze(&self) -> Vec<(String, String)> {
        vec![("NekoConne".into(), format!("{} files · {} AssetBundles", self.files.len(), self.bundles.len()))]
    }
}

#[cfg(test)]
#[path = "smoke.rs"]
mod smoke;
