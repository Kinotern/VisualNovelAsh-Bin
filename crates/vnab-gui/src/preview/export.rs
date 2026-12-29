//! 预览内容导出：当前帧/首帧 PNG、全部帧序列、遵循当前播放时序（程序或固定帧率、倍速、循环）的动画 GIF，
//! 以及带 BOM 的 UTF-8 文本。
//!
//! 菜单调用 [`export_items`] 获取可导出项，选定路径后调用 [`export_job`] + 后台 [`ExportJob::run`]。
//! [`ExportKind::wants_folder`] 指示目标路径是目录还是单文件。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, bail, ensure};
use gpui::{prelude::*, *};
use vnab_core::Task;
use vnab_core::browse::{Body, Content, Frame};
use vnab_core::log::{Cat, Line};
use vnab_media::transcode::{AudioFormat, VideoAudioChoice, VideoFormat};

use super::Preview;
#[cfg(test)]
use super::anim::Clock;
use crate::app::Browser;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportKind {
    /// 当前画面帧（PNG）。
    CurrentFrame,
    /// 首帧（静态图即整图，PNG）。
    FirstFrame,
    /// 全部帧（按 `<名>_0000.png`… 输出到目录）。
    AllFrames,
    /// 遵循当前播放时序的动画 GIF。
    Gif,
    /// 带 BOM 的 UTF-8 文本正文。
    Text,
    /// 声音：常见格式转码（WAV 无损浮点 / FLAC 无损 / MP3 / M4A / OGG）。
    Audio(AudioFormat),
    /// 影片：常见格式转码（MP4 / MKV，自动保留所选音轨或当前外挂配乐）。
    Video(VideoFormat),
    /// 字体：SFNT / TTC 字节（`.ttf` / `.otf` / `.ttc` / `.otc`）。
    Font,
    /// 分层图：按图层面板里现在的显隐合成的整图，PNG。
    Shown,
    /// 分层图：一层自己的图（图自己的大小），PNG。
    Layer(usize),
    /// 分层图：全部有像素的图层，`<序号>_<名字>.png`… 导出到一个文件夹。
    AllLayers,
    /// Live2D：导出当前姿态渲染画面 PNG。
    Live2dPng,
    /// Live2D：导出原始 `.l2d` 包。
    Live2dPackage,
    MeshObj,
}

/// 清洗导出文件名中的非法 Windows 字符（含 `>`、`:` 等虚拟路径分隔符）。
#[must_use]
pub fn sanitize_file_name(raw: &str) -> String {
    let leaf = raw.rsplit(['\\', '/', '>']).next().unwrap_or(raw);
    let bad = |ch: char| matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'..='\x1F');
    let cleaned: String = leaf.chars().map(|ch| if bad(ch) { '_' } else { ch }).collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() { "export".to_owned() } else { trimmed.to_owned() }
}

impl ExportKind {
    /// 导出目标是否为目录（否则为单文件）。
    #[must_use]
    pub fn wants_folder(self) -> bool {
        matches!(self, Self::AllFrames | Self::AllLayers)
    }

    #[must_use]
    pub fn extension(self) -> &'static str {
        match self {
            Self::CurrentFrame | Self::FirstFrame | Self::AllFrames | Self::Shown | Self::Layer(_) | Self::AllLayers | Self::Live2dPng => "png",
            Self::Gif => "gif",
            Self::Text => "txt",
            Self::Audio(fmt) => fmt.extension(),
            Self::Video(fmt) => fmt.extension(),
            Self::Font => "ttf",
            Self::Live2dPackage => "l2d",
            Self::MeshObj => "obj",
        }
    }
}

/// 返回当前预览可用的导出项列表 `(标签, 说明, 类型)`。
#[must_use]
pub fn export_items(p: &Preview) -> Vec<(String, String, ExportKind)> {
    let has_video_score = p.video.as_ref().is_some_and(|v| v.music_audio.is_some());
    let mut out = export_items_for(
        &p.content.body,
        p.font.as_ref().map(|fv| fv.file.as_ref()),
        p.clock.animated(),
        p.clock.frame,
        p.layers.as_ref().and_then(|s| s.selected),
        p.live2d.as_ref().is_some_and(|l| l.current_frame().is_some()),
        has_video_score,
    );
    if matches!(p.content.body, Body::Text { .. }) && p.content.merged.as_deref().and_then(|m| m.body.frames()).is_some_and(|f| !f.is_empty()) {
        out.push((tr!("导出合成预览 PNG…", "Export composed preview as PNG…").to_owned(), String::new(), ExportKind::FirstFrame));
    }
    out
}

