//! 引擎中立的结构化媒体检视报告：图片、分层图、动画、音频、视频、字体、Live2D 及各引擎私有格式
//! 共用同一套分组元数据模型，供前端类 Adobe 检视面板统一渲染（前端不认识任何引擎）。

use serde::{Deserialize, Serialize};

/// 单条元数据键值行。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MetaRow {
    pub key: String,
    pub value: String,
    /// 悬停或展开时的补充说明（原始偏移、字节长、枚举解释、出处等）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// 为真时在面板中高亮告警（如未知保留字节、未解析块、截断、编码异常）。
    pub warn: bool,
}

impl MetaRow {
    #[must_use]
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), detail: None, warn: false }
    }

    #[must_use]
    pub fn with_detail(key: impl Into<String>, value: impl Into<String>, detail: impl Into<String>) -> Self {
        Self { key: key.into(), value: value.into(), detail: Some(detail.into()), warn: false }
    }

    #[must_use]
    pub fn warning(key: impl Into<String>, value: impl Into<String>, detail: Option<String>) -> Self {
        Self { key: key.into(), value: value.into(), detail, warn: true }
    }
}

/// 一组逻辑相关的元数据字段（在类 Adobe 面板中以可折叠分组呈现）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct MetaSection {
    /// 稳定标识（如 `"header"`, `"color"`, `"chunks"`, `"tags"`, `"streams"`, `"chapters"`, `"engine"`, `"unknown"`）。
    pub id: String,
    /// 显示标题（按当前界面语言）。
    pub title: String,
    pub rows: Vec<MetaRow>,
}

impl MetaSection {
    #[must_use]
    pub fn new(id: impl Into<String>, title: impl Into<String>) -> Self {
        Self { id: id.into(), title: title.into(), rows: Vec::new() }
    }

    pub fn push(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.rows.push(MetaRow::new(key, value));
        self
    }

    pub fn push_detail(&mut self, key: impl Into<String>, value: impl Into<String>, detail: impl Into<String>) -> &mut Self {
        self.rows.push(MetaRow::with_detail(key, value, detail));
        self
    }

    pub fn push_warn(&mut self, key: impl Into<String>, value: impl Into<String>, detail: Option<String>) -> &mut Self {
        self.rows.push(MetaRow::warning(key, value, detail));
        self
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

/// 画布叠层参考标记的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum GuideKind {
    /// 画布原点 / 基准偏移点（如 TLG0 `offs_x`/`offs_y`、PNG `oFFs`、CBG/HG 原点）。
    Origin,
    /// 纯定位 / 占位矩形层（如 UI-PSD 的 `#`/`rect`/`##`、`layer_id < 0`）。
    Placeholder,
    /// 碰撞 / 裁剪 / 触发热区矩形（如 HG-3 `ats####`）。
    Hitbox,
    /// 多帧单帧偏移区域。
    Frame,
    /// Photoshop 参考线（`left` 有效且 `width == 0` 表示竖线，`top` 有效且 `height == 0` 表示横线）。
    GuideLine,
}

/// 画布上的空间参考（原点十字、热区矩形、定位层框、参考线）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CanvasGuide {
    pub label: String,
    pub left: i64,
    pub top: i64,
    pub width: i64,
    pub height: i64,
    pub kind: GuideKind,
}

/// 时间轴标记种类（音频与视频共用）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MarkerKind {
    /// 循环区间（`smpl`、Vorbis `LOOPSTART`/`LOOPLENGTH`、`.sli`、BGI `bw`、CS `LoopPoint.txt`）。
    Loop,
    /// Cue 点 / 跳转点（WAV `cue `、`.sli` Label）。
    Cue,
    /// 视频章节（FFmpeg `AVChapter`）。
    Chapter,
    /// 通用时间标签或事件（如 Live2D `UserData`）。
    Label,
}

/// 时间轴上的区间或点标记。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TimelineMarker {
    pub label: String,
    pub start_sec: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sec: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start_sample: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_sample: Option<u64>,
    pub kind: MarkerKind,
}

