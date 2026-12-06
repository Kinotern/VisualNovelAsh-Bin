//! PIMG（.pimg）：PSB 里的图层图。根字典有画布的 `width`、`height`，图层列表 `layers`（从上到下）和各层的图片资源
//! `<图层编号>.tlg`。`same_image` 是和另一层用同一张图；没有图的是组或者占位的层。
//!
//! 读法、画法照游戏的 `psdlayer.tjs`（`PSDInfo.loadPIMG`、`loadDATA`、`initLayers`，`PSDLayer.redrawRect`）：
//! `layer_type` 0 是画的层、2 是组，别的种类引擎不收；图是 `psb://<文件>/<same_image 或 layer_id>.tlg`，编号小于 0 的没有图；
//! 组按 `group_layer_id` 找（只在组里找）；从下往上画，最下面一张原样拷贝（`copyRect`），其余按混合模式和不透明度叠（`operateRect`）；
//! 层的大小是图的大小（`loadImages` 把层设成图的大小）。混合照引擎的图层类型（TVPLayerType）。
//!
//! 字段：根上引擎只读 `width`、`height`、`layers` 和 `<编号>.tlg` 的图片资源（[`ROOT_KEYS`]），图层的字段见 [`LAYER_KEYS`]。
//! 引擎 `loadPIMG` 把整个图层字典拷过去（`Scripts.clone`），这里不认识的字段也不丢：原样收进 [`Layer::extra`]、[`Pimg::extra`]，
//! 预览里写成“未解析的字段”，不猜含义。PSD 的文字层导出成 PIMG 时只留下位置和大小（[`Layer::placeholder`]），
//! 文件里没有文字内容、字体、字号、颜色，运行时的文字由界面脚本（`@text`、`@number` 等）画。

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result, bail, ensure};

use crate::psb::{Psb, Value};

/// 图片解码器：文件内容 → 宽、高、RGBA。
pub type Decoder<'a> = &'a dyn Fn(&[u8]) -> Result<(u32, u32, Vec<u8>)>;

/// 图层字典里引擎读的字段（`psdlayer.tjs`）：`PSDInfo.infonames` 的 14 个（`layer_type`、`name`、`left`、`top`、`width`、
/// `height`、`type`、`opacity`、`visible`、`layer_id`、`group_layer_id`、`base`、`images`、`diff_id`），`loadPIMG` 的 `same_image`，
/// `loadDATA` 的 `layerFilename`（图层表里写了图名的）。`base`、`images`、`diff_id` 是图层表的差分列（`setDiff` 按 `diff_id` 换最下面一层）。
pub const LAYER_KEYS: [&str; 16] = [
    "layer_type",
    "name",
    "left",
    "top",
    "width",
    "height",
    "type",
    "opacity",
    "visible",
    "layer_id",
    "group_layer_id",
    "base",
    "images",
    "diff_id",
    "same_image",
    "layerFilename",
];

/// 图层表的差分列（`PSDInfo.infonames` 后三个）：这里不画差分，原样显示。
pub const DIFF_KEYS: [&str; 3] = ["base", "images", "diff_id"];

/// PIMG 根字典里引擎读的键（`loadPIMG`：`.width`、`.height`、`.layers`）；另外是图片资源 `<编号>.tlg`（[`is_image_key`]）。
pub const ROOT_KEYS: [&str; 3] = ["width", "height", "layers"];

/// 根上图片资源的键：`<编号>.tlg`（引擎拼的 `psb://<文件>/<编号>.tlg`）。
pub fn is_image_key(k: &str) -> bool {
    k.strip_suffix(".tlg").is_some_and(|n| !n.is_empty() && n.parse::<i64>().is_ok())
}

/// 画布最大的像素数（防坏数据）。
const MAX_PIXELS: u64 = 1 << 28;

/// 一个图层。
#[derive(Debug, Clone, PartialEq)]
pub struct Layer {
    pub id: i64,
    pub name: String,
    pub left: i64,
    pub top: i64,
    pub width: i64,
    pub height: i64,
    pub opacity: u8,
    pub visible: bool,
    /// `layer_type`：0 是画的层，2 是组。
    pub kind: i64,
    /// `type`：混合模式（TVPLayerType）。
    pub blend: i64,
    /// 所在的组的图层编号。
    pub group: Option<i64>,
    /// 用哪个编号的图：自己的，或者 `same_image` 指的。
    pub image: i64,
    /// 图片资源的名字（PIMG 是根字典的键，图层表是图片文件名）；编号小于 0 的没有。
    pub resource: Option<String>,
    /// 写了的 `same_image`（和这个编号的层共用一张图）。
    pub same_image: Option<i64>,
    /// 图层表的差分列（[`DIFF_KEYS`]）写了的，原样。
    pub diff: Vec<(String, Value)>,
    /// 引擎不读的字段（不在 [`LAYER_KEYS`] 里的），按文件里的次序原样。
    pub extra: Vec<(String, Value)>,
}

