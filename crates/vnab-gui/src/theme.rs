//! 主题配色、字体与通用基础控件。

use std::sync::{Arc, OnceLock};

use gpui::{
    Bounds, ContentMask, Corners, Div, ElementId, FontWeight, Pixels, RenderImage, SharedString, Stateful, Window, div, point, prelude::*, px, rgb, rgba, size,
};

/// 浮层绘制优先级（传给 `gpui::deferred(...).with_priority(...)`）：数值越大越靠上。
pub const Z_SEARCH: usize = 1;
pub const Z_POPUP: usize = 2;
pub const Z_ADDRESS: usize = 3;
pub const Z_MODAL: usize = 4;
pub const Z_RIPPLE: usize = 5;

/// 界面调色板；通过 [`set_dark`] 在深色与浅色主题间切换。
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub background: u32,
    pub panel: u32,
    pub border: u32,
    pub text: u32,
    pub secondary: u32,
    pub tertiary: u32,
    pub accent: u32,
    pub accent_text: u32,
    /// 叠加在 `accent` / `selected` 背景之上的主文字与图标色。
    pub on_accent: u32,
    /// 叠加在 `accent` / `selected` 背景之上的次级文字与图标色。
    pub on_accent_muted: u32,
    pub control: u32,
    pub control_hover: u32,
    pub control_active: u32,
    pub selected: u32,
    pub selected_dim: u32,
    pub danger: u32,
    pub warning: u32,
    pub success: u32,
    /// 悬停/激活行的半透明叠加色（RGBA）。
    pub hover: u32,
    /// 图像预览舞台背景色。
    pub stage: u32,
    /// 强调色控件的悬停与按下态颜色。
    pub accent_hover: u32,
    pub accent_active: u32,
    /// 弹窗背后的半透明遮罩色（RGBA）。
    pub scrim: u32,
    /// 设置卡片的半透明填充色（RGBA）。
    pub card_bg: u32,
    /// 当前激活分栏的半透明着色（RGBA）。
    pub active_tint: u32,
    /// 输入框文本选区高亮色（RGBA）。
    pub text_sel: u32,
    /// 拖拽目标与起始页的虚线边框色。
    pub dashed: u32,
    /// 格式化文本的结构缩进辅助线颜色（每级一条淡竖线，RGBA）。
    pub guide: u32,
    /// 滚动条的滑块、悬停 / 拖动时的滑块、悬停时的轨道（RGBA，`scrollbar`）。
    pub scroll_thumb: u32,
    pub scroll_thumb_hover: u32,
    pub scroll_track: u32,
    /// 光标所在块的那条缩进辅助线、配对括号的底色（RGBA，结构化文本）。
    pub guide_active: u32,
    pub bracket_pair: u32,
    /// 文本 / 脚本 update 差异块：新增 / 修改（绿块）与删除（红块）的行底色（RGBA）与左标色（RGB）。
    pub diff_add_bg: u32,
    pub diff_del_bg: u32,
    pub diff_add_bar: u32,
    pub diff_del_bar: u32,
    /// 脚本内联文本控制符（`%f...;`、`#80ff88c0;`、`[r]` 等）突出前景色（RGB）与微底色（RGBA）。
    pub ctrl_fg: u32,
    pub ctrl_bg: u32,
    /// `vnab` 工具自己生成的说明注释（`#!` / `//!` / `;!`）前景色（RGB）。
    pub tool_comment: u32,
    /// 游戏原文件自带注释（`;` / `//` / `#`）前景色（RGB）。
    pub comment: u32,
    /// 脚本 / 反汇编头指令（`#encoding` / `#v1` / `#psb` 等）前景色（RGB）。
    pub directive: u32,
    /// 代码语法着色：关键字、字符串、字面数字、内置类型/键名/指令、函数名（RGB）。
    pub syn_keyword: u32,
    pub syn_string: u32,
    pub syn_number: u32,
    pub syn_type: u32,
    pub syn_func: u32,
}

