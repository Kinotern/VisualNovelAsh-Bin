//! BGI `BF_Movie`（BM 动画）解析、帧序列解码与完整重建编码。
//! 复用 `images::decode_v2_frame_into` 与 `images::encode_v2_frame`（增量块覆盖上一帧画布），
//! 支持导出 `frames.toml` + `frame_000.png…` 并自由修改帧图像、改尺寸、增删改序后无损回封。

use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use vnab_core::browse::Frame;
use vnab_core::inspect::{InspectReport, MetaSection, hex_preview};

pub const BM_MAGIC: &[u8; 8] = b"BF_Movie";
pub const FRAMES_TOML: &str = "frames.toml";

/// `BF_Movie` 帧序列清单（`frames.toml`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FramesManifest {
    pub format: String,
    pub fps: u32,
    pub bpp: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    pub frames: Vec<String>,
}

/// `BF_Movie` 头部与帧偏移索引。
#[derive(Debug, Clone)]
pub struct MovieInfo {
    pub version: u32,
    pub width: u32,
    pub height: u32,
    pub bpp: u16,
    pub surface_format: u32,
    pub fps: u32,
    pub declared_frames: u32,
    pub quant: [u8; 128],
    pub frame_offsets: Vec<usize>,
}

#[must_use]
pub fn is_bm(data: &[u8]) -> bool {
    data.len() >= 196 && data.starts_with(BM_MAGIC)
}

/// 解析 `BF_Movie` 192 字节头与帧偏移表。
pub fn parse_info(data: &[u8]) -> Result<MovieInfo> {
    ensure!(is_bm(data), "{}", tr!("不是完整的 BF_Movie 文件", "not a complete BF_Movie file"));
    let version = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let width = u32::from_le_bytes([data[20], data[21], data[22], data[23]]);
    let height = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let bpp = u32::from_le_bytes([data[28], data[29], data[30], data[31]]);
    let surface_format = u32::from_le_bytes([data[32], data[33], data[34], data[35]]);
    let fps = u32::from_le_bytes([data[36], data[37], data[38], data[39]]);
    let declared_frames = u32::from_le_bytes([data[40], data[41], data[42], data[43]]);
    ensure!(width > 0 && height > 0 && matches!(bpp, 24 | 32), "{}", tr!("BM 动画尺寸或位深无效", "invalid BM movie dimensions or bit depth"));
    let first_off = u32::from_le_bytes([data[192], data[193], data[194], data[195]]) as usize;
    ensure!(
        first_off >= 196 && first_off <= data.len() && (first_off - 192).is_multiple_of(4),
        "{}",
        tr!("BM 动画帧偏移表无效", "invalid BM movie frame offset table")
    );
    let count = (first_off - 192) / 4;
    let mut offsets = Vec::with_capacity(count);
    for i in 0..count {
        let p = 192 + i * 4;
        offsets.push(u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]) as usize);
    }
    ensure!(
        offsets.windows(2).all(|w| w[0] < w[1]) && offsets.last().is_some_and(|&o| o < data.len()),
        "{}",
        tr!("BM 动画帧偏移超出文件边界", "BM movie frame offsets out of range")
    );
    let mut quant = [0u8; 128];
    quant.copy_from_slice(&data[64..192]);
    Ok(MovieInfo {
        version,
        width,
        height,
        bpp: bpp as u16,
        surface_format,
        fps: if fps == 0 { 30 } else { fps },
        declared_frames,
        quant,
        frame_offsets: offsets,
    })
}