/// 数：整数，或者写成整数的字串（`.txt` 图层表的格子都是字串，引擎用 `int` 转）。别的报错。
fn number(v: &Value, key: &str) -> Result<i64> {
    let bad = || trf!("图层的 {key} 不是整数：{}", "layer {key} is not an integer: {}", v.to_text());
    match v {
        Value::Int(n, _) => Ok(*n),
        Value::Bool(b) => Ok(i64::from(*b)),
        Value::Str(s) => s.trim().parse().with_context(bad),
        _ => match v.as_f64() {
            Some(f) if f.fract() == 0.0 && f.abs() < 9.0e15 => Ok(f as i64),
            _ => bail!("{}", bad()),
        },
    }
}

/// 写了的数（没写、写空的给 None）。
fn int(v: &Value, key: &str) -> Result<Option<i64>> {
    match v.get(key) {
        None => Ok(None),
        Some(x) if x.is_nil() || x.as_str() == Some("") => Ok(None),
        Some(x) => number(x, key).map(Some),
    }
}

/// 必须写了的数。
fn need(v: &Value, key: &str) -> Result<i64> {
    int(v, key)?.with_context(|| trf!("图层缺 {key}", "layer has no {key}"))
}

impl Layer {
    /// 一个图层的字典（还没有图）。画的层要有位置、大小、混合、不透明度、显示状态；组要有编号、显示状态。
    fn read(l: &Value) -> Result<Self> {
        let kind = need(l, "layer_type")?;
        let name = l.get("name").and_then(Value::as_str).context(tr!("图层没有名字", "layer has no name"))?.to_owned();
        let at = |e: anyhow::Error| e.context(trf!("图层 {name}", "layer {name}"));
        let paints = kind == 0;
        let num = |k: &str| if paints { need(l, k) } else { Ok(int(l, k)?.unwrap_or_default()) };
        let id = need(l, "layer_id").map_err(at)?;
        let opacity = if paints { need(l, "opacity").map_err(at)? } else { int(l, "opacity").map_err(at)?.unwrap_or(255) };
        let opacity = u8::try_from(opacity).map_err(|_| at(anyhow::anyhow!("opacity {opacity}")))?;
        Ok(Self {
            id,
            left: num("left").map_err(at)?,
            top: num("top").map_err(at)?,
            width: num("width").map_err(at)?,
            height: num("height").map_err(at)?,
            opacity,
            visible: need(l, "visible").map_err(at)? != 0,
            kind,
            blend: if paints { need(l, "type").map_err(at)? } else { int(l, "type").map_err(at)?.unwrap_or(13) },
            group: int(l, "group_layer_id").map_err(at)?,
            image: int(l, "same_image").map_err(at)?.unwrap_or(id),
            same_image: int(l, "same_image").map_err(at)?,
            resource: None,
            diff: DIFF_KEYS.iter().filter_map(|k| l.get(k).filter(|v| !v.is_nil()).map(|v| ((*k).to_owned(), v.clone()))).collect(),
            extra: l.dict().unwrap_or_default().iter().filter(|(k, _)| !LAYER_KEYS.contains(&k.as_str())).cloned().collect(),
            name,
        })
    }

    pub fn is_group(&self) -> bool {
        self.kind == 2
    }

    /// 是有图、要画的层。
    pub fn paints(&self) -> bool {
        self.kind == 0 && self.resource.is_some()
    }

    /// 画的层（`layer_type` 0）却没有像素：图层编号小于 0，PIMG 里没有 `<编号>.tlg`、图层表里没有图的文件名。
    /// 文件里只有它的位置和大小；合成时不画。
    pub fn placeholder(&self) -> bool {
        self.kind == 0 && self.resource.is_none()
    }
}

/// 图层树的一个节点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Node {
    /// 图层列表里的下标。
    pub layer: usize,
    pub children: Vec<Self>,
}

/// 一张图层图。
#[derive(Debug, Clone, PartialEq)]
pub struct Pimg {
    pub width: u32,
    pub height: u32,
    /// 从上到下。
    pub layers: Vec<Layer>,
    /// 根上引擎不读的键（不在 [`ROOT_KEYS`] 里、也不是图片资源的），原样。图层表没有。
    pub extra: Vec<(String, Value)>,
    /// 根上没有哪一层用到的图片资源的键（引擎不会去读它们）。图层表没有。
    pub unused: Vec<String>,
    /// 被 `loadPIMG` 跳过的非 `0` / `2` 种类图层记录 `(layer_type, name)`（引擎不收，但保留供面板完整披露）。
    pub skipped: Vec<(i64, String)>,
}

