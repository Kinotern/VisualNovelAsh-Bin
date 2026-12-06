//! 统一右键菜单体系的矩阵单测与源码防回退守卫测试。

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gpui::{Bounds, point, px, size};
use vnab_core::Task;
use vnab_core::browse::{Content, EngineSettings, ExportAction, ExportRole, ImportAction, Item, ItemKind, Loc, Media, Produces, Tag, Tool, action_id, words};
use vnab_core::engine::{Engine, Game, MenuEntry as CliMenuEntry, Support};

use crate::preview::ExportKind;
use crate::settings::Sort;

use super::model::{MenuAnchor, MenuBuilder, MenuEntry, MenuGroup, MenuItem, MenuModel, MenuState, TextInputOp, norm_label};
use super::registry::{
    BrowserAction, EditorMenuCaps, LayerMenuAction, PeMenuInfo, PreviewMenuCtx, RowMenu, SearchHitMenu, TextMenuCtx, VideoMenuCtx, ViewerAction,
    build_column_menu, build_console_menu, build_game_more_menu, build_layer_row_menu, build_preview_editor_menu, build_preview_font_menu, build_preview_menu,
    build_preview_pe_menu, build_preview_text_menu, build_preview_video_menu, build_props_menu, build_row_menu, build_search_result_menu, build_sort_menu,
    build_studio_dock_menu, build_text_input_menu, build_tools_menu, build_video_scores_menu, build_video_tracks_menu, build_viewer_item_menu,
    build_viewer_stage_menu,
};

struct DummyEngine;
impl Engine for DummyEngine {
    fn id(&self) -> &'static str {
        "dummy"
    }
    fn name(&self) -> &'static str {
        "Dummy"
    }
    fn description(&self) -> String {
        String::new()
    }
    fn layout_evidence(&self, _: &Path) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    fn open(&self, _: &Path) -> anyhow::Result<Arc<dyn Game>> {
        anyhow::bail!("dummy")
    }
    fn support(&self) -> Support {
        Support::default()
    }
    fn run(&self, _: &[String], _: &Task) -> anyhow::Result<()> {
        Ok(())
    }
    fn help(&self) -> String {
        String::new()
    }
    fn menu(&self) -> Vec<CliMenuEntry> {
        Vec::new()
    }
}

struct DummyGame(PathBuf);
impl Game for DummyGame {
    fn engine(&self) -> &'static dyn Engine {
        &DummyEngine
    }
    fn root(&self) -> &Path {
        &self.0
    }
    fn children(&self, _: &Loc, _: &EngineSettings) -> anyhow::Result<Vec<Item>> {
        Ok(Vec::new())
    }
    fn is_archive(&self, _: &Path) -> bool {
        false
    }
    fn load(&self, _: &Loc, _: &EngineSettings, _: &Task) -> anyhow::Result<Content> {
        anyhow::bail!("dummy")
    }
    fn tools(&self, _: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    fn rebuild(&self, _: &vnab_core::browse::Edit, _: &str, _: &EngineSettings, _: &Task) -> anyhow::Result<String> {
        Ok(String::new())
    }
}

fn sample_item(name: &str, kind: ItemKind, media: Media) -> Item {
    Item { name: name.into(), kind, size: 16, count: None, time: 0, loc: Loc::Path(PathBuf::from(name)), tag: Tag::media(media) }
}

fn labels<A>(m: &MenuModel<A>) -> Vec<String> {
    m.entries.iter().filter_map(MenuEntry::as_item).map(|it| it.label.clone()).collect()
}

fn ids<A>(m: &MenuModel<A>) -> Vec<String> {
    m.entries.iter().filter_map(MenuEntry::as_item).map(|it| it.id.clone()).collect()
}