fn export_items_for(
    body: &Body, font: Option<&super::font::Analysis>, animated: bool, frame: usize, selected_layer: Option<usize>, has_live2d_frame: bool,
    has_video_score: bool,
) -> Vec<(String, String, ExportKind)> {
    let mut out = Vec::new();
    // 字体预览优先判别：提供字体文件导出，绝不提供无意义的“导出为 UTF-8 文本…”。
    if let Some(res) = font {
        if let Ok(a) = res {
            out.push((trf!("导出字体文件（.{}）…", "Export font (.{})…", a.file.suggested_ext()), String::new(), ExportKind::Font));
        }
        return out;
    }
    match body {
        Body::Layered(l) => {
            out.push((tr!("导出当前显示的整图 PNG…", "Export the picture as shown as PNG…").to_owned(), String::new(), ExportKind::Shown));
            let selected = selected_layer.and_then(|i| l.layers.get(i).map(|x| (i, x)));
            if let Some((i, x)) = selected.filter(|(_, x)| x.pixels) {
                out.push((trf!("导出这一层（{}）PNG…", "Export this layer ({}) as PNG…", x.name), String::new(), ExportKind::Layer(i)));
            }
            let pixel_layers = l.layers.iter().filter(|x| x.pixels).count();
            if pixel_layers > 0 {
                out.push((
                    if vnab_core::i18n::zh() {
                        format!("导出全部图层 PNG（{pixel_layers} 层）…")
                    } else {
                        format!("Export all layers as PNG ({pixel_layers} {})…", vnab_core::log::noun(pixel_layers, "layers"))
                    },
                    String::new(),
                    ExportKind::AllLayers,
                ));
            }
        }
        Body::Image(frames) | Body::Animation { frames, .. } if !frames.is_empty() => {
            if animated && frames.len() > 1 {
                out.push((
                    trf!("导出当前帧 PNG（第 {} 帧）…", "Export the current frame as PNG (frame {})…", frame + 1),
                    String::new(),
                    ExportKind::CurrentFrame,
                ));
                out.push((tr!("导出第一帧 PNG…", "Export the first frame as PNG…").to_owned(), String::new(), ExportKind::FirstFrame));
                out.push((
                    if vnab_core::i18n::zh() {
                        format!("导出全部帧 PNG（{} 帧）…", frames.len())
                    } else {
                        format!("Export all frames as PNG ({} {})…", frames.len(), vnab_core::log::noun(frames.len(), "frames"))
                    },
                    String::new(),
                    ExportKind::AllFrames,
                ));
            } else {
                out.push((tr!("导出为 PNG…", "Export as PNG…").to_owned(), String::new(), ExportKind::FirstFrame));
            }
            if animated {
                out.push((tr!("导出动画 GIF（按当前播放方式）…", "Export an animated GIF (current timing)…").to_owned(), String::new(), ExportKind::Gif));
            }
        }
        Body::Text { .. } | Body::Info(_) => {
            out.push((tr!("导出为 UTF-8 文本…", "Export as UTF-8 text…").to_owned(), String::new(), ExportKind::Text));
        }
        Body::Audio(_) => {
            for fmt in AudioFormat::ALL {
                out.push((fmt.export_label().to_owned(), fmt.short_note().to_owned(), ExportKind::Audio(fmt)));
            }
        }
        Body::Video(_) => {
            let note = if has_video_score { tr!("H.264 + AAC · 含当前配乐", "H.264 + AAC · with score") } else { VideoFormat::Mp4.short_note() };
            for fmt in VideoFormat::ALL {
                out.push((fmt.export_label().to_owned(), note.to_owned(), ExportKind::Video(fmt)));
            }
        }
        Body::Mesh(_) => out.push((tr!("导出模型 OBJ…", "Export mesh as OBJ…").to_owned(), "UV0".into(), ExportKind::MeshObj)),
        Body::Live2d(_) => {
            if has_live2d_frame {
                out.push((tr!("导出当前姿态 PNG…", "Export current pose as PNG…").to_owned(), String::new(), ExportKind::Live2dPng));
            }
            out.push((tr!("导出原 .l2d 包…", "Export original .l2d package…").to_owned(), String::new(), ExportKind::Live2dPackage));
        }
        _ => {}
    }
    out
}

