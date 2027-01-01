//! 全应用上下文菜单声明式注册中心。
//!
//! 统一装配主浏览器（`BrowserAction`）、图层面板（`LayerMenuAction`）与立绘查看器（`ViewerAction`）的所有菜单表面：
//! - 严格依据 ABI 11 结构化元数据（[`ExportRole`]、[`Produces`]、[`ImportKind`]、[`vnab_core::browse::action_id`]）排序与去重；
//! - 零硬编码魔法 Action ID 字符串；
//! - 主窗口列表、顶栏导出、预览区、图层行共享同一套引擎导出与写回分组逻辑，保留全部 `note` 与确认文案。

use std::path::PathBuf;
use std::sync::Arc;

use gpui::Entity;
use vnab_core::browse::{ExportAction, ExportRole, ImportAction, ImportKind, Item, Loc, Media, Produces, Section, Tool, words};
use vnab_core::engine::Game;

use crate::input::TextInput;
use crate::model;
use crate::preview::{ExportKind, Mode};
use crate::settings::{Sort, SortKey};

use super::model::{MenuBuilder, MenuGroup, MenuItem, MenuModel, TextInputOp};

/// 分层图图层行右键动作（主窗口预览与立绘查看器共用）。
#[derive(Clone)]
pub enum LayerMenuAction {
    Solo(usize),
    OnlyPixels(usize),
    ExportLayer(usize),
    ExportShown,
    ExportAllLayers,
    EngineExport(ExportAction),
    CopyName(String),
    ReplacePng(usize),
    EngineImport(ImportAction),
}

/// 主窗口统一菜单动作枚举（替代原有分散的 `app::MenuAction`、`preview::MenuAct` 与 `layers::menu` 闭包）。
#[derive(Clone)]
pub enum BrowserAction {
    ExportRows {
        depth: usize,
        rows: Vec<usize>,
        target: model::ExportTarget,
    },
    ExportColumn {
        depth: usize,
    },
    ExportItem(Arc<dyn Game>, Loc, ExportAction),
    ImportItem(Arc<dyn Game>, Loc, ImportAction),
    PreviewOriginal {
        depth: usize,
        item: Item,
    },
    OpenEmbedded {
        depth: usize,
        item: Item,
    },
    UnpackExe {
        path: PathBuf,
        packer_name: String,
    },
    UnpackExeSaveAs {
        path: PathBuf,
        packer_name: String,
    },
    ArchiveAction {
        path: PathBuf,
        embedded: bool,
        extract: bool,
    },
    ExpandStego(PathBuf),
    CopyText(String),
    Reveal(PathBuf),
    RemoveRoot(PathBuf),
    RemoveRoots(Vec<PathBuf>),
    AskRemoveAll,
    Tool(Arc<dyn Game>, Tool),
    Viewer(Arc<dyn Game>),
    Port(Arc<dyn Game>),
    SelectAllColumn(usize),
    SelectAllConsole,
    SelectAllProps,
    SetSort(usize, Sort),
    Refresh,
    // 预览区统一动作
    PreviewCopy,
    PreviewSelectAll,
    PreviewToggleNode(usize),
    PreviewExpandAll,
    PreviewCollapseAll,
    PreviewJsonPretty(bool),
    PreviewExport(ExportKind),
    PreviewVideoScore(Option<usize>),
    PreviewVideoTrack(Option<usize>),
    PreviewSetMode(Mode),
    EditorCut,
    EditorCopy,
    EditorPaste,
    EditorSelectAll,
    EditorUndo,
    EditorRedo,
    // 图层面板
    Layer(LayerMenuAction),
    // 右侧 Studio 检视面板
    StudioExpandAll,
    StudioCollapseAll,
    // 全局搜索结果
    SearchJump {
        chain: Vec<String>,
        key: String,
        at: crate::search::Where,
    },
    SearchExpandAll,
    SearchCollapseAll,
    // 单行输入框右键编辑
    TextInput {
        input: Entity<TextInput>,
        op: TextInputOp,
    },
    /// 禁用占位项（如“先选择文件”）。
    Noop,
}

/// 立绘查看器统一菜单动作枚举。
#[derive(Clone)]
pub enum ViewerAction {
    Layer(LayerMenuAction),
    CopyText(String),
    SelectAllProps,
    StageFit,
    StageActual,
    StageToggleTrim,
    ExportCurrent,
    ExportGroup,
    ExportPage,
    PickGroup { cat: usize, item: usize },
    SelectVariant(String),
    TextInput { input: Entity<TextInput>, op: TextInputOp },
}

/// 列表行右键菜单上下文（同时用于后台异步补齐 `MenuTools` 后重建菜单）。
#[derive(Clone)]
pub struct RowMenu {
    pub depth: usize,
    pub rows: Vec<usize>,
    pub items: Vec<Item>,
    pub game: Option<Arc<dyn Game>>,
    /// 顶栏 `导出…` 下拉：仅展示导出分组与本栏全部导出。
    pub export_only: bool,
    /// 当前栏是否已完成列出（决定 `export_only` 是否附带“导出这一栏的全部原文件…”）。
    pub column_listed: bool,
}

/// 预览页静态脱壳能力摘要（若当前预览是可脱壳磁盘 PE）。
#[derive(Clone)]
pub struct PeMenuInfo {
    pub path: PathBuf,
    pub packer_name: String,
}

/// 多行代码编辑器当前可用编辑状态。
#[derive(Debug, Clone, Copy)]
pub struct EditorMenuCaps {
    pub has_selection: bool,
    pub can_undo: bool,
    pub can_redo: bool,
}

/// 文本 / 树 / Diff / JSON 预览右键上下文。
#[derive(Debug, Clone, Copy, Default)]
pub struct TextMenuCtx {
    pub has_selection: bool,
    pub is_diff: bool,
    pub has_fold: bool,
    pub is_tree: bool,
    pub tree_toggle_node: Option<(usize, bool)>,
    pub json_toggle: Option<bool>,
}

/// 视频音轨与外部配乐选择项上下文。
#[derive(Clone, Default)]
pub struct VideoMenuCtx {
    /// `(FFmpeg 流序号, 展示标签, 是否当前选中)`；仅当音轨数 ≥ 2 时填充。
    pub tracks: Vec<(usize, String, bool)>,
    /// 音轨为“自动选择”时为 `true`。
    pub track_auto: bool,
    /// `(配乐下标, 展示标签, 是否当前选中)`。
    pub scores: Vec<(usize, String, bool)>,
    /// 当前无声（未选配乐）时为 `true`。
    pub score_silent: bool,
}

