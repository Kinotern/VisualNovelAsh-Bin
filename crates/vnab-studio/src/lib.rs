//! vnab 类 Adobe 统一媒体检视工作区组件（宿主侧独立 crate，不认识任何具体引擎）。

#[macro_use]
extern crate vnab_core;

pub mod channels;
pub mod dock;
pub mod inspector;
pub mod ruler;
pub mod status;
pub mod theme;

pub use channels::{ChannelStats, ChannelView, apply_channel_filter, render_channels_panel, render_histogram, render_palette_grid};
pub use dock::{DockGroup, DockTab, render_dock_collapsed_rail, render_dock_group_header, render_dock_shell};
pub use inspector::{ExtraNote, MarkerJumpFn, render_inspect_report, render_markers_list};
pub use ruler::{RULER_SIZE, paint_canvas_guides, render_h_ruler, render_ruler_corner, render_v_ruler, specs_for_stage};
pub use status::{StatusChip, format_dpi, render_status_bar};
pub use theme::{StudioPalette, StudioTheme};
