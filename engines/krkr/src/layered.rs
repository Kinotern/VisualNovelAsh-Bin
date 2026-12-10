//! 分层图的预览、导出：PIMG 和图层表（见 [`crate::sheet`]）给成 [`vnab_core::browse::Layered`]。
//!
//! 各层显不显示照游戏的 `isShowLayer`（[`Pimg::shown_with`]：自己和各级层组都可见才画），合成照 [`crate::pimg`]
//! （从下往上，最下面一张原样拷贝，其余按混合模式和不透明度叠）。前端只传各层自己的显示状态，规则都在这里。

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::browse::{Frame, LayerInfo, LayerSource, Layered};
use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection};

use crate::compose::{self, Cache};
use crate::game::Game;
use crate::images::{self, Image};
use crate::pimg::{self, Pimg};
use crate::psb::Psb;
use crate::sheet::{self, Sheet};

fn frame(i: Image) -> Frame {
    Frame { width: i.width, height: i.height, channels: 4, pixels: i.rgba, delay_ms: 0 }
}

/// 界面布局里一次只显示一层的层组的名字：游戏脚本里的 `@prof`（KAGEX 界面的人物介绍控件，如
/// `@prof page=profile_sub name=prof … namebase="ch%s:41:42:43" … radio`）按 `name=` 绑定界面图里同名的层组，
/// 运行时按选中的人物只显示组里的一层（`profile_text.pimg` 的 `prof` 组是每个人物一层介绍文字）。
/// 缓存在 `Game` 实例上，重建后自动刷新。
pub fn exclusive_names(game: &Game) -> Result<Arc<HashSet<String>>> {
    game.exclusive_names()
}

/// 第 `i` 层是不是一次只显示一层的层组（[`exclusive_names`]：最上一级、名字是 `@prof` 绑定的）。
pub fn exclusive(game: &Game, p: &Pimg, i: usize) -> Result<bool> {
    let Some(l) = p.layers.get(i) else { return Ok(false) };
    Ok(l.is_group() && p.parent(i).is_none() && exclusive_names(game)?.contains(&l.name))
}

/// 各层自己的默认显示状态：文件里写的；一次只显示一层的层组（[`exclusive`]）里只留显示着的最下面一层
/// （列表里最后的一个，游戏运行时按选中的人物换成别的层）。
pub fn default_own(game: &Game, p: &Pimg) -> Result<Vec<bool>> {
    let mut own: Vec<bool> = p.layers.iter().map(|l| l.visible).collect();
    for g in 0..p.layers.len() {
        if !exclusive(game, p, g)? {
            continue;
        }
        let kids: Vec<usize> = (0..p.layers.len()).filter(|&k| p.parent(k) == Some(g) && own[k]).collect();
        for &k in kids.iter().rev().skip(1) {
            own[k] = false;
        }
    }
    Ok(own)
}

/// 没有像素的层是什么（图层面板的悬停说明）：按图层记录的字段（`layer_type`、图层编号），不按名字。
pub fn layer_note(l: &pimg::Layer) -> Option<String> {
    if l.placeholder() {
        return Some(trf!(
            "占位图层：图层编号 {}，文件里没有这一层的像素，只有位置 {},{} 和大小 {}×{}（PSD 导出时没有栅格化的文字、形状或空图层；界面布局用它的范围定文字、按钮等的位置，由游戏运行时绘制）。合成时不画",
            "Placeholder layer: layer id {}; the file has no pixels for it, only the position {},{} and the size {}×{} (a text, shape or empty layer the PSD export did not rasterise; UI layouts use its box to place text, buttons and the like drawn by the game at run time). Not drawn when composing",
            l.image,
            l.left,
            l.top,
            l.width,
            l.height
        ));
    }
    (!l.is_group() && l.kind != 0).then(|| {
        trf!("图层种类 layer_type = {}（不是画的层，也不是层组），合成时不画", "layer_type = {} (neither a drawn layer nor a group); not drawn", l.kind)
    })
}