/// 一份完整的结构化媒体检视报告。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
pub struct InspectReport {
    /// 分组元数据（文件头、色彩/通道、辅助块/标签、音视频流、引擎私有字段、未知/保留字节等）。
    pub sections: Vec<MetaSection>,
    /// 原始调色板（索引色 PNG/BMP/GIF、EAGLS 16-bit 索引+Alpha 等）：RGBA8 列表。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub palette: Option<Vec<[u8; 4]>>,
    /// 原始画布 DPI（如 PNG `pHYs`、JPEG JFIF/EXIF、BMP、PSD `1005`）：`(dpi_x, dpi_y)`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dpi: Option<(f64, f64)>,
    /// 原始色彩模型与位深摘要（如 `"RGB/8"`、`"RGBA/8"`、`"索引 8 位 + Alpha"`、`"YUV420P 8 位"`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_summary: Option<String>,
    /// 画布参考矩形与原点。
    pub guides: Vec<CanvasGuide>,
    /// 音频 / 视频时间轴循环区间、Cue 点、章节标记。
    pub markers: Vec<TimelineMarker>,
    /// 顶层告警摘要（如未解析保留字段、截断、多循环等）。
    pub warnings: Vec<String>,
}

impl InspectReport {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
            && self.palette.is_none()
            && self.dpi.is_none()
            && self.color_summary.is_none()
            && self.guides.is_empty()
            && self.markers.is_empty()
            && self.warnings.is_empty()
    }

    pub fn push_section(&mut self, sec: MetaSection) {
        if !sec.is_empty() {
            if let Some(existing) = self.sections.iter_mut().find(|s| s.id == sec.id) {
                for row in sec.rows {
                    if let Some(dup) = existing.rows.iter_mut().find(|r| r.key == row.key && r.value == row.value) {
                        if dup.detail.is_none() && row.detail.is_some() {
                            dup.detail = row.detail;
                        }
                        dup.warn |= row.warn;
                    } else {
                        existing.rows.push(row);
                    }
                }
            } else {
                self.sections.push(sec);
            }
        }
    }

    /// 合并另一份检视报告（如引擎私有报告 + 宿主通用块报告），保留双方全部字段。
    pub fn merge(&mut self, other: Self) {
        for sec in other.sections {
            self.push_section(sec);
        }
        if self.palette.is_none() {
            self.palette = other.palette;
        }
        if self.dpi.is_none() {
            self.dpi = other.dpi;
        }
        if self.color_summary.is_none() {
            self.color_summary = other.color_summary;
        }
        for g in other.guides {
            if !self.guides.contains(&g) {
                self.guides.push(g);
            }
        }
        for m in other.markers {
            if !self
                .markers
                .iter()
                .any(|x| x.label == m.label && x.kind == m.kind && x.start_sample == m.start_sample && (x.start_sec - m.start_sec).abs() < 1e-6)
            {
                self.markers.push(m);
            }
        }
        for w in other.warnings {
            if !self.warnings.contains(&w) {
                self.warnings.push(w);
            }
        }
    }
}

/// 将一段非零保留/未解析字节格式化为简洁十六进制串（超长截断并标注总字节数）。
#[must_use]
pub fn hex_preview(bytes: &[u8], max: usize) -> String {
    let take = bytes.len().min(max);
    let mut s = bytes[..take].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ");
    if bytes.len() > max {
        s.push_str(&format!(" … ({} B)", bytes.len()));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_section_and_merge_deduplicate_identical_rows() {
        let mut a = InspectReport::default();
        let mut s1 = MetaSection::new("container", "Container");
        s1.push("Format", "MPEG-PS");
        s1.push("FPS", "59.940 fps");
        a.push_section(s1);

        let mut b = InspectReport::default();
        let mut s2 = MetaSection::new("container", "Container");
        s2.push_detail("Format", "MPEG-PS", "detail");
        s2.push("FPS", "59.940 fps");
        s2.push("Bitrate", "2637 kbps");
        b.push_section(s2);

        a.merge(b);
        assert_eq!(a.sections.len(), 1);
        assert_eq!(a.sections[0].rows.len(), 3);
        assert_eq!(a.sections[0].rows[0].detail.as_deref(), Some("detail"));
        assert_eq!(a.sections[0].rows[2].key, "Bitrate");
    }
}