/// 通用预览区右键上下文（供 Header / Image / Audio / Video / Live2D / Text / Editor / PE / Font 共用）。
#[derive(Clone)]
pub struct PreviewMenuCtx {
    pub name: String,
    pub loc: Loc,
    pub game: Option<Arc<dyn Game>>,
    pub export_actions: Vec<ExportAction>,
    pub import_actions: Vec<ImportAction>,
    pub preview_exports: Vec<(String, String, ExportKind)>,
    pub packer: Option<PeMenuInfo>,
}

/// 全局搜索结果行右键上下文。
#[derive(Clone)]
pub struct SearchHitMenu {
    pub shown_path: String,
    pub line_text: Option<String>,
    pub jump: Option<(Vec<String>, String, crate::search::Where)>,
    pub can_fold: bool,
}

// ---------------------------------------------------------------------- 共享辅助函数

/// 宿主通用转换导出选项（供单选、多选行菜单与顶栏导出共用）。
#[derive(Debug, Clone, Copy)]
pub struct ConversionOption {
    pub id: &'static str,
    pub label: &'static str,
    pub note: &'static str,
    pub target: model::ExportTarget,
    pub produces: Produces,
}

/// 宿主按 [`Media`] 提供的常规标准格式转换列表：
/// - 图片：PNG；
/// - 音频：WAV（无损浮点）/ FLAC / MP3 / M4A (AAC) / OGG (Opus)；
/// - 视频：MP4 / MKV（H.264 + AAC）；
/// - 文本：UTF-8 文本。
#[must_use]
pub fn conversions(media: Media) -> Vec<ConversionOption> {
    use vnab_media::transcode::{AudioFormat, VideoFormat};

    match media {
        Media::Image => vec![ConversionOption {
            id: "png",
            label: words::export_png_as(),
            note: "",
            target: model::ExportTarget::DefaultConverted,
            produces: Produces::Png,
        }],
        Media::Audio => AudioFormat::ALL
            .into_iter()
            .map(|fmt| ConversionOption {
                id: fmt.extension(),
                label: fmt.export_label(),
                note: fmt.short_note(),
                target: model::ExportTarget::Audio(fmt),
                produces: if fmt == AudioFormat::Wav { Produces::Wav } else { Produces::Other },
            })
            .collect(),
        Media::Video => VideoFormat::ALL
            .into_iter()
            .map(|fmt| ConversionOption {
                id: fmt.extension(),
                label: fmt.export_label(),
                note: fmt.short_note(),
                target: model::ExportTarget::Video(fmt),
                produces: Produces::Other,
            })
            .collect(),
        Media::Text => vec![ConversionOption {
            id: "txt",
            label: tr!("导出为 UTF-8 文本…", "Export as UTF-8 text…"),
            note: "",
            target: model::ExportTarget::DefaultConverted,
            produces: Produces::Text,
        }],
        Media::Script | Media::Data | Media::Binary | Media::Unknown => Vec::new(),
    }
}

/// 解析列表项对应的磁盘文件路径（与 `preview::pe::disk_path` 共用；是否为 PE 由后台 `detect_file` 按魔数核验）。
#[must_use]
pub fn host_exe_path(item: &Item, game: Option<&Arc<dyn Game>>) -> Option<PathBuf> {
    if item.kind != vnab_core::browse::ItemKind::File {
        return None;
    }
    crate::preview::pe::disk_path(&item.loc, game, &item.name)
}

fn push_unpack_entries(b: &mut MenuBuilder<BrowserAction>, path: &std::path::Path, packer_name: &str) {
    let out_path = vnab_core::unpack::default_output_path(path);
    let out_name = out_path.file_name().map_or_else(|| out_path.display().to_string(), |s| s.to_string_lossy().into_owned());
    b.push(
        MenuGroup::Export,
        MenuItem::new(
            "export.unpack_default",
            trf!("解开 {packer_name} 壳 → {out_name}", "Unpack {packer_name} → {out_name}"),
            BrowserAction::UnpackExe { path: path.to_path_buf(), packer_name: packer_name.to_owned() },
        )
        .note(tr!("同目录，不覆盖", "same folder, no overwrite")),
    );
    b.push(
        MenuGroup::Export,
        MenuItem::new(
            "export.unpack_save_as",
            trf!("解开 {packer_name} 壳并另存为…", "Unpack {packer_name} Save As…"),
            BrowserAction::UnpackExeSaveAs { path: path.to_path_buf(), packer_name: packer_name.to_owned() },
        )
        .note(tr!("自选路径，不覆盖", "choose path, no overwrite")),
    );
}

/// 按 `ExportRole`（`Canonical` → `Secondary`）把引擎单条目导出动作加入导出组（不含 `Raw`）。
fn push_engine_non_raw_exports<A>(b: &mut MenuBuilder<A>, exports: &[ExportAction], mut make: impl FnMut(&ExportAction) -> A) {
    for role in [ExportRole::Canonical, ExportRole::Secondary] {
        for act in exports.iter().filter(|a| a.role == role) {
            b.push(MenuGroup::Export, MenuItem::new(format!("export.engine.{}", act.id), act.label.clone(), make(act)).note(act.note.clone()));
        }
    }
}

/// 按规范顺序把引擎写回动作加入 `Write` 组：`Replace` / `Add` 在前，`Delete` 在末尾（均保留 `note`）。
fn push_engine_imports<A>(b: &mut MenuBuilder<A>, imports: &[ImportAction], mut make: impl FnMut(&ImportAction) -> A) {
    for act in imports.iter().filter(|a| a.kind != ImportKind::Delete).chain(imports.iter().filter(|a| a.kind == ImportKind::Delete)) {
        b.push(MenuGroup::Write, MenuItem::new(format!("write.engine.{}", act.id), act.label.clone(), make(act)).note(act.note.clone()).danger(true));
    }
}

fn push_clipboard_for_loc(b: &mut MenuBuilder<BrowserAction>, name: &str, loc: &Loc) {
    if !name.is_empty() {
        b.push(MenuGroup::Clipboard, MenuItem::new("clip.copy_name", tr!("复制名称", "Copy the name"), BrowserAction::CopyText(name.to_owned())));
    }
    if let Loc::Path(p) = loc {
        b.push(MenuGroup::Clipboard, MenuItem::new("clip.copy_path", tr!("复制路径", "Copy the path"), BrowserAction::CopyText(p.display().to_string())));
        b.push(MenuGroup::Clipboard, MenuItem::new("clip.reveal", tr!("在资源管理器中显示", "Show in Explorer"), BrowserAction::Reveal(p.clone())));
    }
}