pub const DARK: Palette = Palette {
    background: 0x1c1c1e,
    panel: 0x242426,
    border: 0x37373b,
    text: 0xf5f5f7,
    secondary: 0x98989f,
    tertiary: 0x6b6b73,
    accent: 0x0a84ff,
    accent_text: 0x9dcaff,
    on_accent: 0xffffff,
    on_accent_muted: 0xdcecff,
    control: 0x363639,
    control_hover: 0x46464b,
    control_active: 0x2b2b2f,
    selected: 0x0a84ff,
    selected_dim: 0x3a3a40,
    danger: 0xff8a82,
    warning: 0xffd60a,
    success: 0x30d158,
    hover: 0xffffff0d,
    stage: 0x2a2a2e,
    accent_hover: 0x409cff,
    accent_active: 0x0066cc,
    scrim: 0x00000080,
    card_bg: 0xffffff08,
    active_tint: 0xffffff05,
    text_sel: 0x0a84ff55,
    dashed: 0x5a5a62,
    guide: 0xffffff17,
    scroll_thumb: 0xffffff40,
    scroll_thumb_hover: 0xffffff80,
    scroll_track: 0xffffff0d,
    guide_active: 0xffffff45,
    bracket_pair: 0xffffff33,
    diff_add_bg: 0x2ea04330,
    diff_del_bg: 0xf8514930,
    diff_add_bar: 0x3fb950,
    diff_del_bar: 0xff7b72,
    ctrl_fg: 0xffb86c,
    ctrl_bg: 0xffb86c22,
    tool_comment: 0x5ec2b7,
    comment: 0x7c7c85,
    directive: 0x7db8ff,
    syn_keyword: 0xd98cff,
    syn_string: 0x8bd49c,
    syn_number: 0xe6c87a,
    syn_type: 0x6fd4f2,
    syn_func: 0x7db8ff,
};

pub const LIGHT: Palette = Palette {
    background: 0xf5f5f7,
    panel: 0xffffff,
    border: 0xd2d2d7,
    text: 0x1d1d1f,
    secondary: 0x6e6e73,
    tertiary: 0x98989d,
    accent: 0x0071e3,
    accent_text: 0x0058b0,
    on_accent: 0xffffff,
    on_accent_muted: 0xe2f0ff,
    control: 0xe8e8ed,
    control_hover: 0xdcdce1,
    control_active: 0xcfcfd6,
    selected: 0x0071e3,
    selected_dim: 0xd1d1d6,
    danger: 0xd70015,
    warning: 0xb25000,
    success: 0x248a3d,
    hover: 0x0000000d,
    stage: 0xe5e5ea,
    accent_hover: 0x0077ed,
    accent_active: 0x005bb5,
    scrim: 0x00000040,
    card_bg: 0x00000005,
    active_tint: 0x00000004,
    text_sel: 0x0071e340,
    dashed: 0xa1a1a6,
    guide: 0x0000001a,
    scroll_thumb: 0x00000038,
    scroll_thumb_hover: 0x00000070,
    scroll_track: 0x0000000d,
    guide_active: 0x00000045,
    bracket_pair: 0x00000026,
    diff_add_bg: 0x2da44e24,
    diff_del_bg: 0xcf222e22,
    diff_add_bar: 0x1a7f37,
    diff_del_bar: 0xcf222e,
    ctrl_fg: 0xb34d00,
    ctrl_bg: 0xd96b001a,
    tool_comment: 0x0e7c71,
    comment: 0x76767e,
    directive: 0x0066cc,
    syn_keyword: 0x9b2393,
    syn_string: 0x1c7c32,
    syn_number: 0x9e5b00,
    syn_type: 0x0b5f8a,
    syn_func: 0x0058b0,
};

static DARK_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_dark(on: bool) {
    DARK_ON.store(on, std::sync::atomic::Ordering::Relaxed);
}

