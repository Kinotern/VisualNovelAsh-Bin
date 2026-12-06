//! 类 Photoshop 底部文档状态栏：以 1 px 细竖线分隔的左对齐紧凑遥测信息条
//! （缩放比例、尺寸与 DPI、色深、实时光标坐标与拾色值）。

use gpui::{AnyElement, FontWeight, InteractiveElement, IntoElement, ParentElement, SharedString, Styled, div, px, rgb};

use crate::theme::StudioTheme;

/// 底部文档状态栏中的单条遥测信息项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusChip {
    pub label: SharedString,
    pub mono: bool,
    pub accent: bool,
    /// 绘制在标签前的可选 24 位 RGB 色块（用于像素吸管读数）。
    pub swatch: Option<u32>,
}

impl StatusChip {
    #[must_use]
    pub fn text(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), mono: false, accent: false, swatch: None }
    }

    #[must_use]
    pub fn mono(label: impl Into<SharedString>) -> Self {
        Self { label: label.into(), mono: true, accent: false, swatch: None }
    }

    #[must_use]
    pub fn with_accent(mut self, accent: bool) -> Self {
        self.accent = accent;
        self
    }

    #[must_use]
    pub fn with_swatch(mut self, rgb_val: u32) -> Self {
        self.swatch = Some(rgb_val);
        self
    }
}

/// 将可选的 `(dpi_x, dpi_y)` 格式化为简洁字符串（`72 ppi` 或 `72×96 ppi`）。
#[must_use]
pub fn format_dpi(dpi: Option<(f64, f64)>) -> Option<String> {
    let (x, y) = dpi?;
    if !x.is_finite() || !y.is_finite() || x <= 0.0 || y <= 0.0 {
        return None;
    }
    if (x - y).abs() < 0.2 { Some(format!("{x:.0} ppi")) } else { Some(format!("{x:.0}×{y:.0} ppi")) }
}

/// 渲染紧凑型类 Photoshop 底部文档状态栏（高 `22 px`）。
#[must_use]
pub fn render_status_bar(chips: &[StatusChip], theme: StudioTheme) -> AnyElement {
    let mut bar = div()
        .flex_none()
        .w_full()
        .h(px(22.))
        .px(px(8.))
        .bg(rgb(theme.panel_alt))
        .border_t_1()
        .border_color(rgb(theme.border))
        .flex()
        .items_center()
        .gap(px(8.))
        .overflow_hidden();

    for (idx, chip) in chips.iter().enumerate() {
        if idx > 0 {
            bar = bar.child(div().flex_none().w(px(1.)).h(px(12.)).bg(rgb(theme.border)));
        }
        let fg = if chip.accent { theme.accent_text } else { theme.muted };
        let mut cell =
            div().id(("studio-status", idx)).flex_none().flex().items_center().gap(px(4.)).whitespace_nowrap().text_size(px(10.5)).text_color(rgb(fg));
        if chip.mono {
            cell = cell.font_family(theme.mono_font);
        }
        if chip.accent {
            cell = cell.font_weight(FontWeight::SEMIBOLD);
        }
        if let Some(sw) = chip.swatch {
            cell = cell.child(div().flex_none().size(px(10.)).rounded(px(2.)).border_1().border_color(rgb(theme.border)).bg(rgb(sw)));
        }
        cell = cell.child(chip.label.clone());
        bar = bar.child(cell);
    }

    bar.into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_formatting_handles_isotropic_and_anisotropic() {
        assert_eq!(format_dpi(Some((72.0, 72.0))).as_deref(), Some("72 ppi"));
        assert_eq!(format_dpi(Some((300.0, 150.0))).as_deref(), Some("300×150 ppi"));
        assert_eq!(format_dpi(Some((0.0, 72.0))), None);
        assert_eq!(format_dpi(None), None);
    }
}