/// 验证任意菜单模型均满足统一不变量：
/// 1) 无首尾分隔线、无连续分隔线、无后随空组的孤立标题；
/// 2) 稳定 ID 全局唯一，同组内无重复可见标签，无旧式 `" · "` 拼前缀；
/// 3) 每个菜单项的 `label` 与 `id` 均非空。
fn assert_menu_invariants<A>(name: &str, m: &MenuModel<A>) {
    assert!(!matches!(m.entries.first(), Some(MenuEntry::Separator)), "{name}: leading separator");
    assert!(!matches!(m.entries.last(), Some(MenuEntry::Separator)), "{name}: trailing separator");
    assert!(!m.entries.windows(2).any(|w| matches!(w[0], MenuEntry::Separator) && matches!(w[1], MenuEntry::Separator)), "{name}: consecutive separators");
    let mut seen_ids = HashSet::new();
    let mut group_labels = HashSet::new();
    for (i, e) in m.entries.iter().enumerate() {
        match e {
            MenuEntry::Separator => group_labels.clear(),
            MenuEntry::Heading(h) => {
                assert!(!h.trim().is_empty(), "{name}: empty heading");
                let has_item = m.entries[i + 1..]
                    .iter()
                    .take_while(|x| !matches!(x, MenuEntry::Separator | MenuEntry::Heading(_)))
                    .any(|x| matches!(x, MenuEntry::Item(_) | MenuEntry::Loading));
                assert!(has_item, "{name}: dangling heading {h:?}");
            }
            MenuEntry::Loading => {}
            MenuEntry::Item(it) => {
                assert!(!it.id.is_empty(), "{name}: empty id on {:?}", it.label);
                assert!(!it.label.trim().is_empty(), "{name}: empty label on {:?}", it.id);
                assert!(seen_ids.insert(it.id.clone()), "{name}: duplicate id {:?}", it.id);
                assert!(group_labels.insert(norm_label(&it.label)), "{name}: duplicate label {:?} in same group", it.label);
            }
        }
    }
}

/// 守卫测试（类比 `scrollbar::tests::scroll_containers_come_from_one_place`）：
/// 禁止在 `src/menu/` 之外直接挂载 `Z_POPUP` 弹层、定义平行 `MenuAct`，或硬编码魔法 Action ID 字符串。
#[::core::prelude::v1::test]
fn context_menus_come_from_one_place() {
    const BANNED: &[&str] =
        &["with_priority(Z_POPUP)", "enum MenuAct", "MenuAct::", "== \"raw\"", "!= \"raw\"", "== \"replace_raw\"", "\"save_layers\"", "\"save_live2d\""];
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut bad = Vec::new();
    let mut stack = vec![src.clone()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).unwrap() {
            let p = e.unwrap().path();
            let rel = p.strip_prefix(&src).unwrap().to_string_lossy().replace('\\', "/");
            if p.is_dir() {
                if rel != "menu" {
                    stack.push(p);
                }
                continue;
            }
            if p.extension().is_none_or(|x| x != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&p).unwrap();
            for (n, line) in text.lines().enumerate() {
                let code = line.split("//").next().unwrap_or("");
                if BANNED.iter().any(|b| code.contains(b)) {
                    bad.push(format!("{rel}:{}: {}", n + 1, line.trim()));
                }
            }
        }
    }
    assert!(bad.is_empty(), "检测到绕过 src/menu/ 的平行菜单或魔法 Action ID：\n{}", bad.join("\n"));
}