/// 是不是 PIMG（根字典有画布大小和图层列表）。
pub fn is_pimg(psb: &Psb) -> bool {
    let key = |k| psb.get(k).is_some();
    key("width") && key("height") && matches!(psb.get("layers"), Some(Value::List(_)))
}

/// 引擎收的图层：0 画的层、2 组（`switch(layer_type)` 只有这两支，别的行不进图层表）。
fn taken(v: &Value) -> Result<bool> {
    Ok(matches!(need(v, "layer_type")?, 0 | 2))
}

fn canvas(width: Option<i64>, height: Option<i64>, what: &str) -> Result<(u32, u32)> {
    let bad = || trf!("{what}的画布大小不对", "bad {what} canvas size");
    let (w, h) = (width.with_context(bad)?, height.with_context(bad)?);
    let (w, h) = (u32::try_from(w).ok().with_context(bad)?, u32::try_from(h).ok().with_context(bad)?);
    ensure!(w > 0 && h > 0 && u64::from(w) * u64::from(h) <= MAX_PIXELS, "{}", bad());
    Ok((w, h))
}

impl Pimg {
    pub fn parse(psb: &Psb) -> Result<Self> {
        ensure!(is_pimg(psb), "{}", tr!("不是 PIMG", "not a PIMG"));
        let (width, height) = canvas(int(&psb.root, "width")?, int(&psb.root, "height")?, "PIMG ")?;
        let mut layers = Vec::new();
        let mut skipped = Vec::new();
        for l in psb.get("layers").and_then(Value::list).unwrap_or_default() {
            ensure!(l.dict().is_some(), "{}", tr!("PIMG 的图层不是字典", "PIMG layer is not a dictionary"));
            if !taken(l)? {
                let kind = need(l, "layer_type")?;
                let name = l.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                skipped.push((kind, name));
                continue;
            }
            let mut out = Layer::read(l)?;
            if out.kind == 0 && out.image >= 0 {
                // 引擎拼的名字是 `<编号>.tlg`。
                let key = format!("{}.tlg", out.image);
                ensure!(
                    psb.get(&key).and_then(|v| psb.resource(v)).is_some(),
                    "{}",
                    trf!("PIMG 的图层 {} 要的图 {key} 不在文件里", "PIMG layer {} needs image {key}, which is not in the file", out.name)
                );
                out.resource = Some(key);
            }
            layers.push(out);
        }
        let used: HashSet<&str> = layers.iter().filter_map(|l| l.resource.as_deref()).collect();
        let root = psb.root.dict().unwrap_or_default();
        let extra = root.iter().filter(|(k, _)| !ROOT_KEYS.contains(&k.as_str()) && !is_image_key(k)).cloned().collect();
        let unused = root.iter().map(|(k, _)| k).filter(|k| is_image_key(k) && !used.contains(k.as_str())).cloned().collect();
        let p = Self { width, height, layers, extra, unused, skipped };
        p.check()?;
        Ok(p)
    }

    /// 图层表（`loadDATA`）：一行一个图层，没有 `layer_type` 的一行是画布大小（最后一行为准）；图是单独的文件，
    /// 名字是行里写的 `layerFilename`，或者 `layer_id` 是正整数的 `<表名>_<编号>`、别的写法的就是 `layer_id` 本身。
    /// 一行 `layer_type` 都没有的不是图层表，给 None。
    pub fn from_table(rows: &[Value], name: &str) -> Result<Option<Self>> {
        if !rows.iter().any(|r| r.get("layer_type").is_some_and(|v| !v.is_nil() && v.as_str() != Some(""))) {
            return Ok(None);
        }
        let mut page = None;
        let mut layers = Vec::new();
        let mut skipped = Vec::new();
        for r in rows {
            if int(r, "layer_type")?.is_none() {
                page = Some((int(r, "width")?, int(r, "height")?));
                continue;
            }
            if !taken(r)? {
                let kind = need(r, "layer_type")?;
                let name = r.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                skipped.push((kind, name));
                continue;
            }
            let mut l = Layer::read(r)?;
            if l.kind == 0 {
                l.resource = match r.get("layerFilename").and_then(Value::as_str) {
                    Some(f) => Some(f.to_owned()),
                    None if l.id < 0 => None,
                    None => {
                        // `getLayerImageName`：正整数（`^[1-9][0-9]*$`）的拼上表名，0 就是文件名 `0`。
                        Some(if l.id > 0 { format!("{name}_{}", l.id) } else { l.id.to_string() })
                    }
                };
            }
            layers.push(l);
        }
        let (w, h) = page.with_context(|| trf!("图层表 {name} 没有画布大小的一行", "layer table {name} has no canvas row"))?;
        let (width, height) = canvas(w, h, tr!("图层表", "layer table "))?;
        let p = Self { width, height, layers, extra: Vec::new(), unused: Vec::new(), skipped };
        p.check()?;
        Ok(Some(p))
    }