/// 把引擎单条目导出、预览独有导出、原文件导出、PE 脱壳与引擎写回统一装进预览菜单构建器。
fn push_preview_exports_and_writes(b: &mut MenuBuilder<BrowserAction>, ctx: &PreviewMenuCtx) {
    let has_engine = ctx.game.is_some();
    let raw_action = has_engine.then(|| ctx.export_actions.iter().find(|a| a.role == ExportRole::Raw)).flatten();
    let engine_produces = |p: Produces| has_engine && ctx.export_actions.iter().any(|a| a.role != ExportRole::Raw && a.produces == p);
    let has_non_raw = has_engine && ctx.export_actions.iter().any(|a| a.role != ExportRole::Raw);

    if let Some(g) = &ctx.game {
        push_engine_non_raw_exports(b, &ctx.export_actions, |act| BrowserAction::ExportItem(g.clone(), ctx.loc.clone(), act.clone()));
    }

    for (label, note, kind) in &ctx.preview_exports {
        // 引擎已给出 Raw 导出时不重复列 Live2D 原包；引擎已给出对应可编辑导出时不重复列通用单帧/WAV/文本转换。
        if raw_action.is_some() && matches!(kind, ExportKind::Live2dPackage) {
            continue;
        }
        let suppressed = match kind {
            ExportKind::FirstFrame => engine_produces(Produces::Png) || has_non_raw,
            ExportKind::Audio(vnab_media::transcode::AudioFormat::Wav) => engine_produces(Produces::Wav),
            ExportKind::Text => engine_produces(Produces::Text),
            _ => false,
        };
        if suppressed {
            continue;
        }
        b.push(MenuGroup::Export, MenuItem::new(format!("export.preview.{kind:?}"), label.clone(), BrowserAction::PreviewExport(*kind)).note(note.clone()));
    }

    if let (Some(g), Some(raw_act)) = (&ctx.game, raw_action) {
        b.push(
            MenuGroup::Export,
            MenuItem::new("export.raw", words::export_original(), BrowserAction::ExportItem(g.clone(), ctx.loc.clone(), raw_act.clone()))
                .note(raw_act.note.clone()),
        );
    }

    if let Some(pk) = &ctx.packer {
        push_unpack_entries(b, &pk.path, &pk.packer_name);
    }

    if let Some(g) = &ctx.game {
        push_engine_imports(b, &ctx.import_actions, |act| BrowserAction::ImportItem(g.clone(), ctx.loc.clone(), act.clone()));
    }
}

// ---------------------------------------------------------------------- 各界面菜单构建器