#[::core::prelude::v1::test]
fn keyboard_navigation_skips_non_actionable_and_wraps() {
    let mut b = MenuBuilder::new();
    b.push_heading(MenuGroup::Primary, "Group 1");
    b.push(MenuGroup::Primary, MenuItem::new("a", "Disabled First", 1u8).enabled(false));
    b.push(MenuGroup::Primary, MenuItem::new("b", "First Enabled", 2u8));
    b.push_separator(MenuGroup::Primary);
    b.push(MenuGroup::Export, MenuItem::new("c", "Middle Enabled", 3u8));
    b.push_loading(MenuGroup::Export);
    b.push(MenuGroup::Write, MenuItem::new("d", "Danger Write", 4u8));
    let model = b.build();
    assert_menu_invariants("kb_nav", &model);

    let mut st = MenuState::new("kb", MenuAnchor::Cursor(point(px(0.), px(0.))), model).unwrap();
    assert_eq!(st.active_action(), None);
    assert!(st.move_highlight(1));
    assert_eq!(st.active_action(), Some(2));
    assert!(st.move_highlight(1));
    assert_eq!(st.active_action(), Some(3));
    assert!(st.move_highlight(1));
    assert_eq!(st.active_action(), Some(4));
    // 向下越界时回绕到首个可用项。
    assert!(st.move_highlight(1));
    assert_eq!(st.active_action(), Some(2));
    // 向上越界时回绕到最后一个可用项。
    assert!(st.move_highlight(-1));
    assert_eq!(st.active_action(), Some(4));
    assert!(st.highlight_edge(false));
    assert_eq!(st.active_action(), Some(2));
    assert!(st.highlight_edge(true));
    assert_eq!(st.active_action(), Some(4));

    // 空模型返回 `None`（空菜单守卫）。
    assert!(MenuState::new("empty", MenuAnchor::Cursor(point(px(0.), px(0.))), MenuModel::<u8>::default()).is_none());
}

#[::core::prelude::v1::test]
fn anchor_below_uses_bottom_left_with_fallback() {
    let valid = Bounds::new(point(px(100.), px(20.)), size(px(80.), px(26.)));
    let a = MenuAnchor::below_or_cursor(valid, point(px(5.), px(5.)));
    assert_eq!(a.origin(), point(px(100.), px(50.)));

    let zero = Bounds::default();
    let f = MenuAnchor::below_or_cursor(zero, point(px(42.), px(64.)));
    assert_eq!(f.origin(), point(px(42.), px(64.)));
}

#[::core::prelude::v1::test]
fn row_menu_canonical_order_dedup_and_write_group() {
    for zh in [true, false] {
        vnab_core::i18n::with_zh(zh, || {
            let game: Arc<dyn Game> = Arc::new(DummyGame(PathBuf::from("D:/game")));
            let m = RowMenu {
                depth: 2,
                rows: vec![0],
                items: vec![sample_item("cg.pimg", ItemKind::File, Media::Image)],
                game: Some(game.clone()),
                export_only: false,
                column_listed: true,
            };
            let exports = vec![
                ExportAction::secondary(action_id::EXPORT_DIFF_MERGED, words::export_diff_merged_dir(), "cg_merged")
                    .note("diff.toml + PNG")
                    .dir()
                    .produces(Produces::Png),
                ExportAction::canonical(action_id::EXPORT_PSD, words::export_psd(), "cg.psd").note(".psd").produces(Produces::Png),
                ExportAction::raw("cg.pimg"),
            ];
            let imports = vec![
                ImportAction::delete(words::into_archive_out_dir()),
                ImportAction::replace(action_id::IMPORT_PSD, words::import_psd(), words::into_archive_out_dir()).extensions(["psd"]),
            ];
            let tools = vec![
                Tool::new("View header", "", vec!["info".into()]).info(),
                Tool::new("Export to workplace", words::into_archive_out_dir(), vec!["exp".into()]).produces(Produces::Other),
                Tool::new("Rebuild archive", words::into_archive_out_dir(), vec!["wr".into()]).write(),
            ];
            let model = build_row_menu(&m, Some(&tools), &exports, &imports, None, &[], None);
            assert_menu_invariants("row_canonical", &model);

            let id_list = ids(&model);
            // 槽位顺序：Primary (tool.info) < Canonical (psd) < Secondary (diff_merged) < Raw < Tool(export) < Clipboard < Replace < Tool(write) < Delete。
            let pos = |id: &str| id_list.iter().position(|x| x == id).unwrap_or_else(|| panic!("missing {id} in {id_list:?}"));
            assert!(pos("tool.info.0") < pos("export.engine.psd"));
            assert!(pos("export.engine.psd") < pos("export.engine.diff_merged"));
            assert!(pos("export.engine.diff_merged") < pos("export.raw"));
            assert!(pos("export.raw") < pos("tool.export.1"));
            assert!(pos("tool.export.1") < pos("clip.copy_name"));
            assert!(pos("clip.copy_name") < pos("write.engine.import_psd"));
            assert!(pos("write.engine.import_psd") < pos("write.tool.0"));
            assert!(pos("write.tool.0") < pos("write.engine.delete_member"));

            // 引擎已声明 `Produces::Png`，宿主通用 PNG 转换导出自动抑制。
            assert!(!id_list.iter().any(|x| x.starts_with("export.conv.")), "{id_list:?}");

            // 所有写操作项均为 `danger = true` 且保留说明文案。
            for it in model.entries.iter().filter_map(MenuEntry::as_item).filter(|it| it.id.starts_with("write.")) {
                assert!(it.danger, "write item {:?} must be danger", it.id);
                assert!(!it.note.is_empty(), "write item {:?} must preserve note", it.id);
            }
        });
    }
}