    /// 组都找得到、不绕圈。
    fn check(&self) -> Result<()> {
        let groups: HashMap<i64, usize> = self.layers.iter().enumerate().filter(|(_, l)| l.is_group()).map(|(n, l)| (l.id, n)).collect();
        for (i, l) in self.layers.iter().enumerate() {
            if let Some(g) = l.group {
                ensure!(groups.contains_key(&g), "{}", trf!("图层 {} 的组 {g} 不存在", "the group {g} of layer {} does not exist", l.name));
            }
            let (mut at, mut n) = (self.parent(i), 0);
            while let Some(p) = at {
                n += 1;
                ensure!(p != i && n <= self.layers.len(), "{}", trf!("图层 {} 的组绕成了圈", "the groups of layer {} form a loop", l.name));
                at = self.parent(p);
            }
        }
        Ok(())
    }

    /// 图层树（同级从上到下）。
    pub fn tree(&self) -> Vec<Node> {
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); self.layers.len()];
        let mut top = Vec::new();
        for i in 0..self.layers.len() {
            match self.parent(i).and_then(|p| kids.get_mut(p)) {
                Some(k) => k.push(i),
                None => top.push(i),
            }
        }
        fn build(i: usize, kids: &[Vec<usize>]) -> Node {
            let list = kids.get(i).map(Vec::as_slice).unwrap_or_default();
            Node { layer: i, children: list.iter().map(|&k| build(k, kids)).collect() }
        }
        top.into_iter().map(|i| build(i, &kids)).collect()
    }

    /// 所在的组（下标）。
    pub fn parent(&self, i: usize) -> Option<usize> {
        let g = self.layers.get(i)?.group?;
        self.layers.iter().position(|l| l.is_group() && l.id == g)
    }

    /// 文件里写的显示状态：自己和各级组都可见的。
    pub fn shown(&self) -> Vec<bool> {
        self.shown_with(&self.layers.iter().map(|l| l.visible).collect::<Vec<_>>())
    }

    /// 各层自己可不可见（按下标）换成 `own` 之后，自己和各级组都可见的（`isShowLayer`）。
    pub fn shown_with(&self, own: &[bool]) -> Vec<bool> {
        (0..self.layers.len())
            .map(|i| {
                let (mut at, mut n) = (Some(i), 0);
                while let Some(x) = at {
                    n += 1;
                    if n > self.layers.len() || own.get(x) != Some(&true) {
                        return false;
                    }
                    at = self.parent(x);
                }
                true
            })
            .collect()
    }

    /// 一层的图片文件。
    pub fn bytes<'a>(&self, psb: &'a Psb, layer: usize) -> Option<&'a [u8]> {
        let name = self.layers.get(layer)?.resource.as_deref()?;
        psb.resource(psb.get(name)?)
    }

    /// 解码一层；没有图的给 None。
    pub fn decode(&self, psb: &Psb, layer: usize, decoder: Decoder<'_>) -> Result<Option<(u32, u32, Vec<u8>)>> {
        let Some(b) = self.bytes(psb, layer) else { return Ok(None) };
        let name = self.layers.get(layer).map(|l| l.name.clone()).unwrap_or_default();
        let (w, h, rgba) = decoder(b).with_context(|| trf!("PIMG 的图层 {name}", "PIMG layer {name}"))?;
        let size = u64::from(w) * u64::from(h) * 4;
        ensure!(rgba.len() as u64 == size, "{}", trf!("PIMG 的图层 {name} 像素数不对", "PIMG layer {name} has a wrong pixel count"));
        Ok(Some((w, h, rgba)))
    }

    /// 要画的层（从下往上的下标）：显示着的、有图的层。没有像素的层（[`Layer::placeholder`]）不画，也不算错：
    /// 文件里只有它的位置和大小（PSD 导出时没有栅格化的文字、形状、空层，界面布局拿它当区域用）。
    pub fn painted(&self, shown: &[bool]) -> Vec<usize> {
        self.layers.iter().enumerate().rev().filter(|(i, l)| l.paints() && shown.get(*i) == Some(&true)).map(|(i, _)| i).collect()
    }

    /// 合成：`shown` 是各层画不画（按下标，已经算上组）。得到整张画布的 RGBA。
    pub fn compose(&self, psb: &Psb, shown: &[bool], decoder: Decoder<'_>) -> Result<Vec<u8>> {
        let mut out = vec![0u8; self.width as usize * self.height as usize * 4];
        for (n, i) in self.painted(shown).into_iter().enumerate() {
            let l = &self.layers[i];
            let (w, h, rgba) = self.decode(psb, i, decoder)?.with_context(|| l.name.clone())?;
            // 最底层不透明度 < 255 时不能走全不透明直拷快路径（逆向 `psdlayer.tjs` redrawRect 仅在全不透明时用 copyRect），需按混合模式画到透明画布。
            let mode = if n == 0 && l.opacity == 255 { None } else { Some(Blend::new(l.blend).with_context(|| l.name.clone())?) };
            draw(&mut out, (self.width, self.height), (&rgba, w, h), (l.left, l.top), mode, l.opacity)?;
        }
        Ok(out)
    }
}

