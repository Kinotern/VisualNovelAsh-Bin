//! `.pimg`（分层图）与 `.dpak`（差分图包）的自由编辑导入 / 导出：
//!
//! - `.pimg` ⇄ `layers.toml` 文件夹（支持缩放图层更新 PSB 宽高、改坐标 / 不透明度 / 显隐 / 混合模式 / 名字、重排、增删图层，未改动资源逐字节保持不变）；
//! - `.pimg` ⇄ Photoshop `.psd`（经 [`vnab_kit::psd`]，完整保留层组、`lyid`、Unicode 图层名、坐标、不透明度、显隐与混合模式）；
//! - `.pimg` 轻量补丁（`save_layers` TOML 契约，供浏览器实时写回单层属性与 PNG）；
//! - `.dpak` ⇄ `diff.toml` 文件夹（支持直接编辑切片图与 `oFFs` 坐标、增删差分项，以及 `mode = "merged"` 全画布合图编辑后自动求像素差并裁剪最小包围盒写回 `oFFs`）。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use vnab_kit::psd::{self, PsdDoc, PsdLayer, PsdLayerKind};

use crate::compose;
use crate::fsx;
use crate::game::{self, Game};
use crate::images::{self, Image};
use crate::layered;
use crate::pimg::{self, Pimg};
use crate::psb::{Psb, Value};
use crate::tlg;

/// `layers.toml` 清单文件名称。
pub const LAYERS_TOML: &str = "layers.toml";
/// `.dpak` 清单文件名称。
pub const DIFF_TOML: &str = "diff.toml";

fn default_opacity() -> u8 {
    255
}

fn default_visible() -> bool {
    true
}

fn default_blend() -> String {
    "ps_normal".to_owned()
}

/// `.pimg` 自由编辑文件夹清单（`layers.toml`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayersManifest {
    pub width: u32,
    pub height: u32,
    #[serde(default, rename = "layer")]
    pub layers: Vec<LayerEntry>,
}

/// `layers.toml` 中的单层描述（按从上到下的显示顺序）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerEntry {
    pub id: i64,
    pub name: String,
    /// `"image"` | `"group"` | `"placeholder"`
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_id: Option<i64>,
    #[serde(default)]
    pub left: i64,
    #[serde(default)]
    pub top: i64,
    #[serde(default)]
    pub width: i64,
    #[serde(default)]
    pub height: i64,
    #[serde(default = "default_opacity")]
    pub opacity: u8,
    #[serde(default = "default_visible")]
    pub visible: bool,
    #[serde(default = "default_blend")]
    pub blend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub same_image: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
}

/// GUI `write_item("save_layers", ...)` 共享 TOML 契约。
#[derive(Debug, Default, Deserialize)]
pub struct SaveLayersPatch {
    #[serde(default, rename = "layer")]
    pub layers: Vec<LayerPatch>,
}

/// 单层补丁字段（省略的字段保持原值）。
#[derive(Debug, Default, Deserialize)]
pub struct LayerPatch {
    pub index: usize,
    #[serde(default)]
    pub visible: Option<bool>,
    #[serde(default)]
    pub opacity: Option<u8>,
    #[serde(default)]
    pub left: Option<i64>,
    #[serde(default)]
    pub top: Option<i64>,
    #[serde(default)]
    pub png_hex: Option<String>,
}

/// `.dpak` 自由编辑文件夹清单（`diff.toml`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffManifest {
    /// `"cutout"`（直接切片 + `oFFs`）或 `"merged"`（全画布合图，导入时自动差分裁剪）
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    #[serde(default, rename = "item")]
    pub items: Vec<DiffEntry>,
}

/// `diff.toml` 中的单张资源图条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiffEntry {
    pub key: String,
    pub png: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_y: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_ref: Option<String>,
}

/// 将混合模式名称（TVPLayerType 名称、PSD 名称或整数编号）转为 TVPLayerType 编号。
pub fn blend_id_from_name(name: &str) -> Result<i64> {
    let trimmed = name.trim();
    let low = trimmed.to_ascii_lowercase();
    let known = match low.as_str() {
        "opaque" => Some(1),
        "alpha" => Some(2),
        "additive" => Some(3),
        "subtractive" => Some(4),
        "multiplicative" => Some(5),
        "dodge" => Some(8),
        "darken" => Some(9),
        "lighten" => Some(10),
        "screen" => Some(11),
        "add_alpha" => Some(12),
        "ps_normal" | "normal" | "norm" | "pass_through" | "passthrough" | "pass" => Some(13),
        "ps_additive" | "linear_dodge" | "add" | "lddg" => Some(14),
        "ps_subtractive" | "subtract" | "fsub" => Some(15),
        "ps_multiplicative" | "multiply" | "mul" => Some(16),
        "ps_screen" | "scrn" => Some(17),
        "ps_overlay" | "overlay" | "over" => Some(18),
        "ps_hard_light" | "hard_light" | "hlit" => Some(19),
        "ps_soft_light" | "soft_light" | "slit" => Some(20),
        "ps_color_dodge" | "color_dodge" | "div" => Some(21),
        "ps_color_dodge5" => Some(22),
        "ps_color_burn" | "color_burn" | "idiv" => Some(23),
        "ps_lighten" | "lite" => Some(24),
        "ps_darken" | "dark" => Some(25),
        "ps_difference" | "difference" | "diff" => Some(26),
        "ps_difference5" => Some(27),
        "ps_exclusion" | "exclusion" | "smud" => Some(28),
        _ => None,
    };
    if let Some(id) = known {
        return Ok(id);
    }
    if let Ok(n) = trimmed.parse::<i64>() {
        return Ok(n);
    }
    if let Some(rest) = low.strip_prefix("mode ").or_else(|| trimmed.strip_prefix("模式 "))
        && let Ok(n) = rest.trim().parse::<i64>()
    {
        return Ok(n);
    }
    bail!("{}", trf!("不支持的混合模式：{name}", "unsupported blend mode: {name}"))
}

fn tvp_to_psd_blend(mode: i64) -> [u8; 4] {
    let std_key = match pimg::blend_name(mode) {
        Some("opaque" | "alpha" | "add_alpha" | "ps_normal") | None => "normal",
        Some("additive" | "ps_additive") => "linear_dodge",
        Some("subtractive" | "ps_subtractive") => "subtract",
        Some("multiplicative" | "ps_multiplicative") => "multiply",
        Some("dodge" | "ps_color_dodge" | "ps_color_dodge5") => "color_dodge",
        Some("darken" | "ps_darken") => "darken",
        Some("lighten" | "ps_lighten") => "lighten",
        Some("screen" | "ps_screen") => "screen",
        Some("ps_overlay") => "overlay",
        Some("ps_hard_light") => "hard_light",
        Some("ps_soft_light") => "soft_light",
        Some("ps_color_burn") => "color_burn",
        Some("ps_difference" | "ps_difference5") => "difference",
        Some("ps_exclusion") => "exclusion",
        Some(other) => other,
    };
    psd::key_to_blend(std_key).unwrap_or(*b"norm")
}

fn psd_to_tvp_blend(blend: [u8; 4], orig: Option<i64>) -> i64 {
    if let Some(old) = orig
        && tvp_to_psd_blend(old) == blend
    {
        return old;
    }
    match &blend {
        b"norm" | b"pass" => 13,
        b"lddg" => 14,
        b"fsub" => 15,
        b"mul " => 16,
        b"scrn" => 17,
        b"over" => 18,
        b"hLit" => 19,
        b"sLit" => 20,
        b"div " => 21,
        b"idiv" => 23,
        b"lite" => 24,
        b"dark" => 25,
        b"diff" => 26,
        b"smud" => 28,
        _ => blend_id_from_name(psd::blend_to_key(blend)).unwrap_or(13),
    }
}

fn encode_pimg_image(img: &Image, orig_raw: Option<&[u8]>) -> Result<Vec<u8>> {
    if let Some(raw) = orig_raw {
        if let Ok(was) = images::decode(raw) {
            if was == *img {
                return Ok(raw.to_vec());
            }
            if (was.width, was.height) == (img.width, img.height)
                && let Ok(encoded) = images::encode_like(img, raw)
            {
                return Ok(encoded);
            }
        }
        // 尺寸变化或原格式不适合直接写回：原为 PNG 时按 PNG 写回，否则按 TLG5（PIMG 标准资源格式）写回。
        if images::detect(raw) == Some(images::Format::Png)
            && let Ok(encoded) = images::encode_like(img, raw)
        {
            return Ok(encoded);
        }
    }
    tlg::encode5(img, 4)
}

fn layer_png_rel(id: i64, name: &str, used: &mut HashSet<String>) -> Result<String> {
    let safe = layered::safe_layer_name(name);
    let base = if safe.is_empty() { format!("{id}") } else { format!("{id}_{safe}") };
    let mut candidate = crate::cmd::member_rel(&format!("{base}.png"))?;
    let mut suffix = 2usize;
    while !used.insert(candidate.to_lowercase()) {
        candidate = crate::cmd::member_rel(&format!("{base}_{suffix}.png"))?;
        suffix += 1;
    }
    Ok(candidate)
}

/// 将 `.pimg` PSB 导出为自由编辑文件夹（`layers.toml` + 每个唯一资源的 `<id>_<safe_name>.png`）。
pub fn export_layers_dir(psb: &Psb, dir: &Path) -> Result<()> {
    let p = Pimg::parse(psb)?;
    fsx::create_dir(dir)?;
    let mut res_to_png: HashMap<String, String> = HashMap::new();
    let mut used_names: HashSet<String> = HashSet::new();
    let mut entries = Vec::with_capacity(p.layers.len());

    for (i, l) in p.layers.iter().enumerate() {
        let kind = if l.is_group() {
            "group"
        } else if l.paints() {
            "image"
        } else {
            "placeholder"
        };
        let mut width = l.width;
        let mut height = l.height;
        let png = if let Some(res_key) = &l.resource {
            let raw = p.bytes(psb, i).with_context(|| trf!("图层 {} 缺少图像资源", "layer {} missing image resource", l.name))?;
            let img = images::decode(raw).with_context(|| trf!("无法解码图层 {}", "cannot decode layer {}", l.name))?;
            width = i64::from(img.width);
            height = i64::from(img.height);
            let rel = match res_to_png.get(res_key) {
                Some(existing) => existing.clone(),
                None => {
                    let file = layer_png_rel(l.id, &l.name, &mut used_names)?;
                    fsx::write(&dir.join(&file), &images::to_png(&img)?)?;
                    res_to_png.insert(res_key.clone(), file.clone());
                    file
                }
            };
            Some(rel)
        } else {
            None
        };
        let blend = pimg::blend_name(l.blend).map_or_else(|| l.blend.to_string(), str::to_owned);
        entries.push(LayerEntry {
            id: l.id,
            name: l.name.clone(),
            kind: kind.to_owned(),
            parent_id: l.group,
            left: l.left,
            top: l.top,
            width,
            height,
            opacity: l.opacity,
            visible: l.visible,
            blend,
            same_image: l.same_image,
            resource: l.resource.clone(),
            png,
        });
    }

    let manifest = LayersManifest { width: p.width, height: p.height, layers: entries };
    let text = toml::to_string_pretty(&manifest).context(tr!("无法生成 layers.toml", "cannot serialize layers.toml"))?;
    fsx::write(&dir.join(LAYERS_TOML), text.as_bytes())
}

/// 构造单个 PIMG 图层字典，尽可能保留原图层未解析的附加字段与差分列。
fn build_layer_dict(entry: &LayerEntry, blend: i64, width: i64, height: i64, orig: Option<&pimg::Layer>) -> Value {
    let layer_type = match entry.kind.as_str() {
        "group" => 2,
        _ => 0,
    };
    let mut dict: Vec<(String, Value)> = Vec::new();
    dict.push(("layer_type".to_owned(), Value::int(layer_type)));
    dict.push(("name".to_owned(), Value::str(&entry.name)));
    dict.push(("layer_id".to_owned(), Value::int(entry.id)));
    if let Some(g) = entry.parent_id {
        dict.push(("group_layer_id".to_owned(), Value::int(g)));
    }
    dict.push(("left".to_owned(), Value::int(entry.left)));
    dict.push(("top".to_owned(), Value::int(entry.top)));
    dict.push(("width".to_owned(), Value::int(width)));
    dict.push(("height".to_owned(), Value::int(height)));
    dict.push(("opacity".to_owned(), Value::int(i64::from(entry.opacity))));
    dict.push(("visible".to_owned(), Value::int(i64::from(entry.visible))));
    dict.push(("type".to_owned(), Value::int(blend)));
    if let Some(s) = entry.same_image {
        dict.push(("same_image".to_owned(), Value::int(s)));
    }
    if let Some(old) = orig {
        for (k, v) in &old.diff {
            dict.push((k.clone(), v.clone()));
        }
        for (k, v) in &old.extra {
            dict.push((k.clone(), v.clone()));
        }
    }
    Value::Dict(dict)
}