#[must_use]
pub fn is_dark() -> bool {
    DARK_ON.load(std::sync::atomic::Ordering::Relaxed)
}

#[must_use]
pub fn pal() -> &'static Palette {
    if is_dark() { &DARK } else { &LIGHT }
}

macro_rules! colour {
    ($($name:ident),*) => {
        $(
            #[must_use]
            pub fn $name() -> u32 {
                pal().$name
            }
        )*
    };
}

colour!(
    background,
    panel,
    border,
    text,
    secondary,
    tertiary,
    accent,
    accent_text,
    on_accent,
    on_accent_muted,
    control,
    control_hover,
    control_active,
    selected,
    selected_dim,
    danger,
    warning,
    success,
    hover,
    stage,
    accent_hover,
    accent_active,
    scrim,
    card_bg,
    active_tint,
    text_sel,
    dashed,
    guide,
    scroll_thumb,
    scroll_thumb_hover,
    scroll_track,
    guide_active,
    bracket_pair,
    diff_add_bg,
    diff_del_bg,
    diff_add_bar,
    diff_del_bar,
    ctrl_fg,
    ctrl_bg,
    tool_comment,
    comment,
    directive,
    syn_keyword,
    syn_string,
    syn_number,
    syn_type,
    syn_func
);
pub const UI_FONT: &str = "Microsoft YaHei UI";
pub const MONO_FONT: &str = "Cascadia Mono";
pub const ROW_H: f32 = 24.;

/// 构建与当前深/浅色主题同步的 [`vnab_studio::StudioTheme`]。
#[must_use]
pub fn studio() -> vnab_studio::StudioTheme {
    let dark = is_dark();
    let p = pal();
    let sp = vnab_studio::StudioPalette::for_dark(dark);
    vnab_studio::StudioTheme {
        surface: p.background,
        panel: p.panel,
        panel_alt: sp.panel_alt,
        border: p.border,
        text: p.text,
        muted: p.secondary,
        subtle: p.tertiary,
        accent: p.accent,
        accent_text: p.accent_text,
        on_accent: p.on_accent,
        warn: p.warning,
        danger: p.danger,
        success: p.success,
        control: p.control,
        control_hover: p.control_hover,
        hover: p.hover,
        canvas_bg: p.stage,
        ruler_bg: sp.ruler_bg,
        ruler_tick: sp.ruler_tick,
        ruler_text: sp.ruler_text,
        loop_fill: sp.loop_fill,
        guide_placeholder: sp.guide_placeholder,
        guide_hitbox: sp.guide_hitbox,
        guide_origin: sp.guide_origin,
        guide_line: sp.guide_line,
        ui_font: UI_FONT,
        mono_font: MONO_FONT,
    }
}