/// 把一张图画到画布上：`mode` 为空的原样拷贝（最下面一张），否则按混合模式和不透明度叠；超出画布的不画。
pub(crate) fn draw(
    out: &mut [u8], canvas: (u32, u32), (rgba, w, h): (&[u8], u32, u32), (left, top): (i64, i64), mode: Option<Blend>, opacity: u8,
) -> Result<()> {
    let (cw, ch) = (i64::from(canvas.0), i64::from(canvas.1));
    let (x0, x1) = (left.clamp(0, cw), left.saturating_add(i64::from(w)).clamp(0, cw));
    let (y0, y1) = (top.clamp(0, ch), top.saturating_add(i64::from(h)).clamp(0, ch));
    if x0 >= x1 {
        return Ok(());
    }
    let count = usize::try_from(x1 - x0)? * 4;
    for y in y0..y1 {
        let from = usize::try_from((y - top) * i64::from(w) + x0 - left)? * 4;
        let to = usize::try_from(y * cw + x0)? * 4;
        let (Some(d), Some(s)) = (out.get_mut(to..to + count), rgba.get(from..from + count)) else {
            bail!("{}", tr!("图的像素不够", "picture data too short"))
        };
        match mode {
            None => d.copy_from_slice(s),
            Some(m) => d.as_chunks_mut::<4>().0.iter_mut().zip(s.as_chunks::<4>().0).for_each(|(d, s)| m.apply(d, *s, opacity)),
        }
    }
    Ok(())
}

/// 混合模式的名字（TVPLayerType）；不认识的、不画东西的（0 ltBinder、6 ltEffect、7 ltFilter）给 None，合成时报错。
pub fn blend_name(mode: i64) -> Option<&'static str> {
    Some(match mode {
        1 => "opaque",
        2 => "alpha",
        3 => "additive",
        4 => "subtractive",
        5 => "multiplicative",
        8 => "dodge",
        9 => "darken",
        10 => "lighten",
        11 => "screen",
        12 => "add_alpha",
        13 => "ps_normal",
        14 => "ps_additive",
        15 => "ps_subtractive",
        16 => "ps_multiplicative",
        17 => "ps_screen",
        18 => "ps_overlay",
        19 => "ps_hard_light",
        20 => "ps_soft_light",
        21 => "ps_color_dodge",
        22 => "ps_color_dodge5",
        23 => "ps_color_burn",
        24 => "ps_lighten",
        25 => "ps_darken",
        26 => "ps_difference",
        27 => "ps_difference5",
        28 => "ps_exclusion",
        _ => return None,
    })
}

/// 混合模式在 Photoshop 里的叫法（图层面板显示）。吉里吉里的 `ps_*` 模式就是照 PSD 的模式做的；`alpha`、`add_alpha`（预乘）
/// 是普通的透明叠加，PSD 叫“正常”；`opaque` 不看透明度整块盖上。不认识的模式给 None（合成到它时报错）。
pub fn blend_title(mode: i64) -> Option<&'static str> {
    Some(match mode {
        1 => tr!("正常（不透明）", "Normal (opaque)"),
        2 | 12 | 13 => tr!("正常", "Normal"),
        3 | 14 => tr!("线性减淡（添加）", "Linear Dodge (Add)"),
        4 | 15 => tr!("减去", "Subtract"),
        5 | 16 => tr!("正片叠底", "Multiply"),
        8 | 21 => tr!("颜色减淡", "Color Dodge"),
        22 => tr!("颜色减淡（Photoshop 5）", "Color Dodge (Photoshop 5)"),
        9 | 25 => tr!("变暗", "Darken"),
        10 | 24 => tr!("变亮", "Lighten"),
        11 | 17 => tr!("滤色", "Screen"),
        18 => tr!("叠加", "Overlay"),
        19 => tr!("强光", "Hard Light"),
        20 => tr!("柔光", "Soft Light"),
        23 => tr!("颜色加深", "Color Burn"),
        26 => tr!("差值", "Difference"),
        27 => tr!("差值（Photoshop 5）", "Difference (Photoshop 5)"),
        28 => tr!("排除", "Exclusion"),
        _ => return None,
    })
}