/// `PlacesRow` / `ColumnRow` / `TopbarExport` 统一构建器（纯函数，可直接单测）。
#[must_use]
pub fn build_row_menu(
    m: &RowMenu, tools: Option<&[Tool]>, export_actions: &[ExportAction], import_actions: &[ImportAction], places_game: Option<&Arc<dyn Game>>,
    game_tools: &[Tool], packer: Option<&(PathBuf, vnab_core::unpack::PackerInfo)>,
) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    let n = m.items.len();
    let Some(first) = m.items.first() else {
        if m.export_only && m.depth > 0 && m.column_listed {
            b.push(
                MenuGroup::Export,
                MenuItem::new(
                    "export.column_all",
                    tr!("导出这一栏的全部原文件…", "Export all originals of this column…"),
                    BrowserAction::ExportColumn { depth: m.depth },
                ),
            );
        }
        return b.build();
    };

    let missing = first.tag.origin.as_ref().is_some_and(|o| o.missing);
    if n == 1
        && !missing
        && !m.export_only
        && let Loc::Path(path) = &first.loc
    {
        for (enabled, embedded, list_id, extract_id, list, extract) in [
            (
                vnab_archive::archives::is_candidate(path),
                false,
                "archive.list",
                "archive.extract",
                tr!("列出压缩包成员", "List archive members"),
                tr!("解压到…", "Extract archive to…"),
            ),
            (
                vnab_archive::stego::is_candidate(path),
                true,
                "stego.list",
                "stego.extract",
                tr!("检查内嵌文件", "Check for embedded files"),
                tr!("提取内嵌文件到…", "Extract embedded files to…"),
            ),
        ] {
            if enabled {
                b.push(MenuGroup::Primary, MenuItem::new(list_id, list, BrowserAction::ArchiveAction { path: path.clone(), embedded, extract: false }));
                b.push(MenuGroup::Export, MenuItem::new(extract_id, extract, BrowserAction::ArchiveAction { path: path.clone(), embedded, extract: true }));
                if !embedded && first.kind == vnab_core::browse::ItemKind::File {
                    b.push(
                        MenuGroup::Primary,
                        MenuItem::new(
                            "archive.preview-original",
                            tr!("按原文件预览", "Preview original file"),
                            BrowserAction::PreviewOriginal { depth: m.depth, item: first.clone() },
                        ),
                    );
                }
                if embedded {
                    b.push(
                        MenuGroup::Primary,
                        MenuItem::new(
                            "stego.play",
                            tr!("播放原视频", "Play original video"),
                            BrowserAction::PreviewOriginal { depth: m.depth, item: first.clone() },
                        ),
                    );
                    b.push(
                        MenuGroup::Export,
                        MenuItem::new(
                            "stego.expand",
                            tr!("提取并解包内嵌文件…", "Extract and unpack embedded files…"),
                            BrowserAction::ExpandStego(path.clone()),
                        ),
                    );
                }
            }
        }
    }
    let export_rows = |target| BrowserAction::ExportRows { depth: m.depth, rows: m.rows.clone(), target };
    let tool_produces = |p: Produces| tools.is_some_and(|t| t.iter().any(|x| x.section == Section::Export && x.produces == p));
    let action_produces = |p: Produces| export_actions.iter().any(|a| a.role != ExportRole::Raw && a.produces == p);
    let produced = |p: Produces| tool_produces(p) || action_produces(p);

    // 起始位置（depth == 0）
    if m.depth == 0 {
        if m.export_only {
            if let Some(g) = places_game {
                b.push(
                    MenuGroup::Export,
                    MenuItem::new("export.port", tr!("导出移植数据包", "Export the port package"), BrowserAction::Port(g.clone()))
                        .note(words::into(vnab_core::workplace::PORT)),
                );
            }
            b.push(
                MenuGroup::Export,
                MenuItem::new("export.all_orig", tr!("导出全部原文件…", "Export all originals…"), export_rows(model::ExportTarget::Original)),
            );
            return b.build();
        }
        if let Some(g) = places_game {
            b.push(MenuGroup::Primary, MenuItem::new("places.viewer", tr!("立绘查看器…", "Character viewer…"), BrowserAction::Viewer(g.clone())));
            for (idx, t) in game_tools.iter().filter(|t| t.section == Section::Info).enumerate() {
                b.push(
                    MenuGroup::Primary,
                    MenuItem::new(format!("places.info.{idx}"), t.title.clone(), BrowserAction::Tool(g.clone(), t.clone())).note(t.note.clone()),
                );
            }
            b.push(
                MenuGroup::Export,
                MenuItem::new("export.port", tr!("导出移植数据包", "Export the port package"), BrowserAction::Port(g.clone()))
                    .note(words::into(vnab_core::workplace::PORT)),
            );
        }
        if n == 1 {
            push_clipboard_for_loc(&mut b, &first.name, &first.loc);
            if let Loc::Path(p) = &first.loc {
                b.push(
                    MenuGroup::Manage,
                    MenuItem::new("manage.remove_root", tr!("从列表中移除", "Remove from the list"), BrowserAction::RemoveRoot(p.clone())).danger(true),
                );
            }
        } else {
            let paths: Vec<PathBuf> = m
                .items
                .iter()
                .filter_map(|item| match &item.loc {
                    Loc::Path(p) => Some(p.clone()),
                    _ => None,
                })
                .collect();
            if paths.len() == n {
                b.push(
                    MenuGroup::Export,
                    MenuItem::new("export.selected_orig", tr!("导出选中项的原文件…", "Export selected originals…"), export_rows(model::ExportTarget::Original)),
                );
                b.push(
                    MenuGroup::Manage,
                    MenuItem::new("manage.remove_roots", trf!("移除选中的 {n} 个", "Remove {n} selected"), BrowserAction::RemoveRoots(paths)).danger(true),
                );
            }
        }
        b.push(MenuGroup::Manage, MenuItem::new("manage.remove_all", tr!("全部移除…", "Remove all…"), BrowserAction::AskRemoveAll).danger(true));
        return b.build();
    }

    // 列内条目（depth > 0）
    if n == 1 {
        if !missing {
            if let Some(g) = &m.game {
                push_engine_non_raw_exports(&mut b, export_actions, |act| BrowserAction::ExportItem(g.clone(), first.loc.clone(), act.clone()));
            }
            if model::is_container(first) {
                if !tool_produces(Produces::Original) {
                    b.push(
                        MenuGroup::Export,
                        MenuItem::new("export.all_orig", tr!("导出全部原文件…", "Export all originals…"), export_rows(model::ExportTarget::Original)),
                    );
                }
            } else {
                if !m.export_only && model::is_openable_file(first) {
                    b.push(
                        MenuGroup::Primary,
                        MenuItem::new(
                            "primary.open_embedded",
                            if matches!(first.loc, Loc::Path(_)) {
                                tr!("分栏浏览压缩包", "Browse archive in columns")
                            } else {
                                tr!("打开内嵌文件", "Open embedded files")
                            },
                            BrowserAction::OpenEmbedded { depth: m.depth, item: first.clone() },
                        ),
                    );
                }
                if !tool_produces(Produces::Original) && first.tag.media != Media::Binary {
                    let raw_act = m.game.as_ref().and_then(|g| export_actions.iter().find(|a| a.role == ExportRole::Raw).map(|a| (g, a)));
                    let (act, note) = match raw_act {
                        Some((g, ra)) => (BrowserAction::ExportItem(g.clone(), first.loc.clone(), ra.clone()), ra.note.clone()),
                        None => (export_rows(model::ExportTarget::Original), String::new()),
                    };
                    b.push(MenuGroup::Export, MenuItem::new("export.raw", words::export_original(), act).note(note));
                }
                for opt in conversions(first.tag.media) {
                    if opt.produces != Produces::Other && produced(opt.produces) {
                        continue;
                    }
                    b.push(MenuGroup::Export, MenuItem::new(format!("export.conv.{}", opt.id), opt.label, export_rows(opt.target)).note(opt.note));
                }
            }
        }
    } else {
        // 多选：仅提供批量原文件导出与同类型常规格式转码导出（引擎单条目工具不适用）。
        let files = m.items.iter().all(|i| !model::is_container(i));
        b.push(
            MenuGroup::Export,
            MenuItem::new(
                "export.multi_orig",
                trf!("导出原文件（已选 {n} 个）…", "Export the originals ({n} selected)…"),
                export_rows(model::ExportTarget::Original),
            ),
        );
        let media = first.tag.media;
        if files && m.items.iter().all(|i| i.tag.media == media) {
            for opt in conversions(media) {
                let stem = opt.label.trim_end_matches('…');
                b.push(
                    MenuGroup::Export,
                    MenuItem::new(format!("export.multi_conv.{}", opt.id), trf!("{stem}（已选 {n} 个）…", "{stem} ({n} selected)…"), export_rows(opt.target))
                        .note(opt.note),
                );
            }
        }
    }

    // 引擎 item_tools（信息 → Primary；非危险导出 → Export；写回 → Write，位于 Replace/Add 与 Delete 之间）
    let mut write_tools: Vec<&Tool> = Vec::new();
    if !missing && let (Some(g), Some(tools)) = (&m.game, tools) {
        for (idx, t) in tools.iter().enumerate() {
            match t.section {
                Section::Info if !m.export_only => {
                    b.push(
                        MenuGroup::Primary,
                        MenuItem::new(format!("tool.info.{idx}"), t.title.clone(), BrowserAction::Tool(g.clone(), t.clone())).note(t.note.clone()),
                    );
                }
                Section::Export if !t.danger => {
                    b.push(
                        MenuGroup::Export,
                        MenuItem::new(format!("tool.export.{idx}"), t.title.clone(), BrowserAction::Tool(g.clone(), t.clone())).note(t.note.clone()),
                    );
                }
                Section::Export | Section::Write if !m.export_only => write_tools.push(t),
                _ => {}
            }
        }
    }

    // 宿主静态脱壳（排在导出组末尾，单选磁盘可执行文件时生效）
    if n == 1
        && !missing
        && let Some((exe_path, info)) = packer
    {
        push_unpack_entries(&mut b, exe_path, &info.name);
    }

    // 顶栏 `导出…` 模式：仅导出组 + 本栏全部导出
    if m.export_only {
        if m.game.is_some() && tools.is_none() && !missing && n == 1 {
            b.push_loading(MenuGroup::Export);
        }
        if m.column_listed {
            b.push_separator(MenuGroup::Export);
            b.push(
                MenuGroup::Export,
                MenuItem::new(
                    "export.column_all",
                    tr!("导出这一栏的全部原文件…", "Export all originals of this column…"),
                    BrowserAction::ExportColumn { depth: m.depth },
                ),
            );
        }
        return b.build();
    }

    if n == 1 && m.game.is_some() && tools.is_none() && !missing {
        b.push_loading(MenuGroup::Export);
    }

    // 写回组顺序：ImportAction(Replace / Add) → Tool(Write) → ImportAction(Delete)
    if n == 1
        && !missing
        && let Some(g) = &m.game
    {
        for act in import_actions.iter().filter(|a| a.kind != ImportKind::Delete) {
            b.push(
                MenuGroup::Write,
                MenuItem::new(format!("write.engine.{}", act.id), act.label.clone(), BrowserAction::ImportItem(g.clone(), first.loc.clone(), act.clone()))
                    .note(act.note.clone()),
            );
        }
        for (idx, t) in write_tools.into_iter().enumerate() {
            b.push(
                MenuGroup::Write,
                MenuItem::new(format!("write.tool.{idx}"), t.title.clone(), BrowserAction::Tool(g.clone(), t.clone())).note(t.note.clone()),
            );
        }
        for act in import_actions.iter().filter(|a| a.kind == ImportKind::Delete) {
            b.push(
                MenuGroup::Write,
                MenuItem::new(format!("write.engine.{}", act.id), act.label.clone(), BrowserAction::ImportItem(g.clone(), first.loc.clone(), act.clone()))
                    .note(act.note.clone()),
            );
        }
    }

    if n == 1 {
        push_clipboard_for_loc(&mut b, &first.name, &first.loc);
    }

    b.build()
}