fn layer_props_with_size(l: &pimg::Layer, decoded: Option<(i64, i64)>) -> Vec<(String, String)> {
    let kind_val = if l.is_group() {
        tr!("2（层组）", "2 (group)").to_owned()
    } else if l.placeholder() {
        tr!("0（占位 / 定位层，无像素）", "0 (placeholder / sizing layer, no pixels)").to_owned()
    } else if l.kind == 0 {
        tr!("0（图像层）", "0 (image layer)").to_owned()
    } else {
        l.kind.to_string()
    };
    let blend_val = match (pimg::blend_title(l.blend), pimg::blend_name(l.blend)) {
        (Some(title), Some(raw)) => trf!("{title}（{raw}，type = {}）", "{title} ({raw}, type = {})", l.blend),
        (Some(title), None) => trf!("{title}（type = {}）", "{title} (type = {})", l.blend),
        (None, Some(raw)) => trf!("{raw}（type = {}）", "{raw} (type = {})", l.blend),
        (None, None) => trf!("未知（type = {}）", "unknown (type = {})", l.blend),
    };
    let mut out = vec![
        (tr!("图层编号（layer_id）", "Layer ID (layer_id)").to_owned(), l.id.to_string()),
        (tr!("图层类型（layer_type）", "Layer type (layer_type)").to_owned(), kind_val),
        (tr!("混合模式（type）", "Blend mode (type)").to_owned(), blend_val),
    ];
    if let Some(g) = l.group {
        out.push((tr!("所在层组编号（group_layer_id）", "Group ID (group_layer_id)").to_owned(), g.to_string()));
    }
    if let Some(res) = &l.resource {
        out.push((tr!("图像资源", "Image resource").to_owned(), res.clone()));
    }
    if let Some(s) = l.same_image {
        out.push((tr!("共用图像（same_image）", "Shared image (same_image)").to_owned(), trf!("图层编号 {s} 的图像", "the image of layer ID {s}")));
    }
    if let Some((dw, dh)) = decoded
        && (dw, dh) != (l.width, l.height)
        && (l.width > 0 || l.height > 0)
    {
        out.push((tr!("PSB 声明尺寸", "PSB declared size").to_owned(), format!("{} × {}", l.width, l.height)));
    }
    for (k, v) in &l.diff {
        out.push((trf!("差分列 {k}", "Difference column {k}"), v.to_text()));
    }
    for (k, v) in &l.extra {
        out.push((tr!("未解析的字段", "Unparsed field").to_owned(), format!("{k} = {}", v.to_text())));
    }
    out
}

/// PIMG 根上的属性（预览的属性区）：引擎不读的键（原样写成“未解析的字段：键 = 值”）、没有哪一层用到的图像资源、被跳过的非绘制图层。
pub fn root_notes(p: &Pimg) -> Vec<String> {
    let mut out: Vec<String> =
        p.extra.iter().map(|(k, v)| vnab_core::browse::prop(tr!("未解析的字段", "Unparsed field"), format!("{k} = {}", v.to_text()))).collect();
    if !p.unused.is_empty() {
        out.push(vnab_core::browse::prop_hint(
            tr!("未被图层引用的图像资源", "Image resources no layer uses"),
            p.unused.join(tr!("、", ", ")),
            tr!(
                "引擎按图层的 same_image 或 layer_id 拼 psb://<文件>/<编号>.tlg 取图，这些资源没有图层引用，引擎不读",
                "the engine fetches psb://<file>/<id>.tlg by each layer's same_image or layer_id; no layer refers to these, so the engine never reads them"
            ),
        ));
    }
    if !p.skipped.is_empty() {
        let summary: Vec<String> = p.skipped.iter().map(|(k, n)| format!("{n} (layer_type = {k})")).collect();
        out.push(vnab_core::browse::prop_hint(
            tr!("非绘制图层（已跳过）", "Non-drawn layers (skipped)"),
            summary.join(tr!("、", ", ")),
            tr!(
                "psdlayer.tjs 只收取 layer_type 为 0（图像）和 2（层组）的条目，这些条目的原始数据可在「结构 / 文本」页签查看",
                "psdlayer.tjs only loads layer_type 0 (image) and 2 (group); inspect raw records in the Structure / Text tabs"
            ),
        ));
    }
    out
}

/// 判断 PIMG / 图层表中的第 `index` 层是否为占位 / 定位层（含负编号、无图资源及官方 `psdconv` 的 `#` / `rect` / `##` 约定）。
#[must_use]
pub fn is_placeholder(p: &Pimg, index: usize) -> bool {
    let Some(l) = p.layers.get(index) else { return false };
    if l.is_group() {
        return false;
    }
    if l.id < 0 || l.resource.is_none() || l.name.eq_ignore_ascii_case("rect") || l.name.starts_with('#') {
        return true;
    }
    let mut cur = p.parent(index);
    let mut guard = 0usize;
    while let Some(g) = cur {
        guard += 1;
        if guard > p.layers.len() {
            break;
        }
        if p.layers.get(g).is_some_and(|parent| parent.name.starts_with('#')) {
            return true;
        }
        cur = p.parent(g);
    }
    false
}

/// 拼出第 `index` 层的层组路径（`组/名`）。
fn layer_path(p: &Pimg, index: usize) -> String {
    let mut names = vec![p.layers.get(index).map(|l| l.name.as_str()).unwrap_or_default()];
    let mut at = p.parent(index);
    while let Some(parent) = at.filter(|_| names.len() <= p.layers.len()) {
        names.push(p.layers[parent].name.as_str());
        at = p.parent(parent);
    }
    names.reverse();
    names.join("/")
}

