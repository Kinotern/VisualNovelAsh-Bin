//! 纯 Rust 无损 Photoshop PSD v1（`8BPS`，8 位 RGB / RGBA）读写器。
//!
//! 图层列表 [`PsdDoc::layers`] 采用 Photoshop PSD 文件原生次序（自底向上）：
//! 一个层组在底部以 [`PsdLayerKind::GroupDivider`]（`lsct = 3`）开始，接着是组内各子层（自底向上），
//! 最后在顶部以 [`PsdLayerKind::GroupOpen`]（`lsct = 1`）或 [`PsdLayerKind::GroupClosed`]（`lsct = 2`）收口。

use anyhow::{Context as _, Result, bail, ensure};
use vnab_core::{tr, trf};

/// PSD v1 最大画布尺寸（规范上限 30,000 × 30,000）。
const MAX_PSD_DIM: u32 = 30_000;
/// 单个通道解码上限（防畸形文件 OOM，约 512 MiB）。
const MAX_PLANE_BYTES: usize = 512 * 1024 * 1024;

/// 一份 8 位 RGBA Photoshop PSD 文档。
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PsdDoc {
    pub width: u32,
    pub height: u32,
    /// PSD 原生自底向上图层列表。
    pub layers: Vec<PsdLayer>,
    /// 合成预览图（RGBA8，`width * height * 4` 字节）；写入时为 `None` 则写入全透明画布。
    pub composite: Option<Vec<u8>>,
    /// 分辨率（来自 ImageResource `1005` ResolutionInfo）：`(h_dpi, v_dpi)`。
    pub dpi: Option<(f64, f64)>,
    /// 参考线列表（来自 ImageResource `1032` Grid & Guides）：`(像素位置, 是否水平线)`。
    pub guides: Vec<(i32, bool)>,
    /// Alpha 通道名称列表（来自 ImageResource `1006`）。
    pub alpha_channel_names: Vec<String>,
    /// 是否包含 ICC 色彩配置文件（ImageResource `1039`）。
    pub has_icc: bool,
    /// 是否包含 EXIF 元数据（ImageResource `1058` / `1059`）。
    pub has_exif: bool,
    /// 是否包含 XMP 元数据（ImageResource `1060`）。
    pub has_xmp: bool,
    /// 文件中出现的全部 ImageResource 块 ID 列表（按文件次序）。
    pub resource_ids: Vec<u16>,
    /// Color Mode Data 段字节长度。
    pub color_mode_data_len: usize,
    /// Layer & Mask 段中是否包含非空全局图层蒙版（Global Layer Mask Info）。
    pub has_global_mask: bool,
}

/// PSD 中的单个图层或层组记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PsdLayer {
    pub name: String,
    pub kind: PsdLayerKind,
    pub opacity: u8,
    pub visible: bool,
    pub blend: [u8; 4],
    pub layer_id: Option<u32>,
    /// 是否为剪贴蒙版图层（图层记录 `clipping != 0`）。
    pub clipping: bool,
    /// 图层记录原始 `flags` 字节（位 1 = 隐藏，位 3–4 = 像素与外观无关等）。
    pub flags: u8,
    /// 是否包含用户 / 矢量蒙版通道（通道 ID `-2` 或 `-3`）。
    pub has_user_mask: bool,
    /// 填充不透明度（附加块 `iOpa`，0–255）。
    pub fill_opacity: Option<u8>,
    /// 图层标签颜色索引（附加块 `lclr`）。
    pub sheet_color: Option<u16>,
    /// 图层保护标志（附加块 `lspf`：透明 / 合成 / 位置锁定）。
    pub protect_flags: Option<u32>,
    /// 其余所有 `8BIM` / `8B64` 附加图层块键名（如 `lfx2`、`TySh`、`vmsk`、`SoLd` 等）。
    pub extra_tags: Vec<String>,
}

impl Default for PsdLayer {
    fn default() -> Self {
        Self {
            name: String::new(),
            kind: PsdLayerKind::Image { left: 0, top: 0, width: 0, height: 0, rgba: Vec::new() },
            opacity: 255,
            visible: true,
            blend: *b"norm",
            layer_id: None,
            clipping: false,
            flags: 0,
            has_user_mask: false,
            fill_opacity: None,
            sheet_color: None,
            protect_flags: None,
            extra_tags: Vec::new(),
        }
    }
}

/// 图层种类：像素层或层组标记。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PsdLayerKind {
    Image { left: i32, top: i32, width: u32, height: u32, rgba: Vec<u8> },
    GroupOpen,
    GroupClosed,
    GroupDivider,
}

/// 将 PSD 4 字节混合模式键转为规范名称字符串。
#[must_use]
pub fn blend_to_key(blend: [u8; 4]) -> &'static str {
    match &blend {
        b"pass" => "pass_through",
        b"norm" => "normal",
        b"diss" => "dissolve",
        b"dark" => "darken",
        b"mul " => "multiply",
        b"idiv" => "color_burn",
        b"lbrn" => "linear_burn",
        b"dkCl" => "darker_color",
        b"lite" => "lighten",
        b"scrn" => "screen",
        b"div " => "color_dodge",
        b"lddg" => "linear_dodge",
        b"lgCl" => "lighter_color",
        b"over" => "overlay",
        b"sLit" => "soft_light",
        b"hLit" => "hard_light",
        b"vLit" => "vivid_light",
        b"lLit" => "linear_light",
        b"pLit" => "pin_light",
        b"hMix" => "hard_mix",
        b"diff" => "difference",
        b"smud" => "exclusion",
        b"fsub" => "subtract",
        b"fdiv" => "divide",
        b"hue " => "hue",
        b"sat " => "saturation",
        b"colr" => "color",
        b"lum " => "luminosity",
        _ => "normal",
    }
}

/// 将标准 PSD 混合模式名称（或 4 字节 PSD 混合键）转为 PSD 4 字节键；未知模式显式报错。
pub fn key_to_blend(key: &str) -> Result<[u8; 4]> {
    let trimmed = key.trim();
    Ok(match trimmed.to_ascii_lowercase().as_str() {
        "pass_through" | "passthrough" | "pass" => *b"pass",
        "normal" | "norm" => *b"norm",
        "dissolve" | "diss" => *b"diss",
        "darken" | "dark" => *b"dark",
        "multiply" | "mul" | "mul " => *b"mul ",
        "color_burn" | "idiv" => *b"idiv",
        "linear_burn" | "lbrn" => *b"lbrn",
        "darker_color" | "dkcl" => *b"dkCl",
        "lighten" | "lite" => *b"lite",
        "screen" | "scrn" => *b"scrn",
        "color_dodge" | "div" | "div " => *b"div ",
        "linear_dodge" | "lddg" => *b"lddg",
        "lighter_color" | "lgcl" => *b"lgCl",
        "overlay" | "over" => *b"over",
        "soft_light" | "slit" => *b"sLit",
        "hard_light" | "hlit" => *b"hLit",
        "vivid_light" | "vlit" => *b"vLit",
        "linear_light" | "llit" => *b"lLit",
        "pin_light" | "plit" => *b"pLit",
        "hard_mix" | "hmix" => *b"hMix",
        "difference" | "diff" => *b"diff",
        "exclusion" | "smud" => *b"smud",
        "subtract" | "fsub" => *b"fsub",
        "divide" | "fdiv" => *b"fdiv",
        "hue" | "hue " => *b"hue ",
        "saturation" | "sat" | "sat " => *b"sat ",
        "color" | "colr" => *b"colr",
        "luminosity" | "lum" | "lum " => *b"lum ",
        _ => bail!("{}", trf!("不支持的 PSD 混合模式：{trimmed}", "unsupported PSD blend mode: {trimmed}")),
    })
}