fn push_sort_items(b: &mut MenuBuilder<BrowserAction>, depth: usize, sort: Sort) {
    b.push_heading(MenuGroup::Primary, tr!("排序依据", "Sort by"));
    for (id, key, label) in [
        ("sort.name", SortKey::Name, tr!("名称", "Name")),
        ("sort.date", SortKey::Date, tr!("日期", "Date")),
        ("sort.size", SortKey::Size, tr!("大小", "Size")),
        ("sort.kind", SortKey::Kind, tr!("类型", "Kind")),
    ] {
        b.push(MenuGroup::Primary, MenuItem::new(id, label, BrowserAction::SetSort(depth, Sort { key, desc: sort.desc })).checked(sort.key == key));
    }
    b.push_separator(MenuGroup::Primary);
    b.push(
        MenuGroup::Primary,
        MenuItem::new("sort.asc", tr!("升序", "Ascending"), BrowserAction::SetSort(depth, Sort { key: sort.key, desc: false })).checked(!sort.desc),
    );
    b.push(
        MenuGroup::Primary,
        MenuItem::new("sort.desc", tr!("降序", "Descending"), BrowserAction::SetSort(depth, Sort { key: sort.key, desc: true })).checked(sort.desc),
    );
}

/// 栏头排序按钮（`名称 ↑`）专属下拉菜单：只含排序字段与升序 / 降序。
#[must_use]
pub fn build_sort_menu(depth: usize, sort: Sort) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    if depth > 0 {
        push_sort_items(&mut b, depth, sort);
    }
    b.build()
}

/// 栏目空白处右键菜单（`ColumnBlank`）：全选、刷新、排序与导出整栏。
#[must_use]
pub fn build_column_menu(depth: usize, sort: Sort, has_files: bool, listed: bool) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    if depth > 0 && has_files {
        b.push(MenuGroup::Primary, MenuItem::new("col.select_all", tr!("全选", "Select all"), BrowserAction::SelectAllColumn(depth)).shortcut("Ctrl+A"));
    }
    b.push(MenuGroup::Primary, MenuItem::new("col.refresh", tr!("刷新", "Refresh"), BrowserAction::Refresh).shortcut("F5"));
    if depth > 0 {
        b.push_separator(MenuGroup::Primary);
        push_sort_items(&mut b, depth, sort);
    }
    if depth > 0 && listed {
        b.push(
            MenuGroup::Export,
            MenuItem::new("export.column_all", tr!("导出这一栏的全部原文件…", "Export all originals of this column…"), BrowserAction::ExportColumn { depth }),
        );
    }
    b.build()
}

/// `TopbarTools` 下拉菜单（按 `Tool::group` 分组，非危险在前、写回标红在后，带加载占位）。
#[must_use]
pub fn build_tools_menu(game: &Arc<dyn Game>, tools: &[Tool], loading: bool) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new().without_write_heading();
    let mut groups: Vec<&str> = Vec::new();
    for t in tools {
        if !groups.contains(&t.group.as_str()) {
            groups.push(&t.group);
        }
    }
    let mut seq = 0usize;
    for (gi, grp) in groups.into_iter().enumerate() {
        if gi > 0 {
            b.push_separator(MenuGroup::Primary);
        }
        b.push_heading(MenuGroup::Primary, grp);
        let of: Vec<&Tool> = tools.iter().filter(|t| t.group == grp).collect();
        for t in of.iter().filter(|t| !t.danger).chain(of.iter().filter(|t| t.danger)) {
            b.push(
                MenuGroup::Primary,
                MenuItem::new(format!("tools.{seq}"), t.title.clone(), BrowserAction::Tool(game.clone(), (*t).clone())).note(t.note.clone()).danger(t.danger),
            );
            seq += 1;
        }
    }
    if loading {
        b.push_loading(MenuGroup::Primary);
    }
    b.build()
}

/// `TopbarGameMore` 窄窗口下的“更多 ▾”下拉菜单（与 `PlacesRow` 保持一致文案与备注）。
#[must_use]
pub fn build_game_more_menu(game: &Arc<dyn Game>) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    b.push(MenuGroup::Primary, MenuItem::new("more.viewer", tr!("立绘查看器…", "Character viewer…"), BrowserAction::Viewer(game.clone())));
    b.push(
        MenuGroup::Export,
        MenuItem::new("more.port", tr!("导出移植数据包", "Export the port package"), BrowserAction::Port(game.clone()))
            .note(words::into(vnab_core::workplace::PORT)),
    );
    b.build()
}

/// `PreviewHeader` / `PreviewImage` / `PreviewAudio` / `PreviewLive2d` 共用菜单。
#[must_use]
pub fn build_preview_menu(ctx: &PreviewMenuCtx) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    push_preview_exports_and_writes(&mut b, ctx);
    push_clipboard_for_loc(&mut b, &ctx.name, &ctx.loc);
    b.build()
}