/// 为 PIMG / 图层表构建结构化检视报告：
/// - 为全部占位 / 定位图层输出 [`CanvasGuide`]（[`GuideKind::Placeholder`]）；
/// - 汇报画布尺寸、图层计数、根部附加字段、未被图层引用的资源、跳过的非 0/2 图层，以及图层附加/差分字段。
#[must_use]
pub fn inspect_pimg(p: &Pimg) -> InspectReport {
    let mut rep = InspectReport::default();

    let groups = p.layers.iter().filter(|l| l.is_group()).count();
    let placeholders = (0..p.layers.len()).filter(|&i| is_placeholder(p, i)).count();
    let painted = p.layers.iter().filter(|l| l.paints()).count();
    let shared = p.layers.iter().filter(|l| l.same_image.is_some()).count();

    let mut hdr = MetaSection::new("pimg_header", tr!("分层图概要", "Layered Image Summary"));
    hdr.push(tr!("画布", "Canvas"), format!("{} × {}", p.width, p.height));
    hdr.push_detail(
        tr!("图层", "Layers"),
        p.layers.len().to_string(),
        trf!("图像 {painted}，层组 {groups}，占位 / 定位 {placeholders}", "image {painted}, group {groups}, placeholder {placeholders}"),
    );
    if shared > 0 {
        hdr.push(tr!("共用图像（same_image）", "Shared image (same_image)"), shared.to_string());
    }
    rep.push_section(hdr);

    let mut ph_sec = MetaSection::new("placeholders", tr!("定位 / 占位图层", "Placeholder / Sizing Layers"));
    for (i, l) in p.layers.iter().enumerate() {
        if !is_placeholder(p, i) {
            continue;
        }
        let path = layer_path(p, i);
        rep.guides.push(CanvasGuide { label: path.clone(), left: l.left, top: l.top, width: l.width, height: l.height, kind: GuideKind::Placeholder });
        ph_sec.push_detail(
            path,
            format!("({}, {}) {}×{}", l.left, l.top, l.width, l.height),
            format!("layer_id={}, layer_type={}, visible={}", l.id, l.kind, l.visible),
        );
    }
    rep.push_section(ph_sec);

    if !p.extra.is_empty() {
        let mut ex = MetaSection::new("engine", tr!("根部附加字段", "Root Extra Fields"));
        for (k, v) in &p.extra {
            ex.push(k.clone(), v.to_text());
        }
        rep.push_section(ex);
    }

    if !p.unused.is_empty() {
        let mut un = MetaSection::new("unused", tr!("未被图层引用的图像资源", "Unreferenced Image Resources"));
        for key in &p.unused {
            un.push_warn(key.clone(), tr!("未引用", "Unreferenced"), None);
        }
        rep.warnings.push(trf!("存在 {} 个未被图层引用的图像资源：{}", "{} unreferenced image resource entries: {}", p.unused.len(), p.unused.join(", ")));
        rep.push_section(un);
    }

    if !p.skipped.is_empty() {
        let mut sk = MetaSection::new("skipped", tr!("非绘制图层（已跳过）", "Skipped Non-Drawn Layers"));
        let mut summary = Vec::with_capacity(p.skipped.len());
        for (kind, name) in &p.skipped {
            let val = format!("layer_type = {kind}");
            sk.push_warn(name.clone(), val.clone(), None);
            summary.push(format!("{name} ({val})"));
        }
        rep.warnings.push(trf!("跳过 {} 个非 0/2 类型图层：{}", "Skipped {} non-0/2 layer entries: {}", p.skipped.len(), summary.join(", ")));
        rep.push_section(sk);
    }

    let mut lex = MetaSection::new("layer_extras", tr!("图层附加与差分字段", "Layer Extra & Diff Fields"));
    for (i, l) in p.layers.iter().enumerate() {
        if l.diff.is_empty() && l.extra.is_empty() {
            continue;
        }
        let path = layer_path(p, i);
        for (k, v) in &l.diff {
            lex.push(format!("{path}.{k}"), v.to_text());
        }
        for (k, v) in &l.extra {
            lex.push(format!("{path}.{k}"), v.to_text());
        }
    }
    rep.push_section(lex);

    rep
}

/// 各层的说明；`size` 给有图的层的图的大小（层的大小是图的大小，`loadImages`）。
fn infos(p: &Pimg, size: impl Fn(usize) -> Result<(u32, u32)>) -> Result<Vec<LayerInfo>> {
    p.layers
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let pixels = l.paints();
            let placeholder = is_placeholder(p, i);
            let (width, height, decoded) = if pixels {
                let (w, h) = size(i).with_context(|| trf!("图层 {}", "layer {}", l.name))?;
                (i64::from(w), i64::from(h), Some((i64::from(w), i64::from(h))))
            } else {
                (l.width, l.height, None)
            };
            Ok(LayerInfo {
                name: l.name.clone(),
                parent: p.parent(i),
                group: l.is_group(),
                left: l.left,
                top: l.top,
                width,
                height,
                opacity: l.opacity,
                visible: l.visible,
                // 不认识的模式照写编号（合成到它时报错，见 `pimg::Blend::new`）。
                blend: pimg::blend_name(l.blend).map_or_else(|| trf!("模式 {}", "mode {}", l.blend), str::to_owned),
                blend_title: pimg::blend_title(l.blend).map_or_else(|| trf!("模式 {}", "mode {}", l.blend), str::to_owned),
                pixels,
                placeholder,
                note: layer_note(l),
                label: None,
                exclusive: false,
                props: layer_props_with_size(l, decoded),
            })
        })
        .collect()
}