/// 将文档编码为无损 PSD v1（8 位 RGBA，PackBits RLE 压缩）。
pub fn write(doc: &PsdDoc) -> Result<Vec<u8>> {
    ensure!(
        doc.width > 0 && doc.height > 0 && doc.width <= MAX_PSD_DIM && doc.height <= MAX_PSD_DIM,
        "{}",
        trf!("PSD 画布尺寸 {}×{} 超出 PSD v1 范围（1–{MAX_PSD_DIM}）", "PSD canvas {}×{} is outside PSD v1 bounds (1–{MAX_PSD_DIM})", doc.width, doc.height)
    );
    ensure!(
        doc.layers.len() <= i16::MAX as usize,
        "{}",
        trf!("PSD 图层数量 {} 超出 PSD v1 上限 {}", "PSD layer count {} exceeds PSD v1 limit {}", doc.layers.len(), i16::MAX)
    );
    let canvas_rgba_len = (doc.width as usize)
        .checked_mul(doc.height as usize)
        .and_then(|n| n.checked_mul(4))
        .context(tr!("PSD 画布尺寸溢出", "PSD canvas dimensions overflow"))?;
    if let Some(comp) = &doc.composite {
        ensure!(
            comp.len() == canvas_rgba_len,
            "{}",
            trf!(
                "PSD 合成图字节数 {} 与画布 {}×{} RGBA 不一致（期望 {canvas_rgba_len}）",
                "PSD composite length {} does not match {}×{} RGBA (expected {canvas_rgba_len})",
                comp.len(),
                doc.width,
                doc.height
            )
        );
    }

    let mut out = Vec::new();

    // 1. 文件头（File Header，26 字节）
    out.extend_from_slice(b"8BPS");
    out.extend_from_slice(&1u16.to_be_bytes()); // 版本 1
    out.extend_from_slice(&[0u8; 6]); // 保留字节
    out.extend_from_slice(&4u16.to_be_bytes()); // 4 通道（RGBA）
    out.extend_from_slice(&doc.height.to_be_bytes());
    out.extend_from_slice(&doc.width.to_be_bytes());
    out.extend_from_slice(&8u16.to_be_bytes()); // 8 位色深
    out.extend_from_slice(&3u16.to_be_bytes()); // RGB 色彩模式

    // 2. 色彩模式数据段（Color Mode Data Section，空）
    out.extend_from_slice(&0u32.to_be_bytes());

    // 3. 图像资源段（Image Resources Section）：写入 ResolutionInfo (1005)、可选 AlphaChannelNames (1006)、可选 Guides (1032) 与 VersionInfo (1057)。
    let resources = encode_image_resources(doc);
    out.extend_from_slice(&(resources.len() as u32).to_be_bytes());
    out.extend_from_slice(&resources);

    // 4. 图层与蒙版信息段（Layer and Mask Information Section）
    if doc.layers.is_empty() {
        out.extend_from_slice(&0u32.to_be_bytes());
    } else {
        let layer_info = encode_layer_info(&doc.layers)?;
        let section_len = 4u32
            .checked_add(u32::try_from(layer_info.len()).context(tr!("PSD 图层段过大", "PSD layer section is too large"))?)
            .and_then(|n| n.checked_add(4))
            .context(tr!("PSD 图层段长度溢出", "PSD layer section length overflow"))?;
        out.extend_from_slice(&section_len.to_be_bytes());
        out.extend_from_slice(&(layer_info.len() as u32).to_be_bytes());
        out.extend_from_slice(&layer_info);
        // 全局图层蒙版信息（空）
        out.extend_from_slice(&0u32.to_be_bytes());
    }

    // 5. 图像数据段（合并后的 RGBA 合成图，PackBits RLE 压缩）
    let w = doc.width as usize;
    let h = doc.height as usize;
    out.extend_from_slice(&1u16.to_be_bytes()); // PackBits RLE 压缩
    let total_rows = 4usize.checked_mul(h).context(tr!("PSD 合成图行数溢出", "PSD composite row count overflow"))?;
    let mut row_counts: Vec<u16> = Vec::with_capacity(total_rows);
    let mut rle_body = Vec::new();
    let mut scanline = vec![0u8; w];
    for ch in 0..4usize {
        for y in 0..h {
            match &doc.composite {
                Some(rgba) => {
                    let row_start = y * w * 4;
                    for x in 0..w {
                        scanline[x] = rgba[row_start + x * 4 + ch];
                    }
                }
                None => scanline.fill(0),
            }
            let start = rle_body.len();
            packbits_encode(&scanline, &mut rle_body);
            let row_len = u16::try_from(rle_body.len() - start).context(tr!("PSD 合成图单行 RLE 超出 u16 上限", "PSD composite RLE row exceeds u16 limit"))?;
            row_counts.push(row_len);
        }
    }
    for c in row_counts {
        out.extend_from_slice(&c.to_be_bytes());
    }
    out.extend_from_slice(&rle_body);

    Ok(out)
}

fn write_image_resource(out: &mut Vec<u8>, id: u16, payload: &[u8]) {
    out.extend_from_slice(b"8BIM");
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&[0u8, 0u8]); // 空 Pascal 字符串（1 字节长度 + 1 字节偶对齐填充 = 2）
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    if !payload.len().is_multiple_of(2) {
        out.push(0);
    }
}