/// `PreviewText`（Read / Table / Tree / Source / Hex）统一四段菜单（Primary | Export | Clipboard | Write）。
#[must_use]
pub fn build_preview_text_menu(ctx: &PreviewMenuCtx, text: TextMenuCtx) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    if text.is_diff {
        b.push(MenuGroup::Primary, MenuItem::new("text.expand_all", tr!("展开全部红绿块", "Expand all diff blocks"), BrowserAction::PreviewExpandAll));
        b.push(MenuGroup::Primary, MenuItem::new("text.collapse_all", tr!("折叠全部红绿块", "Fold all diff blocks"), BrowserAction::PreviewCollapseAll));
    } else if text.is_tree {
        if let Some((node, is_open)) = text.tree_toggle_node {
            let label = if is_open { tr!("折叠", "Collapse") } else { tr!("展开", "Expand") };
            b.push(MenuGroup::Primary, MenuItem::new("text.toggle_node", label, BrowserAction::PreviewToggleNode(node)));
        }
        b.push(MenuGroup::Primary, MenuItem::new("text.expand_all", tr!("全部展开", "Expand all"), BrowserAction::PreviewExpandAll));
        b.push(MenuGroup::Primary, MenuItem::new("text.collapse_all", tr!("全部折叠", "Collapse all"), BrowserAction::PreviewCollapseAll));
    } else if text.has_fold {
        b.push(MenuGroup::Primary, MenuItem::new("text.expand_all", tr!("全部展开", "Expand all"), BrowserAction::PreviewExpandAll));
        b.push(MenuGroup::Primary, MenuItem::new("text.collapse_all", tr!("全部折叠", "Collapse all"), BrowserAction::PreviewCollapseAll));
    }
    if let Some(json_on) = text.json_toggle {
        let (label, next) = if json_on { (tr!("显示原文", "Show as is"), false) } else { (tr!("格式化 JSON", "Format JSON"), true) };
        b.push(MenuGroup::Primary, MenuItem::new("text.json_toggle", label, BrowserAction::PreviewJsonPretty(next)));
    }

    push_preview_exports_and_writes(&mut b, ctx);

    if text.has_selection {
        b.push(MenuGroup::Clipboard, MenuItem::new("text.copy", tr!("复制", "Copy"), BrowserAction::PreviewCopy).shortcut("Ctrl+C"));
    }
    b.push(MenuGroup::Clipboard, MenuItem::new("text.select_all", tr!("全选", "Select all"), BrowserAction::PreviewSelectAll).shortcut("Ctrl+A"));
    b.build()
}

/// `PreviewEditor` 多行编辑器右键菜单（含快捷键列、正确禁用态与同文件导出/写回）。
#[must_use]
pub fn build_preview_editor_menu(ctx: &PreviewMenuCtx, caps: EditorMenuCaps) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    b.push(MenuGroup::Primary, MenuItem::new("ed.cut", tr!("剪切", "Cut"), BrowserAction::EditorCut).shortcut("Ctrl+X").enabled(caps.has_selection));
    b.push(MenuGroup::Primary, MenuItem::new("ed.copy", tr!("复制", "Copy"), BrowserAction::EditorCopy).shortcut("Ctrl+C").enabled(caps.has_selection));
    b.push(MenuGroup::Primary, MenuItem::new("ed.paste", tr!("粘贴", "Paste"), BrowserAction::EditorPaste).shortcut("Ctrl+V"));
    b.push(MenuGroup::Primary, MenuItem::new("ed.select_all", tr!("全选", "Select all"), BrowserAction::EditorSelectAll).shortcut("Ctrl+A"));
    b.push_separator(MenuGroup::Primary);
    b.push(MenuGroup::Primary, MenuItem::new("ed.undo", tr!("撤销", "Undo"), BrowserAction::EditorUndo).shortcut("Ctrl+Z").enabled(caps.can_undo));
    b.push(MenuGroup::Primary, MenuItem::new("ed.redo", tr!("重做", "Redo"), BrowserAction::EditorRedo).shortcut("Ctrl+Y").enabled(caps.can_redo));
    push_preview_exports_and_writes(&mut b, ctx);
    b.build()
}

fn push_video_tracks(b: &mut MenuBuilder<BrowserAction>, v: &VideoMenuCtx, with_heading: bool) {
    if v.tracks.len() < 2 {
        return;
    }
    if with_heading {
        b.push_heading(MenuGroup::Primary, tr!("音轨", "Audio track"));
    }
    b.push(MenuGroup::Primary, MenuItem::new("video.track.auto", tr!("自动选择", "Auto"), BrowserAction::PreviewVideoTrack(None)).checked(v.track_auto));
    for (idx, label, on) in &v.tracks {
        b.push(MenuGroup::Primary, MenuItem::new(format!("video.track.{idx}"), label.clone(), BrowserAction::PreviewVideoTrack(Some(*idx))).checked(*on));
    }
}

fn push_video_scores(b: &mut MenuBuilder<BrowserAction>, v: &VideoMenuCtx, with_heading: bool) {
    if v.scores.is_empty() {
        return;
    }
    if with_heading {
        b.push_heading(MenuGroup::Primary, tr!("配乐", "Score"));
    }
    b.push(MenuGroup::Primary, MenuItem::new("video.score.silent", tr!("无声", "Silent"), BrowserAction::PreviewVideoScore(None)).checked(v.score_silent));
    for (i, label, on) in &v.scores {
        b.push(MenuGroup::Primary, MenuItem::new(format!("video.score.{i}"), label.clone(), BrowserAction::PreviewVideoScore(Some(*i))).checked(*on));
    }
}

/// `PreviewVideoTracks` 音轨按钮下拉菜单。
#[must_use]
pub fn build_video_tracks_menu(v: &VideoMenuCtx) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    push_video_tracks(&mut b, v, false);
    b.build()
}

/// `PreviewVideoScores` 配乐按钮下拉菜单。
#[must_use]
pub fn build_video_scores_menu(v: &VideoMenuCtx) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    push_video_scores(&mut b, v, false);
    b.build()
}

/// `PreviewVideo` 视频画面右键菜单（音轨/配乐 + 导出 + 复制 + 写回，无配乐时仍可导出）。
#[must_use]
pub fn build_preview_video_menu(ctx: &PreviewMenuCtx, v: &VideoMenuCtx) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    let has_tracks = v.tracks.len() >= 2;
    let has_scores = !v.scores.is_empty();
    push_video_tracks(&mut b, v, has_scores || has_tracks);
    if has_tracks && has_scores {
        b.push_separator(MenuGroup::Primary);
    }
    push_video_scores(&mut b, v, has_scores);
    push_preview_exports_and_writes(&mut b, ctx);
    push_clipboard_for_loc(&mut b, &ctx.name, &ctx.loc);
    b.build()
}