/// `own` 要和图层一样多。
fn check_own(p: &Pimg, own: &[bool]) -> Result<()> {
    ensure!(own.len() == p.layers.len(), "{}", trf!("显示状态有 {} 项，图层有 {} 个", "{} visibility flags for {} layers", own.len(), p.layers.len()));
    Ok(())
}

/// 一层：有图的层的下标，别的报错。
fn pixel_layer(p: &Pimg, index: usize) -> Result<&pimg::Layer> {
    let l = p.layers.get(index).with_context(|| trf!("没有第 {index} 个图层", "there is no layer {index}"))?;
    ensure!(l.paints(), "{}", trf!("图层 {} 没有自己的图（层组或占位的层）", "layer {} has no image of its own (a group or a placeholder)", l.name));
    Ok(l)
}

/// 图在同一个 PSB 里的 PIMG（磁盘上的文件、包里的文件也能看）。
pub struct PsbLayers {
    psb: Arc<Psb>,
    pimg: Pimg,
    decoded: Mutex<HashMap<usize, Arc<Image>>>,
}

fn decoder(b: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    images::decode(b).map(|i| (i.width, i.height, i.rgba))
}

impl PsbLayers {
    fn decode_layer(&self, index: usize) -> Result<Arc<Image>> {
        if let Some(img) = self.decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&index) {
            return Ok(img.clone());
        }
        let l = pixel_layer(&self.pimg, index)?;
        let (width, height, rgba) = self.pimg.decode(&self.psb, index, &decoder)?.with_context(|| l.name.clone())?;
        let img = Arc::new(Image { width, height, rgba });
        self.decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(index, img.clone());
        Ok(img)
    }
}

impl LayerSource for PsbLayers {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        check_own(&self.pimg, own)?;
        let shown = self.pimg.shown_with(own);
        let mut out = vec![0u8; self.pimg.width as usize * self.pimg.height as usize * 4];
        for (n, i) in self.pimg.painted(&shown).into_iter().enumerate() {
            let l = &self.pimg.layers[i];
            let img = self.decode_layer(i)?;
            let mode = if n == 0 && l.opacity == 255 { None } else { Some(pimg::Blend::new(l.blend).with_context(|| l.name.clone())?) };
            pimg::draw(&mut out, (self.pimg.width, self.pimg.height), (&img.rgba, img.width, img.height), (l.left, l.top), mode, l.opacity)?;
        }
        Ok(frame(Image { width: self.pimg.width, height: self.pimg.height, rgba: out }))
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        let img = self.decode_layer(index)?;
        Ok(frame((*img).clone()))
    }
}

/// 游戏封包里的 PIMG、图层表：图按 [`Sheet::plan`] 找（图层表的图是单独的成员）。
pub struct SheetLayers {
    game: Arc<Game>,
    sheet: Sheet,
    cache: Cache,
    decoded: Mutex<HashMap<usize, Arc<Image>>>,
}

impl SheetLayers {
    /// 只画第 `index` 层的拼法里的那一部分。
    fn part(&self, index: usize) -> Result<compose::Part> {
        pixel_layer(&self.sheet.pimg, index)?;
        let only: Vec<bool> = (0..self.sheet.pimg.layers.len()).map(|k| k == index).collect();
        let plan = self.sheet.plan(&self.game, &only)?;
        match <[compose::Part; 1]>::try_from(plan.parts) {
            Ok([p]) => Ok(p),
            Err(v) => bail!("{}", trf!("只画一层却拼出 {} 部分", "one layer gave {} parts", v.len())),
        }
    }

    fn decode_layer(&self, index: usize, part: &compose::Part) -> Result<Arc<Image>> {
        if let Some(img) = self.decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(&index) {
            return Ok(img.clone());
        }
        let img = compose::part_image(&self.game, &self.cache, part)?;
        ensure!((img.width, img.height) == part.size, "{}", trf!("{} 的大小变了", "the size of {} changed", part.name));
        let img = Arc::new(img);
        self.decoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(index, img.clone());
        Ok(img)
    }
}

impl LayerSource for SheetLayers {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        check_own(&self.sheet.pimg, own)?;
        let shown = self.sheet.pimg.shown_with(own);
        let painted = self.sheet.pimg.painted(&shown);
        let plan = self.sheet.plan(&self.game, &shown)?;
        if let ([only_idx], [only]) = (painted.as_slice(), plan.parts.as_slice())
            && (only.left, only.top, only.blend) == (0, 0, compose::COPY)
            && only.size == (plan.width, plan.height)
        {
            return Ok(frame((*self.decode_layer(*only_idx, only)?).clone()));
        }
        let mut out = vec![0u8; plan.width as usize * plan.height as usize * 4];
        for (idx, p) in painted.into_iter().zip(&plan.parts) {
            let img = self.decode_layer(idx, p)?;
            let mode = if p.blend == compose::COPY { None } else { Some(pimg::Blend::new(p.blend).with_context(|| p.name.clone())?) };
            pimg::draw(&mut out, (plan.width, plan.height), (&img.rgba, img.width, img.height), (p.left, p.top), mode, p.opacity)?;
        }
        Ok(frame(Image { width: plan.width, height: plan.height, rgba: out }))
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        let part = self.part(index)?;
        let img = self.decode_layer(index, &part)?;
        Ok(frame((*img).clone()))
    }
}