/// 逐帧解码 `BF_Movie`（支持 `max_frames` 上限以防预览超长动画占用过多内存）。
pub fn decode_frames(data: &[u8], max_frames: Option<usize>) -> Result<(MovieInfo, Vec<Frame>)> {
    let info = parse_info(data)?;
    let (w, h) = (info.width as usize, info.height as usize);
    let count = max_frames.map_or(info.frame_offsets.len(), |lim| lim.min(info.frame_offsets.len()));
    let delay_ms = (1000u32 / info.fps.max(1)).max(1);
    let mut canvas = vec![0u8; w * h * 4];
    if info.bpp == 24 {
        for px in canvas.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    let mut frames = Vec::with_capacity(count);
    for i in 0..count {
        let start = info.frame_offsets[i];
        let end = info.frame_offsets.get(i + 1).copied().unwrap_or(data.len());
        if end > start {
            crate::images::decode_v2_frame_into(&data[start..end], &info.quant, w, h, info.bpp, &mut canvas, i > 0)?;
        }
        frames.push(Frame { width: info.width, height: info.height, channels: 4, pixels: canvas.clone(), delay_ms });
    }
    Ok((info, frames))
}

/// 生成 `BF_Movie` 的结构化检视报告（含版本、表面格式、声明/实际帧数、预览截断告警与未解析保留字节）。
#[must_use]
pub fn inspect(data: &[u8], info: &MovieInfo, preview_limit: Option<usize>) -> InspectReport {
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("engine", tr!("BF_Movie 动画头", "BF_Movie Header"));
    let raw_fps = data.get(36..40).map_or(info.fps, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]));
    hdr.push(tr!("格式版本", "Version"), format!("{} (0x{:X})", info.version, info.version));
    hdr.push(tr!("画面尺寸", "Dimensions"), format!("{}×{}", info.width, info.height));
    hdr.push(tr!("位深", "Bit depth"), format!("{} bpp", info.bpp));
    hdr.push(tr!("表面格式", "Surface format"), format!("0x{:08X} ({})", info.surface_format, info.surface_format));
    if raw_fps == 0 {
        hdr.push_detail(
            tr!("帧率", "Frame rate"),
            format!("{} fps", info.fps),
            tr!("头部原始值为 0，按默认 30 fps 播放", "Raw header value is 0; defaulting to 30 fps"),
        );
    } else {
        hdr.push(tr!("帧率", "Frame rate"), format!("{} fps", info.fps));
    }
    hdr.push(tr!("声明帧数", "Declared frames"), info.declared_frames.to_string());
    hdr.push(tr!("偏移表帧数", "Indexed frames"), info.frame_offsets.len().to_string());
    if info.declared_frames as usize != info.frame_offsets.len() {
        let msg = trf!(
            "声明帧数（{}）与帧偏移表条目数（{}）不一致",
            "Declared frame count ({}) differs from frame offset table count ({})",
            info.declared_frames,
            info.frame_offsets.len()
        );
        hdr.push_warn(tr!("帧数差异", "Frame count mismatch"), &msg, None);
        rep.warnings.push(msg);
    }
    if let Some(lim) = preview_limit
        && (info.frame_offsets.len() > lim || info.declared_frames as usize > lim)
    {
        let total = info.frame_offsets.len().max(info.declared_frames as usize);
        let msg = trf!(
            "预览仅解码前 {lim} 帧（共 {total} 帧）；完整帧序列请使用导出功能",
            "Preview capped at first {lim} of {total} frames; export for the full sequence"
        );
        hdr.push_warn(tr!("预览截断", "Preview cap"), &msg, None);
        rep.warnings.push(msg);
    }
    rep.color_summary = Some(if info.bpp == 32 { "RGBA/8 (YCbCr 8×8 DCT + Alpha)" } else { "RGB/8 (YCbCr 8×8 DCT)" }.to_owned());
    rep.push_section(hdr);

    let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
    for (label, s, e) in [("0x08..0x10 (8..16)", 8usize, 16usize), ("0x2C..0x40 (44..64)", 44usize, 64usize)] {
        if let Some(slice) = data.get(s..e)
            && slice.iter().any(|&b| b != 0)
        {
            let hex = hex_preview(slice, 32);
            let msg = trf!("{} 存在非零未解析字节（{} B）", "Non-zero unparsed bytes at {} ({} B)", label, slice.len());
            unk.push_warn(label, hex, Some(msg.clone()));
            rep.warnings.push(msg);
        }
    }
    rep.push_section(unk);
    rep
}

/// 将已解封装的 `BF_Movie` 导出到目录：`frames.toml` + `frame_000.png…`。
pub fn export_to_dir(unwrapped: &[u8], dir: &Path) -> Result<(MovieInfo, usize)> {
    let (info, frames) = decode_frames(unwrapped, None)?;
    let mut names = Vec::with_capacity(frames.len());
    for (fi, frame) in frames.iter().enumerate() {
        let name = format!("frame_{fi:03}.png");
        let png = crate::images::to_png(frame)?;
        vnab_core::fsx::write(&dir.join(&name), &png)?;
        names.push(name);
    }
    let manifest =
        FramesManifest { format: "BF_Movie".to_owned(), fps: info.fps, bpp: info.bpp, width: Some(info.width), height: Some(info.height), frames: names };
    let toml_text = toml::to_string_pretty(&manifest).context("serialize frames.toml")?;
    vnab_core::fsx::write(&dir.join(FRAMES_TOML), toml_text.as_bytes())?;
    Ok((info, frames.len()))
}

