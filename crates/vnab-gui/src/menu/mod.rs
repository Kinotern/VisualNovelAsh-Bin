//! 宿主统一右键菜单与弹层注册体系：数据模型、唯一渲染壳、全视图声明式注册表与防回退守卫测试。
//!
//! 整套界面（主浏览器 `Browser` 与立绘查看器 `Viewer`）的所有上下文菜单、下拉按钮菜单与浮动弹层遮罩均经由本模块构建：
//! - [`model`]：五段式 [`MenuGroup`]、[`MenuAnchor`]、[`MenuItem`]、[`MenuBuilder`]、[`MenuState`] 与键盘导航；
//! - [`render`]：唯一 `Z_POPUP` 遮罩 [`popup_scrim`] 与唯一菜单渲染器 [`render_menu`]（含 `scrollbar::area_with`、勾选槽、快捷键列、备注列）；
//! - [`registry`]：全应用菜单表面的声明式装配中心（零魔法字符串、按 `ExportRole` / `Produces` / `action_id` 精确去重）。

pub mod model;
pub mod registry;
pub mod render;

#[cfg(test)]
mod tests;

pub use model::{MenuAnchor, MenuBuilder, MenuGroup, MenuItem, MenuModel, MenuState, TextInputOp};
pub use registry::{
    BrowserAction, EditorMenuCaps, LayerMenuAction, PeMenuInfo, PreviewMenuCtx, RowMenu, SearchHitMenu, TextMenuCtx, VideoMenuCtx, ViewerAction,
};
pub use render::{MenuKeyOutcome, handle_menu_key, popup_scrim, render_menu};