/// 原始 PIMG 图层保持可编辑；仅点击眼睛时按游戏的 `seton` 差分表选层。
struct CgSelectionSource {
    inner: Arc<dyn LayerSource>,
    rule: crate::viewer::CgSetOn,
}

impl LayerSource for CgSelectionSource {
    fn compose(&self, own: &[bool]) -> Result<Frame> {
        self.inner.compose(own)
    }

    fn layer(&self, index: usize) -> Result<Frame> {
        self.inner.layer(index)
    }

    fn select(&self, own: &[bool], index: usize, on: bool) -> Option<Vec<bool>> {
        self.rule.choose(own, index, on)
    }

    fn variants(&self) -> &[vnab_core::browse::LayerVariant] {
        &self.rule.variants
    }
}

/// 一张分层图：画布、各层的说明和来源。
pub struct Layers {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<LayerInfo>,
    /// 图层的结构（取名字的路径、按名字找层用）。
    pub pimg: Pimg,
    pub source: Arc<dyn LayerSource>,
}

impl Layers {
    /// 一个 PSB；不是 PIMG 的给 None。
    pub fn of_psb(psb: Psb) -> Result<Option<Self>> {
        if !pimg::is_pimg(&psb) {
            return Ok(None);
        }
        let pimg = Pimg::parse(&psb)?;
        let size = |i: usize| -> Result<(u32, u32)> {
            let b = pimg.bytes(&psb, i).context(tr!("图不在文件里", "the image is not in the file"))?;
            images::size(b).context(tr!("不是支持的图片格式", "not a known image"))
        };
        let layers = infos(&pimg, size)?;
        let source = Arc::new(PsbLayers { psb: Arc::new(psb), pimg: pimg.clone(), decoded: Mutex::new(HashMap::new()) });
        Ok(Some(Self { width: pimg.width, height: pimg.height, layers, pimg, source }))
    }

    /// 一个已解析好的 PSB，在游戏上下文中套用 `@prof` 互斥层组默认显隐（避免二次解压与二次 `Psb::parse`）。
    pub fn of_psb_in_game(game: &Game, psb: Psb, member: &str) -> Result<Option<Self>> {
        let Some(mut me) = Self::of_psb(psb)? else { return Ok(None) };
        let rule = crate::viewer::cg_seton(game, &me.pimg, member);
        let own = match &rule {
            Some(rule) => rule.initial(&default_own(game, &me.pimg)?),
            None => default_own(game, &me.pimg)?,
        };
        for (i, l) in me.layers.iter_mut().enumerate() {
            l.visible = own[i];
        }
        if let Some(rule) = rule {
            me.source = Arc::new(CgSelectionSource { inner: me.source.clone(), rule });
        }
        let ex = exclusive_names(game)?;
        for l in &mut me.layers {
            if l.group && l.parent.is_none() && ex.contains(&l.name) {
                l.exclusive = true;
            }
        }
        Ok(Some(me))
    }

    /// 已解析好的 [`Sheet`] 构造分层图（避免重复读取与解析 `.txt`/`.pbd` 图层表）。
    pub fn of_sheet(game: &Arc<Game>, sheet: Sheet, cache: Cache) -> Result<Self> {
        let pimg = sheet.pimg.clone();
        let source = SheetLayers { game: game.clone(), sheet, cache, decoded: Mutex::new(HashMap::new()) };
        let mut layers = infos(&pimg, |k| source.part(k).map(|p| p.size))?;
        let own = default_own(game, &pimg)?;
        for (i, l) in layers.iter_mut().enumerate() {
            l.visible = own[i];
            l.exclusive = exclusive(game, &pimg, i)?;
        }
        Ok(Self { width: pimg.width, height: pimg.height, layers, pimg, source: Arc::new(source) })
    }

    /// 游戏封包里的成员（PIMG、图层表）；不是的给 None。
    pub fn of_member(game: &Arc<Game>, a: usize, i: usize) -> Result<Option<Self>> {
        let cache = Cache::default();
        let Some(sheet) = sheet::open(game, &cache, a, i)? else { return Ok(None) };
        let name = game.archive(a)?.entry(i)?.name.clone();
        let mut layers = Self::of_sheet(game, sheet, cache)?;
        if let Some(rule) = crate::viewer::cg_seton(game, &layers.pimg, &name) {
            layers.source = Arc::new(CgSelectionSource { inner: layers.source.clone(), rule });
        }
        if let Some(own) = crate::viewer::default_cg_own(game, &layers.pimg, &name) {
            for (layer, visible) in layers.layers.iter_mut().zip(own) {
                layer.visible = visible;
            }
        }
        Ok(Some(layers))
    }