/// 通用按钮控件。
pub fn button(id: impl Into<ElementId>, label: impl Into<SharedString>, primary: bool, enabled: bool) -> Stateful<Div> {
    let (bg, hover_bg, active_bg) = if primary { (accent(), accent_hover(), accent_active()) } else { (control(), control_hover(), control_active()) };
    let fg = if primary {
        if enabled { on_accent() } else { on_accent_muted() }
    } else if enabled {
        text()
    } else {
        tertiary()
    };
    let b = div()
        .id(id)
        // 不被压扁：窄的时候由排布决定少放哪些，按钮本身不缩、不折行。
        .flex_none()
        .whitespace_nowrap()
        .h(px(26.))
        .px(px(10.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .text_size(px(12.5))
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .child(label.into());
    if enabled { b.cursor_pointer().hover(move |s| s.bg(rgb(hover_bg))).active(move |s| s.bg(rgb(active_bg))) } else { b.opacity(0.6) }
}

/// 界面使用的内置矢量图标（随 `lib/vnab_gui.dll` 打包）。单色 SVG 由 GPUI 作为遮罩并按元素文字色着色，
/// 自动跟随深色 / 浅色主题。
pub struct Assets;

/// 深浅主题切换图标，参照 GalTranslPP（其窗口栏采用 ElaWidgetTools 的 `ElaAppBar`：浅色模式显示 `MoonStars`，
/// 深色模式显示 `SunBright`，见 `ElaAppBarPrivate::_onThemeModeChange`）。SVG 为本地自绘（未取自 Font Awesome）：
/// 八道圆端短光芒的实心太阳与配两颗四角星的弯月。
pub const ICON_SUN: &str = "icons/sun-bright.svg";
pub const ICON_MOON: &str = "icons/moon-stars.svg";

/// 图层面板的图标：照 Photoshop 图层面板的位置和含义（眼睛、层组的文件夹和展开三角、锁、链接、底部的导出 / 全部显示 / 还原），
/// 自己画的单色线条图（不是 Adobe 的图标文件），亮暗主题都按文字颜色画。
pub const ICON_EYE: &str = "icons/eye.svg";
pub const ICON_FOLDER: &str = "icons/folder.svg";
pub const ICON_FOLDER_OPEN: &str = "icons/folder-open.svg";
pub const ICON_CARET_RIGHT: &str = "icons/caret-right.svg";
pub const ICON_CARET_DOWN: &str = "icons/caret-down.svg";
pub const ICON_LOCK: &str = "icons/lock.svg";
pub const ICON_LINK: &str = "icons/link.svg";
pub const ICON_EXPORT_LAYER: &str = "icons/export-layer.svg";
pub const ICON_EXPORT_IMAGE: &str = "icons/export-image.svg";
pub const ICON_LAYERS_ALL: &str = "icons/layers-all.svg";
pub const ICON_RESET: &str = "icons/reset.svg";
/// 没有像素的层（占位层）的缩略图：虚线框。
pub const ICON_PLACEHOLDER: &str = "icons/placeholder.svg";
pub const ICON_PICTURE: &str = "icons/picture.svg";

/// 编进 exe 的图标：(路径, 内容)。
const ICONS: [(&str, &[u8]); 15] = [
    (ICON_SUN, include_bytes!("../assets/icons/sun-bright.svg")),
    (ICON_MOON, include_bytes!("../assets/icons/moon-stars.svg")),
    (ICON_EYE, include_bytes!("../assets/icons/eye.svg")),
    (ICON_FOLDER, include_bytes!("../assets/icons/folder.svg")),
    (ICON_FOLDER_OPEN, include_bytes!("../assets/icons/folder-open.svg")),
    (ICON_CARET_RIGHT, include_bytes!("../assets/icons/caret-right.svg")),
    (ICON_CARET_DOWN, include_bytes!("../assets/icons/caret-down.svg")),
    (ICON_LOCK, include_bytes!("../assets/icons/lock.svg")),
    (ICON_LINK, include_bytes!("../assets/icons/link.svg")),
    (ICON_EXPORT_LAYER, include_bytes!("../assets/icons/export-layer.svg")),
    (ICON_EXPORT_IMAGE, include_bytes!("../assets/icons/export-image.svg")),
    (ICON_LAYERS_ALL, include_bytes!("../assets/icons/layers-all.svg")),
    (ICON_RESET, include_bytes!("../assets/icons/reset.svg")),
    (ICON_PLACEHOLDER, include_bytes!("../assets/icons/placeholder.svg")),
    (ICON_PICTURE, include_bytes!("../assets/icons/picture.svg")),
];

impl gpui::AssetSource for Assets {
    fn load(&self, path: &str) -> anyhow::Result<Option<std::borrow::Cow<'static, [u8]>>> {
        Ok(ICONS.iter().find(|(p, _)| *p == path).map(|(_, b)| std::borrow::Cow::Borrowed(*b)))
    }

    fn list(&self, path: &str) -> anyhow::Result<Vec<SharedString>> {
        Ok(ICONS.iter().map(|(p, _)| *p).filter(|p| p.starts_with(path)).map(SharedString::from).collect())
    }
}

/// 一个图标（[`Assets`]），按 `color` 画。
pub fn icon(path: &'static str, size: f32, color: u32) -> gpui::Svg {
    gpui::svg().path(path).size(px(size)).flex_none().text_color(rgb(color))
}

/// 带单色矢量图标（[`Assets`]）的方形按钮，图标随文字色着色。
pub fn icon_button(id: impl Into<ElementId>, icon: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .size(px(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(6.))
        .bg(rgb(control()))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(control_hover())))
        .active(|s| s.bg(rgb(control_active())))
        .child(gpui::svg().path(icon).size(px(15.)).text_color(rgb(text())))
}