fn encode_image_resources(doc: &PsdDoc) -> Vec<u8> {
    // 1005: ResolutionInfo — Fixed 16.16 DPI，像素/英寸（1），英寸（3）；默认 72 DPI。
    let (hx, hy) = doc.dpi.filter(|&(x, y)| x.is_finite() && y.is_finite() && x > 0.0 && y > 0.0).unwrap_or((72.0, 72.0));
    let to_fixed = |v: f64| (v * 65536.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
    let mut res_info = Vec::with_capacity(16);
    res_info.extend_from_slice(&to_fixed(hx).to_be_bytes());
    res_info.extend_from_slice(&1u16.to_be_bytes()); // 像素/英寸（pixels/inch）
    res_info.extend_from_slice(&3u16.to_be_bytes()); // 英寸（inches）
    res_info.extend_from_slice(&to_fixed(hy).to_be_bytes());
    res_info.extend_from_slice(&1u16.to_be_bytes());
    res_info.extend_from_slice(&3u16.to_be_bytes());

    // 1057: VersionInfo — version=1，hasRealMergedData=1，writer="vnab"，reader="vnab"，fileVersion=1。
    const VERSION_INFO: [u8; 33] = [
        0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00, 0x00, 0x04, 0x00, b'v', 0x00, b'n', 0x00, b'a', 0x00, b'b', 0x00, 0x00, 0x00, 0x04, 0x00, b'v', 0x00, b'n',
        0x00, b'a', 0x00, b'b', 0x00, 0x00, 0x00, 0x01,
    ];
    let mut out = Vec::with_capacity(96);
    write_image_resource(&mut out, 1005, &res_info);
    if !doc.alpha_channel_names.is_empty() {
        let mut names = Vec::new();
        for name in &doc.alpha_channel_names {
            let bytes = name.as_bytes();
            let len = bytes.len().min(255);
            names.push(len as u8);
            names.extend_from_slice(&bytes[..len]);
        }
        write_image_resource(&mut out, 1006, &names);
    }
    if !doc.guides.is_empty() {
        let count = u32::try_from(doc.guides.len()).unwrap_or(u32::MAX);
        let mut guides = Vec::with_capacity(16 + doc.guides.len() * 5);
        guides.extend_from_slice(&1u32.to_be_bytes()); // 版本号 = 1
        guides.extend_from_slice(&576u32.to_be_bytes()); // 水平网格周期（18px * 32）
        guides.extend_from_slice(&576u32.to_be_bytes()); // 垂直网格周期
        guides.extend_from_slice(&count.to_be_bytes());
        for &(px, horizontal) in &doc.guides {
            guides.extend_from_slice(&px.saturating_mul(32).to_be_bytes());
            guides.push(u8::from(horizontal));
        }
        write_image_resource(&mut out, 1032, &guides);
    }
    write_image_resource(&mut out, 1057, &VERSION_INFO);
    out
}

fn encode_layer_info(layers: &[PsdLayer]) -> Result<Vec<u8>> {
    // 负图层数表示合并合成图的第一个 Alpha 通道承载透明度。
    let count_i16 = -(i16::try_from(layers.len()).context(tr!("PSD 图层数量溢出", "PSD layer count overflow"))?);
    let mut records = Vec::new();
    let mut channel_blobs: Vec<Vec<u8>> = Vec::with_capacity(layers.len() * 4);

    records.extend_from_slice(&count_i16.to_be_bytes());

    for (idx, layer) in layers.iter().enumerate() {
        let (top, left, bottom, right, ch_data): (i32, i32, i32, i32, [Vec<u8>; 4]) = match &layer.kind {
            PsdLayerKind::Image { left, top, width, height, rgba } => {
                let expected = (*width as usize)
                    .checked_mul(*height as usize)
                    .and_then(|n| n.checked_mul(4))
                    .with_context(|| trf!("第 {idx} 个图层尺寸溢出", "Layer {idx} dimensions overflow"))?;
                ensure!(
                    rgba.len() == expected,
                    "{}",
                    trf!(
                        "图层 {:?} 像素字节数 {} 与 {}×{} RGBA 不一致（期望 {expected}）",
                        "Layer {:?} pixel length {} does not match {}×{} RGBA (expected {expected})",
                        layer.name,
                        rgba.len(),
                        width,
                        height
                    )
                );
                let w_i32 = i32::try_from(*width).with_context(|| trf!("图层 {:?} 宽度超出 i32", "Layer {:?} width exceeds i32", layer.name))?;
                let h_i32 = i32::try_from(*height).with_context(|| trf!("图层 {:?} 高度超出 i32", "Layer {:?} height exceeds i32", layer.name))?;
                let right = left.checked_add(w_i32).with_context(|| trf!("图层 {:?} 右边界溢出", "Layer {:?} right bound overflow", layer.name))?;
                let bottom = top.checked_add(h_i32).with_context(|| trf!("图层 {:?} 下边界溢出", "Layer {:?} bottom bound overflow", layer.name))?;
                let chans = encode_layer_channels(*width as usize, *height as usize, rgba)?;
                (*top, *left, bottom, right, chans)
            }
            PsdLayerKind::GroupOpen | PsdLayerKind::GroupClosed | PsdLayerKind::GroupDivider => {
                let empty = 0u16.to_be_bytes().to_vec();
                (0, 0, 0, 0, [empty.clone(), empty.clone(), empty.clone(), empty])
            }
        };

        records.extend_from_slice(&top.to_be_bytes());
        records.extend_from_slice(&left.to_be_bytes());
        records.extend_from_slice(&bottom.to_be_bytes());
        records.extend_from_slice(&right.to_be_bytes());
        records.extend_from_slice(&4u16.to_be_bytes()); // 4 个通道：-1 (A)、0 (R)、1 (G)、2 (B)

        let ids: [i16; 4] = [-1, 0, 1, 2];
        for (cid, blob) in ids.iter().zip(ch_data.iter()) {
            let blen = u32::try_from(blob.len()).with_context(|| trf!("图层 {:?} 通道数据过大", "Layer {:?} channel data is too large", layer.name))?;
            records.extend_from_slice(&cid.to_be_bytes());
            records.extend_from_slice(&blen.to_be_bytes());
        }
        channel_blobs.extend(ch_data);

        // 混合模式签名与键：穿透分组在图层记录中写 `norm`，在 `lsct` 块中写 `pass`。
        let record_blend = match layer.kind {
            PsdLayerKind::GroupOpen | PsdLayerKind::GroupClosed if layer.blend == *b"pass" => *b"norm",
            _ => layer.blend,
        };
        records.extend_from_slice(b"8BIM");
        records.extend_from_slice(&record_blend);
        records.push(layer.opacity);
        records.push(u8::from(layer.clipping));
        let mut flags = (layer.flags & !0x02) | if layer.visible { 0u8 } else { 0x02 };
        if !matches!(layer.kind, PsdLayerKind::Image { .. }) {
            flags |= 0x18; // 像素数据与外观无关
        }
        records.push(flags);
        records.push(0); // 填充字节

        // 附加数据区（Extra data field）
        let mut extra = Vec::new();
        extra.extend_from_slice(&0u32.to_be_bytes()); // 图层蒙版数据长度 = 0
        extra.extend_from_slice(&0u32.to_be_bytes()); // 图层混合范围长度 = 0

        // 按 4 字节对齐的传统 Pascal 字符串（非 ASCII 图层名回退为 ASCII 占位）。
        let pascal_bytes: Vec<u8> = layer.name.bytes().take(255).map(|b| if (0x20..=0x7E).contains(&b) { b } else { b'?' }).collect();
        extra.push(pascal_bytes.len() as u8);
        extra.extend_from_slice(&pascal_bytes);
        let pascal_total = (1 + pascal_bytes.len()).next_multiple_of(4);
        extra.resize(extra.len() + (pascal_total - 1 - pascal_bytes.len()), 0);

        // 附加图层信息：`luni`（UTF-16BE Unicode 图层名）
        let units: Vec<u16> = layer.name.encode_utf16().collect();
        let mut luni = Vec::with_capacity(4 + units.len() * 2 + 2);
        let ucount = u32::try_from(units.len()).context(tr!("PSD 图层名称过长", "PSD layer name is too long"))?;
        luni.extend_from_slice(&ucount.to_be_bytes());
        for u in &units {
            luni.extend_from_slice(&u.to_be_bytes());
        }
        if !units.len().is_multiple_of(2) {
            luni.extend_from_slice(&0u16.to_be_bytes());
        }
        write_extra_block(&mut extra, *b"luni", &luni)?;

        // 附加图层信息：`lyid`（存在时写入）
        if let Some(id) = layer.layer_id {
            write_extra_block(&mut extra, *b"lyid", &id.to_be_bytes())?;
        }

        // 附加图层信息：`iOpa`（填充不透明度）、`lclr`（标签色）、`lspf`（保护标志）
        if let Some(fill) = layer.fill_opacity {
            write_extra_block(&mut extra, *b"iOpa", &[fill, 0, 0, 0])?;
        }
        if let Some(color) = layer.sheet_color {
            let [hi, lo] = color.to_be_bytes();
            write_extra_block(&mut extra, *b"lclr", &[hi, lo, 0, 0, 0, 0, 0, 0])?;
        }
        if let Some(prot) = layer.protect_flags {
            write_extra_block(&mut extra, *b"lspf", &prot.to_be_bytes())?;
        }

        // 附加图层信息：`lsct`（分组分隔标记）
        match layer.kind {
            PsdLayerKind::GroupOpen => {
                let mut lsct = Vec::with_capacity(12);
                lsct.extend_from_slice(&1u32.to_be_bytes());
                lsct.extend_from_slice(b"8BIM");
                lsct.extend_from_slice(&layer.blend);
                write_extra_block(&mut extra, *b"lsct", &lsct)?;
            }
            PsdLayerKind::GroupClosed => {
                let mut lsct = Vec::with_capacity(12);
                lsct.extend_from_slice(&2u32.to_be_bytes());
                lsct.extend_from_slice(b"8BIM");
                lsct.extend_from_slice(&layer.blend);
                write_extra_block(&mut extra, *b"lsct", &lsct)?;
            }
            PsdLayerKind::GroupDivider => {
                write_extra_block(&mut extra, *b"lsct", &3u32.to_be_bytes())?;
            }
            PsdLayerKind::Image { .. } => {}
        }

        let extra_len = u32::try_from(extra.len()).context(tr!("PSD 图层扩展段过大", "PSD layer extra data is too large"))?;
        records.extend_from_slice(&extra_len.to_be_bytes());
        records.extend_from_slice(&extra);
    }

    for blob in channel_blobs {
        records.extend_from_slice(&blob);
    }
    if !records.len().is_multiple_of(2) {
        records.push(0);
    }
    Ok(records)
}

fn write_extra_block(dst: &mut Vec<u8>, key: [u8; 4], data: &[u8]) -> Result<()> {
    let len = u32::try_from(data.len()).context(tr!("PSD 附加块过大", "PSD additional block is too large"))?;
    dst.extend_from_slice(b"8BIM");
    dst.extend_from_slice(&key);
    dst.extend_from_slice(&len.to_be_bytes());
    dst.extend_from_slice(data);
    if !data.len().is_multiple_of(2) {
        dst.push(0);
    }
    Ok(())
}

/// 编码单个像素图层的 4 个通道（次序 `-1`=A, `0`=R, `1`=G, `2`=B）。
fn encode_layer_channels(width: usize, height: usize, rgba: &[u8]) -> Result<[Vec<u8>; 4]> {
    if width == 0 || height == 0 {
        let empty = 0u16.to_be_bytes().to_vec();
        return Ok([empty.clone(), empty.clone(), empty.clone(), empty]);
    }
    // 通道顺序对应 ID [-1, 0, 1, 2] → RGBA 下标 [3, 0, 1, 2]。
    let rgba_offsets = [3usize, 0, 1, 2];
    let mut result: Vec<Vec<u8>> = Vec::with_capacity(4);
    let mut scanline = vec![0u8; width];
    for ch in rgba_offsets {
        let mut counts = Vec::with_capacity(height);
        let mut body = Vec::new();
        for y in 0..height {
            let row_start = y * width * 4;
            for x in 0..width {
                scanline[x] = rgba[row_start + x * 4 + ch];
            }
            let start = body.len();
            packbits_encode(&scanline, &mut body);
            let row_len = u16::try_from(body.len() - start).context(tr!("PSD 图层单行 RLE 超出 u16 上限", "PSD layer RLE row exceeds u16 limit"))?;
            counts.push(row_len);
        }
        let mut blob = Vec::with_capacity(2 + height * 2 + body.len());
        blob.extend_from_slice(&1u16.to_be_bytes()); // PackBits RLE 压缩
        for c in counts {
            blob.extend_from_slice(&c.to_be_bytes());
        }
        blob.extend_from_slice(&body);
        result.push(blob);
    }
    let [a, r, g, b]: [Vec<u8>; 4] = result.try_into().map_err(|_| anyhow::anyhow!("internal channel count mismatch"))?;
    Ok([a, r, g, b])
}

/// 从字节流解析 PSD v1（8 位 RGB / RGBA，支持 Raw 与 PackBits RLE）。
pub fn read(bytes: &[u8]) -> Result<PsdDoc> {
    let mut r = Reader::new(bytes);

    // 1. 文件头（File Header，26 字节）
    let sig = r.take(4, "header signature")?;
    ensure!(sig == b"8BPS", "{}", tr!("不是有效的 PSD 文件（缺少 8BPS 文件头）", "Not a valid PSD file (missing 8BPS header)"));
    let version = r.u16("version")?;
    ensure!(version == 1, "{}", trf!("不支持的 PSD 版本 {version}（仅支持版本 1）", "Unsupported PSD version {version} (only version 1 is supported)"));
    r.skip(6, "reserved")?;
    let channels = r.u16("channels")?;
    let height = r.u32("height")?;
    let width = r.u32("width")?;
    let depth = r.u16("depth")?;
    let color_mode = r.u16("color mode")?;

    ensure!(depth == 8, "{}", trf!("不支持 {depth} 位色深 PSD（仅支持 8 位）", "Unsupported {depth}-bit PSD (only 8-bit is supported)"));
    ensure!(
        color_mode == 3,
        "{}",
        trf!("不支持色彩模式 {color_mode} 的 PSD（仅支持 RGB 模式 3）", "Unsupported PSD color mode {color_mode} (only RGB mode 3 is supported)")
    );
    ensure!(channels >= 3, "{}", trf!("PSD 通道数 {channels} 少于 3，无法读取 RGB", "PSD has {channels} channels (need at least 3 for RGB)"));
    ensure!(width > 0 && height > 0, "{}", trf!("PSD 画布尺寸 {width}×{height} 无效", "Invalid PSD canvas size {width}×{height}"));

    // 2. 色彩模式数据段（Color Mode Data Section）
    let color_mode_data_len = r.u32("color mode length")? as usize;
    r.skip(color_mode_data_len, "color mode data")?;

    // 3. 图像资源段（Image Resources Section）
    let res_len = r.u32("image resources length")? as usize;
    let res_bytes = r.take(res_len, "image resources")?;
    let res_meta = parse_image_resources(res_bytes);

    // 4. 图层与蒙版信息段（Layer and Mask Information Section）
    let layer_section_len = r.u32("layer section length")? as usize;
    let layer_section = r.take(layer_section_len, "layer section")?;
    let (layers, has_global_mask) = parse_layer_section(layer_section)?;

    // 5. 图像数据段（合并合成图）
    let composite = if r.remaining() == 0 { None } else { Some(parse_composite(r.rest(), width as usize, height as usize, usize::from(channels))?) };

    Ok(PsdDoc {
        width,
        height,
        layers,
        composite,
        dpi: res_meta.dpi,
        guides: res_meta.guides,
        alpha_channel_names: res_meta.alpha_channel_names,
        has_icc: res_meta.has_icc,
        has_exif: res_meta.has_exif,
        has_xmp: res_meta.has_xmp,
        resource_ids: res_meta.resource_ids,
        color_mode_data_len,
        has_global_mask,
    })
}

#[derive(Default)]
struct ImageResourceMeta {
    dpi: Option<(f64, f64)>,
    guides: Vec<(i32, bool)>,
    alpha_channel_names: Vec<String>,
    has_icc: bool,
    has_exif: bool,
    has_xmp: bool,
    resource_ids: Vec<u16>,
}

fn parse_image_resources(section: &[u8]) -> ImageResourceMeta {
    let mut meta = ImageResourceMeta::default();
    let mut r = Reader::new(section);
    while r.remaining() >= 12 {
        let Ok(sig) = r.take(4, "image resource signature") else { break };
        if sig != b"8BIM" {
            break;
        }
        let Ok(id) = r.u16("image resource id") else { break };
        let Ok(nlen) = r.u8("image resource name length") else { break };
        let name_len = usize::from(nlen);
        if r.skip(name_len, "image resource name").is_err() {
            break;
        }
        if !(1 + name_len).is_multiple_of(2) && r.skip(1, "image resource name pad").is_err() {
            break;
        }
        let Ok(sz) = r.u32("image resource size") else { break };
        let sz = sz as usize;
        let Ok(data) = r.take(sz, "image resource data") else { break };
        if !sz.is_multiple_of(2) && r.remaining() > 0 && r.skip(1, "image resource data pad").is_err() {
            break;
        }
        meta.resource_ids.push(id);
        match id {
            1005 if data.len() >= 16 => {
                if let (Some(h), Some(v)) = (data.get(0..4).and_then(|s| s.first_chunk::<4>()), data.get(8..12).and_then(|s| s.first_chunk::<4>())) {
                    let hres = f64::from(u32::from_be_bytes(*h)) / 65536.0;
                    let vres = f64::from(u32::from_be_bytes(*v)) / 65536.0;
                    meta.dpi = Some((hres, vres));
                }
            }
            1006 => {
                let mut p = 0usize;
                while let Some(&l) = data.get(p) {
                    p += 1;
                    let len = usize::from(l);
                    let Some(name_slice) = data.get(p..p.saturating_add(len)) else { break };
                    meta.alpha_channel_names.push(String::from_utf8_lossy(name_slice).into_owned());
                    p += len;
                }
            }
            1032 if data.len() >= 16 => {
                if let Some(cnt_chunk) = data.get(12..16).and_then(|s| s.first_chunk::<4>()) {
                    let count = u32::from_be_bytes(*cnt_chunk) as usize;
                    for gi in 0..count {
                        let Some(go) = 16usize.checked_add(gi.saturating_mul(5)) else { break };
                        let Some(loc_chunk) = data.get(go..go + 4).and_then(|s| s.first_chunk::<4>()) else { break };
                        let Some(&dir) = data.get(go + 4) else { break };
                        let px = i32::from_be_bytes(*loc_chunk) / 32;
                        meta.guides.push((px, dir != 0));
                    }
                }
            }
            1039 => meta.has_icc = true,
            1058 | 1059 => meta.has_exif = true,
            1060 => meta.has_xmp = true,
            _ => {}
        }
    }
    meta
}

struct RawLayerRecord {
    top: i32,
    left: i32,
    width: u32,
    height: u32,
    channels: Vec<(i16, usize)>,
    blend: [u8; 4],
    opacity: u8,
    visible: bool,
    clipping: bool,
    flags: u8,
    has_user_mask: bool,
    name: String,
    layer_id: Option<u32>,
    section_divider: Option<u32>,
    fill_opacity: Option<u8>,
    sheet_color: Option<u16>,
    protect_flags: Option<u32>,
    extra_tags: Vec<String>,
}

fn parse_layer_section(section: &[u8]) -> Result<(Vec<PsdLayer>, bool)> {
    if section.is_empty() {
        return Ok((Vec::new(), false));
    }
    let mut r = Reader::new(section);
    let layer_info_len = r.u32("layer info length")? as usize;
    let info = r.take(layer_info_len, "layer info")?;
    let has_global_mask = if r.remaining() >= 4 { r.u32("global layer mask length")? > 0 } else { false };
    if layer_info_len == 0 {
        return Ok((Vec::new(), has_global_mask));
    }
    let mut lr = Reader::new(info);
    let raw_count = lr.i16("layer count")?;
    let count = usize::from(raw_count.unsigned_abs());
    let mut records = Vec::with_capacity(count);

    for idx in 0..count {
        let top = lr.i32("layer top")?;
        let left = lr.i32("layer left")?;
        let bottom = lr.i32("layer bottom")?;
        let right = lr.i32("layer right")?;
        ensure!(
            bottom >= top && right >= left,
            "{}",
            trf!(
                "PSD 第 {idx} 个图层边界无效（top={top}, left={left}, bottom={bottom}, right={right}）",
                "PSD layer {idx} has invalid bounds (top={top}, left={left}, bottom={bottom}, right={right})"
            )
        );
        let width = u32::try_from(i64::from(right) - i64::from(left)).context(tr!("PSD 图层宽度溢出", "PSD layer width overflow"))?;
        let height = u32::try_from(i64::from(bottom) - i64::from(top)).context(tr!("PSD 图层高度溢出", "PSD layer height overflow"))?;

        let ch_count = usize::from(lr.u16("layer channel count")?);
        let mut channels = Vec::with_capacity(ch_count);
        for _ in 0..ch_count {
            let cid = lr.i16("channel id")?;
            let clen = lr.u32("channel data length")? as usize;
            channels.push((cid, clen));
        }
        let has_user_mask = channels.iter().any(|&(cid, _)| cid == -2 || cid == -3);

        let bsig = lr.take(4, "blend signature")?;
        ensure!(bsig == b"8BIM", "{}", trf!("PSD 第 {idx} 个图层缺少 8BIM 混合模式签名", "PSD layer {idx} is missing the 8BIM blend signature"));
        let bkey_slice = lr.take(4, "blend key")?;
        let mut blend = [bkey_slice[0], bkey_slice[1], bkey_slice[2], bkey_slice[3]];
        let opacity = lr.u8("opacity")?;
        let clipping = lr.u8("clipping")? != 0;
        let flags = lr.u8("flags")?;
        let visible = (flags & 0x02) == 0;
        let _filler = lr.u8("filler")?;

        let extra_len = lr.u32("extra data length")? as usize;
        let extra = lr.take(extra_len, "extra data")?;
        let parsed_extra = parse_layer_extra(extra, idx)?;
        if matches!(parsed_extra.section_divider, Some(1 | 2))
            && let Some(sub_blend) = parsed_extra.divider_blend
        {
            blend = sub_blend;
        }

        records.push(RawLayerRecord {
            top,
            left,
            width,
            height,
            channels,
            blend,
            opacity,
            visible,
            clipping,
            flags,
            has_user_mask,
            name: parsed_extra.name,
            layer_id: parsed_extra.layer_id,
            section_divider: parsed_extra.section_divider,
            fill_opacity: parsed_extra.fill_opacity,
            sheet_color: parsed_extra.sheet_color,
            protect_flags: parsed_extra.protect_flags,
            extra_tags: parsed_extra.extra_tags,
        });
    }

    let mut out = Vec::with_capacity(records.len());
    for (idx, rec) in records.into_iter().enumerate() {
        let w = rec.width as usize;
        let h = rec.height as usize;
        let pixels = w.checked_mul(h).with_context(|| trf!("PSD 第 {idx} 个图层像素数溢出", "PSD layer {idx} pixel count overflow"))?;
        ensure!(pixels <= MAX_PLANE_BYTES, "{}", trf!("PSD 第 {idx} 个图层尺寸过大（{}×{}）", "PSD layer {idx} is too large ({}×{})", rec.width, rec.height));
        let mut ch_r: Option<Vec<u8>> = None;
        let mut ch_g: Option<Vec<u8>> = None;
        let mut ch_b: Option<Vec<u8>> = None;
        let mut ch_a: Option<Vec<u8>> = None;

        for (cid, clen) in rec.channels {
            let blob = lr.take(clen, "layer channel image data")?;
            let target = match cid {
                0 => Some(&mut ch_r),
                1 => Some(&mut ch_g),
                2 => Some(&mut ch_b),
                -1 => Some(&mut ch_a),
                _ => None,
            };
            if let Some(slot) = target {
                if pixels == 0 {
                    *slot = Some(Vec::new());
                } else {
                    *slot = Some(decode_channel_plane(blob, w, h)?);
                }
            }
        }

        let kind = match rec.section_divider {
            Some(1) => PsdLayerKind::GroupOpen,
            Some(2) => PsdLayerKind::GroupClosed,
            Some(3) => PsdLayerKind::GroupDivider,
            _ => {
                let mut rgba = vec![0u8; pixels.checked_mul(4).context(tr!("PSD 图层 RGBA 长度溢出", "PSD layer RGBA length overflow"))?];
                for i in 0..pixels {
                    rgba[i * 4] = ch_r.as_ref().and_then(|v| v.get(i).copied()).unwrap_or(0);
                    rgba[i * 4 + 1] = ch_g.as_ref().and_then(|v| v.get(i).copied()).unwrap_or(0);
                    rgba[i * 4 + 2] = ch_b.as_ref().and_then(|v| v.get(i).copied()).unwrap_or(0);
                    rgba[i * 4 + 3] = ch_a.as_ref().and_then(|v| v.get(i).copied()).unwrap_or(255);
                }
                PsdLayerKind::Image { left: rec.left, top: rec.top, width: rec.width, height: rec.height, rgba }
            }
        };

        out.push(PsdLayer {
            name: rec.name,
            kind,
            opacity: rec.opacity,
            visible: rec.visible,
            blend: rec.blend,
            layer_id: rec.layer_id,
            clipping: rec.clipping,
            flags: rec.flags,
            has_user_mask: rec.has_user_mask,
            fill_opacity: rec.fill_opacity,
            sheet_color: rec.sheet_color,
            protect_flags: rec.protect_flags,
            extra_tags: rec.extra_tags,
        });
    }

    Ok((out, has_global_mask))
}

struct LayerExtra {
    name: String,
    layer_id: Option<u32>,
    section_divider: Option<u32>,
    divider_blend: Option<[u8; 4]>,
    fill_opacity: Option<u8>,
    sheet_color: Option<u16>,
    protect_flags: Option<u32>,
    extra_tags: Vec<String>,
}

fn parse_layer_extra(extra: &[u8], idx: usize) -> Result<LayerExtra> {
    let mut r = Reader::new(extra);
    let mask_len = r.u32("layer mask length")? as usize;
    r.skip(mask_len, "layer mask")?;
    let ranges_len = r.u32("blending ranges length")? as usize;
    r.skip(ranges_len, "blending ranges")?;

    // 按 4 字节对齐的 Pascal 字符串。
    let name_len = usize::from(r.u8("pascal name length")?);
    let name_bytes = r.take(name_len, "pascal name")?;
    let pascal_total = (1 + name_len).next_multiple_of(4);
    r.skip(pascal_total - 1 - name_len, "pascal padding")?;
    let mut name = String::from_utf8_lossy(name_bytes).into_owned();
    let mut layer_id = None;
    let mut section_divider = None;
    let mut divider_blend = None;
    let mut fill_opacity = None;
    let mut sheet_color = None;
    let mut protect_flags = None;
    let mut extra_tags = Vec::new();

    while r.remaining() >= 12 {
        let sig = r.take(4, "additional block signature")?;
        ensure!(sig == b"8BIM" || sig == b"8B64", "{}", trf!("PSD 第 {idx} 个图层附加块签名无效", "PSD layer {idx} has an invalid additional block signature"));
        let key = r.take(4, "additional block key")?;
        let dlen = r.u32("additional block length")? as usize;
        let data = r.take(dlen, "additional block data")?;
        if !dlen.is_multiple_of(2) && r.remaining() > 0 {
            r.skip(1, "additional block padding")?;
        }
        // 部分写入器对附加块执行 4 字节对齐（例如 `iOpa` 长度 1 后补 3 字节零）：若后续偏移 2 处紧接 8BIM/8B64，则跳过对齐零字节。
        if r.remaining() >= 6
            && !r.rest().starts_with(b"8BIM")
            && !r.rest().starts_with(b"8B64")
            && r.rest().get(0..2) == Some(&[0, 0])
            && r.rest().get(2..6).is_some_and(|s| s == b"8BIM" || s == b"8B64")
        {
            r.skip(2, "additional block 4-byte alignment")?;
        }
        match key {
            b"luni" => {
                if let Some(decoded) = parse_luni(data) {
                    name = decoded;
                }
            }
            b"lyid" => {
                if let Some(chunk) = data.first_chunk::<4>() {
                    layer_id = Some(u32::from_be_bytes(*chunk));
                }
            }
            b"lsct" | b"lsdk" => {
                if let Some(chunk) = data.first_chunk::<4>() {
                    section_divider = Some(u32::from_be_bytes(*chunk));
                }
                if data.len() >= 12 && &data[4..8] == b"8BIM" {
                    divider_blend = Some([data[8], data[9], data[10], data[11]]);
                }
            }
            b"iOpa" => {
                fill_opacity = data.first().copied();
            }
            b"lclr" => {
                if let Some(chunk) = data.first_chunk::<2>() {
                    sheet_color = Some(u16::from_be_bytes(*chunk));
                }
            }
            b"lspf" => {
                if let Some(chunk) = data.first_chunk::<4>() {
                    protect_flags = Some(u32::from_be_bytes(*chunk));
                }
            }
            _ => {
                extra_tags.push(String::from_utf8_lossy(key).into_owned());
            }
        }
    }

    Ok(LayerExtra { name, layer_id, section_divider, divider_blend, fill_opacity, sheet_color, protect_flags, extra_tags })
}

fn parse_luni(data: &[u8]) -> Option<String> {
    let count = u32::from_be_bytes(*data.first_chunk::<4>()?) as usize;
    let byte_len = count.checked_mul(2)?;
    let raw = data.get(4..4usize.checked_add(byte_len)?)?;
    let mut units: Vec<u16> = raw.as_chunks::<2>().0.iter().map(|c| u16::from_be_bytes(*c)).collect();
    while units.last() == Some(&0) {
        units.pop();
    }
    Some(String::from_utf16_lossy(&units))
}

fn decode_channel_plane(blob: &[u8], width: usize, height: usize) -> Result<Vec<u8>> {
    let mut r = Reader::new(blob);
    let comp = r.u16("channel compression")?;
    let expected = width.checked_mul(height).context(tr!("PSD 通道尺寸溢出", "PSD channel dimensions overflow"))?;
    match comp {
        0 => {
            let raw = r.take(expected, "raw channel pixels")?;
            Ok(raw.to_vec())
        }
        1 => {
            let mut counts = Vec::with_capacity(height);
            for _ in 0..height {
                counts.push(usize::from(r.u16("rle row count")?));
            }
            let mut out = Vec::with_capacity(expected);
            for (y, row_len) in counts.into_iter().enumerate() {
                let packed = r.take(row_len, "rle row data")?;
                packbits_decode(packed, width, &mut out)
                    .with_context(|| trf!("PSD 通道第 {y} 行 PackBits 解码失败", "PSD channel row {y} PackBits decode failed"))?;
            }
            Ok(out)
        }
        other => bail!(
            "{}",
            trf!(
                "不支持的 PSD 通道压缩方式 {other}（仅支持 0=Raw、1=PackBits）",
                "Unsupported PSD channel compression {other} (only 0=Raw and 1=PackBits are supported)"
            )
        ),
    }
}

fn parse_composite(data: &[u8], width: usize, height: usize, channels: usize) -> Result<Vec<u8>> {
    let pixels = width.checked_mul(height).context(tr!("PSD 合成图尺寸溢出", "PSD composite dimensions overflow"))?;
    ensure!(pixels <= MAX_PLANE_BYTES, "{}", trf!("PSD 合成图尺寸过大（{width}×{height}）", "PSD composite is too large ({width}×{height})"));
    let mut r = Reader::new(data);
    let comp = r.u16("composite compression")?;
    let mut planes: Vec<Vec<u8>> = Vec::with_capacity(channels.min(4));
    match comp {
        0 => {
            for ch in 0..channels {
                let raw = r.take(pixels, "raw composite plane")?;
                if ch < 4 {
                    planes.push(raw.to_vec());
                }
            }
        }
        1 => {
            let total_rows = channels.checked_mul(height).context(tr!("PSD 合成图行数溢出", "PSD composite row count overflow"))?;
            let mut counts = Vec::with_capacity(total_rows);
            for _ in 0..total_rows {
                counts.push(usize::from(r.u16("composite rle row count")?));
            }
            let mut row_idx = 0usize;
            for ch in 0..channels {
                let mut plane = if ch < 4 { Vec::with_capacity(pixels) } else { Vec::new() };
                for y in 0..height {
                    let row_len = counts[row_idx];
                    row_idx += 1;
                    let packed = r.take(row_len, "composite rle row")?;
                    if ch < 4 {
                        packbits_decode(packed, width, &mut plane).with_context(|| {
                            trf!("PSD 合成图通道 {ch} 第 {y} 行 PackBits 解码失败", "PSD composite channel {ch} row {y} PackBits decode failed")
                        })?;
                    }
                }
                if ch < 4 {
                    planes.push(plane);
                }
            }
        }
        other => bail!(
            "{}",
            trf!(
                "不支持的 PSD 合成图压缩方式 {other}（仅支持 0=Raw、1=PackBits）",
                "Unsupported PSD composite compression {other} (only 0=Raw and 1=PackBits are supported)"
            )
        ),
    }

    let mut rgba = vec![0u8; pixels.checked_mul(4).context(tr!("PSD 合成图 RGBA 长度溢出", "PSD composite RGBA length overflow"))?];
    let has_alpha = planes.len() >= 4;
    for i in 0..pixels {
        rgba[i * 4] = planes[0][i];
        rgba[i * 4 + 1] = planes[1][i];
        rgba[i * 4 + 2] = planes[2][i];
        rgba[i * 4 + 3] = if has_alpha { planes[3][i] } else { 255 };
    }
    Ok(rgba)
}

/// PackBits RLE 编码单行扫描线。
fn packbits_encode(row: &[u8], out: &mut Vec<u8>) {
    let mut i = 0;
    let n = row.len();
    while i < n {
        // 统计从 `i` 起的连续相同字节数（上限 128）。
        let mut run = 1;
        while i + run < n && run < 128 && row[i + run] == row[i] {
            run += 1;
        }
        if run >= 3 {
            // 重复段：头字节为 `(1 - run) as i8 -> u8`。
            out.push((257 - run) as u8);
            out.push(row[i]);
            i += run;
            continue;
        }
        // 累积最多 128 字节的字面段，遇到 3 个及以上连续相同字节时提前截断。
        let lit_start = i;
        let mut lit_len = 0;
        while i < n && lit_len < 128 {
            if i + 2 < n && row[i] == row[i + 1] && row[i] == row[i + 2] {
                break;
            }
            i += 1;
            lit_len += 1;
        }
        out.push((lit_len - 1) as u8);
        out.extend_from_slice(&row[lit_start..lit_start + lit_len]);
    }
}

/// PackBits RLE 解码单行扫描线到 `out`，严格校验目标宽度。
fn packbits_decode(src: &[u8], expected_width: usize, out: &mut Vec<u8>) -> Result<()> {
    let start_len = out.len();
    let mut i = 0;
    while i < src.len() {
        let header = src[i] as i8;
        i += 1;
        if header == -128 {
            // PackBits 显式空操作字节（0x80）。
            continue;
        }
        if header >= 0 {
            let count = usize::from(header as u8) + 1;
            let end = i.checked_add(count).context(tr!("PackBits 字面段越界", "PackBits literal run out of bounds"))?;
            let slice = src.get(i..end).context(tr!("PackBits 字面段截断", "Truncated PackBits literal run"))?;
            ensure!((out.len() - start_len) + count <= expected_width, "{}", tr!("PackBits 解码行超出目标宽度", "PackBits decoded row exceeds expected width"));
            out.extend_from_slice(slice);
            i = end;
        } else {
            let count = usize::from((1i16 - i16::from(header)) as u8);
            let val = *src.get(i).context(tr!("PackBits 重复段缺少字节值", "Truncated PackBits repeat run"))?;
            i += 1;
            ensure!((out.len() - start_len) + count <= expected_width, "{}", tr!("PackBits 解码行超出目标宽度", "PackBits decoded row exceeds expected width"));
            out.resize(out.len() + count, val);
        }
    }
    let decoded = out.len() - start_len;
    ensure!(
        decoded == expected_width,
        "{}",
        trf!("PackBits 行解码得到 {decoded} 字节，期望 {expected_width} 字节", "PackBits row decoded {decoded} bytes, expected {expected_width}")
    );
    Ok(())
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    fn rest(&self) -> &'a [u8] {
        self.buf.get(self.pos..).unwrap_or_default()
    }

    fn take(&mut self, n: usize, what: &str) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).with_context(|| trf!("PSD 读取 {what} 时偏移溢出", "PSD offset overflow reading {what}"))?;
        let slice = self.buf.get(self.pos..end).with_context(|| trf!("PSD 数据在 {what} 处截断", "Truncated PSD at {what}"))?;
        self.pos = end;
        Ok(slice)
    }

    fn skip(&mut self, n: usize, what: &str) -> Result<()> {
        self.take(n, what)?;
        Ok(())
    }

    fn u8(&mut self, what: &str) -> Result<u8> {
        Ok(self.take(1, what)?[0])
    }

    fn u16(&mut self, what: &str) -> Result<u16> {
        let b = self.take(2, what)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn i16(&mut self, what: &str) -> Result<i16> {
        let b = self.take(2, what)?;
        Ok(i16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self, what: &str) -> Result<u32> {
        let b = self.take(4, what)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self, what: &str) -> Result<i32> {
        let b = self.take(4, what)?;
        Ok(i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_multilayer_nested_groups_cjk_and_offsets() {
        let img1: Vec<u8> = (0..(4 * 3)).flat_map(|i| [(i * 19) as u8, (i * 37) as u8, (i * 53) as u8, 255]).collect();
        let img2: Vec<u8> = vec![10, 20, 30, 128, 200, 210, 220, 0, 10, 20, 30, 128, 255, 255, 255, 255];
        let composite: Vec<u8> = (0..(16 * 12)).flat_map(|i| [(i & 0xFF) as u8, ((i * 3) & 0xFF) as u8, 99, 200]).collect();

        let doc = PsdDoc {
            width: 16,
            height: 12,
            layers: vec![
                PsdLayer {
                    name: "背景_ベース".into(),
                    kind: PsdLayerKind::Image { left: -4, top: -2, width: 4, height: 3, rgba: img1 },
                    opacity: 255,
                    visible: true,
                    blend: *b"norm",
                    layer_id: Some(101),
                    ..Default::default()
                },
                PsdLayer { name: "</Layer group>".into(), kind: PsdLayerKind::GroupDivider, flags: 0x18, ..Default::default() },
                PsdLayer { name: "</Layer group>".into(), kind: PsdLayerKind::GroupDivider, flags: 0x18, ..Default::default() },
                PsdLayer {
                    name: "表情/笑顔😊".into(),
                    kind: PsdLayerKind::Image { left: 5, top: 3, width: 2, height: 2, rgba: img2 },
                    opacity: 180,
                    visible: false,
                    blend: *b"mul ",
                    layer_id: Some(202),
                    flags: 0x02,
                    ..Default::default()
                },
                PsdLayer {
                    name: "内部差分".into(),
                    kind: PsdLayerKind::GroupClosed,
                    opacity: 220,
                    visible: true,
                    blend: *b"scrn",
                    layer_id: Some(203),
                    flags: 0x18,
                    ..Default::default()
                },
                PsdLayer {
                    name: "角色立绘组".into(),
                    kind: PsdLayerKind::GroupOpen,
                    opacity: 255,
                    visible: true,
                    blend: *b"pass",
                    layer_id: Some(204),
                    flags: 0x18,
                    ..Default::default()
                },
            ],
            composite: Some(composite),
            dpi: Some((72.0, 72.0)),
            resource_ids: vec![1005, 1057],
            ..Default::default()
        };

        let bytes = write(&doc).unwrap();
        assert!(bytes.starts_with(b"8BPS"));
        let decoded = read(&bytes).unwrap();
        assert_eq!(decoded, doc);
    }

    #[test]
    fn roundtrip_none_composite_zero_size_layer_and_blend_helpers() {
        let doc = PsdDoc {
            width: 8,
            height: 6,
            layers: vec![PsdLayer {
                name: "empty".into(),
                kind: PsdLayerKind::Image { left: 0, top: 0, width: 0, height: 0, rgba: Vec::new() },
                opacity: 128,
                visible: true,
                blend: key_to_blend("linear_dodge").unwrap(),
                layer_id: Some(1),
                ..Default::default()
            }],
            composite: None,
            ..Default::default()
        };
        let bytes = write(&doc).unwrap();
        let decoded = read(&bytes).unwrap();
        assert_eq!(decoded.layers, doc.layers);
        assert_eq!(decoded.composite, Some(vec![0u8; 8 * 6 * 4]));

        for key in [
            "pass_through",
            "normal",
            "dissolve",
            "darken",
            "multiply",
            "color_burn",
            "linear_burn",
            "darker_color",
            "lighten",
            "screen",
            "color_dodge",
            "linear_dodge",
            "lighter_color",
            "overlay",
            "soft_light",
            "hard_light",
            "vivid_light",
            "linear_light",
            "pin_light",
            "hard_mix",
            "difference",
            "exclusion",
            "subtract",
            "divide",
            "hue",
            "saturation",
            "color",
            "luminosity",
        ] {
            assert_eq!(blend_to_key(key_to_blend(key).unwrap()), key);
        }
        assert!(key_to_blend("ps_multiplicative").is_err());
        assert!(key_to_blend("unknown_blend").is_err());
    }

    #[test]
    fn packbits_edge_cases_and_raw_rgb3_psd() {
        // 覆盖超长重复段（>128）、超长字面段（>128）、交替重复与 2 字节重复及空行。
        let mut cases: Vec<Vec<u8>> =
            vec![vec![], vec![42], vec![7, 7], vec![7, 7, 7], vec![9; 128], vec![9; 300], (0..260).map(|i| (i % 251) as u8).collect()];
        let mut mixed = Vec::new();
        mixed.extend([1, 2, 3, 3, 4, 5, 5, 5, 5, 6, 7, 8, 8, 9, 9, 9]);
        cases.push(mixed);

        for row in cases {
            let mut packed = Vec::new();
            packbits_encode(&row, &mut packed);
            let mut decoded = Vec::new();
            packbits_decode(&packed, row.len(), &mut decoded).unwrap();
            assert_eq!(decoded, row);
        }

        // PackBits 空操作字节 0x80 应被干净忽略。
        let mut out = Vec::new();
        packbits_decode(&[0x80, 0x01, b'A', b'B', 0x80], 2, &mut out).unwrap();
        assert_eq!(out, b"AB");

        // 构造无图层、Raw 压缩（compression = 0）的最小 3 通道 RGB PSD。
        let mut rgb_psd = Vec::new();
        rgb_psd.extend_from_slice(b"8BPS");
        rgb_psd.extend_from_slice(&1u16.to_be_bytes());
        rgb_psd.extend_from_slice(&[0u8; 6]);
        rgb_psd.extend_from_slice(&3u16.to_be_bytes()); // 3 通道（RGB）
        rgb_psd.extend_from_slice(&1u32.to_be_bytes()); // 高 = 1
        rgb_psd.extend_from_slice(&2u32.to_be_bytes()); // 宽 = 2
        rgb_psd.extend_from_slice(&8u16.to_be_bytes());
        rgb_psd.extend_from_slice(&3u16.to_be_bytes()); // RGB 色彩模式
        rgb_psd.extend_from_slice(&0u32.to_be_bytes()); // 色彩模式数据（空）
        rgb_psd.extend_from_slice(&0u32.to_be_bytes()); // 图像资源（空）
        rgb_psd.extend_from_slice(&0u32.to_be_bytes()); // 图层段（空）
        rgb_psd.extend_from_slice(&0u16.to_be_bytes()); // 压缩方式 = 0（Raw）
        rgb_psd.extend_from_slice(&[10, 20, 30, 40, 50, 60]); // R0, R1, G0, G1, B0, B1

        let doc = read(&rgb_psd).unwrap();
        assert!(doc.layers.is_empty());
        assert_eq!(doc.composite, Some(vec![10, 30, 50, 255, 20, 40, 60, 255]));

        // 截断的 PSD 必须返回 Err 而非 panic。
        for cut in 0..rgb_psd.len() {
            let _ = read(&rgb_psd[..cut]);
        }
        assert!(read(b"NOT_A_PSD").is_err());
    }

    #[test]
    fn metadata_roundtrip_dpi_guides_and_layer_blocks() {
        let doc = PsdDoc {
            width: 32,
            height: 24,
            layers: vec![PsdLayer {
                name: "meta_layer".into(),
                kind: PsdLayerKind::Image { left: 2, top: 4, width: 2, height: 2, rgba: vec![255; 16] },
                opacity: 200,
                visible: true,
                blend: *b"over",
                layer_id: Some(77),
                clipping: true,
                flags: 0x08,
                fill_opacity: Some(150),
                sheet_color: Some(3),
                protect_flags: Some(0x8000_0007),
                ..Default::default()
            }],
            composite: None,
            dpi: Some((300.0, 150.5)),
            guides: vec![(12, false), (18, true), (-4, false)],
            alpha_channel_names: vec!["Alpha 1".into(), "Mask_UI".into()],
            ..Default::default()
        };

        let bytes = write(&doc).unwrap();
        let decoded = read(&bytes).unwrap();
        assert_eq!(decoded.dpi, Some((300.0, 150.5)));
        assert_eq!(decoded.guides, vec![(12, false), (18, true), (-4, false)]);
        assert_eq!(decoded.alpha_channel_names, vec!["Alpha 1", "Mask_UI"]);
        assert_eq!(decoded.resource_ids, vec![1005, 1006, 1032, 1057]);
        assert!(!decoded.has_icc && !decoded.has_exif && !decoded.has_xmp);
        assert_eq!(decoded.color_mode_data_len, 0);
        assert!(!decoded.has_global_mask);

        let layer = &decoded.layers[0];
        assert!(layer.clipping);
        assert_eq!(layer.flags, 0x08);
        assert_eq!(layer.fill_opacity, Some(150));
        assert_eq!(layer.sheet_color, Some(3));
        assert_eq!(layer.protect_flags, Some(0x8000_0007));
        assert!(!layer.has_user_mask);
        assert!(layer.extra_tags.is_empty());
    }

    #[test]
    fn raw_psd_resources_masks_and_extra_tags() {
        let mut psd = Vec::new();
        // 文件头：2x1 8 位 RGBA
        psd.extend_from_slice(b"8BPS");
        psd.extend_from_slice(&1u16.to_be_bytes());
        psd.extend_from_slice(&[0u8; 6]);
        psd.extend_from_slice(&4u16.to_be_bytes());
        psd.extend_from_slice(&1u32.to_be_bytes());
        psd.extend_from_slice(&2u32.to_be_bytes());
        psd.extend_from_slice(&8u16.to_be_bytes());
        psd.extend_from_slice(&3u16.to_be_bytes());

        // 非空色彩模式数据段（6 字节）
        psd.extend_from_slice(&6u32.to_be_bytes());
        psd.extend_from_slice(&[1, 2, 3, 4, 5, 6]);

        // 图像资源段：1005 (DPI 96x96)、1032 (2 条参考线)、1039 (ICC)、1058 (EXIF)、1060 (XMP)
        let mut irb = Vec::new();
        let mut push_irb = |id: u16, payload: &[u8]| {
            irb.extend_from_slice(b"8BIM");
            irb.extend_from_slice(&id.to_be_bytes());
            irb.extend_from_slice(&[0u8, 0u8]); // 空 Pascal 名（偶字节对齐）
            irb.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            irb.extend_from_slice(payload);
            if payload.len() % 2 == 1 {
                irb.push(0);
            }
        };
        let mut res = Vec::new();
        res.extend_from_slice(&(96u32 << 16).to_be_bytes());
        res.extend_from_slice(&1u16.to_be_bytes());
        res.extend_from_slice(&1u16.to_be_bytes());
        res.extend_from_slice(&(96u32 << 16).to_be_bytes());
        res.extend_from_slice(&1u16.to_be_bytes());
        res.extend_from_slice(&1u16.to_be_bytes());
        push_irb(1005, &res);

        let mut guides = Vec::new();
        guides.extend_from_slice(&1u32.to_be_bytes());
        guides.extend_from_slice(&576u32.to_be_bytes());
        guides.extend_from_slice(&576u32.to_be_bytes());
        guides.extend_from_slice(&2u32.to_be_bytes());
        guides.extend_from_slice(&(64i32 * 32).to_be_bytes());
        guides.push(0); // 垂直参考线
        guides.extend_from_slice(&(32i32 * 32).to_be_bytes());
        guides.push(1); // 水平参考线
        push_irb(1032, &guides);

        push_irb(1039, b"ICC!");
        push_irb(1058, b"EXIF");
        push_irb(1060, b"<x:xmpmeta/>");

        psd.extend_from_slice(&(irb.len() as u32).to_be_bytes());
        psd.extend_from_slice(&irb);

        // 图层与蒙版段：1 个带用户蒙版 (-2)、clipping=1、flags=0x03、iOpa (1 字节)、lclr、lspf 及未知附加块的图层
        let mut layer_info = Vec::new();
        layer_info.extend_from_slice(&1i16.to_be_bytes()); // 1 个图层
        // 矩形区域：top=0, left=0, bottom=1, right=1 (1x1)
        layer_info.extend_from_slice(&0i32.to_be_bytes());
        layer_info.extend_from_slice(&0i32.to_be_bytes());
        layer_info.extend_from_slice(&1i32.to_be_bytes());
        layer_info.extend_from_slice(&1i32.to_be_bytes());
        // 5 个通道：-1(A)、0(R)、1(G)、2(B)、-2(用户蒙版)
        layer_info.extend_from_slice(&5u16.to_be_bytes());
        for cid in [-1i16, 0, 1, 2, -2] {
            layer_info.extend_from_slice(&cid.to_be_bytes());
            layer_info.extend_from_slice(&3u32.to_be_bytes()); // 2 字节压缩标记 + 1 字节像素
        }
        layer_info.extend_from_slice(b"8BIMnorm");
        layer_info.push(210); // 不透明度
        layer_info.push(1); // 剪贴蒙版
        layer_info.push(0x03); // 标志：锁定透明 + 隐藏
        layer_info.push(0); // 填充字节

        // 附加数据区
        let mut extra = Vec::new();
        extra.extend_from_slice(&0u32.to_be_bytes()); // 图层蒙版数据长度
        extra.extend_from_slice(&0u32.to_be_bytes()); // 混合范围长度
        extra.extend_from_slice(&[1, b'X', 0, 0]); // Pascal 图层名 "X"（4 字节对齐）
        let mut push_blk = |key: &[u8; 4], body: &[u8]| {
            extra.extend_from_slice(b"8BIM");
            extra.extend_from_slice(key);
            extra.extend_from_slice(&(body.len() as u32).to_be_bytes());
            extra.extend_from_slice(body);
            if body.len() % 2 == 1 {
                extra.push(0);
            }
        };
        push_blk(b"iOpa", &[123]); // 1 字节 iOpa（偶字节对齐）
        push_blk(b"lclr", &[0, 5, 0, 0, 0, 0, 0, 0]);
        push_blk(b"lspf", &0x0000_0005u32.to_be_bytes());
        push_blk(b"lfx2", &[0, 0, 0, 0]);
        push_blk(b"TySh", &[0, 0]);
        push_blk(b"vmsk", &[0, 0]);
        push_blk(b"SoLd", &[0, 0]);

        layer_info.extend_from_slice(&(extra.len() as u32).to_be_bytes());
        layer_info.extend_from_slice(&extra);

        // 通道数据：5 个通道 ×（2 字节 Raw 压缩标记 + 1 字节像素值）
        for val in [255u8, 10, 20, 30, 128] {
            layer_info.extend_from_slice(&0u16.to_be_bytes());
            layer_info.push(val);
        }
        if layer_info.len() % 2 == 1 {
            layer_info.push(0);
        }

        let mut layer_and_mask = Vec::new();
        layer_and_mask.extend_from_slice(&(layer_info.len() as u32).to_be_bytes());
        layer_and_mask.extend_from_slice(&layer_info);
        // 非空全局图层蒙版信息（13 字节）
        layer_and_mask.extend_from_slice(&13u32.to_be_bytes());
        layer_and_mask.extend_from_slice(&[0u8; 13]);

        psd.extend_from_slice(&(layer_and_mask.len() as u32).to_be_bytes());
        psd.extend_from_slice(&layer_and_mask);

        // 合成图：Raw 压缩 4 通道 2x1
        psd.extend_from_slice(&0u16.to_be_bytes());
        psd.extend_from_slice(&[0u8; 8]);

        let doc = read(&psd).unwrap();
        assert_eq!(doc.color_mode_data_len, 6);
        assert!(doc.has_global_mask);
        assert_eq!(doc.dpi, Some((96.0, 96.0)));
        assert_eq!(doc.guides, vec![(64, false), (32, true)]);
        assert!(doc.has_icc && doc.has_exif && doc.has_xmp);
        assert_eq!(doc.resource_ids, vec![1005, 1032, 1039, 1058, 1060]);
        assert_eq!(doc.layers.len(), 1);
        let l = &doc.layers[0];
        assert!(l.clipping);
        assert!(!l.visible);
        assert_eq!(l.flags, 0x03);
        assert!(l.has_user_mask);
        assert_eq!(l.fill_opacity, Some(123));
        assert_eq!(l.sheet_color, Some(5));
        assert_eq!(l.protect_flags, Some(5));
        assert_eq!(l.extra_tags, vec!["lfx2", "TySh", "vmsk", "SoLd"]);
    }
}