/// 将一组尺寸一致的 RGBA [`Frame`] 编码为 `BF_Movie` 二进制（保留原模板中的版本、量化表与保留字段）。
pub fn encode_frames(frames: &[Frame], fps: u32, bpp: u16, template: Option<&[u8]>) -> Result<Vec<u8>> {
    ensure!(!frames.is_empty(), "{}", tr!("BM 动画至少需要 1 帧", "BM movie requires at least 1 frame"));
    ensure!(matches!(bpp, 24 | 32), "{}", trf!("BM 动画位深必须为 24 或 32，实际为 {bpp}", "BM movie bpp must be 24 or 32, got {bpp}"));
    let width = frames[0].width;
    let height = frames[0].height;
    ensure!(width > 0 && height > 0, "{}", tr!("BM 动画尺寸必须大于 0", "BM movie dimensions must be positive"));
    for (i, f) in frames.iter().enumerate() {
        ensure!(
            f.width == width && f.height == height,
            "{}",
            trf!(
                "第 {i} 帧尺寸（{}x{}）与首帧（{width}x{height}）不一致",
                "frame {i} dimensions ({}x{}) differ from first frame ({width}x{height})",
                f.width,
                f.height
            )
        );
    }

    let mut hdr = [0u8; 192];
    let mut quant = [2u8; 128];
    if let Some(t) = template.filter(|t| is_bm(t)) {
        hdr.copy_from_slice(&t[..192]);
        quant.copy_from_slice(&t[64..192]);
        for q in &mut quant {
            if *q == 0 {
                *q = 1;
            }
        }
    } else {
        hdr[..8].copy_from_slice(BM_MAGIC);
        hdr[16..20].copy_from_slice(&1u32.to_le_bytes());
    }
    hdr[..8].copy_from_slice(BM_MAGIC);
    hdr[20..24].copy_from_slice(&width.to_le_bytes());
    hdr[24..28].copy_from_slice(&height.to_le_bytes());
    hdr[28..32].copy_from_slice(&u32::from(bpp).to_le_bytes());
    hdr[36..40].copy_from_slice(&fps.max(1).to_le_bytes());
    let declared_frames =
        u32::try_from(frames.len()).map_err(|_| anyhow::anyhow!("{}", tr!("BM 动画帧数超出 32 位上限", "BM movie frame count exceeds u32 limit")))?;
    hdr[40..44].copy_from_slice(&declared_frames.to_le_bytes());
    hdr[64..192].copy_from_slice(&quant);

    let mut encoded_frames = Vec::with_capacity(frames.len());
    let mut prev_rgba: Option<Vec<u8>> = None;
    for frame in frames {
        let cur_rgba = frame.to_rgba()?;
        let body = crate::images::encode_v2_frame(frame, bpp, &quant, prev_rgba.as_deref())?;
        encoded_frames.push(body);
        prev_rgba = Some(cur_rgba);
    }

    let table_len = frames.len() * 4;
    let first_off = 192 + table_len;
    let total_payload: usize = encoded_frames.iter().map(Vec::len).sum();
    let mut out = Vec::with_capacity(first_off + total_payload);
    out.extend_from_slice(&hdr);
    let mut cur_off = first_off;
    for body in &encoded_frames {
        let off_u32 = u32::try_from(cur_off).map_err(|_| anyhow::anyhow!("{}", tr!("BM 动画超出 32 位偏移范围", "BM movie exceeds 32-bit offset range")))?;
        out.extend_from_slice(&off_u32.to_le_bytes());
        cur_off += body.len();
    }
    for body in &encoded_frames {
        out.extend_from_slice(body);
    }
    Ok(out)
}