/// 分段切换标签（chip）控件。
pub fn chip(id: impl Into<ElementId>, label: impl Into<SharedString>, on: bool) -> Stateful<Div> {
    let (bg, hover_bg, active_bg, fg) =
        if on { (accent(), accent_hover(), accent_active(), on_accent()) } else { (control(), control_hover(), control_active(), text()) };
    div()
        .id(id)
        .flex_none()
        .whitespace_nowrap()
        .h(px(24.))
        .px(px(9.))
        .flex()
        .items_center()
        .rounded(px(5.))
        .text_size(px(12.))
        .cursor_pointer()
        .bg(rgb(bg))
        .text_color(rgb(fg))
        .hover(move |s| s.bg(rgb(hover_bg)))
        .active(move |s| s.bg(rgb(active_bg)))
        .child(label.into())
}

/// 生成单张透明底棋盘格平铺贴图（灰阶，RGBA 与 BGRA 相同）。
fn build_checker_tile(tile: u32, cell: u32, dark: bool) -> Arc<RenderImage> {
    let (a, b): (u8, u8) = if dark { (0x34, 0x26) } else { (0xe8, 0xd4) };
    let img = image::RgbaImage::from_fn(tile, tile, |x, y| {
        let v = if ((x / cell) + (y / cell)).is_multiple_of(2) { a } else { b };
        image::Rgba([v, v, v, 0xff])
    });
    Arc::new(RenderImage::new(vec![image::Frame::new(img)]))
}

fn checker_tile(small: bool, dark: bool) -> (Arc<RenderImage>, f32) {
    static DARK_LARGE: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static LIGHT_LARGE: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static DARK_SMALL: OnceLock<Arc<RenderImage>> = OnceLock::new();
    static LIGHT_SMALL: OnceLock<Arc<RenderImage>> = OnceLock::new();
    match (small, dark) {
        (false, true) => (DARK_LARGE.get_or_init(|| build_checker_tile(256, 8, true)).clone(), 256.),
        (false, false) => (LIGHT_LARGE.get_or_init(|| build_checker_tile(256, 8, false)).clone(), 256.),
        (true, true) => (DARK_SMALL.get_or_init(|| build_checker_tile(64, 4, true)).clone(), 64.),
        (true, false) => (LIGHT_SMALL.get_or_init(|| build_checker_tile(64, 4, false)).clone(), 64.),
    }
}