/// 一种混合。各通道的公式照吉里吉里的图层类型说明（Photoshop 5 的覆盖、差值和柔光按它的写法）。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Blend(u8);

impl Blend {
    pub(crate) fn new(mode: i64) -> Result<Self> {
        let known = u8::try_from(mode).ok().filter(|_| blend_name(mode).is_some());
        known.map(Self).with_context(|| trf!("不支持的图层混合模式 {mode}", "unsupported layer blend mode {mode}"))
    }

    /// 把一个直通 alpha 的像素画到底上。
    pub(crate) fn apply(self, dest: &mut [u8; 4], src: [u8; 4], opacity: u8) {
        // 不看透明度的几种：图本来就是黑底、白底的。
        let alpha = if matches!(self.0, 1 | 3..=5 | 8..=11) { 255 } else { u32::from(src[3]) };
        let sa = (alpha * u32::from(opacity) + 127) / 255;
        // sa == 0 快路径：预乘加色（mode 12 ltAddAlpha）在 src[3] == 0 但 RGB > 0 且 opacity > 0 时仍会加亮底图，不能跳过。
        if opacity == 0 || (sa == 0 && self.0 != 12) {
            return;
        }
        let da = u32::from(dest[3]);
        let total = sa * 255 + da * (255 - sa);
        if total == 0 {
            return;
        }
        if matches!(self.0, 1 | 2 | 13) {
            for (d, s) in dest.iter_mut().zip(src).take(3) {
                let color = u32::from(s) * sa * 255 + u32::from(*d) * da * (255 - sa);
                *d = ((color + total / 2) / total) as u8;
            }
        } else {
            let unit = |v: u32| f64::from(v) / 255.0;
            let (a, b) = (unit(sa), unit(da));
            let out = f64::from(total) / (255.0 * 255.0);
            for (dc, sc) in dest.iter_mut().zip(src).take(3) {
                let (d, s) = (unit(u32::from(*dc)), unit(u32::from(sc)));
                let color = if self.0 == 12 {
                    // 颜色已经乘过 alpha。
                    d * b * (1.0 - a) + s * unit(u32::from(opacity))
                } else {
                    b * self.channel(d, s, a) + (1.0 - b) * a * s
                };
                *dc = (color / out * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
        dest[3] = ((total + 127) / 255) as u8;
    }

    /// 一个通道的混合结果（已经按 alpha 和底色插值）。
    fn channel(self, d: f64, s: f64, a: f64) -> f64 {
        let dodge = |d: f64, s: f64| if s >= 1.0 { 1.0 } else { (d / (1.0 - s)).min(1.0) };
        let overlay = |d: f64, s: f64| if d < 0.5 { 2.0 * d * s } else { 1.0 - 2.0 * (1.0 - d) * (1.0 - s) };
        let mixed = match self.0 {
            // Photoshop 5 的两种：不透明度乘在颜色上，不再插值。
            22 => return dodge(d, s * a),
            27 => return (d - s * a).abs(),
            3 | 14 => (d + s).min(1.0),
            4 | 15 => (d + s - 1.0).max(0.0),
            5 | 16 => d * s,
            8 | 21 => dodge(d, s),
            9 | 25 => d.min(s),
            10 | 24 => d.max(s),
            11 | 17 => 1.0 - (1.0 - d) * (1.0 - s),
            18 => overlay(d, s),
            19 => overlay(s, d),
            20 => d.powf(if s >= 0.5 { 0.5 / s } else { (1.0 - s) * 2.0 }),
            23 if s == 0.0 => 0.0,
            23 => (1.0 - (1.0 - d) / s).max(0.0),
            26 => (d - s).abs(),
            28 => d + s - 2.0 * d * s,
            _ => s,
        };
        d * (1.0 - a) + mixed * a
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(id: i64, group: Option<i64>, kind: i64, more: &[(&str, Value)]) -> Value {
        let mut d: Vec<(String, Value)> = [("layer_id", id), ("layer_type", kind), ("left", 0), ("top", 0), ("width", 2), ("height", 1), ("opacity", 255)]
            .iter()
            .map(|(k, v)| ((*k).to_owned(), Value::int(*v)))
            .collect();
        d.push(("type".into(), Value::int(13)));
        d.push(("visible".into(), Value::int(1)));
        d.push(("name".into(), Value::str(format!("L{id}"))));
        d.extend(group.map(|g| ("group_layer_id".to_owned(), Value::int(g))));
        for (k, v) in more {
            d.retain(|(x, _)| x != k);
            d.push(((*k).to_owned(), v.clone()));
        }
        Value::Dict(d)
    }

    fn png(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut e = png::Encoder::new(&mut out, w, h);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        e.write_header().unwrap().write_image_data(rgba).unwrap();
        out
    }

    fn decoder(b: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
        let i = image::load_from_memory(b)?.to_rgba8();
        Ok((i.width(), i.height(), i.into_raw()))
    }

    fn sample(layers: Vec<Value>, images: Vec<(&str, Vec<u8>)>) -> Psb {
        let mut root = vec![("width".to_owned(), Value::int(2)), ("height".to_owned(), Value::int(1)), ("layers".to_owned(), Value::List(layers))];
        for (i, (name, _)) in images.iter().enumerate() {
            root.push(((*name).to_owned(), Value::Res(i as u32)));
        }
        let mut p = Psb::new(2, Value::Dict(root));
        p.resources = images.into_iter().map(|x| x.1).collect();
        Psb::parse(&p.build().unwrap()).unwrap()
    }

    #[test]
    fn layers_and_compose() {
        let red = png(2, 1, &[255, 0, 0, 255, 255, 0, 0, 255]);
        let half = png(1, 1, &[0, 0, 255, 128]);
        let list = |last: Value| {
            vec![
                layer(9, None, 2, &[("visible", Value::int(0)), ("name", Value::str("组"))]),
                layer(3, Some(9), 0, &[("same_image", Value::int(1))]),
                layer(2, None, 0, &[("left", Value::int(1)), ("width", Value::int(1))]),
                layer(1, None, 0, &[]),
                last,
                // 引擎不收的种类。
                layer(8, None, 5, &[]),
            ]
        };
        let psb = sample(list(layer(-5, None, 0, &[("visible", Value::int(0))])), vec![("1.tlg", red.clone()), ("2.tlg", half.clone())]);
        let p = Pimg::parse(&psb).unwrap();
        assert_eq!((p.width, p.height, p.layers.len()), (2, 1, 5));
        assert_eq!(p.shown(), [false, false, true, true, false]);
        let tree = p.tree();
        assert_eq!(tree.iter().map(|n| n.layer).collect::<Vec<_>>(), [0, 2, 3, 4]);
        assert_eq!(tree[0].children, [Node { layer: 1, children: vec![] }]);
        assert!(p.layers[1].paints() && !p.layers[4].paints() && p.layers[0].is_group());
        assert_eq!(p.compose(&psb, &p.shown(), &decoder).unwrap(), [255, 0, 0, 255, 127, 0, 128, 255]);
        // 最下面一张原样拷贝。
        assert_eq!(p.compose(&psb, &[false, false, true], &decoder).unwrap(), [0, 0, 0, 0, 0, 0, 255, 128]);
        assert_eq!(p.decode(&psb, 2, &decoder).unwrap().unwrap().0, 1);
        assert!(p.decode(&psb, 0, &decoder).unwrap().is_none());
        assert!(p.compose(&psb, &p.shown(), &|_| Ok((9, 9, vec![]))).is_err());
        // 显示着却没有图的层（占位层）不画、不报错；不认识的混合模式报错。
        assert!(p.layers[4].placeholder());
        assert_eq!(
            p.compose(&psb, &[false, false, false, true, true], &decoder).unwrap(),
            p.compose(&psb, &[false, false, false, true, false], &decoder).unwrap()
        );
        let odd =
            sample(vec![layer(4, None, 0, &[("type", Value::int(6)), ("same_image", Value::int(1))]), layer(1, None, 0, &[])], vec![("1.tlg", red.clone())]);
        let q = Pimg::parse(&odd).unwrap();
        assert!(q.compose(&odd, &[false, true], &decoder).is_ok() && q.compose(&odd, &[true, true], &decoder).is_err());
        // 找不到的组、图、缺字段。
        for bad in [
            layer(4, Some(77), 0, &[("visible", Value::int(0))]),
            layer(4, None, 0, &[("same_image", Value::int(7))]),
            layer(4, None, 0, &[("opacity", Value::Null)]),
            layer(4, None, 0, &[("opacity", Value::int(300))]),
            layer(4, None, 0, &[("left", Value::str("x"))]),
        ] {
            assert!(Pimg::parse(&sample(list(bad), vec![("1.tlg", red.clone()), ("2.tlg", half.clone())])).is_err());
        }
    }

    /// 引擎不读的字段原样留着；没有图层引用的图像资源列出来；same_image、图层表的差分列记下。
    #[test]
    fn unparsed_fields_are_kept() {
        let red = png(2, 1, &[255; 8]);
        let odd = [("font", Value::str("ＭＳ ゴシック")), ("same_image", Value::int(1)), ("diff_id", Value::int(3))];
        let mut psb = sample(vec![layer(2, None, 0, &odd), layer(1, None, 0, &[])], vec![("1.tlg", red.clone()), ("7.tlg", red)]);
        if let Value::Dict(d) = &mut psb.root {
            d.push(("comment".into(), Value::str("x")));
        }
        let p = Pimg::parse(&psb).unwrap();
        assert_eq!(p.layers[0].extra, [("font".to_owned(), Value::str("ＭＳ ゴシック"))]);
        assert_eq!((p.layers[0].same_image, p.layers[1].same_image), (Some(1), None));
        assert_eq!(p.layers[0].diff, [("diff_id".to_owned(), Value::int(3))]);
        assert!(p.layers[1].extra.is_empty() && p.layers[1].diff.is_empty());
        assert_eq!(p.extra, [("comment".to_owned(), Value::str("x"))]);
        assert_eq!(p.unused, ["7.tlg"]);
        assert!(is_image_key("12.tlg") && is_image_key("-1.tlg") && !is_image_key(".tlg") && !is_image_key("a.tlg") && !is_image_key("1.png"));
        // 引擎读的字段都在表里，不当成未解析的。
        assert!(["layer_type", "same_image", "group_layer_id", "layerFilename", "diff_id"].iter().all(|k| LAYER_KEYS.contains(k)));
    }

    #[test]
    fn odd_layers() {
        // 画布外的层、字串写的数。
        let red = png(2, 1, &[255; 8]);
        let far = [("left", Value::int(i64::MAX)), ("top", Value::int(i64::MIN)), ("width", Value::str("-1"))];
        let psb = sample(vec![layer(1, None, 2, &[]), layer(3, Some(1), 0, &far)], vec![("3.tlg", red.clone())]);
        let p = Pimg::parse(&psb).unwrap();
        assert_eq!((p.shown(), p.layers[1].width), (vec![true; 2], -1));
        p.compose(&psb, &[true; 2], &decoder).unwrap();
        // 组绕圈。
        let looped = sample(vec![layer(1, Some(2), 2, &[]), layer(2, Some(1), 2, &[])], vec![]);
        assert!(Pimg::parse(&looped).is_err());
        assert!(Pimg::parse(&Psb::new(2, Value::Null)).is_err());
        let mut bad = sample(vec![Value::Null], vec![]);
        assert!(Pimg::parse(&bad).is_err());
        bad.root = Value::Dict(vec![("width".into(), Value::int(0)), ("height".into(), Value::int(1)), ("layers".into(), Value::List(vec![]))]);
        assert!(Pimg::parse(&bad).is_err());
    }

    #[test]
    fn blends() {
        let mix = |mode, d: u8, s: u8, a: u8| {
            let mut dest = [d, d, d, 255];
            Blend::new(mode).unwrap().apply(&mut dest, [s, s, s, a], 255);
            dest[0]
        };
        assert_eq!([mix(13, 10, 200, 255), mix(16, 128, 128, 255), mix(14, 200, 100, 255), mix(17, 128, 128, 255)], [200, 64, 255, 192]);
        assert_eq!([mix(26, 50, 200, 255), mix(24, 50, 200, 255), mix(25, 50, 200, 255), mix(15, 200, 100, 255)], [150, 200, 50, 45]);
        // 不看透明度的；不认识的、不画东西的报错。
        assert_eq!([mix(1, 0, 90, 0), mix(2, 7, 90, 0), mix(5, 255, 90, 0)], [90, 7, 90]);
        // ltAddAlpha（mode 12）在 src[3] == 0 但 RGB > 0 且 opacity > 0 时仍应叠亮底图（不可被 sa == 0 快路径跳过）。
        let mut glow = [100, 100, 100, 255];
        Blend::new(12).unwrap().apply(&mut glow, [50, 0, 0, 0], 255);
        assert_eq!(glow, [150, 100, 100, 255]);
        // opacity == 0 时任何模式都不改底图。
        let mut same = [100, 100, 100, 255];
        Blend::new(12).unwrap().apply(&mut same, [50, 50, 50, 255], 0);
        assert_eq!(same, [100, 100, 100, 255]);
        // 最底层不透明度 < 255 时不能走全不透明直拷快路径，alpha 应乘上 opacity（画布 2×1，首像素即该层）。
        let solid = png(1, 1, &[200, 100, 50, 255]);
        let semi = sample(vec![layer(1, None, 0, &[("opacity", Value::int(128)), ("type", Value::int(13))])], vec![("1.tlg", solid)]);
        let sp = Pimg::parse(&semi).unwrap();
        assert_eq!(&sp.compose(&semi, &[true], &decoder).unwrap()[..4], &[200, 100, 50, 128]);
        assert!([0, 6, 7, 29, 99, -1].iter().all(|m| Blend::new(*m).is_err()));
        for mode in (0..40).filter(|m| blend_name(*m).is_some()) {
            for d in [0, 1, 128, 255] {
                for s in [0, 1, 128, 255] {
                    mix(mode, d, s, 77);
                }
            }
        }
    }
}