/// 从包含 `frames.toml`（或按文件名排序的 `*.png`）的目录重建 `BF_Movie`，
/// 若提供原始成员则自动沿用量化表、保留头字段与外层 DSC/BSE/SDC 封装。
pub fn encode_from_dir(dir: &Path, original_member: Option<&[u8]>) -> Result<Vec<u8>> {
    let (template_unwrapped, wrapper) = match original_member {
        Some(orig) => {
            let (u, w) = crate::codec::unwrap_layer(orig)?;
            (Some(u), w)
        }
        None => (None, crate::codec::Wrapper::None),
    };
    let template_info = template_unwrapped.as_deref().and_then(|u| parse_info(u).ok());

    let manifest_path = dir.join(FRAMES_TOML);
    let (fps, bpp, frame_files): (u32, u16, Vec<String>) = if manifest_path.is_file() {
        let text = vnab_core::fsx::read_text(&manifest_path)?;
        let manifest: FramesManifest =
            toml::from_str(&text).with_context(|| trf!("无法解析动画帧清单 {}", "cannot parse movie manifest {}", manifest_path.display()))?;
        ensure!(manifest.format == "BF_Movie", "{}", tr!("frames.toml 的 format 必须为 BF_Movie", "frames.toml format must be BF_Movie"));
        ensure!(!manifest.frames.is_empty(), "{}", tr!("frames.toml 中的 frames 列表不能为空", "frames list in frames.toml cannot be empty"));
        (manifest.fps.max(1), manifest.bpp, manifest.frames)
    } else {
        let mut pngs: Vec<String> = std::fs::read_dir(dir)
            .with_context(|| dir.display().to_string())?
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let p = e.path();
                if p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("png")) { e.file_name().into_string().ok() } else { None }
            })
            .collect();
        pngs.sort();
        ensure!(!pngs.is_empty(), "{}", trf!("目录 {} 中没有找到 frames.toml 或 PNG 帧文件", "no frames.toml or PNG frames found in {}", dir.display()));
        let fps = template_info.as_ref().map_or(30, |i| i.fps);
        let bpp = template_info.as_ref().map_or(32, |i| i.bpp);
        (fps, bpp, pngs)
    };

    let mut frames = Vec::with_capacity(frame_files.len());
    for rel in &frame_files {
        let path = vnab_core::workplace::join_member(dir, rel)?;
        let bytes = vnab_core::fsx::read(&path)?;
        frames.push(crate::images::decode_png(&bytes)?);
    }

    let bm_bytes = encode_frames(&frames, fps, bpp, template_unwrapped.as_deref())?;
    crate::codec::wrap_layer(&bm_bytes, &wrapper)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_frame(w: u32, h: u32, r: u8, g: u8, b: u8, a: u8) -> Frame {
        let mut pixels = Vec::with_capacity((w * h * 4) as usize);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&[r, g, b, a]);
        }
        Frame { width: w, height: h, channels: 4, pixels, delay_ms: 0 }
    }

    #[test]
    fn bm_export_edit_resize_reorder_add_delete_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("vnab-bgi-bm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let f0 = make_frame(16, 16, 200, 40, 40, 255);
        let f1 = make_frame(16, 16, 200, 40, 40, 255); // 完全相同的差分帧，用于验证零差异保护
        let f2 = make_frame(16, 16, 40, 180, 220, 128);
        let bm_raw = encode_frames(&[f0, f1, f2], 24, 32, None).unwrap();
        let bm_wrapped = crate::codec::encode_dsc(&bm_raw, None).unwrap();

        let (info, count) = export_to_dir(&bm_raw, &tmp).unwrap();
        assert_eq!((info.width, info.height, info.fps, info.bpp, count), (16, 16, 24, 32, 3));
        assert!(tmp.join(FRAMES_TOML).is_file());

        // 编辑：所有帧缩放到 24x16，删除 frame_001，新增 frame_extra，重排并改帧率为 60 fps
        let r0 = make_frame(24, 16, 30, 210, 50, 255);
        let r1 = make_frame(24, 16, 50, 60, 230, 200);
        let r2 = make_frame(24, 16, 240, 220, 20, 255);
        std::fs::write(tmp.join("frame_000.png"), crate::images::to_png(&r0).unwrap()).unwrap();
        std::fs::write(tmp.join("frame_002.png"), crate::images::to_png(&r1).unwrap()).unwrap();
        std::fs::write(tmp.join("frame_extra.png"), crate::images::to_png(&r2).unwrap()).unwrap();
        let manifest = FramesManifest {
            format: "BF_Movie".to_owned(),
            fps: 60,
            bpp: 32,
            width: Some(24),
            height: Some(16),
            frames: vec!["frame_extra.png".into(), "frame_002.png".into(), "frame_000.png".into()],
        };
        std::fs::write(tmp.join(FRAMES_TOML), toml::to_string_pretty(&manifest).unwrap()).unwrap();

        let rebuilt_wrapped = encode_from_dir(&tmp, Some(&bm_wrapped)).unwrap();
        let (rebuilt_unwrapped, wrap) = crate::codec::unwrap_layer(&rebuilt_wrapped).unwrap();
        assert!(!wrap.is_none());
        let (info2, frames2) = decode_frames(&rebuilt_unwrapped, None).unwrap();
        assert_eq!((info2.width, info2.height, info2.fps, info2.bpp, frames2.len()), (24, 16, 60, 32, 3));
        // 帧 0 偏黄 (240, 220, 20)，帧 1 偏蓝且 alpha 为 200，帧 2 偏绿
        assert!(frames2[0].pixels[0] > 200 && frames2[0].pixels[1] > 180 && frames2[0].pixels[2] < 60);
        assert_eq!(frames2[1].pixels[3], 200);
        assert!(frames2[2].pixels[1] > 180 && frames2[2].pixels[0] < 60);

        // inspect 报告：预览截断警告与非零未解析头字节告警。
        let mut bm_dirty = bm_raw.clone();
        bm_dirty[10] = 0x77;
        bm_dirty[50] = 0x88;
        let rep = inspect(&bm_dirty, &info, Some(2));
        assert!(rep.warnings.len() >= 3, "{:?}", rep.warnings);
        assert!(rep.sections.iter().any(|s| s.id == "unknown" && s.rows.len() == 2));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