/// 自包含的导出任务载荷（可在工作线程执行）。
pub struct ExportJob {
    content: Arc<Content>,
    kind: ExportKind,
    frame: usize,
    timing: GifTiming,
    /// 编辑模式下的修改文本（有改动时优先于原文本导出）。
    lines: Option<Vec<String>>,
    /// 分层图：各层自己的显示状态（点导出时的）。
    own: Vec<bool>,
    /// Live2D：当前姿态帧（点导出时的画面）。
    live2d_frame: Option<Arc<Frame>>,
    /// 字体预览解析结果（用于导出 SFNT / TTC）。
    font: Option<Arc<super::font::Analysis>>,
    /// 影片预览当前选中的音轨或外挂配乐。
    video_audio: Option<VideoAudioChoice>,
}

/// 为当前预览构造导出任务；`kind` 不适用时返回 `None`。
#[must_use]
pub fn export_job(p: &Preview, kind: ExportKind) -> Option<ExportJob> {
    // 单层：有自己的图的哪一层都行（右键菜单里的那一层不一定是选中的）。
    let layer = match (kind, &p.content.body) {
        (ExportKind::Layer(i), Body::Layered(l)) => l.layers.get(i).is_some_and(|x| x.pixels),
        _ => false,
    };
    let video_audio = p.video.as_ref().map(|v| {
        if let Some(a) = &v.music_audio {
            VideoAudioChoice::External { audio: a.clone(), looping: v.music_loop }
        } else {
            VideoAudioChoice::Container(v.audio_track)
        }
    });
    (layer || export_items(p).iter().any(|(_, _, k)| *k == kind)).then(|| ExportJob {
        content: p.content.clone(),
        kind,
        frame: p.clock.frame,
        timing: p.clock.sequence(),
        lines: p.dirty.then(|| p.lines.clone()),
        own: p.layers.as_ref().map(|s| s.own.clone()).unwrap_or_default(),
        live2d_frame: p.live2d.as_ref().and_then(|l| l.current_frame()),
        font: p.font.as_ref().map(|fv| fv.file.clone()),
        video_audio,
    })
}

impl ExportJob {
    /// 建议的默认输出文件名或目录名。
    #[must_use]
    pub fn file_name(&self) -> String {
        let base = sanitize_file_name(&self.content.name);
        let stem = Path::new(&base).file_stem().map_or_else(|| base.clone(), |s| s.to_string_lossy().into_owned());
        let stem = sanitize_file_name(&stem);
        match self.kind {
            ExportKind::CurrentFrame => format!("{stem}_{:04}.png", self.frame),
            ExportKind::AllFrames | ExportKind::AllLayers => stem,
            ExportKind::Layer(i) => layer_file_name(&self.content, i),
            ExportKind::Font => {
                let ext = self.font.as_deref().and_then(|r| r.as_ref().ok()).map_or(ExportKind::Font.extension(), |a| a.file.suggested_ext());
                format!("{stem}.{ext}")
            }
            k => format!("{stem}.{}", k.extension()),
        }
    }

    fn frames(&self) -> &[Frame] {
        match &self.content.body {
            Body::Image(f) | Body::Animation { frames: f, .. } => f,
            Body::Text { .. } => self.content.merged.as_deref().and_then(|m| m.body.frames()).unwrap_or(&[]),
            _ => &[],
        }
    }