/// 重映射任意 `Value` 树中的 `Value::Res` 索引到新资源池，避免保留旧字段或跳过图层时出现悬空引用。
fn remap_psb_value(v: &mut Value, old_res: &[Vec<u8>], new_res: &mut Vec<Vec<u8>>, remap: &mut HashMap<u32, u32>) -> Result<()> {
    match v {
        Value::Res(idx) => {
            let next = match remap.get(idx) {
                Some(&n) => n,
                None => {
                    let data = old_res.get(*idx as usize).context(tr!("PSB 资源序号越界", "PSB resource index out of range"))?;
                    let n = u32::try_from(new_res.len()).context(tr!("PSB 资源数量超限", "too many PSB resources"))?;
                    new_res.push(data.clone());
                    remap.insert(*idx, n);
                    n
                }
            };
            *idx = next;
        }
        Value::List(list) => {
            for item in list {
                remap_psb_value(item, old_res, new_res, remap)?;
            }
        }
        Value::Dict(dict) => {
            for (_, val) in dict {
                remap_psb_value(val, old_res, new_res, remap)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// 判断原始 PSB 图层记录是否为 `Pimg::parse` 跳过的非 `0` / `2` 类型条目。
fn is_skipped_layer_value(v: &Value) -> bool {
    let kind = match v.get("layer_type") {
        Some(Value::Int(n, _)) => Some(*n),
        Some(Value::Bool(b)) => Some(i64::from(*b)),
        Some(Value::Str(s)) => s.trim().parse::<i64>().ok(),
        Some(x) => x.as_f64().filter(|f| f.fract() == 0.0).map(|f| f as i64),
        None => None,
    };
    !matches!(kind, Some(0 | 2))
}

/// 重建 `.pimg` PSB：保留原外壳 / 加密 / 版本 / 根上附加字段、未引用资源（`unused`）与非 `0`/`2` 跳过图层（`skipped`），
/// 替换 `width` / `height` / `layers` 与图片资源。
fn rebuild_pimg_psb(orig_psb: &Psb, orig_pimg: &Pimg, width: u32, height: u32, mut layers: Vec<Value>, resources: Vec<(String, Vec<u8>)>) -> Result<Vec<u8>> {
    let mut out = orig_psb.clone();
    let mut res_bytes: Vec<Vec<u8>> = Vec::with_capacity(resources.len() + orig_pimg.unused.len());
    let mut remap: HashMap<u32, u32> = HashMap::new();

    // 保留原 PSB `layers` 中所有非 0/2 类型的跳过条目（如调整图层 / 矢量标记），按原相对下标插回。
    if let Some(Value::List(orig_list)) = orig_psb.get("layers") {
        let mut skipped_entries: Vec<(usize, Value)> =
            orig_list.iter().enumerate().filter(|(_, v)| is_skipped_layer_value(v)).map(|(idx, v)| (idx, v.clone())).collect();
        for (_, val) in &mut skipped_entries {
            remap_psb_value(val, &orig_psb.resources, &mut res_bytes, &mut remap)?;
        }
        for (orig_idx, val) in skipped_entries {
            let pos = orig_idx.min(layers.len());
            layers.insert(pos, val);
        }
    }

    let mut root: Vec<(String, Value)> = Vec::new();
    for (k, v) in &orig_pimg.extra {
        let mut cloned = v.clone();
        remap_psb_value(&mut cloned, &orig_psb.resources, &mut res_bytes, &mut remap)?;
        root.push((k.clone(), cloned));
    }
    root.push(("width".to_owned(), Value::int(i64::from(width))));
    root.push(("height".to_owned(), Value::int(i64::from(height))));
    root.push(("layers".to_owned(), Value::List(layers)));

    let mut emitted_keys: HashSet<String> = HashSet::with_capacity(resources.len() + orig_pimg.unused.len());
    for (key, bytes) in resources {
        let idx = u32::try_from(res_bytes.len()).context(tr!("PSB 资源数量超限", "too many PSB resources"))?;
        res_bytes.push(bytes);
        emitted_keys.insert(key.clone());
        root.push((key, Value::Res(idx)));
    }
    // 无损保留原 PIMG 中未被任何图层引用的图像资源（`orig_pimg.unused`）。
    for unused_key in &orig_pimg.unused {
        if emitted_keys.contains(unused_key) {
            continue;
        }
        if let Some(raw) = orig_psb.get(unused_key).and_then(|v| orig_psb.resource(v)) {
            let idx = u32::try_from(res_bytes.len()).context(tr!("PSB 资源数量超限", "too many PSB resources"))?;
            res_bytes.push(raw.to_vec());
            emitted_keys.insert(unused_key.clone());
            root.push((unused_key.clone(), Value::Res(idx)));
        }
    }

    out.root = Value::Dict(root);
    out.resources = res_bytes;
    out.build()
}

/// 从 `layers.toml` 自由编辑文件夹导入回 `.pimg` PSB 字节流。
/// 支持图层缩放（同步更新 PSB 图层 `width`/`height`）、修改位置 / 不透明度 / 显隐 / 混合模式 / 名称、
/// 重排、新增图层与删除图层，并保证未改动资源的原始字节逐字节不变。
pub fn import_layers_dir(orig_psb_bytes: &[u8], dir: &Path) -> Result<Vec<u8>> {
    let manifest_path = dir.join(LAYERS_TOML);
    let text = fsx::read_text(&manifest_path)?;
    let manifest: LayersManifest = toml::from_str(&text).with_context(|| trf!("无法解析 {}", "cannot parse {}", manifest_path.display()))?;
    let orig_psb = Psb::parse(orig_psb_bytes)?;
    let orig_pimg = Pimg::parse(&orig_psb)?;

    let orig_by_id: HashMap<i64, &pimg::Layer> = orig_pimg.layers.iter().map(|l| (l.id, l)).collect();
    let mut orig_res: HashMap<String, &[u8]> = HashMap::new();
    for (k, v) in orig_psb.root.dict().unwrap_or_default() {
        if let Some(raw) = orig_psb.resource(v) {
            orig_res.insert(k.clone(), raw);
        }
    }

    // 跟踪新资源池（按首次出现顺序去重）及每张资源对应的最新像素尺寸。
    let mut res_order: Vec<(String, Vec<u8>)> = Vec::new();
    let mut res_dims: HashMap<String, (i64, i64)> = HashMap::new();
    let mut new_layers: Vec<Value> = Vec::with_capacity(manifest.layers.len());

    for entry in &manifest.layers {
        let blend = blend_id_from_name(&entry.blend)?;
        let orig_layer = orig_by_id.get(&entry.id).copied();
        let (mut w, mut h) = (entry.width, entry.height);

        if entry.kind == "image" {
            let res_key = entry.resource.clone().unwrap_or_else(|| format!("{}.tlg", entry.same_image.unwrap_or(entry.id)));
            if let Some(&(rw, rh)) = res_dims.get(&res_key) {
                w = rw;
                h = rh;
            } else if let Some(png_rel) = &entry.png {
                let png_path = dir.join(png_rel);
                let png_bytes = fsx::read(&png_path)?;
                let img = images::decode(&png_bytes).with_context(|| png_path.display().to_string())?;
                let encoded = encode_pimg_image(&img, orig_res.get(&res_key).copied())?;
                w = i64::from(img.width);
                h = i64::from(img.height);
                res_dims.insert(res_key.clone(), (w, h));
                res_order.push((res_key, encoded));
            } else if let Some(&orig_raw) = orig_res.get(&res_key) {
                if let Some((ow, oh)) = images::size(orig_raw) {
                    w = i64::from(ow);
                    h = i64::from(oh);
                }
                res_dims.insert(res_key.clone(), (w, h));
                res_order.push((res_key, orig_raw.to_vec()));
            } else {
                bail!("{}", trf!("图层 {} 缺少对应的 PNG 图片文件", "layer {} is missing its PNG file", entry.name));
            }
        }
        new_layers.push(build_layer_dict(entry, blend, w, h, orig_layer));
    }

    rebuild_pimg_psb(&orig_psb, &orig_pimg, manifest.width, manifest.height, new_layers, res_order)
}

/// PSD 导出/导入用于往返保留负编号占位层（`layer_id = -1`）的图层名后缀标记（与 `psdpimg` 一致）。
const LYID_MARKER: &str = "#lyid#";
/// 占位 / 定位层在 PSD 中的半透明黑底填充 Alpha（使 Photoshop 中可直观查看与拖动定位框）。
const PLACEHOLDER_SHADE_ALPHA: u8 = 128;

/// 从 PSD 图层名尾部解析并剥离 `#lyid#<id>` 标记，返回 `(真实层名, 显式编号)`。
fn strip_lyid_marker(name: &str) -> (String, Option<i64>) {
    if let Some((head, tail)) = name.rsplit_once(LYID_MARKER)
        && let Ok(id) = tail.trim().parse::<i64>()
    {
        return (head.to_owned(), Some(id));
    }
    (name.to_owned(), None)
}

/// 生成半透明占位框 RGBA 像素（`RGBA = (0, 0, 0, 128)`）。
fn placeholder_shade_rgba(width: u32, height: u32) -> Result<Vec<u8>> {
    let n = (width as usize)
        .checked_mul(height as usize)
        .and_then(|p| p.checked_mul(4))
        .context(tr!("占位图层尺寸溢出", "placeholder layer dimensions overflow"))?;
    let mut rgba = vec![0u8; n];
    for px in rgba.as_chunks_mut::<4>().0 {
        px[3] = PLACEHOLDER_SHADE_ALPHA;
    }
    Ok(rgba)
}

/// 将 `.pimg` PSB 导出为无损 Photoshop `.psd`（含层组、`lyid`、Unicode 图层名、混合模式、占位定位框与默认合成预览图）。
pub fn export_psd(psb: &Psb, path: &Path) -> Result<()> {
    let p = Pimg::parse(psb)?;
    let mut children: HashMap<Option<usize>, Vec<usize>> = HashMap::new();
    for i in 0..p.layers.len() {
        children.entry(p.parent(i)).or_default().push(i);
    }

    fn emit_nodes(psb: &Psb, p: &Pimg, children: &HashMap<Option<usize>, Vec<usize>>, parent: Option<usize>, out: &mut Vec<PsdLayer>) -> Result<()> {
        let Some(list) = children.get(&parent) else { return Ok(()) };
        // PSD 原生次序自底向上，而 PIMG 为自顶向下：逆序遍历同级节点。
        for &idx in list.iter().rev() {
            let l = &p.layers[idx];
            let layer_id = u32::try_from(l.id).ok();
            let blend = tvp_to_psd_blend(l.blend);
            if l.is_group() {
                out.push(PsdLayer {
                    name: "</Layer group>".to_owned(),
                    kind: PsdLayerKind::GroupDivider,
                    opacity: 255,
                    visible: true,
                    blend: *b"norm",
                    layer_id: None,
                    ..Default::default()
                });
                emit_nodes(psb, p, children, Some(idx), out)?;
                out.push(PsdLayer {
                    name: l.name.clone(),
                    kind: PsdLayerKind::GroupOpen,
                    opacity: l.opacity,
                    visible: l.visible,
                    blend,
                    layer_id,
                    ..Default::default()
                });
            } else if l.paints() {
                let raw = p.bytes(psb, idx).with_context(|| trf!("图层 {} 缺少图像资源", "layer {} missing image resource", l.name))?;
                let img = images::decode(raw).with_context(|| trf!("无法解码图层 {}", "cannot decode layer {}", l.name))?;
                out.push(PsdLayer {
                    name: l.name.clone(),
                    kind: PsdLayerKind::Image {
                        left: i32::try_from(l.left).context(tr!("图层坐标超出 PSD 范围", "layer coordinate exceeds PSD range"))?,
                        top: i32::try_from(l.top).context(tr!("图层坐标超出 PSD 范围", "layer coordinate exceeds PSD range"))?,
                        width: img.width,
                        height: img.height,
                        rgba: img.rgba,
                    },
                    opacity: l.opacity,
                    visible: l.visible,
                    blend,
                    layer_id,
                    ..Default::default()
                });
            } else {
                // 占位 / 定位层（常为 `layer_id = -1`）：参考 `psdpimg` 以半透明占位色绘制定位框并附加 `#lyid#<id>` 后缀，
                // 以便 Photoshop 中直观看到并调整定位矩形，同时导回时精准识别为无像素占位层。
                let psd_name = if l.id < 0 { format!("{}{LYID_MARKER}{}", l.name, l.id) } else { l.name.clone() };
                let (pw, ph, rgba) = if l.width > 0 && l.height > 0 {
                    let w = u32::try_from(l.width).context(tr!("占位图层宽度超出范围", "placeholder layer width out of range"))?;
                    let h = u32::try_from(l.height).context(tr!("占位图层高度超出范围", "placeholder layer height out of range"))?;
                    (w, h, placeholder_shade_rgba(w, h)?)
                } else {
                    (0, 0, Vec::new())
                };
                out.push(PsdLayer {
                    name: psd_name,
                    kind: PsdLayerKind::Image { left: i32::try_from(l.left).unwrap_or(0), top: i32::try_from(l.top).unwrap_or(0), width: pw, height: ph, rgba },
                    opacity: l.opacity,
                    visible: l.visible,
                    blend,
                    layer_id,
                    ..Default::default()
                });
            }
        }
        Ok(())
    }

    let mut psd_layers = Vec::new();
    emit_nodes(psb, &p, &children, None, &mut psd_layers)?;

    let decode = |b: &[u8]| {
        let img = images::decode(b)?;
        Ok((img.width, img.height, img.rgba))
    };
    let visible: Vec<bool> = p.layers.iter().map(|l| l.visible).collect();
    let composite = p.compose(psb, &visible, &decode).ok();

    let doc = PsdDoc { width: p.width, height: p.height, layers: psd_layers, composite, ..Default::default() };
    let bytes = psd::write(&doc)?;
    fsx::write(path, &bytes)
}

/// 官方 `psdconv` `isIgnoreLayer()` 判定：
/// 图层名为 `"rect"`（忽略大小写）、或图层名以 `"#"` 开头、或任意祖先层组名以 `"#"` 开头。
fn is_psdconv_ignore_layer(clean_name: &str, group_stack: &[(i64, String)]) -> bool {
    clean_name.eq_ignore_ascii_case("rect") || clean_name.starts_with('#') || group_stack.iter().any(|(_, gname)| gname.starts_with('#'))
}

/// 取图层内 `alpha > 0` 像素的紧凑包围盒；若全透明则回退图层本身声明矩形。
fn tight_alpha_rect(left: i32, top: i32, width: u32, height: u32, rgba: &[u8]) -> (i64, i64, i64, i64) {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() < w.saturating_mul(h).saturating_mul(4) {
        return (i64::from(left), i64::from(top), i64::from(width), i64::from(height));
    }
    let (mut min_x, mut min_y) = (w, h);
    let (mut max_x, mut max_y) = (0usize, 0usize);
    let px = rgba.as_chunks::<4>().0;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if px[row + x][3] > 0 {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return (i64::from(left), i64::from(top), i64::from(width), i64::from(height));
    }
    (i64::from(left) + min_x as i64, i64::from(top) + min_y as i64, (max_x - min_x + 1) as i64, (max_y - min_y + 1) as i64)
}

/// 纯色检验结果（用于 `psdpimg` `##xxx` 合并定位层）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SolidCheck {
    Empty,
    Solid([u8; 3]),
    NonSolid,
}

/// 检验 `alpha > 0` 像素是否全部为单一纯 RGB 颜色（不限具体颜色与不透明度）。
fn check_solid_rgb(rgba: &[u8]) -> SolidCheck {
    let mut rgb: Option<[u8; 3]> = None;
    for p in rgba.as_chunks::<4>().0 {
        if p[3] == 0 {
            continue;
        }
        let cur = [p[0], p[1], p[2]];
        match rgb {
            None => rgb = Some(cur),
            Some(first) if first == cur => {}
            Some(_) => return SolidCheck::NonSolid,
        }
    }
    match rgb {
        Some(c) => SolidCheck::Solid(c),
        None => SolidCheck::Empty,
    }
}

/// 将 `alpha > 0` 区域按 4-连通分量拆分为轴对齐包围盒（上限 64 个，供 `psdpimg` `##xxx` 合并定位层还原）。
fn alpha_spans(left: i32, top: i32, width: u32, height: u32, rgba: &[u8]) -> Result<Vec<(i64, i64, i64, i64)>> {
    const MAX_SPANS: usize = 64;
    let (w, h) = (width as usize, height as usize);
    let total = w.checked_mul(h).context(tr!("合并定位层尺寸溢出", "merged positioning layer dimensions overflow"))?;
    ensure!(rgba.len() >= total.saturating_mul(4), "{}", tr!("合并定位层像素数据不足", "merged positioning layer pixel buffer too short"));

    let px = rgba.as_chunks::<4>().0;
    let mut visited = vec![false; total];
    let mut queue: Vec<(usize, usize)> = Vec::new();
    let mut spans: Vec<(i64, i64, i64, i64)> = Vec::new();

    for sy in 0..h {
        for sx in 0..w {
            let start = sy * w + sx;
            if visited[start] || px[start][3] == 0 {
                continue;
            }
            ensure!(
                spans.len() < MAX_SPANS,
                "{}",
                trf!("合并定位层拆出的独立矩形超过上限 {MAX_SPANS}", "merged positioning layer contains more than {MAX_SPANS} disjoint regions")
            );
            visited[start] = true;
            queue.clear();
            queue.push((sx, sy));
            let (mut min_x, mut max_x, mut min_y, mut max_y) = (sx, sx, sy, sy);
            while let Some((cx, cy)) = queue.pop() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
                if cx > 0 {
                    let ni = cy * w + (cx - 1);
                    if !visited[ni] && px[ni][3] > 0 {
                        visited[ni] = true;
                        queue.push((cx - 1, cy));
                    }
                }
                if cx + 1 < w {
                    let ni = cy * w + (cx + 1);
                    if !visited[ni] && px[ni][3] > 0 {
                        visited[ni] = true;
                        queue.push((cx + 1, cy));
                    }
                }
                if cy > 0 {
                    let ni = (cy - 1) * w + cx;
                    if !visited[ni] && px[ni][3] > 0 {
                        visited[ni] = true;
                        queue.push((cx, cy - 1));
                    }
                }
                if cy + 1 < h {
                    let ni = (cy + 1) * w + cx;
                    if !visited[ni] && px[ni][3] > 0 {
                        visited[ni] = true;
                        queue.push((cx, cy + 1));
                    }
                }
            }
            spans.push((i64::from(left) + min_x as i64, i64::from(top) + min_y as i64, (max_x - min_x + 1) as i64, (max_y - min_y + 1) as i64));
        }
    }
    spans.sort_unstable_by_key(|&(lx, ty, rw, rh)| (ty, lx, rw, rh));
    Ok(spans)
}

/// 将 `##xxx` 拆出的多个矩形与同父组已有占位层做中心距离最优配对（保留原名与原 `diff`/`extra`）。
fn match_spans_to_placeholders(spans: &[(i64, i64, i64, i64)], candidates: &[usize], orig_layers: &[pimg::Layer]) -> Vec<(usize, (i64, i64, i64, i64))> {
    let mut remaining_spans: Vec<usize> = (0..spans.len()).collect();
    let mut pairs: Vec<(usize, (i64, i64, i64, i64))> = Vec::with_capacity(candidates.len());
    for &orig_idx in candidates {
        let ol = &orig_layers[orig_idx];
        let (ocx, ocy) = (ol.left * 2 + ol.width, ol.top * 2 + ol.height);
        let best_pos = remaining_spans
            .iter()
            .enumerate()
            .min_by_key(|&(_, &si)| {
                let (lx, ty, rw, rh) = spans[si];
                let (scx, scy) = (lx * 2 + rw, ty * 2 + rh);
                ((ocx - scx).abs() + (ocy - scy).abs(), si)
            })
            .map(|(pos, _)| pos);
        if let Some(pos) = best_pos {
            let si = remaining_spans.remove(pos);
            pairs.push((orig_idx, spans[si]));
        }
    }
    pairs
}

/// 从编辑后的 `.psd` 导回 `.pimg` PSB 字节流（支持缩放、改坐标 / 混合模式 / 显隐 / 不透明度 / 改名、重排、增删图层与层组；
/// 支持官方 `psdconv` 的 `rect` / `#...` / `#` 祖先层组定位规则，以及 `psdpimg` 的 `##xxx` 纯色合并定位层拆分；
/// 未修改像素的图层原样保留原资源字节，并保留原 `unused` 资源与 `skipped` 非 0/2 图层）。
pub fn import_psd(orig_psb_bytes: &[u8], path: &Path) -> Result<Vec<u8>> {
    let psd_bytes = fsx::read(path)?;
    let doc = psd::read(&psd_bytes).with_context(|| path.display().to_string())?;
    let orig_psb = Psb::parse(orig_psb_bytes)?;
    let orig_pimg = Pimg::parse(&orig_psb)?;

    let orig_by_id: HashMap<i64, &pimg::Layer> = orig_pimg.layers.iter().map(|l| (l.id, l)).collect();
    let mut orig_res: HashMap<String, &[u8]> = HashMap::new();
    for (k, v) in orig_psb.root.dict().unwrap_or_default() {
        if let Some(raw) = orig_psb.resource(v) {
            orig_res.insert(k.clone(), raw);
        }
    }

    let mut next_id: i64 = orig_pimg.layers.iter().map(|l| l.id).max().unwrap_or(0).max(0) + 1;
    let mut used_ids: HashSet<i64> = HashSet::new();
    let mut alloc_id = |explicit: Option<i64>, cand: Option<u32>| -> i64 {
        if let Some(id) = explicit
            && id > 0
            && used_ids.insert(id)
        {
            return id;
        }
        if let Some(v) = cand {
            let id = i64::from(v);
            if id > 0 && used_ids.insert(id) {
                return id;
            }
        }
        while !used_ids.insert(next_id) {
            next_id += 1;
        }
        let id = next_id;
        next_id += 1;
        id
    };

    let mut group_stack: Vec<(i64, String)> = Vec::new();
    let mut used_orig_ph: HashSet<usize> = HashSet::new();
    let mut new_layers: Vec<Value> = Vec::new();
    let mut res_order: Vec<(String, Vec<u8>)> = Vec::new();
    let mut res_seen: HashSet<String> = HashSet::new();
    // 跟踪本次导入中已写入资源的编码字节，对像素完全一致的新增/修改图层自动复用 `same_image`（与 `psdpimg` 一致）。
    let mut encoded_owners: Vec<(Vec<u8>, i64)> = Vec::new();

    // PSD 图层自底向上，反序遍历得到 PIMG 自顶向下次序。
    for layer in doc.layers.iter().rev() {
        match &layer.kind {
            PsdLayerKind::GroupDivider => {
                group_stack.pop();
            }
            PsdLayerKind::GroupOpen | PsdLayerKind::GroupClosed => {
                let (clean_name, explicit_id) = strip_lyid_marker(&layer.name);
                let id = alloc_id(explicit_id, layer.layer_id);
                let orig = orig_by_id.get(&id).copied();
                let blend = psd_to_tvp_blend(layer.blend, orig.map(|l| l.blend));
                let entry = LayerEntry {
                    id,
                    name: clean_name.clone(),
                    kind: "group".to_owned(),
                    parent_id: group_stack.last().map(|(gid, _)| *gid),
                    left: orig.map_or(0, |l| l.left),
                    top: orig.map_or(0, |l| l.top),
                    width: orig.map_or(0, |l| l.width),
                    height: orig.map_or(0, |l| l.height),
                    opacity: layer.opacity,
                    visible: layer.visible,
                    blend: String::new(),
                    same_image: None,
                    resource: None,
                    png: None,
                };
                new_layers.push(build_layer_dict(&entry, blend, entry.width, entry.height, orig));
                group_stack.push((id, clean_name));
            }
            PsdLayerKind::Image { left, top, width, height, rgba } => {
                let (clean_name, explicit_id) = strip_lyid_marker(&layer.name);
                let parent_id = group_stack.last().map(|(gid, _)| *gid);

                // 1) `psdpimg` `##xxx` 纯色合并定位层：校验纯色并拆分为多个独立定位矩形（layer_id = -1，无 .tlg 资源）。
                if clean_name.starts_with("##") {
                    match check_solid_rgb(rgba) {
                        SolidCheck::Empty => {
                            bail!(
                                "{}",
                                trf!(
                                    "合并定位层 {clean_name} 不含非透明像素（全透明），无法提取定位矩形",
                                    "merged positioning layer {clean_name} is completely transparent and has no positioning rectangles"
                                )
                            );
                        }
                        SolidCheck::NonSolid => {
                            bail!(
                                "{}",
                                trf!(
                                    "合并定位层 {clean_name} 包含多种 RGB 颜色（非纯色），无法按纯色定位矩形拆分",
                                    "merged positioning layer {clean_name} is not a single solid RGB color and cannot be split into positioning rectangles"
                                )
                            );
                        }
                        SolidCheck::Solid(_) => {}
                    }
                    let spans = alpha_spans(*left, *top, *width, *height, rgba)?;
                    ensure!(
                        !spans.is_empty(),
                        "{}",
                        trf!(
                            "合并定位层 {clean_name} 未找到有效的非透明定位矩形",
                            "merged positioning layer {clean_name} has no valid non-transparent rectangles"
                        )
                    );
                    let base = clean_name.trim_start_matches('#');
                    let matching_prefix: Vec<usize> = orig_pimg
                        .layers
                        .iter()
                        .enumerate()
                        .filter(|(idx, l)| {
                            !used_orig_ph.contains(idx)
                                && (l.placeholder() || l.id < 0)
                                && l.group == parent_id
                                && !base.is_empty()
                                && (l.name == base || l.name.starts_with(base))
                        })
                        .map(|(idx, _)| idx)
                        .collect();
                    let all_group_ph: Vec<usize> = orig_pimg
                        .layers
                        .iter()
                        .enumerate()
                        .filter(|(idx, l)| !used_orig_ph.contains(idx) && (l.placeholder() || l.id < 0) && l.group == parent_id)
                        .map(|(idx, _)| idx)
                        .collect();
                    let chosen_pool: Option<Vec<usize>> = if matching_prefix.len() == spans.len() {
                        Some(matching_prefix)
                    } else if all_group_ph.len() == spans.len() {
                        Some(all_group_ph)
                    } else {
                        None
                    };

                    if let Some(pool) = chosen_pool {
                        for (orig_idx, (lx, ty, rw, rh)) in match_spans_to_placeholders(&spans, &pool, &orig_pimg.layers) {
                            used_orig_ph.insert(orig_idx);
                            let orig_ph = &orig_pimg.layers[orig_idx];
                            let blend = psd_to_tvp_blend(layer.blend, Some(orig_ph.blend));
                            let entry = LayerEntry {
                                id: if orig_ph.id < 0 { orig_ph.id } else { -1 },
                                name: orig_ph.name.clone(),
                                kind: "placeholder".to_owned(),
                                parent_id,
                                left: lx,
                                top: ty,
                                width: rw,
                                height: rh,
                                opacity: layer.opacity,
                                visible: layer.visible,
                                blend: String::new(),
                                same_image: None,
                                resource: None,
                                png: None,
                            };
                            new_layers.push(build_layer_dict(&entry, blend, rw, rh, Some(orig_ph)));
                        }
                    } else {
                        let blend = psd_to_tvp_blend(layer.blend, None);
                        for (si, (lx, ty, rw, rh)) in spans.into_iter().enumerate() {
                            let split_name = if si == 0 && base.is_empty() {
                                clean_name.clone()
                            } else if !base.is_empty() {
                                format!("{base}_{si}")
                            } else {
                                format!("{clean_name}_{si}")
                            };
                            let entry = LayerEntry {
                                id: -1,
                                name: split_name,
                                kind: "placeholder".to_owned(),
                                parent_id,
                                left: lx,
                                top: ty,
                                width: rw,
                                height: rh,
                                opacity: layer.opacity,
                                visible: layer.visible,
                                blend: String::new(),
                                same_image: None,
                                resource: None,
                                png: None,
                            };
                            new_layers.push(build_layer_dict(&entry, blend, rw, rh, None));
                        }
                    }
                    continue;
                }

                // 2) 显式 `#lyid#<负编号>` 或官方 `psdconv` `isIgnoreLayer()`（`rect` / `#...` / `#` 祖先层组）：
                // 接受任意颜色与不透明度，只写入紧凑包围盒 `(left, top, width, height)` 与 `layer_id = -1`，不生成 `.tlg` 资源。
                let neg_explicit = explicit_id.filter(|&n| n < 0);
                if neg_explicit.is_some() || is_psdconv_ignore_layer(&clean_name, &group_stack) {
                    let ph_id = neg_explicit.unwrap_or(-1);
                    let orig_ph_idx = orig_pimg
                        .layers
                        .iter()
                        .enumerate()
                        .find(|(idx, l)| !used_orig_ph.contains(idx) && (l.placeholder() || l.id < 0) && l.name == clean_name && l.group == parent_id)
                        .or_else(|| {
                            orig_pimg
                                .layers
                                .iter()
                                .enumerate()
                                .find(|(idx, l)| !used_orig_ph.contains(idx) && (l.placeholder() || l.id < 0) && l.name == clean_name)
                        })
                        .map(|(idx, _)| idx);
                    let orig_ph = orig_ph_idx.map(|idx| {
                        used_orig_ph.insert(idx);
                        &orig_pimg.layers[idx]
                    });
                    let blend = psd_to_tvp_blend(layer.blend, orig_ph.map(|l| l.blend));
                    let (lx, ty, rw, rh) = tight_alpha_rect(*left, *top, *width, *height, rgba);
                    let entry = LayerEntry {
                        id: ph_id,
                        name: clean_name,
                        kind: "placeholder".to_owned(),
                        parent_id,
                        left: lx,
                        top: ty,
                        width: rw,
                        height: rh,
                        opacity: layer.opacity,
                        visible: layer.visible,
                        blend: String::new(),
                        same_image: None,
                        resource: None,
                        png: None,
                    };
                    new_layers.push(build_layer_dict(&entry, blend, rw, rh, orig_ph));
                    continue;
                }
                let id = alloc_id(explicit_id, layer.layer_id);
                let orig = orig_by_id.get(&id).copied();
                let blend = psd_to_tvp_blend(layer.blend, orig.map(|l| l.blend));
                if *width == 0 || *height == 0 {
                    let (w, h) = orig.filter(|l| l.placeholder()).map_or((0, 0), |l| (l.width, l.height));
                    let (lx, ly) = orig.filter(|l| l.placeholder()).map_or((i64::from(*left), i64::from(*top)), |l| (l.left, l.top));
                    let entry = LayerEntry {
                        id,
                        name: clean_name,
                        kind: "placeholder".to_owned(),
                        parent_id,
                        left: lx,
                        top: ly,
                        width: w,
                        height: h,
                        opacity: layer.opacity,
                        visible: layer.visible,
                        blend: String::new(),
                        same_image: None,
                        resource: None,
                        png: None,
                    };
                    new_layers.push(build_layer_dict(&entry, blend, w, h, orig));
                    continue;
                }
                let img = Image { width: *width, height: *height, rgba: rgba.clone() };
                let orig_key = orig.and_then(|l| l.resource.as_deref());
                let orig_raw = orig_key.and_then(|k| orig_res.get(k).copied());
                let unchanged = orig_raw.and_then(|raw| images::decode(raw).ok()).is_some_and(|was| was == img);

                // 共用图像（same_image）的层若在 PSD 里改了像素，则拆出独立 `<id>.tlg` 资源以免串改同源层；
                // 若多个新编码图层像素完全一致，则自动以 `same_image` 去重复用首份资源。
                let (same_image, res_key) = if unchanged
                    && let Some(old) = orig
                    && let Some(key) = orig_key
                {
                    if res_seen.insert(key.to_owned())
                        && let Some(raw) = orig_raw
                    {
                        let owner_id = old.same_image.unwrap_or(old.id);
                        encoded_owners.push((raw.to_vec(), owner_id));
                        res_order.push((key.to_owned(), raw.to_vec()));
                    }
                    (old.same_image, key.to_owned())
                } else {
                    let bytes = encode_pimg_image(&img, orig_raw)?;
                    if let Some((_, owner_id)) = encoded_owners.iter().find(|(b, _)| *b == bytes) {
                        (Some(*owner_id), format!("{owner_id}.tlg"))
                    } else {
                        let key = format!("{id}.tlg");
                        if res_seen.insert(key.clone()) {
                            encoded_owners.push((bytes.clone(), id));
                            res_order.push((key.clone(), bytes));
                        }
                        (None, key)
                    }
                };

                let entry = LayerEntry {
                    id,
                    name: clean_name,
                    kind: "image".to_owned(),
                    parent_id,
                    left: i64::from(*left),
                    top: i64::from(*top),
                    width: i64::from(*width),
                    height: i64::from(*height),
                    opacity: layer.opacity,
                    visible: layer.visible,
                    blend: String::new(),
                    same_image,
                    resource: Some(res_key),
                    png: None,
                };
                new_layers.push(build_layer_dict(&entry, blend, entry.width, entry.height, orig));
            }
        }
    }

    rebuild_pimg_psb(&orig_psb, &orig_pimg, doc.width, doc.height, new_layers, res_order)
}

fn decode_hex(s: &str) -> Result<Vec<u8>> {
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    ensure!(clean.len().is_multiple_of(2), "{}", tr!("十六进制数据长度必须为偶数", "hex string length must be even"));
    let mut out = Vec::with_capacity(clean.len() / 2);
    for pair in clean.as_chunks::<2>().0 {
        let txt = std::str::from_utf8(pair).context(tr!("十六进制数据包含非法字符", "hex string contains invalid characters"))?;
        let byte = u8::from_str_radix(txt, 16).with_context(|| trf!("非法十六进制字节：{txt}", "invalid hex byte: {txt}"))?;
        out.push(byte);
    }
    Ok(out)
}

fn set_dict_key(dict: &mut Vec<(String, Value)>, key: &str, val: Value) {
    if let Some((_, slot)) = dict.iter_mut().find(|(k, _)| k == key) {
        *slot = val;
    } else {
        dict.push((key.to_owned(), val));
    }
}

/// 将共享 `save_layers` TOML 补丁应用到 `.pimg` PSB 字节流（原地修改显隐 / 不透明度 / 坐标 / 单层 PNG）。
pub fn apply_layers_patch(orig_psb_bytes: &[u8], patch_toml: &[u8]) -> Result<Vec<u8>> {
    let text = std::str::from_utf8(patch_toml).context(tr!("图层补丁不是合法的 UTF-8 文本", "layer patch is not valid UTF-8"))?;
    let patch: SaveLayersPatch = toml::from_str(text).context(tr!("无法解析图层补丁 TOML", "cannot parse layer patch TOML"))?;
    let mut psb = Psb::parse(orig_psb_bytes)?;
    let pimg = Pimg::parse(&psb)?;

    struct LayerUpdate<'a> {
        index: usize,
        patch: &'a LayerPatch,
        img: Option<(i64, i64, bool)>,
    }

    let mut pending_resources: Vec<(String, Vec<u8>)> = Vec::new();
    let mut layer_updates: Vec<LayerUpdate<'_>> = Vec::new();

    for lp in &patch.layers {
        let l = pimg
            .layers
            .get(lp.index)
            .with_context(|| trf!("图层序号 {} 越界（共 {} 层）", "layer index {} out of range ({} layers)", lp.index, pimg.layers.len()))?;
        let mut img_update = None;
        if let Some(hex_str) = &lp.png_hex {
            let png_bytes = decode_hex(hex_str)?;
            let img = images::decode(&png_bytes).context(tr!("无法解码补丁中的 PNG 图片", "cannot decode PNG image in layer patch"))?;
            let orig_raw = l.resource.as_deref().and_then(|k| psb.get(k).and_then(|v| psb.resource(v)));
            let encoded = encode_pimg_image(&img, orig_raw)?;
            // 若原层共用图像，替换像素时拆出自身 `<id>.tlg` 资源避免影响其他共用层。
            let (res_key, detached) =
                if l.same_image.is_some() { (format!("{}.tlg", l.id), true) } else { (l.resource.clone().unwrap_or_else(|| format!("{}.tlg", l.id)), false) };
            pending_resources.push((res_key, encoded));
            img_update = Some((i64::from(img.width), i64::from(img.height), detached));
        }
        layer_updates.push(LayerUpdate { index: lp.index, patch: lp, img: img_update });
    }

    // 先更新根资源映射，再更新各层字典字段。
    for (res_key, bytes) in pending_resources {
        if let Some(Value::Res(n)) = psb.get(&res_key).cloned()
            && let Some(slot) = psb.resources.get_mut(n as usize)
        {
            *slot = bytes;
        } else {
            let idx = u32::try_from(psb.resources.len()).context(tr!("PSB 资源数量超限", "too many PSB resources"))?;
            psb.resources.push(bytes);
            if let Value::Dict(root) = &mut psb.root {
                set_dict_key(root, &res_key, Value::Res(idx));
            }
        }
    }

    if let Value::Dict(root) = &mut psb.root
        && let Some((_, Value::List(list))) = root.iter_mut().find(|(k, _)| k == "layers")
    {
        for LayerUpdate { index: idx, patch: lp, img: img_update } in layer_updates {
            if let Some(Value::Dict(dict)) = list.get_mut(idx) {
                if let Some(v) = lp.visible {
                    set_dict_key(dict, "visible", Value::int(i64::from(v)));
                }
                if let Some(o) = lp.opacity {
                    set_dict_key(dict, "opacity", Value::int(i64::from(o)));
                }
                if let Some(x) = lp.left {
                    set_dict_key(dict, "left", Value::int(x));
                }
                if let Some(y) = lp.top {
                    set_dict_key(dict, "top", Value::int(y));
                }
                if let Some((w, h, detached)) = img_update {
                    set_dict_key(dict, "width", Value::int(w));
                    set_dict_key(dict, "height", Value::int(h));
                    if detached {
                        dict.retain(|(k, _)| k != "same_image");
                    }
                }
            }
        }
    }

    psb.build()
}

/// 解析 `.dref` 里的两行引用，返回 `(底图行, 差分行)`。
fn read_dref_lines(game: &Game, a: usize, i: usize) -> Option<(String, String)> {
    let bytes = game.archive(a).ok()?.read(i).ok()?;
    let text = crate::text::decode(&bytes, game.encoding).ok()?.text;
    let mut lines = text.trim_start_matches('\u{FEFF}').lines().map(str::trim).filter(|l| !l.is_empty());
    let base = lines.next()?.to_owned();
    let diff = lines.next()?.to_owned();
    Some((base, diff))
}

/// 按 `.dref` 底图引用字符串加载底图（支持 `psb://<包>/<键>` 或普通图片成员）。
fn load_dref_image(game: &Game, spec: &str) -> Result<Image> {
    if let Some((pack, key)) = game::parse_psb_ref(spec) {
        let (a, i) = game.find(pack).with_context(|| trf!("找不到底图所在的包 {pack}", "cannot find base pack {pack}"))?;
        let bytes = game.picture(a, i)?;
        let psb = game.parse_psb(&bytes)?;
        let raw = psb.get(key).and_then(|v| psb.resource(v)).with_context(|| trf!("{pack} 里没有资源 {key}", "{pack} has no resource {key}"))?;
        return images::decode(raw);
    }
    let (a, i) = game.find(spec).with_context(|| trf!("找不到底图成员 {spec}", "cannot find base image member {spec}"))?;
    images::decode(&game.picture(a, i)?)
}

/// 将 `.dpak`（或任意只装图片资源的 PSB）导出为自由编辑文件夹（`diff.toml` + 各资源 PNG）。
/// `merged == true` 时对被 `.dref` 当差分引用的条目输出与底图拼合后的全画布 PNG，并写入 `mode = "merged"`。
pub fn export_dpak_dir(game: &Game, a: usize, i: usize, dir: &Path, merged: bool) -> Result<()> {
    let arc = game.archive(a)?;
    let member_name = arc.entry(i)?.name.clone();
    let raw_psb = game.picture(a, i)?;
    let psb = game.parse_psb(&raw_psb)?;
    let list: Vec<(&str, &[u8])> = psb
        .root
        .dict()
        .unwrap_or_default()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str(), psb.resource(v)?)))
        .filter(|(_, b)| images::detect(b).is_some())
        .collect();
    ensure!(!list.is_empty(), "{}", tr!("这个 .dpak 里没有图片资源", "this .dpak has no image resources"));

    fsx::create_dir(dir)?;
    let pack_leaf = game::leaf_of(&member_name);
    let dpak_refs = game.dpak_refs().ok();
    let cache = compose::Cache::default();
    let mut used_names: HashSet<String> = HashSet::new();
    let mut items: Vec<DiffEntry> = Vec::with_capacity(list.len());
    let mut common_base: Option<String> = None;

    for (key, raw) in list {
        let base_stem = key.rsplit_once('.').map_or(key, |x| x.0);
        let mut png_rel = crate::cmd::member_rel(&format!("{base_stem}.png"))?;
        if !used_names.insert(png_rel.to_lowercase()) {
            png_rel = crate::cmd::member_rel(&format!("{key}.png"))?;
            used_names.insert(png_rel.to_lowercase());
        }
        let offset = images::png_offset(raw).ok().flatten().and_then(|(x, y)| Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?)));

        let mut dref_name = None;
        let mut base_ref = None;
        let mut wrote_merged = false;

        if let Ok(diff_hits) = game.dref_for_dpak_diff(pack_leaf, key)
            && let Some(&(da, di, ref dname)) = diff_hits.first()
        {
            dref_name = Some(dname.clone());
            if let Some((b_line, _)) = read_dref_lines(game, da, di) {
                if common_base.is_none() {
                    common_base = Some(b_line.clone());
                }
                base_ref = Some(b_line);
            }
            if merged
                && let Ok(Some(plan)) = compose::plan(game, &cache, da, di)
                && let Ok(rendered) = compose::render(game, &cache, &plan)
            {
                fsx::write(&dir.join(&png_rel), &images::to_png(&rendered)?)?;
                wrote_merged = true;
            }
        } else if let Some(refs) = dpak_refs
            && let Some(list_refs) = refs.get(&(crate::xp3::normal(pack_leaf), crate::xp3::normal(key)))
            && let Some((dname, _)) = list_refs.first()
        {
            dref_name = Some(dname.clone());
        }

        if !wrote_merged {
            let png_bytes =
                if images::detect(raw) == Some(images::Format::Png) { raw.to_vec() } else { images::png_with_offset(&images::decode(raw)?, offset)? };
            fsx::write(&dir.join(&png_rel), &png_bytes)?;
        }

        items.push(DiffEntry { key: key.to_owned(), png: png_rel, offset_x: offset.map(|o| o.0), offset_y: offset.map(|o| o.1), dref: dref_name, base_ref });
    }

    let manifest = DiffManifest { mode: if merged { "merged" } else { "cutout" }.to_owned(), base: common_base, items };
    let text = toml::to_string_pretty(&manifest).context(tr!("无法生成 diff.toml", "cannot serialize diff.toml"))?;
    fsx::write(&dir.join(DIFF_TOML), text.as_bytes())
}