    /// 预览的内容：按文件里写的显示状态合成。
    pub fn body(self, export_dir: Option<PathBuf>) -> Result<Layered> {
        let own: Vec<bool> = self.layers.iter().map(|l| l.visible).collect();
        let composite = self.source.compose(&own)?;
        let l = Layered { width: self.width, height: self.height, layers: self.layers, composite, source: self.source, export_dir };
        l.check()?;
        Ok(l)
    }

    /// 一层的路径：各级层组的名字和它自己的，用 `/` 连起来（立绘定义里也这样写，如 `表情/笑`）。
    pub fn path(&self, i: usize) -> String {
        let mut names = vec![self.pimg.layers.get(i).map(|l| l.name.as_str()).unwrap_or_default()];
        let mut at = self.pimg.parent(i);
        while let Some(p) = at.filter(|_| names.len() <= self.pimg.layers.len()) {
            names.push(self.pimg.layers[p].name.as_str());
            at = self.pimg.parent(p);
        }
        names.reverse();
        names.join("/")
    }

    /// 按序号（列表里的下标）、名字或路径（`组/名字`）找一层。找不到、几个同名都报错。
    pub fn find(&self, spec: &str) -> Result<usize> {
        if let Ok(n) = spec.parse::<usize>() {
            ensure!(n < self.layers.len(), "{}", trf!("没有第 {n} 个图层（共 {} 个）", "there is no layer {n} ({} in total)", self.layers.len()));
            return Ok(n);
        }
        let hits: Vec<usize> = (0..self.layers.len()).filter(|&i| self.layers[i].name == spec || self.path(i) == spec).collect();
        match hits.as_slice() {
            [one] => Ok(*one),
            [] => bail!("{}", trf!("没有叫 {spec} 的图层", "no layer named {spec}")),
            many => {
                let list: Vec<String> = many.iter().map(|i| format!("{i} {}", self.path(*i))).collect();
                bail!(
                    "{}",
                    trf!(
                        "叫 {spec} 的图层有几个，用序号或路径指定：{}",
                        "several layers are named {spec}; give the number or the path: {}",
                        list.join(tr!("、", ", "))
                    )
                )
            }
        }
    }
}

/// 图层名作文件名片段的统一清洗：路径分隔符替换为 `_`，其余非法字符与保留名交由 [`crate::cmd::member_path`] 转义。
pub fn safe_layer_name(name: &str) -> String {
    let cleaned = name.replace(['/', '\\'], "_");
    cleaned.trim_matches(['\r', '\n']).to_owned()
}