    pub fn run(&self, path: &Path, task: &Task) -> Result<String> {
        let frames = self.frames();
        match self.kind {
            ExportKind::CurrentFrame | ExportKind::FirstFrame => {
                let i = if self.kind == ExportKind::CurrentFrame { self.frame } else { 0 };
                let f = frames.get(i).context(tr!("没有图片", "No images"))?;
                write_png(f, path)?;
                Ok(String::new())
            }
            ExportKind::AllFrames => {
                vnab_core::fsx::create_dir(path)?;
                let stem = self.file_name();
                for (i, f) in frames.iter().enumerate() {
                    write_png(f, &path.join(format!("{stem}_{i:04}.png")))?;
                }
                Ok(if vnab_core::i18n::zh() {
                    format!("{} 帧", vnab_core::log::count(frames.len()))
                } else {
                    format!("{} {}", vnab_core::log::count(frames.len()), vnab_core::log::noun(frames.len(), "frames"))
                })
            }
            ExportKind::Gif => {
                let (bytes, summary) = gif_with_timing(frames, &self.timing)?;
                vnab_core::fsx::write(path, &bytes)?;
                Ok(summary)
            }
            ExportKind::Shown | ExportKind::Layer(_) => {
                let Body::Layered(l) = &self.content.body else { bail!(tr!("不是分层图", "Not a layered picture")) };
                let f = match self.kind {
                    ExportKind::Layer(i) => l.source.layer(i)?,
                    _ => l.source.compose(&self.own)?,
                };
                write_png(&f, path)?;
                Ok(format!("{}×{}", f.width, f.height))
            }
            ExportKind::AllLayers => {
                let Body::Layered(l) = &self.content.body else { bail!(tr!("不是分层图", "Not a layered picture")) };
                vnab_core::fsx::create_dir(path)?;
                let mut n = 0usize;
                for (i, layer) in l.layers.iter().enumerate() {
                    if !layer.pixels {
                        continue;
                    }
                    let f = l.source.layer(i)?;
                    write_png(&f, &path.join(layer_png_name(i, &layer.name)))?;
                    n += 1;
                }
                ensure!(n > 0, "{}", tr!("没有可导出的图层", "No layers to export"));
                Ok(vnab_core::log::items(n, "个图层", "layers"))
            }
            ExportKind::Audio(fmt) => {
                let Body::Audio(a) = &self.content.body else { bail!(tr!("不是声音", "Not a sound")) };
                vnab_media::transcode::encode_audio_to_path(a, fmt, path, task)
            }
            ExportKind::Video(fmt) => {
                let Body::Video(src) = &self.content.body else { bail!(tr!("不是影片", "Not a video")) };
                let audio = self.video_audio.clone().unwrap_or(VideoAudioChoice::Container(None));
                vnab_media::transcode::transcode_video_to_path(src, fmt, audio, path, task)
            }
            ExportKind::Font => {
                let font = self.font.as_deref().and_then(|r| r.as_ref().ok()).context(tr!("没有可导出的字体数据", "No font data to export"))?;
                let bytes = font.file.sfnt_bytes()?;
                vnab_core::fsx::write(path, &bytes)?;
                Ok(vnab_core::log::size(bytes.len() as u64))
            }
            ExportKind::Text => {
                let lines: Vec<String> = match (&self.lines, &self.content.body) {
                    (Some(l), _) => l.clone(),
                    (None, Body::Text { lines, .. } | Body::Info(lines)) => lines.clone(),
                    _ => bail!(tr!("没有文本", "No text")),
                };
                vnab_core::fsx::write(path, &text_bytes(&lines))?;
                Ok(String::new())
            }
            ExportKind::Live2dPng => {
                let f = self.live2d_frame.as_ref().context(tr!("没有可导出的 Live2D 画面", "No Live2D frame to export"))?;
                write_png(f, path)?;
                Ok(format!("{}×{}", f.width, f.height))
            }
            ExportKind::MeshObj => {
                let Body::Mesh(mesh) = &self.content.body else { bail!("No mesh") };
                let bytes = mesh.obj(task)?;
                vnab_core::fsx::write(path, &bytes)?;
                Ok(vnab_core::log::size(bytes.len() as u64))
            }
            ExportKind::Live2dPackage => {
                let Body::Live2d(l) = &self.content.body else { bail!(tr!("不是 Live2D 包", "Not a Live2D package")) };
                vnab_core::fsx::write(path, &l.bytes)?;
                Ok(vnab_core::log::size(l.bytes.len() as u64))
            }
        }
    }
}