#[::core::prelude::v1::test]
fn missing_binary_and_packed_exe_row_menus() {
    let game: Arc<dyn Game> = Arc::new(DummyGame(PathBuf::from("D:/game")));
    // 缺失占位项：无导出、无写入，仅保留剪贴板项。
    let mut missing = sample_item("ghost.png", ItemKind::File, Media::Image);
    missing.tag.origin = Some(vnab_core::browse::Origin { label: "missing".into(), detail: "test".into(), missing: true });
    let m_missing = RowMenu { depth: 1, rows: vec![0], items: vec![missing], game: Some(game.clone()), export_only: false, column_listed: true };
    let mod_missing = build_row_menu(&m_missing, None, &[ExportAction::raw("ghost.png")], &[ImportAction::delete("→ out")], None, &[], None);
    assert_menu_invariants("missing_row", &mod_missing);
    assert!(ids(&mod_missing).iter().all(|id| id.starts_with("clip.")), "{:?}", ids(&mod_missing));

    // 未加壳的原生 EXE：不提供通用原始导出。
    let m_exe = RowMenu {
        depth: 1,
        rows: vec![0],
        items: vec![sample_item("game.exe", ItemKind::File, Media::Binary)],
        game: Some(game),
        export_only: false,
        column_listed: true,
    };
    let mod_plain = build_row_menu(&m_exe, Some(&[]), &[], &[], None, &[], None);
    assert_menu_invariants("plain_exe", &mod_plain);
    assert!(!ids(&mod_plain).iter().any(|id| id.starts_with("export.")));

    // 加壳 EXE：提供默认脱壳与另存为脱壳两项。
    let packer = (
        PathBuf::from("D:/game/game.exe"),
        vnab_core::unpack::PackerInfo {
            kind: vnab_core::unpack::PackerKind::Mpress,
            name: "MPRESS".to_owned(),
            version: "v2.x".to_owned(),
            detail: String::new(),
        },
    );
    let mod_packed = build_row_menu(&m_exe, Some(&[]), &[], &[], None, &[], Some(&packer));
    assert_menu_invariants("packed_exe", &mod_packed);
    assert!(ids(&mod_packed).contains(&"export.unpack_default".to_owned()));
    assert!(ids(&mod_packed).contains(&"export.unpack_save_as".to_owned()));
}