/// 在 `bounds` 区域内用缓存平铺贴图绘制透明底棋盘格（只绘制与当前裁剪区相交的可见块）。
pub fn paint_checker(window: &mut Window, bounds: Bounds<Pixels>, small: bool) {
    if f32::from(bounds.size.width) <= 0. || f32::from(bounds.size.height) <= 0. {
        return;
    }
    let vis = bounds.intersect(&window.content_mask().bounds);
    if f32::from(vis.size.width) <= 0. || f32::from(vis.size.height) <= 0. {
        return;
    }
    let (tile, tile_px) = checker_tile(small, is_dark());
    let ox = f32::from(bounds.left());
    let oy = f32::from(bounds.top());
    let x0 = ((f32::from(vis.left()) - ox) / tile_px).floor().max(0.) as i32;
    let y0 = ((f32::from(vis.top()) - oy) / tile_px).floor().max(0.) as i32;
    let x1 = ((f32::from(vis.right()) - ox) / tile_px).ceil().max(0.) as i32;
    let y1 = ((f32::from(vis.bottom()) - oy) / tile_px).ceil().max(0.) as i32;
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for ty in y0..y1 {
            let y = oy + ty as f32 * tile_px;
            for tx in x0..x1 {
                let x = ox + tx as f32 * tile_px;
                let rect = Bounds::new(point(px(x), px(y)), size(px(tile_px), px(tile_px)));
                let _ = window.paint_image(rect, Corners::default(), tile.clone(), 0, false);
            }
        }
    });
}

/// 分区小标题。
pub fn caption(text: impl Into<SharedString>) -> Div {
    div().text_size(px(11.5)).font_weight(FontWeight::SEMIBOLD).text_color(rgb(secondary())).child(text.into())
}

/// 设置卡片容器：标题、可选说明及后续控件。
pub fn card(title: impl Into<SharedString>, note: Option<String>) -> Div {
    let d = div()
        .flex()
        .flex_col()
        .gap_2()
        .p(px(12.))
        .rounded(px(8.))
        .bg(rgba(card_bg()))
        .border_1()
        .border_color(rgb(border()))
        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(title.into()));
    match note {
        Some(n) if !n.is_empty() => d.child(div().text_size(px(11.5)).text_color(rgb(secondary())).child(n)),
        _ => d,
    }
}

/// 格式化人类可读的字节大小字符串。
pub fn human_size(bytes: u64) -> String {
    let b = bytes as f64;
    match bytes {
        n if n >= 1 << 30 => format!("{:.1} GB", b / f64::from(1u32 << 30)),
        n if n >= 1 << 20 => format!("{:.1} MB", b / f64::from(1u32 << 20)),
        n if n >= 1 << 10 => format!("{:.1} KB", b / 1024.0),
        _ => format!("{bytes} B"),
    }
}

/// 悬停提示视图。
pub struct Tip(SharedString);

impl gpui::Render for Tip {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
            .max_w(px(640.))
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .bg(rgb(panel()))
            .border_1()
            .border_color(rgb(border()))
            .text_size(px(12.))
            .text_color(rgb(text()))
            .font_family(UI_FONT)
            .child(self.0.clone())
    }
}

/// 创建显示 `text` 的悬停提示视图。
pub fn tip(text: impl Into<SharedString>, cx: &mut gpui::App) -> gpui::AnyView {
    let t = text.into();
    cx.new(|_| Tip(t)).into()
}

/// 透明占位视图（拖拽分隔条时光标下不显示额外浮影）。
pub struct Blank;

impl gpui::Render for Blank {
    fn render(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
        div()
    }
}

#[cfg(test)]
mod tests {
    use gpui::AssetSource as _;

    /// 两个主题切换图标均内置为单色 SVG；未知路径返回 `None` 而非错误。
    #[test]
    fn theme_icons_are_built_in() {
        for p in [super::ICON_SUN, super::ICON_MOON] {
            let b = super::Assets.load(p).unwrap().unwrap();
            let s = std::str::from_utf8(&b).unwrap();
            assert!(s.starts_with("<svg") && s.contains("viewBox=\"0 0 24 24\""), "{p}");
            // 仅使用纯黑填充，便于 GPUI 作为遮罩按文字色重绘。
            assert!(!s.contains("fill=\"#") || s.matches("fill=\"#").count() == s.matches("fill=\"#000\"").count(), "{p}");
        }
        assert!(super::Assets.load("icons/none.svg").unwrap().is_none());
        assert_eq!(super::Assets.list("icons/").unwrap().len(), super::ICONS.len());
    }
}