/// 单层导出的文件名：`<序号>_<名字>.png`（序号三位，名字里不能当文件名的字符写成 `%XX`，见 [`crate::cmd::member_path`]）。
pub fn layer_file(dir: &std::path::Path, index: usize, name: &str) -> Result<PathBuf> {
    crate::cmd::member_path(dir, &format!("{index:03}_{}.png", safe_layer_name(name)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::psb::Value;

    fn png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        images::to_png(&Image { width: w, height: h, rgba: rgba.repeat((w * h) as usize) }).unwrap()
    }

    fn layer(id: i64, name: &str, kind: i64, visible: i64, group: Option<i64>, left: i64) -> Value {
        let mut d: Vec<(String, Value)> = [
            ("layer_id", id),
            ("layer_type", kind),
            ("visible", visible),
            ("left", left),
            ("top", 0),
            ("width", 1),
            ("height", 1),
            ("opacity", 255),
            ("type", 13),
        ]
        .iter()
        .map(|(k, v)| ((*k).to_owned(), Value::int(*v)))
        .collect();
        d.push(("name".into(), Value::str(name)));
        d.extend(group.map(|g| ("group_layer_id".to_owned(), Value::int(g))));
        Value::Dict(d)
    }

    /// 画布 2×1：组“表情”（显示）里有“笑”（显示，红，左 1）、“怒”（隐藏，绿，左 1）；最下面“底”（显示，蓝 2×1）。
    fn sample() -> Psb {
        let layers = vec![layer(9, "表情", 2, 1, None, 0), layer(1, "笑", 0, 1, Some(9), 1), layer(2, "怒", 0, 0, Some(9), 1), layer(3, "底", 0, 1, None, 0)];
        let mut root = vec![("width".to_owned(), Value::int(2)), ("height".to_owned(), Value::int(1)), ("layers".to_owned(), Value::List(layers))];
        let pics = [("1.tlg", png(1, 1, [255, 0, 0, 255])), ("2.tlg", png(1, 1, [0, 255, 0, 255])), ("3.tlg", png(2, 1, [0, 0, 255, 255]))];
        for (n, (k, _)) in pics.iter().enumerate() {
            root.push(((*k).to_owned(), Value::Res(n as u32)));
        }
        let mut p = Psb::new(2, Value::Dict(root));
        p.resources = pics.into_iter().map(|x| x.1).collect();
        Psb::parse(&p.build().unwrap()).unwrap()
    }

    #[test]
    fn compose_visibility_and_single_layers() {
        let l = Layers::of_psb(sample()).unwrap().unwrap();
        assert_eq!(
            l.layers.iter().map(|x| (x.name.as_str(), x.parent, x.group, x.pixels)).collect::<Vec<_>>(),
            [("表情", None, true, false), ("笑", Some(0), false, true), ("怒", Some(0), false, true), ("底", None, false, true)]
        );
        assert_eq!((l.layers[3].width, l.layers[1].left, l.layers[1].blend.as_str()), (2, 1, "ps_normal"));
        let px = |own: &[bool]| l.source.compose(own).unwrap().pixels;
        // 文件里写的：底 + 笑。
        assert_eq!(px(&[true, true, false, true]), [0, 0, 255, 255, 255, 0, 0, 255]);
        // 换成怒。
        assert_eq!(px(&[true, false, true, true]), [0, 0, 255, 255, 0, 255, 0, 255]);
        // 组隐藏：里面的层都不画（isShowLayer），哪怕自己是显示的。
        assert_eq!(px(&[false, true, true, true]), [0, 0, 255, 255, 0, 0, 255, 255]);
        // 只有笑：最下面一张原样拷贝到它的位置。
        assert_eq!(px(&[true, true, false, false]), [0, 0, 0, 0, 255, 0, 0, 255]);
        // 什么都不画。
        assert_eq!(px(&[false; 4]), [0; 8]);
        // 显示状态的个数不对报错。
        assert!(l.source.compose(&[true]).is_err());
        // 单层：图自己的大小；层组、越界报错。
        let f = l.source.layer(3).unwrap();
        assert_eq!((f.width, f.height, f.pixels.len()), (2, 1, 8));
        assert_eq!(l.source.layer(2).unwrap().pixels, [0, 255, 0, 255]);
        assert!(l.source.layer(0).is_err() && l.source.layer(9).is_err());
        // 名字、路径、序号；预览的合成图是文件里写的样子。
        assert_eq!((l.find("笑").unwrap(), l.find("表情/怒").unwrap(), l.find("3").unwrap()), (1, 2, 3));
        assert!(l.find("哭").is_err() && l.find("4").is_err());
        let body = Layers::of_psb(sample()).unwrap().unwrap().body(None).unwrap();
        assert_eq!(body.composite.pixels, [0, 0, 255, 255, 255, 0, 0, 255]);
        assert!(Layers::of_psb(Psb::new(2, Value::Dict(Vec::new()))).unwrap().is_none());
        assert_eq!(layer_file(std::path::Path::new("d"), 7, "a/b:c").unwrap(), std::path::Path::new("d").join("007_a_b%3Ac.png"));
    }

    #[test]
    fn same_names_need_a_number() {
        let layers = vec![layer(1, "x", 0, 1, None, 0), layer(2, "x", 0, 1, None, 0)];
        let root = vec![
            ("width".to_owned(), Value::int(1)),
            ("height".to_owned(), Value::int(1)),
            ("layers".to_owned(), Value::List(layers)),
            ("1.tlg".to_owned(), Value::Res(0)),
            ("2.tlg".to_owned(), Value::Res(1)),
        ];
        let mut p = Psb::new(2, Value::Dict(root));
        p.resources = vec![png(1, 1, [1, 1, 1, 255]), png(1, 1, [2, 2, 2, 255])];
        let l = Layers::of_psb(Psb::parse(&p.build().unwrap()).unwrap()).unwrap().unwrap();
        let e = l.find("x").unwrap_err().to_string();
        assert!(e.contains("0 x") && e.contains("1 x"), "{e}");
    }

    /// 图层的属性：编号、所在层组、共用图像，和引擎不读的字段（原样）；根上的未解析字段、没有图层引用的资源进属性区。
    #[test]
    fn properties_keep_unparsed_fields() {
        let mut odd = layer(2, "字", 0, 1, Some(9), 0);
        if let Value::Dict(d) = &mut odd {
            d.push(("same_image".into(), Value::int(1)));
            d.push(("text".into(), Value::str("仮テキスト")));
        }
        let layers = vec![layer(9, "组", 2, 1, None, 0), odd, layer(1, "底", 0, 1, None, 0)];
        let root = vec![
            ("width".to_owned(), Value::int(1)),
            ("height".to_owned(), Value::int(1)),
            ("layers".to_owned(), Value::List(layers)),
            ("1.tlg".to_owned(), Value::Res(0)),
            ("5.tlg".to_owned(), Value::Res(1)),
            ("tool".to_owned(), Value::int(3)),
        ];
        let mut p = Psb::new(2, Value::Dict(root));
        p.resources = vec![png(1, 1, [1, 1, 1, 255]), png(1, 1, [2, 2, 2, 255])];
        let l = Layers::of_psb(Psb::parse(&p.build().unwrap()).unwrap()).unwrap().unwrap();
        let values: Vec<&str> = l.layers[1].props.iter().map(|(_, v)| v.as_str()).collect();
        assert_eq!(values[0], "2", "{:?}", l.layers[1].props);
        assert!(values.contains(&"9"), "{:?}", l.layers[1].props);
        assert!(values.contains(&"1.tlg"), "{:?}", l.layers[1].props);
        assert!(values.iter().any(|v| v.starts_with("text = ") && v.contains("仮テキスト")), "{values:?}");
        assert!(l.layers[2].props.iter().any(|(_, v)| v == "1.tlg"), "{:?}", l.layers[2].props);
        let notes = root_notes(&l.pimg);
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].ends_with("tool = 3") && notes[1].contains("5.tlg"), "{notes:?}");
    }

    #[test]
    fn layers_of_archive_members() {
        let t = crate::game::tests::make("layered");
        let g = Arc::new(Game::open(Some(t.0.clone()), None).unwrap());
        let (a, i) = g.find("ch_a.pimg").unwrap();
        let l = Layers::of_member(&g, a, i).unwrap().unwrap();
        assert_eq!(l.layers.iter().map(|x| x.name.as_str()).collect::<Vec<_>>(), ["表情", "笑", "怒", "制服", "裸"]);
        // 文件里写的是笑 + 制服；只看怒。
        assert_eq!(&l.source.compose(&l.layers.iter().map(|x| x.visible).collect::<Vec<_>>()).unwrap().pixels[..4], [1, 1, 1, 255]);
        assert_eq!(&l.source.layer(2).unwrap().pixels[..4], [2, 2, 2, 255]);
        assert_eq!(l.path(2), "表情/怒");
        assert!(l.source.layer(0).is_err());
        let (a, i) = g.find("room.png").unwrap();
        assert!(Layers::of_member(&g, a, i).unwrap().is_none());
        // 预览：分层图，导出的默认文件夹在 pic\layers 里。
        let (a, index) = g.find("ch_a.pimg").unwrap();
        let arc = crate::browse::tree::ArcRef::new(&g, &g.archives[a].path);
        let loc = vnab_core::browse::Loc::Engine(Arc::new(crate::browse::tree::KrkrLoc::Entry {
            arc,
            index,
            member: "fgimage/ch_a.pimg".into(),
            shown: "fgimage/ch_a.pimg".into(),
        }));
        let c = crate::browse::content::load(&g, &Cache::default(), &loc, None, &vnab_core::Task::silent()).unwrap();
        let vnab_core::browse::Body::Layered(l) = c.body else { panic!("{:?}", c.body) };
        assert_eq!((l.layers.len(), &l.composite.pixels[..4]), (5, &[1, 1, 1, 255][..]));
        assert_eq!(l.export_dir.unwrap(), vnab_core::workplace::PIC_LAYERS.under(&g.work).join("fgimage").join("ch_a.pimg"));
    }

    #[test]
    fn placeholder_flag_and_inspect_pimg_guides() {
        let mut skipped_layer = layer(50, "adj_layer", 1, 1, None, 0);
        if let Value::Dict(d) = &mut skipped_layer {
            d.push(("custom".into(), Value::int(7)));
        }
        let layers = vec![
            layer(10, "#guide_group", 2, 1, None, 0),
            layer(11, "child_box", 0, 1, Some(10), 2),
            layer(-1, "rect", 0, 1, None, 3),
            layer(1, "base", 0, 1, None, 0),
            skipped_layer,
        ];
        let root = vec![
            ("width".to_owned(), Value::int(8)),
            ("height".to_owned(), Value::int(6)),
            ("layers".to_owned(), Value::List(layers)),
            ("1.tlg".to_owned(), Value::Res(0)),
            ("11.tlg".to_owned(), Value::Res(1)),
            ("99.tlg".to_owned(), Value::Res(2)),
            ("editor".to_owned(), Value::str("psdconv")),
        ];
        let mut p = Psb::new(2, Value::Dict(root));
        p.resources = vec![png(8, 6, [10, 20, 30, 255]), png(1, 1, [255, 0, 0, 255]), png(1, 1, [0, 255, 0, 255])];
        let parsed = Psb::parse(&p.build().unwrap()).unwrap();
        let l = Layers::of_psb(parsed).unwrap().unwrap();
        // #guide_group 本身是层组（非占位层），child_box 位于 '#' 层组下 -> 占位层，rect (id=-1) -> 占位层，base -> false
        assert!(!l.layers[0].placeholder);
        assert!(l.layers[1].placeholder);
        assert!(l.layers[2].placeholder);
        assert!(!l.layers[3].placeholder);

        let rep = inspect_pimg(&l.pimg);
        assert_eq!(rep.guides.len(), 2);
        assert!(rep.guides.iter().all(|g| g.kind == GuideKind::Placeholder));
        assert!(rep.guides.iter().any(|g| g.label == "#guide_group/child_box" && g.left == 2));
        assert!(rep.guides.iter().any(|g| g.label == "rect" && g.left == 3));
        assert!(rep.sections.iter().any(|s| s.id == "engine" && s.rows.iter().any(|r| r.key == "editor")));
        assert!(rep.sections.iter().any(|s| s.id == "unused" && s.rows.iter().any(|r| r.key == "99.tlg")));
        assert!(rep.sections.iter().any(|s| s.id == "skipped" && s.rows.iter().any(|r| r.key == "adj_layer")));
        assert_eq!(rep.warnings.len(), 2);
    }
}