#[::core::prelude::v1::test]
fn all_surfaces_follow_menu_invariants_bilingual() {
    let game: Arc<dyn Game> = Arc::new(DummyGame(PathBuf::from("D:/game")));
    let pctx = PreviewMenuCtx {
        name: "scene.ks".into(),
        loc: Loc::Path(PathBuf::from("D:/game/scene.ks")),
        game: Some(game.clone()),
        export_actions: vec![
            ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_editable_text(), "scene.txt").note(".txt").produces(Produces::Text),
            ExportAction::raw("scene.ks"),
        ],
        import_actions: vec![ImportAction::replace_raw(words::into_archive_out_dir()), ImportAction::delete(words::into_archive_out_dir())],
        preview_exports: vec![
            ("Export UTF-8…".into(), String::new(), ExportKind::Text),
            ("Export GIF…".into(), String::new(), ExportKind::Gif),
            ("Export as MP4…".into(), "H.264 + AAC".into(), ExportKind::Video(vnab_media::transcode::VideoFormat::Mp4)),
        ],
        packer: Some(PeMenuInfo { path: PathBuf::from("D:/game/game.exe"), packer_name: "UPX".into() }),
    };

    for zh in [true, false] {
        vnab_core::i18n::with_zh(zh, || {
            let places = RowMenu {
                depth: 0,
                rows: vec![0],
                items: vec![sample_item("D:/game", ItemKind::Dir, Media::Unknown)],
                game: None,
                export_only: false,
                column_listed: false,
            };
            assert_menu_invariants("PlacesRow", &build_row_menu(&places, None, &[], &[], Some(&game), &[], None));
            let places_exp = RowMenu { export_only: true, ..places };
            let m_places_exp = build_row_menu(&places_exp, None, &[], &[], Some(&game), &[], None);
            assert_menu_invariants("TopbarExport(Places)", &m_places_exp);
            assert!(ids(&m_places_exp).contains(&"export.port".to_owned()));

            let m_sort = build_sort_menu(2, Sort::default());
            assert_menu_invariants("ColumnSort", &m_sort);
            assert!(m_sort.has_check_column());
            assert_eq!(ids(&m_sort), ["sort.name", "sort.date", "sort.size", "sort.kind", "sort.asc", "sort.desc"]);

            let m_col = build_column_menu(2, Sort::default(), true, true);
            assert_menu_invariants("ColumnBlank", &m_col);
            assert!(m_col.has_check_column());
            assert_menu_invariants("ColumnBlank(Places)", &build_column_menu(0, Sort::default(), true, false));

            let tools = vec![
                Tool::new("Extract scripts", words::into_archive_out_dir(), vec!["msg".into()]).group("Whole game"),
                Tool::new("Inject scripts", words::into_archive_out_dir(), vec!["msg".into()]).group("Whole game").write(),
                Tool::new("Unpack archive", words::into_archive_out_dir(), vec!["arc".into()]).group("data.xp3"),
            ];
            assert_menu_invariants("TopbarTools", &build_tools_menu(&game, &tools, true));
            assert_menu_invariants("TopbarGameMore", &build_game_more_menu(&game));

            assert_menu_invariants("PreviewHeader", &build_preview_menu(&pctx));
            let m_text = build_preview_text_menu(
                &pctx,
                TextMenuCtx { has_selection: true, is_diff: false, has_fold: true, is_tree: false, tree_toggle_node: None, json_toggle: Some(false) },
            );
            assert_menu_invariants("PreviewText", &m_text);
            let t_ids = ids(&m_text);
            assert!(t_ids.iter().position(|x| x == "text.expand_all").unwrap() < t_ids.iter().position(|x| x == "export.engine.editable").unwrap());
            assert!(t_ids.iter().position(|x| x == "export.engine.editable").unwrap() < t_ids.iter().position(|x| x == "text.copy").unwrap());
            assert!(t_ids.iter().position(|x| x == "text.copy").unwrap() < t_ids.iter().position(|x| x == "write.engine.replace_raw").unwrap());

            let m_ed = build_preview_editor_menu(&pctx, EditorMenuCaps { has_selection: false, can_undo: true, can_redo: false });
            assert_menu_invariants("PreviewEditor", &m_ed);
            assert!(!m_ed.entries.iter().filter_map(MenuEntry::as_item).find(|it| it.id == "ed.cut").unwrap().enabled);

            let vctx = VideoMenuCtx {
                tracks: vec![(1, "#1 aac".into(), true), (2, "#2 ogg".into(), false)],
                track_auto: false,
                scores: vec![(0, "bgm01".into(), true)],
                score_silent: false,
            };
            assert_menu_invariants("PreviewVideoTracks", &build_video_tracks_menu(&vctx));
            assert_menu_invariants("PreviewVideoScores", &build_video_scores_menu(&vctx));
            assert_menu_invariants("PreviewVideo", &build_preview_video_menu(&pctx, &vctx));
            // 无配乐列表的视频仍保留导出、剪贴板与写入项。
            let v_no_score = build_preview_video_menu(&pctx, &VideoMenuCtx::default());
            assert_menu_invariants("PreviewVideo(NoScore)", &v_no_score);
            assert!(!v_no_score.is_empty());

            assert_menu_invariants("PreviewPe", &build_preview_pe_menu(&pctx, false, Some("PE32+".into())));
            assert_menu_invariants("PreviewFont", &build_preview_font_menu(&pctx, Some("Noto Sans".into())));
            assert_menu_invariants("StudioDock", &build_studio_dock_menu(true, "[Header]\nMagic: PNG".into()));

            let m_layer = build_layer_row_menu(
                0,
                "face_smile",
                true,
                true,
                true,
                &[ExportAction::canonical(action_id::EXPORT_PSD, words::export_psd(), "a.psd").note(".psd"), ExportAction::raw("a.pimg")],
                &[ImportAction::replace(action_id::IMPORT_PSD, words::import_psd(), words::into_archive_out_dir()).extensions(["psd"])],
                BrowserAction::Layer,
            );
            assert_menu_invariants("LayerRow", &m_layer);
            let l_ids = ids(&m_layer);
            // 引擎规范导出排在宿主图层导出之前，原始字节导出排在宿主导出之后。
            assert!(l_ids.iter().position(|x| x == "export.engine.psd").unwrap() < l_ids.iter().position(|x| x == "layer.export_one").unwrap());
            assert!(l_ids.iter().position(|x| x == "layer.export_all").unwrap() < l_ids.iter().position(|x| x == "export.raw").unwrap());
            assert!(l_ids.iter().position(|x| x == "export.raw").unwrap() < l_ids.iter().position(|x| x == "layer.copy_name").unwrap());
            assert!(l_ids.iter().position(|x| x == "layer.copy_name").unwrap() < l_ids.iter().position(|x| x == "write.layer.replace_png").unwrap());

            assert_menu_invariants("ConsoleLog", &build_console_menu(Some("sel".into()), "all".into()));
            assert_menu_invariants("PropsPanel", &build_props_menu(Some("sel".into()), "all".into(), BrowserAction::CopyText, BrowserAction::SelectAllProps));
            assert_menu_invariants("TextInput", &build_text_input_menu(false, true, |op: TextInputOp| op));
            assert_menu_invariants(
                "SearchResults",
                &build_search_result_menu(SearchHitMenu {
                    shown_path: "script/01.ks".into(),
                    line_text: Some("hello".into()),
                    jump: Some((vec!["script".into()], "k".into(), crate::search::Where::Name)),
                    can_fold: true,
                }),
            );
            assert_menu_invariants("ViewerStage", &build_viewer_stage_menu(true, true, true, Some("hero_01".into())));
            assert_menu_invariants("ViewerItem", &build_viewer_item_menu("hero", Some((0, 1)), None, true, true, true));
            let m_vprops: MenuModel<ViewerAction> = build_props_menu(Some("val".into()), "k\tval".into(), ViewerAction::CopyText, ViewerAction::SelectAllProps);
            assert_menu_invariants("ViewerProps", &m_vprops);

            // 校验带 `…` 的 `ExportAction` 与不带 `…` 的 `Tool` 不会产生重复导出标签。
            let mut b = MenuBuilder::new();
            assert!(b.push(MenuGroup::Export, MenuItem::new("a", "导出为 PNG…", 1u8)));
            assert!(b.push(MenuGroup::Export, MenuItem::new("b", "导出为 PNG", 2u8)));
            assert_eq!(labels(&b.build()).len(), 2);
            // 验证 `ExportRole::Raw` 通过枚举字段判定而非字符串字面量。
            assert_eq!(ExportAction::raw("x.bin").role, ExportRole::Raw);
            let _ = LayerMenuAction::ExportShown;
        });
    }
}

