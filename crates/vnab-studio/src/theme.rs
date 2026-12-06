//! 统一的类 Adobe 工作区色板（完全跟随宿主深/浅主题，不硬编码样式）。

/// 由宿主界面（`vnab-gui`）提供给 `vnab-studio` 组件的配色与字体表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StudioTheme {
    /// 主工作区背景色（RGB）。
    pub surface: u32,
    /// 主停靠栏与面板背景色（RGB）。
    pub panel: u32,
    /// 次级标题栏、选项卡条与状态栏背景色（RGB）。
    pub panel_alt: u32,
    /// 1 px 细边框与分隔线颜色（RGB）。
    pub border: u32,
    /// 主前景文字颜色（RGB）。
    pub text: u32,
    /// 次级/弱化前景文字颜色（RGB）。
    pub muted: u32,
    /// 三级提示文字颜色（RGB）。
    pub subtle: u32,
    /// 强调色与激活指示色（RGB）。
    pub accent: u32,
    /// 在 `panel` 背景上清晰可读的强调文字色（RGB）。
    pub accent_text: u32,
    /// 位于 `accent` 填充之上的前景文字色（RGB）。
    pub on_accent: u32,
    /// 警告徽章与高亮色（RGB）。
    pub warn: u32,
    /// 危险/错误高亮色（RGB）。
    pub danger: u32,
    /// 成功与循环区间指示色（RGB）。
    pub success: u32,
    /// 控件与信息条填充色（RGB）。
    pub control: u32,
    /// 控件与信息条悬停填充色（RGB）。
    pub control_hover: u32,
    /// 半透明悬停叠加色（RGBA）。
    pub hover: u32,
    /// 画面后方的画布底色（RGB）。
    pub canvas_bg: u32,
    /// 标尺条背景色（RGB）。
    pub ruler_bg: u32,
    /// 标尺刻度线颜色（RGB）。
    pub ruler_tick: u32,
    /// 标尺数字文本颜色（RGB）。
    pub ruler_text: u32,
    /// 音频循环区间的半透明填充色（RGBA）。
    pub loop_fill: u32,
    /// 占位框与布局框辅助线颜色（RGB）。
    pub guide_placeholder: u32,
    /// 判定框与触发区辅助线颜色（RGB）。
    pub guide_hitbox: u32,
    /// 画布原点十字准星颜色（RGB）。
    pub guide_origin: u32,
    /// 类 Photoshop 参考线颜色（RGB）。
    pub guide_line: u32,
    /// 主界面字体族名。
    pub ui_font: &'static str,
    /// 遥测数据、偏移量与数值用等宽字体族名。
    pub mono_font: &'static str,
}

/// `vnab-studio` 独有的标尺、时间轴与画布辅助线色板（其余通用色板与字体一律由宿主填充）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StudioPalette {
    pub panel_alt: u32,
    pub ruler_bg: u32,
    pub ruler_tick: u32,
    pub ruler_text: u32,
    pub loop_fill: u32,
    pub guide_placeholder: u32,
    pub guide_hitbox: u32,
    pub guide_origin: u32,
    pub guide_line: u32,
}

impl StudioPalette {
    pub const DARK: Self = Self {
        panel_alt: 0x2c2c30,
        ruler_bg: 0x1f1f22,
        ruler_tick: 0x686870,
        ruler_text: 0x9a9aa4,
        loop_fill: 0x30d15836,
        guide_placeholder: 0x38bdf8,
        guide_hitbox: 0xf59e0b,
        guide_origin: 0xf472b6,
        guide_line: 0x22d3ee,
    };

    pub const LIGHT: Self = Self {
        panel_alt: 0xefeff4,
        ruler_bg: 0xf0f0f5,
        ruler_tick: 0x8e8e96,
        ruler_text: 0x5c5c64,
        loop_fill: 0x248a3d30,
        guide_placeholder: 0x0284c7,
        guide_hitbox: 0xd97706,
        guide_origin: 0xdb2777,
        guide_line: 0x0891b2,
    };

    #[must_use]
    pub const fn for_dark(dark: bool) -> Self {
        if dark { Self::DARK } else { Self::LIGHT }
    }
}

impl StudioTheme {
    /// 将 24 位 RGB 颜色与 8 位 Alpha 拼合为 GPUI 使用的 `0xRRGGBBAA` 格式。
    #[must_use]
    pub const fn with_alpha(rgb_val: u32, alpha: u8) -> u32 {
        (rgb_val << 8) | (alpha as u32)
    }
}

/// 使用 [`StudioTheme`] 渲染的共享悬停提示视图。
pub(crate) struct StudioTip {
    text: gpui::SharedString,
    theme: StudioTheme,
}

impl gpui::Render for StudioTip {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl gpui::IntoElement {
        use gpui::{ParentElement, Styled, div, px, rgb};
        div()
            .max_w(px(460.))
            .px(px(8.))
            .py(px(5.))
            .rounded(px(5.))
            .bg(rgb(self.theme.panel))
            .border_1()
            .border_color(rgb(self.theme.border))
            .text_size(px(11.5))
            .text_color(rgb(self.theme.text))
            .font_family(self.theme.ui_font)
            .child(self.text.clone())
    }
}

/// 使用 `StudioTheme` 构造 GPUI 悬停提示回调。
pub(crate) fn studio_tip(text: impl Into<gpui::SharedString>, theme: StudioTheme) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    use gpui::AppContext as _;
    let text = text.into();
    move |_, cx| cx.new(|_| StudioTip { text: text.clone(), theme }).into()
}