/// `PreviewPe` PE 检测页右键菜单。
#[must_use]
pub fn build_preview_pe_menu(ctx: &PreviewMenuCtx, in_hex: bool, summary: Option<String>) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    let (label, target) =
        if in_hex { (tr!("返回 PE 检测", "Back to PE inspection"), Mode::Read) } else { (tr!("切换到 Hex 视图", "Switch to Hex view"), Mode::Hex) };
    b.push(MenuGroup::Primary, MenuItem::new("pe.toggle_hex", label, BrowserAction::PreviewSetMode(target)));
    if let Some(pk) = &ctx.packer {
        push_unpack_entries(&mut b, &pk.path, &pk.packer_name);
    }
    if let Some(s) = summary
        && !s.is_empty()
    {
        b.push(MenuGroup::Clipboard, MenuItem::new("pe.copy_summary", tr!("复制 PE 摘要", "Copy PE summary"), BrowserAction::CopyText(s)));
    }
    push_clipboard_for_loc(&mut b, &ctx.name, &ctx.loc);
    b.build()
}

/// `PreviewFont` 字体页右键菜单。
#[must_use]
pub fn build_preview_font_menu(ctx: &PreviewMenuCtx, family: Option<String>) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    b.push(MenuGroup::Primary, MenuItem::new("font.to_hex", tr!("切换到 Hex 视图", "Switch to Hex view"), BrowserAction::PreviewSetMode(Mode::Hex)));
    push_preview_exports_and_writes(&mut b, ctx);
    if let Some(fam) = family
        && !fam.is_empty()
    {
        b.push(MenuGroup::Clipboard, MenuItem::new("font.copy_family", tr!("复制家族名", "Copy family name"), BrowserAction::CopyText(fam)));
    }
    push_clipboard_for_loc(&mut b, &ctx.name, &ctx.loc);
    b.build()
}

/// `StudioDock` 右侧元数据检视面板右键菜单。
#[must_use]
pub fn build_studio_dock_menu(has_sections: bool, all_text: String) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    if has_sections {
        b.push(MenuGroup::Primary, MenuItem::new("studio.expand_all", tr!("全部展开", "Expand all"), BrowserAction::StudioExpandAll));
        b.push(MenuGroup::Primary, MenuItem::new("studio.collapse_all", tr!("全部折叠", "Collapse all"), BrowserAction::StudioCollapseAll));
    }
    if !all_text.is_empty() {
        b.push(MenuGroup::Clipboard, MenuItem::new("studio.copy_all", tr!("复制全部元数据", "Copy all metadata"), BrowserAction::CopyText(all_text)));
    }
    b.build()
}

/// `LayerRow` 图层行右键菜单（主窗口与立绘查看器统一顺序：引擎规范导出 → 宿主图层导出 → 原文件 → 复制图层名 → 写回）。
#[allow(clippy::too_many_arguments, reason = "图层行上下文参数为平面标量切片，避免额外包装结构体")]
#[must_use]
pub fn build_layer_row_menu<A>(
    layer_idx: usize, layer_name: &str, pixels: bool, any_pixels: bool, editable: bool, export_actions: &[ExportAction], import_actions: &[ImportAction],
    wrap: impl Fn(LayerMenuAction) -> A,
) -> MenuModel<A> {
    let mut b = MenuBuilder::new();
    b.push(
        MenuGroup::Primary,
        MenuItem::new("layer.solo", tr!("只显示这一层", "Show only this layer"), wrap(LayerMenuAction::Solo(layer_idx)))
            .shortcut(tr!("Alt+点眼睛", "Alt+Click eye")),
    );
    if pixels {
        b.push(
            MenuGroup::Primary,
            MenuItem::new("layer.only_pixels", tr!("只看这一层的像素", "View this layer's own pixels"), wrap(LayerMenuAction::OnlyPixels(layer_idx))),
        );
    }

    // 导出组严格遵循规范顺序：引擎 Canonical/Secondary → 宿主图层导出 → 引擎 Raw。
    push_engine_non_raw_exports(&mut b, export_actions, |act| wrap(LayerMenuAction::EngineExport(act.clone())));
    if pixels {
        b.push(
            MenuGroup::Export,
            MenuItem::new("layer.export_one", tr!("导出这一层 PNG…", "Export this layer as PNG…"), wrap(LayerMenuAction::ExportLayer(layer_idx))),
        );
    }
    b.push(
        MenuGroup::Export,
        MenuItem::new("layer.export_shown", tr!("导出当前显示的整图 PNG…", "Export the picture as shown as PNG…"), wrap(LayerMenuAction::ExportShown)),
    );
    if any_pixels {
        b.push(
            MenuGroup::Export,
            MenuItem::new("layer.export_all", tr!("导出全部图层 PNG（文件夹）…", "Export all layers as PNG (folder)…"), wrap(LayerMenuAction::ExportAllLayers)),
        );
    }
    if let Some(raw_act) = export_actions.iter().find(|a| a.role == ExportRole::Raw) {
        b.push(
            MenuGroup::Export,
            MenuItem::new("export.raw", words::export_original(), wrap(LayerMenuAction::EngineExport(raw_act.clone()))).note(raw_act.note.clone()),
        );
    }

    if !layer_name.is_empty() {
        b.push(
            MenuGroup::Clipboard,
            MenuItem::new("layer.copy_name", tr!("复制图层名", "Copy layer name"), wrap(LayerMenuAction::CopyName(layer_name.to_owned()))),
        );
    }

    if editable && pixels {
        b.push(
            MenuGroup::Write,
            MenuItem::new("write.layer.replace_png", tr!("替换这一层 PNG…", "Replace this layer PNG…"), wrap(LayerMenuAction::ReplacePng(layer_idx)))
                .note(tr!("就地更新，点击保存写回", "updates in place; click Save to write")),
        );
    }
    push_engine_imports(&mut b, import_actions, |act| wrap(LayerMenuAction::EngineImport(act.clone())));
    b.build()
}

/// `ConsoleLog` 控制台日志右键菜单。
#[must_use]
pub fn build_console_menu(selection: Option<String>, all: String) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    if let Some(sel) = selection
        && !sel.is_empty()
    {
        b.push(MenuGroup::Clipboard, MenuItem::new("console.copy", tr!("复制", "Copy"), BrowserAction::CopyText(sel)).shortcut("Ctrl+C"));
    }
    if !all.is_empty() {
        b.push(MenuGroup::Clipboard, MenuItem::new("console.copy_all", tr!("复制全部", "Copy all"), BrowserAction::CopyText(all)));
        b.push(MenuGroup::Clipboard, MenuItem::new("console.select_all", tr!("全选", "Select all"), BrowserAction::SelectAllConsole).shortcut("Ctrl+A"));
    }
    b.build()
}