#[::core::prelude::v1::test]
fn audio_and_video_rows_offer_widened_transcode_formats() {
    let game: Arc<dyn Game> = Arc::new(DummyGame(PathBuf::from("D:/game")));
    for zh in [true, false] {
        vnab_core::i18n::with_zh(zh, || {
            // 单选音频且引擎未覆盖 WAV 导出时：提供原始导出 + WAV/FLAC/MP3/M4A/OGG。
            let m_audio = RowMenu {
                depth: 1,
                rows: vec![0],
                items: vec![sample_item("bgm01.ogg", ItemKind::File, Media::Audio)],
                game: Some(game.clone()),
                export_only: false,
                column_listed: true,
            };
            let mod_audio = build_row_menu(&m_audio, Some(&[]), &[], &[], None, &[], None);
            assert_menu_invariants("audio_row", &mod_audio);
            let a_ids = ids(&mod_audio);
            for ext in ["wav", "flac", "mp3", "m4a", "ogg"] {
                assert!(a_ids.contains(&format!("export.conv.{ext}")), "missing {ext} in {a_ids:?}");
            }

            // 引擎已声明 `Produces::Wav` 时，仅抑制宿主 WAV 项，其余 FLAC/MP3/M4A/OGG 保持提供。
            let eng_wav = vec![ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_wav_as(), "bgm01.wav").produces(Produces::Wav)];
            let mod_audio_eng = build_row_menu(&m_audio, Some(&[]), &eng_wav, &[], None, &[], None);
            assert_menu_invariants("audio_row_engine_wav", &mod_audio_eng);
            let ae_ids = ids(&mod_audio_eng);
            assert!(!ae_ids.contains(&"export.conv.wav".to_owned()), "host wav must be suppressed: {ae_ids:?}");
            for ext in ["flac", "mp3", "m4a", "ogg"] {
                assert!(ae_ids.contains(&format!("export.conv.{ext}")), "missing {ext} in {ae_ids:?}");
            }

            // 单选与多选视频均提供原始导出 + MP4 + MKV。
            let m_video = RowMenu {
                depth: 1,
                rows: vec![0],
                items: vec![sample_item("op.mpg", ItemKind::File, Media::Video)],
                game: Some(game.clone()),
                export_only: false,
                column_listed: true,
            };
            let mod_vid = build_row_menu(&m_video, Some(&[]), &[], &[], None, &[], None);
            assert_menu_invariants("video_row", &mod_vid);
            let v_ids = ids(&mod_vid);
            assert!(v_ids.contains(&"export.raw".to_owned()));
            assert!(v_ids.contains(&"export.conv.mp4".to_owned()));
            assert!(v_ids.contains(&"export.conv.mkv".to_owned()));

            let m_vid_multi = RowMenu {
                depth: 1,
                rows: vec![0, 1],
                items: vec![sample_item("op.mpg", ItemKind::File, Media::Video), sample_item("ed.mpg", ItemKind::File, Media::Video)],
                game: Some(game.clone()),
                export_only: false,
                column_listed: true,
            };
            let mod_vid_multi = build_row_menu(&m_vid_multi, Some(&[]), &[], &[], None, &[], None);
            assert_menu_invariants("video_multi_row", &mod_vid_multi);
            let vm_ids = ids(&mod_vid_multi);
            assert!(vm_ids.contains(&"export.multi_orig".to_owned()));
            assert!(vm_ids.contains(&"export.multi_conv.mp4".to_owned()));
            assert!(vm_ids.contains(&"export.multi_conv.mkv".to_owned()));
        });
    }
}