/// 单层导出的文件名：`<序号>_<名字>.png`（序号三位，同命令行；名字里不能当文件名的字符换成 `_`）。
#[must_use]
pub fn layer_png_name(i: usize, name: &str) -> String {
    let bad = |ch: char| matches!(ch, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0'..='\x1F');
    let safe: String = name.chars().map(|ch| if bad(ch) { '_' } else { ch }).collect();
    format!("{i:03}_{safe}.png")
}

fn layer_file_name(c: &Content, i: usize) -> String {
    let name = match &c.body {
        Body::Layered(l) => l.layers.get(i).map(|x| x.name.as_str()).unwrap_or_default(),
        _ => "",
    };
    layer_png_name(i, name)
}

/// 编码为带 BOM 与 CRLF 换行的 UTF-8 字节。
#[must_use]
pub fn text_bytes(lines: &[String]) -> Vec<u8> {
    let mut out = b"\xEF\xBB\xBF".to_vec();
    for l in lines {
        out.extend_from_slice(l.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out
}

pub(crate) fn write_png(f: &Frame, path: &Path) -> Result<()> {
    let img = ::image::RgbaImage::from_raw(f.width, f.height, f.to_rgba()?).context(tr!("图像尺寸无效", "Invalid image size"))?;
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, ::image::ImageFormat::Png)?;
    vnab_core::fsx::write(path, buf.get_ref())
}

/// 按 `clock` 时序将帧序列编码为 GIF，返回字节数据与摘要（帧数、总时长、是否循环）。
type GifTiming = (Vec<(Option<usize>, f64)>, bool);

#[cfg(test)]
fn gif_bytes(frames: &[Frame], clock: &Clock) -> Result<(Vec<u8>, String)> {
    gif_with_timing(frames, &clock.sequence())
}

fn gif_with_timing(frames: &[Frame], (seq, looping): &GifTiming) -> Result<(Vec<u8>, String)> {
    let looping = *looping;
    if frames.is_empty() {
        bail!(tr!("没有图片", "No images"));
    }
    let w = frames.iter().map(|f| f.width).max().unwrap_or(1).max(1);
    let h = frames.iter().map(|f| f.height).max().unwrap_or(1).max(1);
    let gw = u16::try_from(w).context(tr!("图片太宽，GIF 最多 65535", "Image too wide; GIF allows at most 65535"))?;
    let gh = u16::try_from(h).context(tr!("图片太高，GIF 最多 65535", "Image too tall; GIF allows at most 65535"))?;
    let (wu, hu) = (w as usize, h as usize);
    let mut out = Vec::new();
    // GIF 帧延迟单位为整厘秒（上限 65535），且浏览器会将小于 2 cs 的延迟按 10 cs 播放；
    // 无法精确保留的舍入/抬升计数将写入结果摘要。
    let (mut rounded, mut raised) = (0usize, 0usize);
    {
        let mut enc = gif::Encoder::new(&mut out, gw, gh, &[]).context(tr!("建立 GIF 失败", "Failed to create the GIF"))?;
        enc.set_repeat(if looping { gif::Repeat::Infinite } else { gif::Repeat::Finite(0) })?;
        for (img, cs) in seq {
            ensure!(cs.is_finite() && *cs <= 65535.0, "{}", trf!("一帧 {cs} 厘秒，GIF 放不下", "A frame of {cs} cs does not fit a GIF"));
            // 每帧覆盖整个画布；隐藏步骤输出全透明帧。
            let mut rgba = vec![0u8; wu * hu * 4];
            if let Some(f) = img.and_then(|i| frames.get(i)) {
                let src = f.to_rgba()?;
                let fw = f.width as usize;
                for (y, row) in src.chunks_exact(fw * 4).take(hu).enumerate() {
                    let n = fw.min(wu) * 4;
                    if let (Some(d), Some(s)) = (rgba.get_mut(y * wu * 4..y * wu * 4 + n), row.get(..n)) {
                        d.copy_from_slice(s);
                    }
                }
            }
            let mut frame = gif::Frame::from_rgba_speed(gw, gh, &mut rgba, 10);
            let whole = cs.round();
            rounded += usize::from((whole - cs).abs() > 1e-6);
            raised += usize::from(whole < 2.0);
            frame.delay = (whole as u16).max(2);
            frame.dispose = gif::DisposalMethod::Background;
            enc.write_frame(&frame)?;
        }
    }
    let total: f64 = seq.iter().map(|s| s.1).sum::<f64>() / 100.0;
    let lp = if looping { tr!("，循环", ", looping") } else { "" };
    let mut summary = if vnab_core::i18n::zh() {
        format!("{} 帧，{total:.2} 秒{lp}", seq.len())
    } else {
        format!("{} {}, {total:.2} s{lp}", seq.len(), vnab_core::log::noun(seq.len(), "frames"))
    };
    if rounded > 0 {
        summary += &trf!("，{rounded} 帧的时长不是整厘秒，四舍五入了", ", {rounded} frame times rounded to whole centiseconds");
    }
    if raised > 0 {
        summary += &if vnab_core::i18n::zh() {
            format!("，{raised} 帧短于 2 厘秒，按 2 厘秒写")
        } else {
            format!(", {raised} {} shorter than 2 cs written as 2 cs", vnab_core::log::noun(raised, "frames"))
        };
    }
    Ok((out, summary))
}

/// 弹出目标路径/目录选择框并在后台控制台任务中执行导出。
pub fn ask_and_export(this: &mut Browser, kind: ExportKind, cx: &mut Context<Browser>) {
    let Some(job) = this.preview.as_ref().and_then(|p| export_job(p, kind)) else { return };
    // 分层图 / Live2D：引擎约定的文件夹（先建好，对话框才能开在那里）。
    let preset = this.preview.as_ref().and_then(|p| match &p.content.body {
        Body::Layered(l) => l.export_dir.clone(),
        Body::Live2d(l) => l.export_dir.clone(),
        _ => None,
    });
    if let Some(d) = &preset
        && let Err(e) = vnab_core::fsx::create_dir(d)
    {
        this.put(Line::error(Cat::Export, format!("{e:#}")));
        return;
    }
    let work = this.preview.as_ref().and_then(|p| p.game.as_ref().map(|g| g.work()));
    let dir = crate::app::existing_dir(&preset.or(work).unwrap_or_else(|| PathBuf::from(".")));
    let name = job.file_name();
    let rx = if kind.wants_folder() {
        let r = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(tr!("选择导出到的文件夹", "Choose the export folder").into()),
        });
        cx.spawn(async move |_, _| r.await.ok().and_then(Result::ok).flatten().and_then(|v| v.into_iter().next()).map(|d| d.join(&name)))
    } else {
        let r = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn(async move |_, _| r.await.ok().and_then(Result::ok).flatten())
    };
    cx.spawn(async move |weak, cx| {
        if let Some(path) = rx.await {
            let _ = weak.update(cx, |this, cx| {
                let title = trf!("导出 {}", "Export {}", path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                let done = this.to_line(Line::ok(Cat::Export, ""), &path);
                this.spawn_task(title, cx, move |task| {
                    let what = job.run(&path, task)?;
                    let mut line = done;
                    if !what.is_empty() {
                        line.text = format!("{what} {}", line.text);
                    }
                    task.put(line);
                    Ok(())
                });
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{Body, Clock, Frame, gif_bytes, text_bytes};
    use vnab_core::browse::{AnimStep, Animation};

    fn frame(rgba: [u8; 4]) -> Frame {
        Frame { width: 2, height: 2, channels: 4, pixels: rgba.repeat(4), delay_ms: 0 }
    }

    #[test]
    fn gif_of_tiny_animation() {
        let frames = vec![frame([255, 0, 0, 255]), frame([0, 0, 255, 255])];
        let anim = Animation {
            audio: None,
            steps: vec![AnimStep { frame: Some(0), ticks: 3 }, AnimStep { frame: None, ticks: 3 }, AnimStep { frame: Some(1), ticks: 6 }],
            ticks_per_second: 30.0,
            looping: false,
            loop_from: 0,
        };
        let body = Body::Animation { frames: frames.clone(), anim };
        let mut clock = Clock::new(&body, 2, false, 12.0, false);
        clock.speed = 2.0;
        let (bytes, summary) = gif_bytes(&frames, &clock).expect("gif");
        assert!(bytes.starts_with(b"GIF89a"), "{summary}");
        // 回读校验：共 3 帧，2× 倍速使延迟减半（10 cs → 5，20 cs → 10），第 2 帧为空白帧。
        let mut opts = gif::DecodeOptions::new();
        opts.set_color_output(gif::ColorOutput::RGBA);
        let mut dec = opts.read_info(std::io::Cursor::new(&bytes)).expect("decode");
        let mut got = Vec::new();
        while let Some(f) = dec.read_next_frame().expect("frame") {
            got.push((f.delay, f.buffer.get(..4).map(<[u8]>::to_vec)));
        }
        assert_eq!(got.len(), 3);
        assert_eq!(got.iter().map(|g| g.0).collect::<Vec<_>>(), vec![5, 5, 10]);
        assert_eq!(got.first().and_then(|g| g.1.clone()), Some(vec![255, 0, 0, 255]));
        assert_eq!(got.get(1).and_then(|g| g.1.as_ref()).and_then(|p| p.get(3)).copied(), Some(0));
        // 固定帧率 4 FPS 下每帧间隔 25 cs。
        clock.set_by_program(false);
        clock.fps = 4.0;
        let (bytes, _) = gif_bytes(&frames, &clock).expect("gif");
        let mut dec = opts_rgba().read_info(std::io::Cursor::new(&bytes)).expect("decode");
        let mut delays = Vec::new();
        while let Some(f) = dec.read_next_frame().expect("frame") {
            delays.push(f.delay);
        }
        assert_eq!(delays, vec![25, 25]);
        assert!(gif_bytes(&[], &clock).is_err());
    }

    fn opts_rgba() -> gif::DecodeOptions {
        let mut o = gif::DecodeOptions::new();
        o.set_color_output(gif::ColorOutput::RGBA);
        o
    }

    #[test]
    fn text_has_bom() {
        assert_eq!(text_bytes(&["a".into(), "中".into()]), b"\xEF\xBB\xBFa\r\n\xE4\xB8\xAD\r\n".to_vec());
    }

    #[test]
    fn font_preview_offers_font_export_and_never_utf8_text() {
        use super::{ExportJob, ExportKind, export_items_for};
        use std::sync::Arc;
        use vnab_core::browse::Content;

        // 字体解析失败时仍应抑制无意义的 UTF-8 文本导出项。
        let err_font: super::super::font::Analysis = Err("bad font".into());
        assert!(export_items_for(&Body::Info(Vec::new()), Some(&err_font), false, 0, None, false, false).is_empty());

        // 构造包含 head / hhea / hmtx / maxp 的最小合法 TrueType SFNT。
        let mut head = vec![0u8; 54];
        head[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]); // 版本 1.0
        head[12..16].copy_from_slice(&0x5F0F_3CF5u32.to_be_bytes()); // SFNT 魔数（magicNumber）
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // 字形单位（unitsPerEm）
        let mut hhea = vec![0u8; 36];
        hhea[0..4].copy_from_slice(&[0x00, 0x01, 0x00, 0x00]); // 版本 1.0
        hhea[34..36].copy_from_slice(&1u16.to_be_bytes()); // 水平度量项数（numberOfHMetrics = 1）
        let hmtx = vec![0x01, 0xF4, 0x00, 0x00]; // 步进宽 advance=500，左侧留白 lsb=0
        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&[0x00, 0x00, 0x50, 0x00]); // 版本 0.5
        maxp[4..6].copy_from_slice(&1u16.to_be_bytes()); // 字形总数（numGlyphs = 1）
        let sfnt = vnab_media::font::sfnt::write([0, 1, 0, 0], &[(*b"head", &head), (*b"hhea", &hhea), (*b"hmtx", &hmtx), (*b"maxp", &maxp)]);
        let parsed = vnab_media::font::read(Arc::new(sfnt.clone()));
        assert!(parsed.is_ok(), "{:?}", parsed.err());
        let analysis: super::super::font::Analysis = parsed.map(super::super::font::AnalyzedFont::from_file).map_err(|e| format!("{e:#}"));
        let items = export_items_for(&Body::Info(Vec::new()), Some(&analysis), false, 0, None, false, false);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].2, ExportKind::Font);
        assert!(!items.iter().any(|(_, _, k)| *k == ExportKind::Text));

        let c = Content {
            key: "k".into(),
            name: "fonts/myfont.woff".into(),
            bytes: Arc::new(sfnt.clone()),
            info: String::new(),
            notes: Vec::new(),
            body: Body::Info(Vec::new()),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        let job = ExportJob {
            content: Arc::new(c),
            kind: ExportKind::Font,
            frame: 0,
            timing: Clock::new(&Body::Info(Vec::new()), 0, false, 12.0, false).sequence(),
            lines: None,
            own: Vec::new(),
            live2d_frame: None,
            font: Some(Arc::new(analysis)),
            video_audio: None,
        };
        assert_eq!(job.file_name(), "myfont.ttf");
        let dir = std::env::temp_dir().join(format!("vnab-gui-font-export-{}", std::process::id()));
        let out = dir.join("out.ttf");
        job.run(&out, &super::Task::silent()).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), sfnt);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn all_frames_export_uses_zero_based_four_digit_numbering() {
        use super::{ExportJob, ExportKind};
        use std::sync::Arc;
        use vnab_core::browse::Content;

        let frames = vec![frame([255, 0, 0, 255]), frame([0, 255, 0, 255])];
        let body = Body::Image(frames);
        let c = Content {
            key: "k".into(),
            name: "anim/walk.anm".into(),
            bytes: Arc::new(Vec::new()),
            info: String::new(),
            notes: Vec::new(),
            body: body.clone(),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        let job_cur = ExportJob {
            content: Arc::new(c.clone()),
            kind: ExportKind::CurrentFrame,
            frame: 0,
            timing: Clock::new(&body, 2, false, 12.0, false).sequence(),
            lines: None,
            own: Vec::new(),
            live2d_frame: None,
            font: None,
            video_audio: None,
        };
        assert_eq!(job_cur.file_name(), "walk_0000.png");
        let job_all = ExportJob {
            content: Arc::new(c),
            kind: ExportKind::AllFrames,
            frame: 0,
            timing: Clock::new(&body, 2, false, 12.0, false).sequence(),
            lines: None,
            own: Vec::new(),
            live2d_frame: None,
            font: None,
            video_audio: None,
        };
        let dir = std::env::temp_dir().join(format!("vnab-gui-frames-export-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        job_all.run(&dir, &super::Task::silent()).unwrap();
        assert!(dir.join("walk_0000.png").is_file());
        assert!(dir.join("walk_0001.png").is_file());
        assert!(!dir.join("walk_0002.png").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod layer_tests {
    use std::sync::Arc;

    use vnab_core::browse::{Body, Content, Frame, LayerInfo, LayerSource, Layered};

    struct One;

    impl LayerSource for One {
        fn compose(&self, own: &[bool]) -> anyhow::Result<Frame> {
            Ok(Frame { width: 1, height: 1, channels: 1, pixels: vec![u8::from(own.first() == Some(&true))], delay_ms: 0 })
        }

        fn layer(&self, _: usize) -> anyhow::Result<Frame> {
            Ok(Frame { width: 2, height: 1, channels: 1, pixels: vec![9, 9], delay_ms: 0 })
        }
    }

    #[test]
    fn layer_exports_go_back_to_the_engine() {
        let x = LayerInfo {
            name: "表情/笑:1".into(),
            parent: None,
            group: false,
            left: 0,
            top: 0,
            width: 2,
            height: 1,
            opacity: 255,
            visible: true,
            blend: String::new(),
            blend_title: String::new(),
            pixels: true,
            note: None,
            label: None,
            exclusive: false,
            props: Vec::new(),
            placeholder: false,
        };
        let group = LayerInfo {
            name: "组".into(),
            parent: None,
            group: true,
            left: 0,
            top: 0,
            width: 0,
            height: 0,
            opacity: 255,
            visible: true,
            blend: String::new(),
            blend_title: String::new(),
            pixels: false,
            note: None,
            label: None,
            exclusive: false,
            props: Vec::new(),
            placeholder: false,
        };
        let composite = Frame { width: 1, height: 1, channels: 1, pixels: vec![1], delay_ms: 0 };
        let l = Layered { width: 1, height: 1, layers: vec![x, group], composite, source: Arc::new(One), export_dir: None };
        let c = Content {
            key: "k".into(),
            name: "data/ch_a.pimg".into(),
            bytes: Arc::new(Vec::new()),
            info: String::new(),
            notes: Vec::new(),
            body: Body::Layered(l),
            edit: None,
            merged: None,
            diff: None,
            inspect: None,
        };
        assert_eq!(super::layer_file_name(&c, 0), "000_表情_笑_1.png");
        let dir = std::env::temp_dir().join(format!("vnab-gui-layer-export-{}", std::process::id()));
        let job = |kind, own: Vec<bool>| super::ExportJob {
            content: Arc::new(c.clone()),
            kind,
            frame: 0,
            timing: super::Clock::new(&c.body, 1, false, 12.0, false).sequence(),
            lines: None,
            own,
            live2d_frame: None,
            font: None,
            video_audio: None,
        };
        let (a, b, all) = (dir.join("a.png"), dir.join("b.png"), dir.join("all"));
        job(super::ExportKind::Shown, vec![false, true]).run(&a, &super::Task::silent()).unwrap();
        job(super::ExportKind::Layer(0), Vec::new()).run(&b, &super::Task::silent()).unwrap();
        job(super::ExportKind::AllLayers, Vec::new()).run(&all, &super::Task::silent()).unwrap();
        let read = |p: &std::path::Path| image::open(p).unwrap().to_luma8().into_raw();
        // 整图按导出时的显示状态重新合成（不是预览自己的合成图），单层是那一层自己的大小。
        assert_eq!((read(&a), read(&b)), (vec![0], vec![9, 9]));
        // 全部图层导出为文件夹，只写有像素的层（跳过层组）。
        assert!(super::ExportKind::AllLayers.wants_folder());
        assert_eq!(job(super::ExportKind::AllLayers, Vec::new()).file_name(), "ch_a");
        assert_eq!(read(&all.join("000_表情_笑_1.png")), vec![9, 9]);
        assert!(!all.join("001_组.png").exists());
        assert_eq!(job(super::ExportKind::Shown, vec![true, true]).file_name(), "ch_a.png");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