/// `PropsPanel` / `ViewerProps` 属性面板右键菜单（主窗口与查看器共用）。
#[must_use]
pub fn build_props_menu<A>(selection: Option<String>, all: String, copy: impl Fn(String) -> A, select_all: A) -> MenuModel<A> {
    let mut b = MenuBuilder::new();
    if let Some(sel) = selection
        && !sel.is_empty()
    {
        b.push(MenuGroup::Clipboard, MenuItem::new("props.copy", tr!("复制", "Copy"), copy(sel)).shortcut("Ctrl+C"));
    }
    if !all.is_empty() {
        b.push(MenuGroup::Clipboard, MenuItem::new("props.copy_all", tr!("复制全部", "Copy all"), copy(all)));
        b.push(MenuGroup::Clipboard, MenuItem::new("props.select_all", tr!("全选", "Select all"), select_all).shortcut("Ctrl+A"));
    }
    b.build()
}

/// `TextInput` 单行输入框通用右键菜单（剪切 / 复制 / 粘贴 / 全选）。
#[must_use]
pub fn build_text_input_menu<A>(has_selection: bool, has_text: bool, make: impl Fn(TextInputOp) -> A) -> MenuModel<A> {
    let mut b = MenuBuilder::new();
    b.push(MenuGroup::Primary, MenuItem::new("input.cut", tr!("剪切", "Cut"), make(TextInputOp::Cut)).shortcut("Ctrl+X").enabled(has_selection));
    b.push(MenuGroup::Primary, MenuItem::new("input.copy", tr!("复制", "Copy"), make(TextInputOp::Copy)).shortcut("Ctrl+C").enabled(has_selection));
    b.push(MenuGroup::Primary, MenuItem::new("input.paste", tr!("粘贴", "Paste"), make(TextInputOp::Paste)).shortcut("Ctrl+V"));
    b.push(MenuGroup::Primary, MenuItem::new("input.select_all", tr!("全选", "Select all"), make(TextInputOp::SelectAll)).shortcut("Ctrl+A").enabled(has_text));
    b.build()
}

/// `SearchResults` 全局搜索结果右键菜单。
#[must_use]
pub fn build_search_result_menu(hit: SearchHitMenu) -> MenuModel<BrowserAction> {
    let mut b = MenuBuilder::new();
    if let Some((chain, key, at)) = hit.jump {
        b.push(MenuGroup::Primary, MenuItem::new("search.jump", tr!("跳转定位", "Jump to match"), BrowserAction::SearchJump { chain, key, at }));
    }
    if hit.can_fold {
        b.push(MenuGroup::Primary, MenuItem::new("search.expand_all", tr!("全部展开", "Expand all"), BrowserAction::SearchExpandAll));
        b.push(MenuGroup::Primary, MenuItem::new("search.collapse_all", tr!("全部折叠", "Collapse all"), BrowserAction::SearchCollapseAll));
    }
    if !hit.shown_path.is_empty() {
        b.push(MenuGroup::Clipboard, MenuItem::new("search.copy_path", tr!("复制路径", "Copy the path"), BrowserAction::CopyText(hit.shown_path)));
    }
    if let Some(line) = hit.line_text
        && !line.is_empty()
    {
        b.push(MenuGroup::Clipboard, MenuItem::new("search.copy_line", tr!("复制命中行", "Copy matched line"), BrowserAction::CopyText(line)));
    }
    b.build()
}

/// `ViewerStage` 立绘查看器舞台右键菜单。
#[must_use]
pub fn build_viewer_stage_menu(trim: bool, can_export_cur: bool, can_export_group: bool, current_name: Option<String>) -> MenuModel<ViewerAction> {
    let mut b = MenuBuilder::new();
    b.push(MenuGroup::Primary, MenuItem::new("viewer.fit", tr!("适应窗口", "Fit to window"), ViewerAction::StageFit));
    b.push(MenuGroup::Primary, MenuItem::new("viewer.actual", tr!("原始大小（100%）", "Actual size (100%)"), ViewerAction::StageActual));
    b.push(MenuGroup::Primary, MenuItem::new("viewer.trim", tr!("裁边", "Trim transparent borders"), ViewerAction::StageToggleTrim).checked(trim));
    if can_export_cur {
        b.push(MenuGroup::Export, MenuItem::new("viewer.export_cur", tr!("导出当前 PNG", "Export current PNG"), ViewerAction::ExportCurrent));
    }
    if can_export_group {
        b.push(MenuGroup::Export, MenuItem::new("viewer.export_group", tr!("导出本组", "Export group"), ViewerAction::ExportGroup));
    }
    if let Some(name) = current_name
        && !name.is_empty()
    {
        b.push(MenuGroup::Clipboard, MenuItem::new("viewer.copy_name", tr!("复制名称", "Copy the name"), ViewerAction::CopyText(name)));
    }
    b.build()
}

/// `ViewerItem` 立绘查看器左侧分组行 / 缩略图格右键菜单。
#[must_use]
pub fn build_viewer_item_menu(
    label: &str, pick: Option<(usize, usize)>, variant: Option<String>, can_export_cur: bool, can_export_group: bool, can_export_page: bool,
) -> MenuModel<ViewerAction> {
    let mut b = MenuBuilder::new();
    if let Some((cat, item)) = pick {
        b.push(MenuGroup::Primary, MenuItem::new("viewer.pick_group", tr!("查看此分组", "View this group"), ViewerAction::PickGroup { cat, item }));
    }
    if let Some(v) = variant {
        b.push(MenuGroup::Primary, MenuItem::new("viewer.pick_variant", tr!("查看此差分", "View this variant"), ViewerAction::SelectVariant(v)));
    }
    if can_export_cur {
        b.push(MenuGroup::Export, MenuItem::new("viewer.export_cur", tr!("导出当前 PNG", "Export current PNG"), ViewerAction::ExportCurrent));
    }
    if can_export_group {
        b.push(MenuGroup::Export, MenuItem::new("viewer.export_group", tr!("导出本组", "Export group"), ViewerAction::ExportGroup));
    }
    if can_export_page {
        b.push(MenuGroup::Export, MenuItem::new("viewer.export_page", tr!("导出本页全部", "Export this page"), ViewerAction::ExportPage));
    }
    if !label.is_empty() {
        b.push(MenuGroup::Clipboard, MenuItem::new("viewer.copy_name", tr!("复制名称", "Copy the name"), ViewerAction::CopyText(label.to_owned())));
    }
    b.build()
}