/// 计算 `edited` 相对 `base`（同尺寸 RGBA8）的最小改动包围盒，返回 `(cropped, offset_x, offset_y)`；
/// 两图完全一致时返回 `None`。
pub fn compute_diff_crop(base: &Image, edited: &Image) -> Option<(Image, i32, i32)> {
    if (base.width, base.height) != (edited.width, edited.height) || base.width == 0 || base.height == 0 {
        return None;
    }
    let (w, h) = (base.width as usize, base.height as usize);
    let (mut min_x, mut min_y) = (w, h);
    let (mut max_x, mut max_y) = (0usize, 0usize);
    let base_px = base.rgba.as_chunks::<4>().0;
    let edit_px = edited.rgba.as_chunks::<4>().0;
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            if base_px.get(row + x) != edit_px.get(row + x) {
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if min_x > max_x || min_y > max_y {
        return None;
    }
    let cw = max_x - min_x + 1;
    let ch = max_y - min_y + 1;
    let mut rgba = Vec::with_capacity(cw * ch * 4);
    for y in min_y..=max_y {
        let start = (y * w + min_x) * 4;
        rgba.extend_from_slice(edited.rgba.get(start..start + cw * 4).unwrap_or_default());
    }
    Some((Image { width: cw as u32, height: ch as u32, rgba }, min_x as i32, min_y as i32))
}

/// 从 `diff.toml` 自由编辑文件夹导入回 `.dpak` PSB 字节流。
/// 支持直接编辑切片与 `oFFs`（解锁缩放）、`mode = "merged"` 全画布编辑自动求像素差并裁剪最小包围盒写回 `oFFs`，以及增删资源。
pub fn import_dpak_dir(game: &Game, orig_psb_bytes: &[u8], dir: &Path) -> Result<Vec<u8>> {
    let manifest_path = dir.join(DIFF_TOML);
    let text = fsx::read_text(&manifest_path)?;
    let manifest: DiffManifest = toml::from_str(&text).with_context(|| trf!("无法解析 {}", "cannot parse {}", manifest_path.display()))?;
    let orig_psb = game.parse_psb(orig_psb_bytes)?;

    let mut orig_res: HashMap<String, &[u8]> = HashMap::new();
    let mut non_image_root: Vec<(String, Value)> = Vec::new();
    for (k, v) in orig_psb.root.dict().unwrap_or_default() {
        if let Some(raw) = orig_psb.resource(v)
            && images::detect(raw).is_some()
        {
            orig_res.insert(k.clone(), raw);
        } else {
            non_image_root.push((k.clone(), v.clone()));
        }
    }

    let merged_mode = manifest.mode.eq_ignore_ascii_case("merged");
    let mut base_cache: BTreeMap<String, Image> = BTreeMap::new();
    let mut out_entries: Vec<(String, Vec<u8>)> = Vec::with_capacity(manifest.items.len());
    let mut seen_keys: HashSet<String> = HashSet::new();

    for entry in &manifest.items {
        ensure!(seen_keys.insert(entry.key.clone()), "{}", trf!("diff.toml 中存在重复键：{}", "duplicate key in diff.toml: {}", entry.key));
        let png_path = dir.join(&entry.png);
        let png_bytes = fsx::read(&png_path)?;
        let img = images::decode(&png_bytes).with_context(|| png_path.display().to_string())?;
        let orig_raw = orig_res.get(&entry.key).copied();

        if merged_mode && let Some(base_spec) = entry.base_ref.as_deref().or(manifest.base.as_deref()) {
            let base_img = if let Some(b) = base_cache.get(base_spec) {
                b.clone()
            } else {
                let loaded = load_dref_image(game, base_spec)?;
                base_cache.insert(base_spec.to_owned(), loaded.clone());
                loaded
            };
            if (img.width, img.height) == (base_img.width, base_img.height) {
                let encoded = match compute_diff_crop(&base_img, &img) {
                    Some((cropped, ox, oy)) => {
                        // 若与原切片像素和偏移完全一致，逐字节保留原资源。
                        let orig_off = orig_raw.and_then(|r| images::png_offset(r).ok().flatten());
                        if let Some(raw) = orig_raw
                            && orig_off == Some((i64::from(ox), i64::from(oy)))
                            && images::decode(raw).ok().as_ref() == Some(&cropped)
                        {
                            raw.to_vec()
                        } else {
                            images::png_with_offset(&cropped, Some((ox, oy)))?
                        }
                    }
                    None => {
                        let empty = Image { width: 1, height: 1, rgba: vec![0, 0, 0, 0] };
                        images::png_with_offset(&empty, Some((0, 0)))?
                    }
                };
                out_entries.push((entry.key.clone(), encoded));
                continue;
            }
        }

        // 切片模式（或尺寸与底图不同的条目）：支持直接编辑像素、缩放与修改 oFFs。
        let wanted_off = entry
            .offset_x
            .zip(entry.offset_y)
            .or_else(|| images::png_offset(&png_bytes).ok().flatten().and_then(|(x, y)| Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?))));
        let encoded = if let Some(raw) = orig_raw {
            let orig_off = images::png_offset(raw).ok().flatten().and_then(|(x, y)| Some((i32::try_from(x).ok()?, i32::try_from(y).ok()?)));
            let same_px = images::decode(raw).ok().as_ref() == Some(&img);
            if same_px && orig_off == wanted_off {
                raw.to_vec()
            } else if images::detect(raw) == Some(images::Format::Png) {
                if orig_off == wanted_off { images::encode_like(&img, raw)? } else { images::png_with_offset(&img, wanted_off)? }
            } else if wanted_off.is_some() {
                images::png_with_offset(&img, wanted_off)?
            } else {
                encode_pimg_image(&img, Some(raw))?
            }
        } else {
            images::png_with_offset(&img, wanted_off)?
        };
        out_entries.push((entry.key.clone(), encoded));
    }

    let mut out = orig_psb.clone();
    let mut root = non_image_root;
    // 保留非图片键引用的原有资源（极少见），再追加新图片资源。
    let mut new_resources: Vec<Vec<u8>> = Vec::new();
    let mut remap: HashMap<u32, u32> = HashMap::new();
    for (_, v) in &mut root {
        remap_psb_value(v, &orig_psb.resources, &mut new_resources, &mut remap)?;
    }
    for (key, bytes) in out_entries {
        let idx = u32::try_from(new_resources.len()).context(tr!("PSB 资源数量超限", "too many PSB resources"))?;
        new_resources.push(bytes);
        root.push((key, Value::Res(idx)));
    }
    out.root = Value::Dict(root);
    out.resources = new_resources;
    out.build()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::samples::TempDir;

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> Image {
        Image { width: w, height: h, rgba: rgba.repeat((w * h) as usize) }
    }

    fn make_sample_pimg() -> Vec<u8> {
        let make_layer = |id: i64, name: &str, kind: i64, visible: i64, group: Option<i64>, left: i64, top: i64, w: i64, h: i64, blend: i64| {
            let mut d = vec![
                ("layer_type".to_owned(), Value::int(kind)),
                ("name".to_owned(), Value::str(name)),
                ("layer_id".to_owned(), Value::int(id)),
                ("left".to_owned(), Value::int(left)),
                ("top".to_owned(), Value::int(top)),
                ("width".to_owned(), Value::int(w)),
                ("height".to_owned(), Value::int(h)),
                ("opacity".to_owned(), Value::int(255)),
                ("visible".to_owned(), Value::int(visible)),
                ("type".to_owned(), Value::int(blend)),
            ];
            if let Some(g) = group {
                d.push(("group_layer_id".to_owned(), Value::int(g)));
            }
            Value::Dict(d)
        };
        let layers = vec![
            make_layer(10, "表情", 2, 1, None, 0, 0, 0, 0, 13),
            make_layer(1, "笑", 0, 1, Some(10), 1, 0, 2, 2, 16), // ps_multiplicative
            make_layer(2, "怒", 0, 0, Some(10), 1, 0, 2, 2, 14), // ps_additive
            make_layer(3, "底图", 0, 1, None, 0, 0, 4, 4, 13),
        ];
        let mut p = Psb::new(
            2,
            Value::Dict(vec![
                ("width".to_owned(), Value::int(4)),
                ("height".to_owned(), Value::int(4)),
                ("layers".to_owned(), Value::List(layers)),
                ("1.tlg".to_owned(), Value::Res(0)),
                ("2.tlg".to_owned(), Value::Res(1)),
                ("3.tlg".to_owned(), Value::Res(2)),
            ]),
        );
        p.resources = vec![
            tlg::encode5(&solid(2, 2, [255, 0, 0, 255]), 4).unwrap(),
            tlg::encode5(&solid(2, 2, [0, 255, 0, 255]), 4).unwrap(),
            tlg::encode5(&solid(4, 4, [0, 0, 255, 255]), 4).unwrap(),
        ];
        p.build().unwrap()
    }

    #[test]
    fn layers_dir_free_edit_round_trip() {
        let t = TempDir::new("pimg_dir");
        let orig_bytes = make_sample_pimg();
        let orig_psb = Psb::parse(&orig_bytes).unwrap();
        let dir = t.0.join("ch");
        export_layers_dir(&orig_psb, &dir).unwrap();
        assert!(dir.join(LAYERS_TOML).is_file());

        // 未改动导入：原资源字节逐字节保持不变。
        let same_bytes = import_layers_dir(&orig_bytes, &dir).unwrap();
        let same_psb = Psb::parse(&same_bytes).unwrap();
        let same_pimg = Pimg::parse(&same_psb).unwrap();
        assert_eq!(same_pimg.bytes(&same_psb, 3).unwrap(), Pimg::parse(&orig_psb).unwrap().bytes(&orig_psb, 3).unwrap());

        // 自由编辑：缩放图层 1（2×2 → 3×2）、改位置/不透明度/显隐/名字、删除图层 2、新增图层 99！
        let mut manifest: LayersManifest = toml::from_str(&fsx::read_text(&dir.join(LAYERS_TOML)).unwrap()).unwrap();
        let resized_img = solid(3, 2, [200, 10, 20, 255]);
        let l1_png = manifest.layers[1].png.clone().unwrap();
        fsx::write(&dir.join(&l1_png), &images::to_png(&resized_img).unwrap()).unwrap();
        manifest.layers[1].left = 2;
        manifest.layers[1].top = 1;
        manifest.layers[1].opacity = 180;
        manifest.layers[1].name = "大笑".to_owned();
        manifest.layers.remove(2); // 删除“怒”
        let added_img = solid(2, 1, [10, 200, 150, 255]);
        fsx::write(&dir.join("99_badge.png"), &images::to_png(&added_img).unwrap()).unwrap();
        manifest.layers.push(LayerEntry {
            id: 99,
            name: "徽章".to_owned(),
            kind: "image".to_owned(),
            parent_id: None,
            left: 1,
            top: 2,
            width: 0,
            height: 0,
            opacity: 255,
            visible: true,
            blend: "ps_overlay".to_owned(),
            same_image: None,
            resource: None,
            png: Some("99_badge.png".to_owned()),
        });
        fsx::write(&dir.join(LAYERS_TOML), toml::to_string_pretty(&manifest).unwrap().as_bytes()).unwrap();

        let edited_bytes = import_layers_dir(&orig_bytes, &dir).unwrap();
        let edited_psb = Psb::parse(&edited_bytes).unwrap();
        let edited_pimg = Pimg::parse(&edited_psb).unwrap();
        assert_eq!(edited_pimg.layers.len(), 4);
        assert_eq!(
            (
                edited_pimg.layers[1].name.as_str(),
                edited_pimg.layers[1].left,
                edited_pimg.layers[1].top,
                edited_pimg.layers[1].width,
                edited_pimg.layers[1].height,
                edited_pimg.layers[1].opacity
            ),
            ("大笑", 2, 1, 3, 2, 180)
        );
        assert_eq!(images::decode(edited_pimg.bytes(&edited_psb, 1).unwrap()).unwrap(), resized_img);
        // 未改动的底图（现为下标 2）保持原字节完全一致。
        assert_eq!(edited_pimg.bytes(&edited_psb, 2).unwrap(), Pimg::parse(&orig_psb).unwrap().bytes(&orig_psb, 3).unwrap());
        // 新增图层 99 存在且混合模式为 ps_overlay (18)。
        assert_eq!((edited_pimg.layers[3].id, edited_pimg.layers[3].width, edited_pimg.layers[3].height, edited_pimg.layers[3].blend), (99, 2, 1, 18));
        assert_eq!(images::decode(edited_pimg.bytes(&edited_psb, 3).unwrap()).unwrap(), added_img);
    }

    #[test]
    fn psd_bidirectional_round_trip_and_edits() {
        let t = TempDir::new("pimg_psd");
        let orig_bytes = make_sample_pimg();
        let orig_psb = Psb::parse(&orig_bytes).unwrap();
        let orig_pimg = Pimg::parse(&orig_psb).unwrap();
        let psd_path = t.0.join("ch.psd");
        export_psd(&orig_psb, &psd_path).unwrap();

        // 无改动导回：层组、id、名字、坐标、混合模式与未改动资源字节全保留。
        let back_bytes = import_psd(&orig_bytes, &psd_path).unwrap();
        let back_psb = Psb::parse(&back_bytes).unwrap();
        let back_pimg = Pimg::parse(&back_psb).unwrap();
        assert_eq!(back_pimg.layers.len(), orig_pimg.layers.len());
        for (a, b) in orig_pimg.layers.iter().zip(&back_pimg.layers) {
            assert_eq!(
                (a.id, &a.name, a.kind, a.group, a.left, a.top, a.opacity, a.visible, a.blend),
                (b.id, &b.name, b.kind, b.group, b.left, b.top, b.opacity, b.visible, b.blend)
            );
        }
        assert_eq!(back_pimg.bytes(&back_psb, 3).unwrap(), orig_pimg.bytes(&orig_psb, 3).unwrap());

        // 在 PSD 里改一层尺寸、新增一层、删一层，再导回。
        let mut doc = psd::read(&fsx::read(&psd_path).unwrap()).unwrap();
        // 删除“怒”（layer_id == Some(2)）。
        doc.layers.retain(|l| l.layer_id != Some(2));
        // 缩放“笑”（layer_id == Some(1)）为 3×3。
        let big_smile = solid(3, 3, [250, 200, 10, 255]);
        if let Some(l) = doc.layers.iter_mut().find(|l| l.layer_id == Some(1)) {
            l.kind = PsdLayerKind::Image { left: 0, top: 1, width: 3, height: 3, rgba: big_smile.rgba.clone() };
        }
        // 在顶层新增一个像素层。
        let extra = solid(2, 2, [100, 50, 200, 255]);
        doc.layers.push(PsdLayer {
            name: "新贴纸".to_owned(),
            kind: PsdLayerKind::Image { left: 2, top: 2, width: 2, height: 2, rgba: extra.rgba.clone() },
            opacity: 200,
            visible: true,
            blend: *b"scrn",
            layer_id: None,
            ..Default::default()
        });
        fsx::write(&psd_path, &psd::write(&doc).unwrap()).unwrap();

        let edited_bytes = import_psd(&orig_bytes, &psd_path).unwrap();
        let edited_psb = Psb::parse(&edited_bytes).unwrap();
        let edited_pimg = Pimg::parse(&edited_psb).unwrap();
        assert_eq!(edited_pimg.layers.len(), 4);
        assert_eq!((edited_pimg.layers[0].name.as_str(), edited_pimg.layers[0].blend, edited_pimg.layers[0].opacity), ("新贴纸", 17, 200));
        let smile_idx = edited_pimg.layers.iter().position(|l| l.id == 1).unwrap();
        assert_eq!((edited_pimg.layers[smile_idx].width, edited_pimg.layers[smile_idx].height), (3, 3));
        assert_eq!(images::decode(edited_pimg.bytes(&edited_psb, smile_idx).unwrap()).unwrap(), big_smile);
    }

    #[test]
    fn psd_placeholder_and_same_image_round_trip() {
        let t = TempDir::new("pimg_psd_ph");
        let mk_layer = |id: i64, name: &str, left: i64, top: i64, w: i64, h: i64| {
            Value::Dict(vec![
                ("layer_id".to_owned(), Value::int(id)),
                ("layer_type".to_owned(), Value::int(0)),
                ("name".to_owned(), Value::str(name)),
                ("left".to_owned(), Value::int(left)),
                ("top".to_owned(), Value::int(top)),
                ("width".to_owned(), Value::int(w)),
                ("height".to_owned(), Value::int(h)),
                ("opacity".to_owned(), Value::int(255)),
                ("visible".to_owned(), Value::int(1)),
                ("type".to_owned(), Value::int(13)),
            ])
        };
        let layers = vec![mk_layer(-1, "text_rect", 1, 2, 3, 2), mk_layer(1, "base", 0, 0, 4, 4)];
        let mut p = Psb::new(
            3,
            Value::Dict(vec![
                ("width".to_owned(), Value::int(4)),
                ("height".to_owned(), Value::int(4)),
                ("layers".to_owned(), Value::List(layers)),
                ("1.tlg".to_owned(), Value::Res(0)),
            ]),
        );
        p.resources = vec![tlg::encode5(&solid(4, 4, [10, 20, 30, 255]), 4).unwrap()];
        let orig_bytes = p.build().unwrap();
        let orig_psb = Psb::parse(&orig_bytes).unwrap();
        let psd_path = t.0.join("ui.psd");
        export_psd(&orig_psb, &psd_path).unwrap();

        // 导出的 PSD 中占位层应保留半透明定位框与 `#lyid#-1` 标记。
        let mut doc = psd::read(&fsx::read(&psd_path).unwrap()).unwrap();
        let ph = doc.layers.iter_mut().find(|l| l.name == "text_rect#lyid#-1").expect("placeholder exported with #lyid#-1");
        let PsdLayerKind::Image { left, top, width, height, rgba } = &mut ph.kind else { panic!("expected image rect") };
        assert_eq!((*left, *top, *width, *height), (1, 2, 3, 2));
        assert_eq!(rgba[3], PLACEHOLDER_SHADE_ALPHA);
        // 在 Photoshop 里移动占位框并新增两个完全相同的图像层，测试占位层无资源写回与 `same_image` 自动去重。
        *left = 2;
        *top = 1;
        let dup = solid(2, 2, [99, 88, 77, 255]);
        doc.layers.push(PsdLayer {
            name: "dup_a".to_owned(),
            kind: PsdLayerKind::Image { left: 0, top: 0, width: 2, height: 2, rgba: dup.rgba.clone() },
            opacity: 255,
            visible: true,
            blend: *b"norm",
            layer_id: None,
            ..Default::default()
        });
        doc.layers.push(PsdLayer {
            name: "dup_b".to_owned(),
            kind: PsdLayerKind::Image { left: 2, top: 2, width: 2, height: 2, rgba: dup.rgba },
            opacity: 255,
            visible: true,
            blend: *b"norm",
            layer_id: None,
            ..Default::default()
        });
        fsx::write(&psd_path, &psd::write(&doc).unwrap()).unwrap();

        let back = import_psd(&orig_bytes, &psd_path).unwrap();
        let back_psb = Psb::parse(&back).unwrap();
        let back_pimg = Pimg::parse(&back_psb).unwrap();
        let ph_back = back_pimg.layers.iter().find(|l| l.name == "text_rect").expect("placeholder restored");
        assert!(ph_back.placeholder() && ph_back.id == -1 && (ph_back.left, ph_back.top, ph_back.width, ph_back.height) == (2, 1, 3, 2));
        let dup_a = back_pimg.layers.iter().find(|l| l.name == "dup_a").unwrap();
        let dup_b = back_pimg.layers.iter().find(|l| l.name == "dup_b").unwrap();
        // 反序写入：dup_b 先出现成为 owner，dup_a 自动复用 dup_b 的 same_image，不产生重复 TLG 资源！
        assert_eq!(dup_a.same_image, Some(dup_b.id));
        assert_eq!(back_psb.resources.len(), 2);
    }

    #[test]
    fn save_layers_patch_contract_applies_selectively() {
        let orig_bytes = make_sample_pimg();
        let replacement = solid(3, 1, [77, 88, 99, 255]);
        let png_hex: String = images::to_png(&replacement).unwrap().iter().map(|b| format!("{b:02x}")).collect();
        let patch = format!(
            "[[layer]]\nindex = 1\nvisible = false\nopacity = 128\nleft = 5\ntop = 6\npng_hex = \"{png_hex}\"\n\n[[layer]]\nindex = 2\nvisible = true\n"
        );
        let out_bytes = apply_layers_patch(&orig_bytes, patch.as_bytes()).unwrap();
        let psb = Psb::parse(&out_bytes).unwrap();
        let p = Pimg::parse(&psb).unwrap();
        assert_eq!(
            (p.layers[1].visible, p.layers[1].opacity, p.layers[1].left, p.layers[1].top, p.layers[1].width, p.layers[1].height),
            (false, 128, 5, 6, 3, 1)
        );
        assert_eq!(images::decode(p.bytes(&psb, 1).unwrap()).unwrap(), replacement);
        // 图层 2 只改了 visible，其余字段保持原值。
        assert_eq!((p.layers[2].visible, p.layers[2].opacity, p.layers[2].left), (true, 255, 1));
    }

    #[test]
    fn dpak_cutout_and_merged_diff_round_trip() {
        let t = TempDir::new("dpak_io");
        // 构造一个带 base + diff 的 .dpak 和 .dref。
        let base_img = solid(4, 4, [10, 20, 30, 255]);
        let diff_cut = solid(2, 2, [200, 10, 10, 255]);
        let mut dpak = Psb::new(2, Value::Dict(vec![("base.png".to_owned(), Value::Res(0)), ("diff1.png".to_owned(), Value::Res(1))]));
        dpak.resources = vec![images::to_png(&base_img).unwrap(), images::png_with_offset(&diff_cut, Some((1, 2))).unwrap()];
        let dpak_bytes = dpak.build().unwrap();
        let dref_bytes = "\u{FEFF}psb://ev.dpak/base.png\r\npsb://ev.dpak/diff1.png\r\n".as_bytes();
        crate::xp3::tests::create(
            &[("evimage/ev.dpak", &dpak_bytes, false), ("evimage/ev01.dref", dref_bytes, false)],
            &crate::keys::Scheme::Plain,
            &t.0.join("data.xp3"),
        );
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let (a, i) = g.find("evimage/ev.dpak").unwrap();

        // 1) 切片模式导出 + 修改尺寸与 oFFs + 新增资源 + 删除 base 测试
        let cut_dir = g.work.join("cutout");
        export_dpak_dir(&g, a, i, &cut_dir, false).unwrap();
        let mut man: DiffManifest = toml::from_str(&fsx::read_text(&cut_dir.join(DIFF_TOML)).unwrap()).unwrap();
        assert_eq!(man.mode, "cutout");
        assert_eq!((man.items[1].offset_x, man.items[1].offset_y), (Some(1), Some(2)));
        let resized = solid(3, 2, [50, 60, 70, 255]);
        fsx::write(&cut_dir.join(&man.items[1].png), &images::to_png(&resized).unwrap()).unwrap();
        man.items[1].offset_x = Some(0);
        man.items[1].offset_y = Some(1);
        let added = solid(1, 1, [9, 8, 7, 255]);
        fsx::write(&cut_dir.join("extra.png"), &images::to_png(&added).unwrap()).unwrap();
        man.items.push(DiffEntry { key: "extra.png".into(), png: "extra.png".into(), offset_x: Some(3), offset_y: Some(3), dref: None, base_ref: None });
        fsx::write(&cut_dir.join(DIFF_TOML), toml::to_string_pretty(&man).unwrap().as_bytes()).unwrap();
        let new_dpak = import_dpak_dir(&g, &dpak_bytes, &cut_dir).unwrap();
        let psb = Psb::parse(&new_dpak).unwrap();
        let r1 = psb.resource(psb.get("diff1.png").unwrap()).unwrap();
        assert_eq!(images::decode(r1).unwrap(), resized);
        assert_eq!(images::png_offset(r1).unwrap(), Some((0, 1)));
        let r2 = psb.resource(psb.get("extra.png").unwrap()).unwrap();
        assert_eq!(images::decode(r2).unwrap(), added);
        assert_eq!(images::png_offset(r2).unwrap(), Some((3, 3)));

        // 2) 全画布合并模式（diff_merged）导出 + 编辑单点 → 自动裁剪最小包围盒并写精确 oFFs。
        let merged_dir = g.work.join("merged");
        export_dpak_dir(&g, a, i, &merged_dir, true).unwrap();
        let man_m: DiffManifest = toml::from_str(&fsx::read_text(&merged_dir.join(DIFF_TOML)).unwrap()).unwrap();
        assert_eq!(man_m.mode, "merged");
        let mut full = images::decode(&fsx::read(&merged_dir.join(&man_m.items[1].png)).unwrap()).unwrap();
        assert_eq!((full.width, full.height), (4, 4));
        // 重置成底图并在 (2, 1) 与 (3, 2) 写新像素 → 最小包围盒应为 2×2，偏移 (2, 1)！
        full.rgba.clone_from(&base_img.rgba);
        let p1 = (4 + 2) * 4;
        let p2 = (2 * 4 + 3) * 4;
        full.rgba[p1..p1 + 4].copy_from_slice(&[11, 22, 33, 255]);
        full.rgba[p2..p2 + 4].copy_from_slice(&[44, 55, 66, 255]);
        fsx::write(&merged_dir.join(&man_m.items[1].png), &images::to_png(&full).unwrap()).unwrap();
        let merged_back = import_dpak_dir(&g, &dpak_bytes, &merged_dir).unwrap();
        let psb_m = Psb::parse(&merged_back).unwrap();
        let cropped_raw = psb_m.resource(psb_m.get("diff1.png").unwrap()).unwrap();
        let cropped_img = images::decode(cropped_raw).unwrap();
        assert_eq!((cropped_img.width, cropped_img.height), (2, 2));
        assert_eq!(images::png_offset(cropped_raw).unwrap(), Some((2, 1)));
        assert_eq!(&cropped_img.rgba[..4], &[11, 22, 33, 255]);
        assert_eq!(&cropped_img.rgba[12..16], &[44, 55, 66, 255]);
    }

    #[test]
    fn psd_official_psdconv_ignore_rules_arbitrary_color() {
        let t = TempDir::new("pimg_psdconv_ignore");
        let orig_bytes = make_sample_pimg();
        let psd_path = t.0.join("ui_ignore.psd");

        // 在 PSD 中放一张实际底图 + 三种官方 psdconv 忽略定位层：
        // 1) `#base`（亮绿色、不透明度 255、带透明边缘，应自动取紧凑包围盒）
        // 2) `RECT`（大小写无关、亮红色、不透明度 80）
        // 3) `#guides` 层组下的普通命名子层 `slot_a`（亮蓝色、不透明度 200）
        let mut padded_rgba = vec![0u8; 6 * 6 * 4];
        for y in 1..4 {
            for x in 2..5 {
                let p = (y * 6 + x) * 4;
                padded_rgba[p..p + 4].copy_from_slice(&[0, 255, 40, 255]);
            }
        }
        let doc = PsdDoc {
            width: 8,
            height: 8,
            layers: vec![
                PsdLayer {
                    name: "底图".into(),
                    kind: PsdLayerKind::Image { left: 0, top: 0, width: 4, height: 4, rgba: solid(4, 4, [0, 0, 255, 255]).rgba },
                    layer_id: Some(3),
                    ..Default::default()
                },
                PsdLayer {
                    name: "#base".into(),
                    kind: PsdLayerKind::Image { left: 1, top: 0, width: 6, height: 6, rgba: padded_rgba },
                    opacity: 255,
                    layer_id: Some(50),
                    ..Default::default()
                },
                PsdLayer {
                    name: "RECT".into(),
                    kind: PsdLayerKind::Image { left: 2, top: 3, width: 3, height: 2, rgba: solid(3, 2, [255, 20, 10, 80]).rgba },
                    opacity: 190,
                    layer_id: Some(51),
                    ..Default::default()
                },
                PsdLayer { name: "</Layer group>".into(), kind: PsdLayerKind::GroupDivider, ..Default::default() },
                PsdLayer {
                    name: "slot_a".into(),
                    kind: PsdLayerKind::Image { left: 4, top: 5, width: 2, height: 2, rgba: solid(2, 2, [10, 80, 255, 200]).rgba },
                    layer_id: Some(52),
                    ..Default::default()
                },
                PsdLayer { name: "#guides".into(), kind: PsdLayerKind::GroupOpen, layer_id: Some(60), ..Default::default() },
            ],
            ..Default::default()
        };
        fsx::write(&psd_path, &psd::write(&doc).unwrap()).unwrap();

        let rebuilt = import_psd(&orig_bytes, &psd_path).unwrap();
        let psb = Psb::parse(&rebuilt).unwrap();
        let pimg = Pimg::parse(&psb).unwrap();
        // 仅底图生成 1 份资源；3 个忽略定位层均不产生 .tlg 资源！
        assert_eq!(psb.resources.len(), 1);

        let base_ph = pimg.layers.iter().find(|l| l.name == "#base").unwrap();
        assert!(base_ph.placeholder() && base_ph.id == -1 && base_ph.resource.is_none());
        assert_eq!((base_ph.left, base_ph.top, base_ph.width, base_ph.height), (3, 1, 3, 3));

        let rect_ph = pimg.layers.iter().find(|l| l.name == "RECT").unwrap();
        assert!(rect_ph.placeholder() && rect_ph.id == -1 && rect_ph.resource.is_none());
        assert_eq!((rect_ph.left, rect_ph.top, rect_ph.width, rect_ph.height), (2, 3, 3, 2));

        let slot_ph = pimg.layers.iter().find(|l| l.name == "slot_a").unwrap();
        assert!(slot_ph.placeholder() && slot_ph.id == -1 && slot_ph.resource.is_none());
        assert_eq!((slot_ph.group, slot_ph.left, slot_ph.top, slot_ph.width, slot_ph.height), (Some(60), 4, 5, 2, 2));
    }

    #[test]
    fn psd_psdpimg_double_hash_solid_split_and_errors() {
        let t = TempDir::new("pimg_double_hash");
        // 原 PIMG 含父组 20（"menu"）下的两个既有占位层 btn_ok、btn_cancel 以及 1 张底图。
        let mk_ph = |name: &str, grp: Option<i64>, left: i64, top: i64, w: i64, h: i64| {
            let mut d = vec![
                ("layer_id".to_owned(), Value::int(-1)),
                ("layer_type".to_owned(), Value::int(0)),
                ("name".to_owned(), Value::str(name)),
                ("left".to_owned(), Value::int(left)),
                ("top".to_owned(), Value::int(top)),
                ("width".to_owned(), Value::int(w)),
                ("height".to_owned(), Value::int(h)),
                ("opacity".to_owned(), Value::int(255)),
                ("visible".to_owned(), Value::int(1)),
                ("type".to_owned(), Value::int(13)),
            ];
            if let Some(g) = grp {
                d.push(("group_layer_id".to_owned(), Value::int(g)));
            }
            Value::Dict(d)
        };
        let mk_grp = |id: i64, name: &str| {
            Value::Dict(vec![
                ("layer_id".to_owned(), Value::int(id)),
                ("layer_type".to_owned(), Value::int(2)),
                ("name".to_owned(), Value::str(name)),
                ("opacity".to_owned(), Value::int(255)),
                ("visible".to_owned(), Value::int(1)),
                ("type".to_owned(), Value::int(13)),
            ])
        };
        let mut p = Psb::new(
            2,
            Value::Dict(vec![
                ("width".to_owned(), Value::int(16)),
                ("height".to_owned(), Value::int(16)),
                (
                    "layers".to_owned(),
                    Value::List(vec![
                        mk_grp(20, "menu"),
                        mk_ph("btn_ok", Some(20), 1, 1, 3, 2),
                        mk_ph("btn_cancel", Some(20), 8, 1, 4, 2),
                        Value::Dict(vec![
                            ("layer_id".to_owned(), Value::int(1)),
                            ("layer_type".to_owned(), Value::int(0)),
                            ("name".to_owned(), Value::str("bg")),
                            ("left".to_owned(), Value::int(0)),
                            ("top".to_owned(), Value::int(0)),
                            ("width".to_owned(), Value::int(4)),
                            ("height".to_owned(), Value::int(4)),
                            ("opacity".to_owned(), Value::int(255)),
                            ("visible".to_owned(), Value::int(1)),
                            ("type".to_owned(), Value::int(13)),
                        ]),
                    ]),
                ),
                ("1.tlg".to_owned(), Value::Res(0)),
            ]),
        );
        p.resources = vec![tlg::encode5(&solid(4, 4, [30, 30, 30, 255]), 4).unwrap()];
        let orig_bytes = p.build().unwrap();

        // 构造纯色合并定位层 RGBA：两块不连通矩形 (1,2,3,2) 与 (9,2,4,3)，纯青色 RGB(0,220,255)。
        let mut merged_rgba = vec![0u8; 16 * 16 * 4];
        let mut paint_rect = |rx: usize, ry: usize, rw: usize, rh: usize, col: [u8; 4]| {
            for y in ry..ry + rh {
                for x in rx..rx + rw {
                    let at = (y * 16 + x) * 4;
                    merged_rgba[at..at + 4].copy_from_slice(&col);
                }
            }
        };
        paint_rect(1, 2, 3, 2, [0, 220, 255, 180]);
        paint_rect(9, 2, 4, 3, [0, 220, 255, 255]);

        // 另放一个无原匹配的新增合并层 `##frame`（两块纯紫色矩形）。
        let mut frame_rgba = vec![0u8; 16 * 16 * 4];
        for (rx, ry, rw, rh) in [(0, 10, 3, 2), (10, 10, 3, 3)] {
            for y in ry..ry + rh {
                for x in rx..rx + rw {
                    let at = (y * 16 + x) * 4;
                    frame_rgba[at..at + 4].copy_from_slice(&[200, 0, 200, 200]);
                }
            }
        }

        let psd_path = t.0.join("merged.psd");
        let doc = PsdDoc {
            width: 16,
            height: 16,
            layers: vec![
                PsdLayer {
                    name: "bg".into(),
                    kind: PsdLayerKind::Image { left: 0, top: 0, width: 4, height: 4, rgba: solid(4, 4, [30, 30, 30, 255]).rgba },
                    layer_id: Some(1),
                    ..Default::default()
                },
                PsdLayer {
                    name: "##frame".into(),
                    kind: PsdLayerKind::Image { left: 0, top: 0, width: 16, height: 16, rgba: frame_rgba },
                    ..Default::default()
                },
                PsdLayer { name: "</Layer group>".into(), kind: PsdLayerKind::GroupDivider, ..Default::default() },
                PsdLayer {
                    name: "##btn".into(),
                    kind: PsdLayerKind::Image { left: 0, top: 0, width: 16, height: 16, rgba: merged_rgba.clone() },
                    ..Default::default()
                },
                PsdLayer { name: "menu".into(), kind: PsdLayerKind::GroupOpen, layer_id: Some(20), ..Default::default() },
            ],
            ..Default::default()
        };
        fsx::write(&psd_path, &psd::write(&doc).unwrap()).unwrap();

        let back = import_psd(&orig_bytes, &psd_path).unwrap();
        let psb = Psb::parse(&back).unwrap();
        let pimg = Pimg::parse(&psb).unwrap();
        // 仅 bg 产生 1 个资源，所有 ## 拆分矩形都是无资源占位层！
        assert_eq!(psb.resources.len(), 1);
        let ok_l = pimg.layers.iter().find(|l| l.name == "btn_ok").unwrap();
        let cancel_l = pimg.layers.iter().find(|l| l.name == "btn_cancel").unwrap();
        assert!(ok_l.placeholder() && ok_l.id == -1 && (ok_l.left, ok_l.top, ok_l.width, ok_l.height) == (1, 2, 3, 2));
        assert!(cancel_l.placeholder() && cancel_l.id == -1 && (cancel_l.left, cancel_l.top, cancel_l.width, cancel_l.height) == (9, 2, 4, 3));
        let f0 = pimg.layers.iter().find(|l| l.name == "frame_0").unwrap();
        let f1 = pimg.layers.iter().find(|l| l.name == "frame_1").unwrap();
        assert!(f0.placeholder() && f0.id == -1 && (f0.left, f0.top, f0.width, f0.height) == (0, 10, 3, 2));
        assert!(f1.placeholder() && f1.id == -1 && (f1.left, f1.top, f1.width, f1.height) == (10, 10, 3, 3));

        // 错误用例 1：非纯色（出现两种 RGB 颜色）必须明确报错。
        let mut non_solid = merged_rgba;
        non_solid[(2 * 16 + 1) * 4..][..4].copy_from_slice(&[255, 0, 0, 255]);
        let bad_color_path = t.0.join("bad_color.psd");
        let bad_doc = PsdDoc {
            width: 16,
            height: 16,
            layers: vec![PsdLayer {
                name: "##btn".into(),
                kind: PsdLayerKind::Image { left: 0, top: 0, width: 16, height: 16, rgba: non_solid },
                ..Default::default()
            }],
            ..Default::default()
        };
        fsx::write(&bad_color_path, &psd::write(&bad_doc).unwrap()).unwrap();
        assert!(import_psd(&orig_bytes, &bad_color_path).is_err());

        // 错误用例 2：全透明必须明确报错。
        let empty_path = t.0.join("empty_merged.psd");
        let empty_doc = PsdDoc {
            width: 16,
            height: 16,
            layers: vec![PsdLayer {
                name: "##btn".into(),
                kind: PsdLayerKind::Image { left: 0, top: 0, width: 4, height: 4, rgba: vec![0u8; 64] },
                ..Default::default()
            }],
            ..Default::default()
        };
        fsx::write(&empty_path, &psd::write(&empty_doc).unwrap()).unwrap();
        assert!(import_psd(&orig_bytes, &empty_path).is_err());
    }

    #[test]
    fn rebuild_preserves_unused_resources_and_skipped_layers() {
        let t = TempDir::new("pimg_lossless_keep");
        let unused_payload = tlg::encode5(&solid(2, 2, [12, 34, 56, 255]), 4).unwrap();
        let skipped_val = Value::Dict(vec![
            ("layer_type".to_owned(), Value::int(1)),
            ("name".to_owned(), Value::str("adj_curve")),
            ("layer_id".to_owned(), Value::int(77)),
            ("extra_flag".to_owned(), Value::int(42)),
        ]);
        let base_val = Value::Dict(vec![
            ("layer_type".to_owned(), Value::int(0)),
            ("name".to_owned(), Value::str("base")),
            ("layer_id".to_owned(), Value::int(1)),
            ("left".to_owned(), Value::int(0)),
            ("top".to_owned(), Value::int(0)),
            ("width".to_owned(), Value::int(4)),
            ("height".to_owned(), Value::int(4)),
            ("opacity".to_owned(), Value::int(255)),
            ("visible".to_owned(), Value::int(1)),
            ("type".to_owned(), Value::int(13)),
        ]);
        let mut p = Psb::new(
            2,
            Value::Dict(vec![
                ("width".to_owned(), Value::int(4)),
                ("height".to_owned(), Value::int(4)),
                ("custom_root".to_owned(), Value::str("keep_me")),
                ("layers".to_owned(), Value::List(vec![base_val, skipped_val])),
                ("1.tlg".to_owned(), Value::Res(0)),
                ("99.tlg".to_owned(), Value::Res(1)),
            ]),
        );
        p.resources = vec![tlg::encode5(&solid(4, 4, [90, 80, 70, 255]), 4).unwrap(), unused_payload.clone()];
        let orig_bytes = p.build().unwrap();
        let orig_psb = Psb::parse(&orig_bytes).unwrap();
        let orig_pimg = Pimg::parse(&orig_psb).unwrap();
        assert_eq!(orig_pimg.unused, vec!["99.tlg"]);
        assert_eq!(orig_pimg.skipped, vec![(1, "adj_curve".to_owned())]);

        // 1) layers.toml 往返保留 unused 资源与 skipped 图层
        let dir = t.0.join("dir_keep");
        export_layers_dir(&orig_psb, &dir).unwrap();
        let back_dir = import_layers_dir(&orig_bytes, &dir).unwrap();
        let psb_dir = Psb::parse(&back_dir).unwrap();
        let pimg_dir = Pimg::parse(&psb_dir).unwrap();
        assert_eq!(pimg_dir.unused, vec!["99.tlg"]);
        assert_eq!(pimg_dir.skipped, vec![(1, "adj_curve".to_owned())]);
        assert_eq!(psb_dir.resource(psb_dir.get("99.tlg").unwrap()).unwrap(), unused_payload.as_slice());

        // 2) PSD 往返同样保留 unused 资源与 skipped 图层
        let psd_path = t.0.join("keep.psd");
        export_psd(&orig_psb, &psd_path).unwrap();
        let back_psd = import_psd(&orig_bytes, &psd_path).unwrap();
        let psb_psd = Psb::parse(&back_psd).unwrap();
        let pimg_psd = Pimg::parse(&psb_psd).unwrap();
        assert_eq!(pimg_psd.unused, vec!["99.tlg"]);
        assert_eq!(pimg_psd.skipped, vec![(1, "adj_curve".to_owned())]);
        assert_eq!(psb_psd.resource(psb_psd.get("99.tlg").unwrap()).unwrap(), unused_payload.as_slice());
        assert_eq!(psb_psd.get("custom_root").and_then(Value::as_str), Some("keep_me"));
    }
}
