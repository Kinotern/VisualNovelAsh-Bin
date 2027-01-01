//! 设置弹窗：包含语言、外观、预览播放、缓存与各引擎插件专属设置卡片；支持数值输入，点击外部或按 Esc 关闭。

use gpui::{prelude::*, *};
use vnab_core::browse::{SettingKind, setting_bool, setting_str};
use vnab_core::engine;

use crate::app::Browser;
use crate::settings::Settings;
use crate::theme::*;
use vnab_media::audio::Scale;

/// 影响列表或预览的设置发生变更：保存设置、重置已打开游戏并尽量恢复当前浏览路径。
pub fn changed(this: &mut Browser, cx: &mut Context<Browser>) {
    this.guard(cx, |this, cx| {
        let path = this.current_path();
        this.save_settings();
        crate::model::forget_games();
        this.tool_cache.clear();
        this.clear_cache();
        this.clear_preview(cx);
        this.reset_roots();
        this.restore_path(path, cx);
        cx.notify();
    });
}

fn set(this: &mut Browser, id: &'static str, key: &'static str, v: toml::Value, cx: &mut Context<Browser>) {
    this.settings.engine.entry(id.to_owned()).or_default().insert(key.to_owned(), v);
    changed(this, cx);
}

/// 解析输入整数；非整数或超出 `min..=max` 范围时返回 `None`。
#[must_use]
pub fn parse_number(text: &str, min: i64, max: i64) -> Option<i64> {
    text.trim().parse::<i64>().ok().filter(|v| (min..=max).contains(v))
}

fn mark_valid(this: &Browser, key: &str, valid: bool, cx: &mut Context<Browser>) {
    if let Some(input) = this.num_inputs.get(key) {
        input.update(cx, |i, cx| i.set_invalid(!valid, cx));
    }
}

/// 处理数值框 `key`（`anim_fps`、`cache_max_mb` 或 `<engine>.<setting>`）的输入；
/// 引擎设置在关闭设置窗口时统一重建列表（按 Enter 时立即生效）。
pub fn number_typed(this: &mut Browser, key: &str, text: &str, submitted: bool, cx: &mut Context<Browser>) {
    if key == "anim_fps" {
        let parsed = parse_number(text, 1, 60).and_then(|v| u16::try_from(v).ok());
        mark_valid(this, key, parsed.is_some(), cx);
        if let Some(v) = parsed {
            this.settings.anim_fps = f32::from(v);
            this.save_settings();
            cx.notify();
        }
        return;
    }
    if key == "cache_max_mb" {
        let parsed = parse_number(text, 0, 65_536).and_then(|v| u32::try_from(v).ok());
        mark_valid(this, key, parsed.is_some(), cx);
        if let Some(v) = parsed {
            this.settings.cache_max_mb = v;
            this.settings.apply_cache_limit();
            this.save_settings();
            if submitted && v > 0 {
                this.prune_cache_async(u64::from(v) * 1024 * 1024);
            }
            cx.notify();
        }
        return;
    }
    let Some((id, field)) = key.split_once('.') else { return };
    let Some(e) = engine::by_id(id) else { return };
    let Some(f) = e.settings().into_iter().find(|f| f.key == field) else { return };
    let SettingKind::Number { min, max, .. } = f.kind else { return };
    let parsed = parse_number(text, min, max);
    mark_valid(this, key, parsed.is_some(), cx);
    if let Some(v) = parsed {
        this.settings.engine.entry(e.id().to_owned()).or_default().insert(f.key.to_owned(), toml::Value::Integer(v));
        this.engine_dirty = true;
        if submitted {
            this.engine_dirty = false;
            changed(this, cx);
        }
        cx.notify();
    }
}

/// 处理设置窗口中的可选文本配置（`port_entry`、`port_lang`）。
pub fn text_typed(this: &mut Browser, key: &str, text: &str, cx: &mut Context<Browser>) {
    let trimmed = text.trim().to_owned();
    match key {
        "port_entry" => this.settings.port_entry = trimmed,
        "port_lang" => this.settings.port_lang = trimmed,
        _ => return,
    }
    this.save_settings();
    cx.notify();
}

/// 在系统文件管理器中打开指定目录（目录不存在时先创建）。
fn open_dir_in_shell(dir: &std::path::Path, cx: &mut App) -> anyhow::Result<()> {
    #[cfg(all(windows, feature = "agent-debug"))]
    anyhow::ensure!(crate::agent_debug::SESSION.get().is_none(), "Explorer disabled in agent-debug");
    vnab_core::fsx::create_dir(dir)?;
    #[cfg(windows)]
    {
        if std::process::Command::new("explorer").arg(dir).spawn().is_ok() {
            return Ok(());
        }
    }
    cx.reveal_path(dir);
    Ok(())
}

/// 浏览：对所有引擎都有效的列表设置。光暗、虚拟路径在顶栏。
fn browsing(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let on = this.settings.hide_unreferenced;
    let pick = move |v: bool| move |this: &mut Browser, _: &ClickEvent, _: &mut Window, cx: &mut Context<Browser>| this.set_hide_unreferenced(v, cx);
    card(
        tr!("浏览", "Browsing"),
        Some(
            tr!(
                "引擎按自己的引用关系（脚本、表、配置……）报告哪些文件游戏没有引用；无法确定引用关系的引擎不标。不隐藏时这些文件淡化显示。光暗、虚拟路径在顶栏。",
                "Engines report which files the game does not reference, from their own references (scripts, tables, configs…); engines that cannot work this out mark nothing. When not hidden they are shown faded. Light / dark and virtual paths are on the toolbar."
            )
            .into(),
        ),
    )
    .child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(150.)).text_size(px(12.5)).child(tr!("隐藏未引用的文件", "Hide unreferenced files")))
            .child(chip("hide-unused-on", tr!("开", "On"), on).on_click(cx.listener(pick(true))))
            .child(chip("hide-unused-off", tr!("关", "Off"), !on).on_click(cx.listener(pick(false)))),
    )
    .child(preview_toggle("fill-diff", tr!("预览时拼合差分", "Merge diffs in the preview"), this.settings.fill_diff, |s, v| s.fill_diff = v, cx))
    .child(hint(tr!(
        "差分图层（表情、局部差分这类单独一层的图）预览时叠上引擎定义的底图和其余默认图层；关着时只显示这一层。列表、导出、立绘查看器不受影响。引擎给出拼合信息（游戏自己的图层组、分槽定义）的才有，支持哪些见各引擎的说明。",
        "Diff layers (expressions and other partial pictures) are previewed over the base and default layers the engine defines; off shows the layer alone. Listings, exports and the character viewer are not affected. Only where the engine provides the merge (the game's own layer sets or slot definitions); see each engine's notes."
    )))
}

/// 仅影响预览的引擎全局开关（`fill_diff`、`movie_sound`）：保存后清空预览缓存并重载当前预览，不刷新目录列表。
fn preview_toggle(id: &'static str, title: &str, on: bool, apply: fn(&mut Settings, bool), cx: &mut Context<Browser>) -> Div {
    let pick = move |v: bool| {
        move |this: &mut Browser, _: &ClickEvent, _: &mut Window, cx: &mut Context<Browser>| {
            apply(&mut this.settings, v);
            this.save_settings();
            this.clear_cache();
            this.reload_preview(cx);
            cx.notify();
        }
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(150.)).text_size(px(12.5)).child(title.to_owned()))
        .child(chip(SharedString::from(format!("{id}-on")), tr!("开", "On"), on).on_click(cx.listener(pick(true))))
        .child(chip(SharedString::from(format!("{id}-off")), tr!("关", "Off"), !on).on_click(cx.listener(pick(false))))
}

/// 设置项下方的灰色辅助说明。
fn hint(text: &str) -> Div {
    div().pl(px(158.)).text_size(px(11.)).text_color(rgb(tertiary())).child(text.to_owned())
}

fn touch(this: &Browser, cx: &mut Context<Browser>) -> Div {
    card(
        tr!("触摸", "Touch"),
        Some(
            tr!(
                "手指拖动列表、文本即可滚动，松手后有惯性；轻点是单击，长按松开是右键，长按后再拖是选择文本。远程控制软件常把触摸当成鼠标左键发过来，滑不动时打开下面这项。",
                "Drag lists and text with a finger to scroll, with inertia; a tap clicks, a long press opens the menu, dragging after a long press selects text. Remote-control apps often send touches as the left mouse button: turn this on if dragging does not scroll."
            )
            .into(),
        ),
    )
    .child(toggle(
        "mouse-pan",
        tr!("鼠标左键拖动也滚动", "Left-button drags scroll too"),
        this.settings.mouse_pan,
        |s, v| {
            s.mouse_pan = v;
            crate::touch::set_mouse_pan(v);
        },
        cx,
    ))
}

fn language(zh: bool, cx: &mut Context<Browser>) -> Div {
    card(tr!("界面语言", "Language"), Some(tr!("立即生效；命令行也用这个设置。", "Applies immediately; the command line uses it too.").into())).child(
        div()
            .flex()
            .gap_1()
            .child(chip("lang-zh", "中文", zh).on_click(cx.listener(|this, _, _, cx| this.set_language(true, cx))))
            .child(chip("lang-en", "English", !zh).on_click(cx.listener(|this, _, _, cx| this.set_language(false, cx)))),
    )
}

/// 带标题的浏览器开/关设置行。
fn toggle(id: &'static str, title: &str, on: bool, apply: fn(&mut Settings, bool), cx: &mut Context<Browser>) -> Div {
    let pick = move |v: bool| {
        move |this: &mut Browser, _: &ClickEvent, _: &mut Window, cx: &mut Context<Browser>| {
            apply(&mut this.settings, v);
            this.save_settings();
            cx.notify();
        }
    };
    div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(150.)).text_size(px(12.5)).child(title.to_owned()))
        .child(chip(SharedString::from(format!("{id}-on")), tr!("开", "On"), on).on_click(cx.listener(pick(true))))
        .child(chip(SharedString::from(format!("{id}-off")), tr!("关", "Off"), !on).on_click(cx.listener(pick(false))))
}

fn number_row(this: &Browser, key: &str, range: String) -> Div {
    let mut d = div().flex().items_center().gap_2();
    if let Some(input) = this.num_inputs.get(key) {
        d = d.child(div().w(px(72.)).child(input.clone()));
    }
    d.child(div().text_size(px(11.)).text_color(rgb(tertiary())).child(range))
}

fn playback(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let s = &this.settings;
    let fps = div()
        .flex()
        .items_center()
        .gap_2()
        .child(div().w(px(150.)).text_size(px(12.5)).child(tr!("手动帧率（引擎没给帧时长时）", "Manual frame rate (when the engine gives no frame times)")))
        .child(number_row(
            this,
            "anim_fps",
            tr!("帧/秒（1–60）；预览里关掉“使用动画程序”时用", "fps (1–60), used when the preview does not follow the animation program").to_owned(),
        ));
    let mut axis = div().flex().items_center().gap_2().child(div().w(px(150.)).text_size(px(12.5)).child(tr!("频谱频率轴", "Spectrogram axis")));
    for v in Scale::ALL {
        axis = axis.child(chip(SharedString::from(format!("axis-{v:?}")), v.name(), s.spectrum_scale == v).on_click(cx.listener(move |this, _, _, cx| {
            this.settings.spectrum_scale = v;
            this.save_settings();
            // 频谱图在解码阶段生成，切换坐标轴后立即清空缓存并重载当前预览。
            this.clear_cache();
            this.reload_preview(cx);
            cx.notify();
        })));
    }
    card(tr!("预览播放", "Preview playback"), Some(tr!("图片动画、声音和影片的播放方式。", "How animations, sounds and movies play.").into()))
        .child(caption(tr!("动画", "Animations")))
        .child(toggle("anim-auto", tr!("自动播放", "Play automatically"), s.anim_autoplay, |s, v| s.anim_autoplay = v, cx))
        .child(toggle("anim-loop", tr!("循环播放", "Loop"), s.anim_loop, |s, v| s.anim_loop = v, cx))
        .child(fps)
        .child(caption(tr!("声音与影片", "Sounds and movies")))
        .child(toggle("audio-auto", tr!("选中即播放", "Play when selected"), s.audio_autoplay, |s, v| s.audio_autoplay = v, cx))
        .child(toggle("audio-loop", tr!("循环", "Loop"), s.looping, |s, v| s.looping = v, cx))
        .child(toggle("audio-next", tr!("自动下一个", "Play the next one"), s.auto_next, |s, v| s.auto_next = v, cx))
        .child(preview_toggle("movie-sound", tr!("无声影片按脚本配乐", "Score silent movies"), s.movie_sound, |s, v| s.movie_sound = v, cx))
        .child(hint(tr!(
            "影片文件本身没有声音、脚本播放它时同时播放音频的，预览按脚本的配法配上（预览里仍可选“无声”或别的配法）。引擎给出脚本配乐的才有，支持哪些见各引擎的说明。",
            "A movie with no sound track that the scripts play while a sound runs is previewed with that sound (the preview still offers silence and the other scores). Only where the engine provides script scores; see each engine's notes."
        )))
        .child(axis)
}

/// 格式化插件路径：位于 `vnab.exe` 所在目录之下时写相对路径（如 `plugin\vnab_<id>.dll`），否则写完整路径。
#[must_use]
pub fn plugin_path(p: &std::path::Path, exe_dir: Option<&std::path::Path>) -> String {
    exe_dir.and_then(|d| p.strip_prefix(d).ok()).map_or_else(|| p.display().to_string(), |r| r.display().to_string())
}

/// 装着的引擎插件（一行一个：名字、版本、相对路径；有引擎自己的设置的，点这一行打开它的设置页），和加载不了的。
fn plugins_card(cx: &mut Context<Browser>) -> Div {
    let exe = std::env::current_exe().ok();
    let dir = exe.as_deref().and_then(std::path::Path::parent);
    let mut c = card(
        tr!("引擎插件", "Engine plugins"),
        Some(tr!("有“设置 ›”的点这一行，打开这个引擎自己必须的设置。", "Click a row marked “Settings ›” for the settings that engine needs.").into()),
    );
    let mut table = div().flex().flex_col();
    for (i, p) in vnab_core::plugin::plugins().into_iter().enumerate() {
        let e = p.engine;
        let has = !e.settings().is_empty();
        let id = e.id();
        let row = div()
            .id(("plugin-row", i))
            .flex()
            .items_center()
            .gap_3()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(5.))
            .text_size(px(12.))
            .child(div().w(px(130.)).child(e.name()))
            .child(div().w(px(70.)).text_color(rgb(secondary())).child(p.version.clone()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_family(MONO_FONT)
                    .text_color(rgb(secondary()))
                    .child(plugin_path(&p.path, dir)),
            )
            .child(div().w(px(64.)).text_color(rgb(accent_text())).child(if has { tr!("设置 ›", "Settings ›") } else { "" }));
        let row = if has {
            row.cursor_pointer().hover(|s| s.bg(rgba(hover()))).on_click(cx.listener(move |this, _, _, cx| {
                this.settings_engine = Some(id);
                cx.notify();
            }))
        } else {
            row
        };
        table = table.child(row);
    }
    for p in vnab_core::plugin::problems() {
        table =
            table.child(div().px(px(8.)).py(px(4.)).text_size(px(12.)).text_color(rgb(danger())).child(format!("{}：{}", plugin_path(&p.path, dir), p.error)));
    }
    c = c.child(table);
    c
}

fn engine_card(this: &Browser, e: &'static dyn engine::Engine, cx: &mut Context<Browser>) -> Option<Div> {
    let fields = e.settings();
    if fields.is_empty() {
        return None;
    }
    let id = e.id();
    let current = this.settings.engine(id);
    let mut c = card(e.name(), Some(e.description()));
    for f in fields {
        let key = f.key;
        let mut row = div().flex().flex_col().gap_1().child(div().text_size(px(12.5)).child(f.title.clone()));
        if !f.note.is_empty() {
            row = row.child(div().text_size(px(11.)).text_color(rgb(tertiary())).child(f.note.clone()));
        }
        let controls = match f.kind {
            SettingKind::Bool { default } => {
                let on = setting_bool(&current, key, default);
                div()
                    .flex()
                    .gap_1()
                    .child(chip(SharedString::from(format!("{id}-{key}-on")), tr!("开", "On"), on).on_click(cx.listener(move |this, _, _, cx| {
                        set(this, id, key, toml::Value::Boolean(true), cx);
                    })))
                    .child(chip(SharedString::from(format!("{id}-{key}-off")), tr!("关", "Off"), !on).on_click(cx.listener(move |this, _, _, cx| {
                        set(this, id, key, toml::Value::Boolean(false), cx);
                    })))
            }
            SettingKind::Choice { options, default } => {
                let cur = setting_str(&current, key, &default).to_owned();
                let mut d = div().flex().flex_wrap().gap_1();
                for (value, label) in options {
                    let on = cur == value;
                    d = d.child(chip(SharedString::from(format!("{id}-{key}-{value}")), label, on).on_click(cx.listener(move |this, _, _, cx| {
                        set(this, id, key, toml::Value::String(value.clone()), cx);
                    })));
                }
                d
            }
            SettingKind::Number { min, max, default } => {
                number_row(this, &format!("{id}.{key}"), trf!("{min}–{max}，默认 {default}；回车立即应用", "{min}–{max}, default {default}; Enter applies"))
            }
        };
        c = c.child(row.child(controls));
    }
    Some(c)
}

/// 判断编码是否命中选择器筛选词（匹配名称、说明或代码页编号）。
#[must_use]
pub fn encoding_matches(cp: vnab_core::encoding::Codepage, filter: &str) -> bool {
    let f = filter.trim().to_lowercase();
    f.is_empty() || cp.name().contains(&f) || cp.description().to_lowercase().contains(&f) || cp.windows_codepage().to_string().contains(&f)
}

/// 渲染单个编码选择行：展示当前值，展开时提供可筛选的全量编码列表。
fn encoding_row(this: &Browser, write: bool, cx: &mut Context<Browser>) -> Div {
    use vnab_core::encoding::Codepage;
    let current = if write { this.settings.write_encoding.clone() } else { this.settings.read_encoding.clone() };
    let empty_label = if write {
        tr!("默认（各类文件按自己的规则，一般与读取时相同）", "Default (each file type's own rule, usually as read)")
    } else {
        tr!("自动（各类文件按内容判断）", "Automatic (detected per file type)")
    };
    let shown = if current.is_empty() { empty_label.to_owned() } else { Codepage::parse(&current).map_or_else(|_| current.clone(), Codepage::label) };
    let title = if write { tr!("写入编码", "Write encoding") } else { tr!("读取编码", "Read encoding") };
    let open = this.enc_picker.as_ref().is_some_and(|(w, _)| *w == write);
    let mut row = div().flex().flex_col().gap_1().child(
        div().flex().items_center().gap_2().child(div().w(px(80.)).text_size(px(12.5)).child(title)).child(
            div()
                .id(if write { "enc-write" } else { "enc-read" })
                .flex_1()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(5.))
                .bg(rgb(control()))
                .border_1()
                .border_color(rgb(if open { accent() } else { border() }))
                .cursor_pointer()
                .text_size(px(12.5))
                .child(format!("{shown}  ▾"))
                .on_click(cx.listener(move |this, _, window, cx| this.toggle_enc_picker(write, window, cx))),
        ),
    );
    if let (true, Some((_, input))) = (open, &this.enc_picker) {
        let item = |id: String, label: String, value: String, on: bool, cx: &mut Context<Browser>| {
            div()
                .id(SharedString::from(id))
                .px(px(10.))
                .py(px(3.))
                .rounded(px(4.))
                .text_size(px(12.5))
                .cursor_pointer()
                .when(on, |s| s.bg(rgb(accent())).text_color(rgb(on_accent())))
                .when(!on, |s| s.hover(|s| s.bg(rgba(hover()))))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if write {
                        this.settings.write_encoding.clone_from(&value);
                    } else {
                        this.settings.read_encoding.clone_from(&value);
                    }
                    this.enc_picker = None;
                    changed(this, cx);
                }))
        };
        let mut list = crate::scrollbar::area_with(if write { "enc-list-w" } else { "enc-list-r" }, &this.enc_scroll)
            .flex()
            .flex_col()
            .max_h(px(260.))
            .pr(px(crate::scrollbar::GUTTER));
        list = list.child(item(format!("enc-{write}-none"), empty_label.to_owned(), String::new(), current.is_empty(), cx));
        let selected = Codepage::parse(&current).ok();
        for &cp in Codepage::ALL.iter().filter(|&&cp| encoding_matches(cp, &this.enc_filter)) {
            let label = format!("{}  ({})", cp.label(), cp.windows_codepage());
            list = list.child(item(format!("enc-{write}-{}", cp.name()), label, cp.name().to_owned(), selected == Some(cp), cx));
        }
        row = row.child(div().pl(px(88.)).flex().flex_col().gap_1().child(input.clone()).child(list));
    }
    row
}

fn encodings(this: &Browser, cx: &mut Context<Browser>) -> Div {
    card(
        tr!("文本编码", "Text encoding"),
        Some(
            tr!(
                "所有引擎、所有文本类文件共用。读取“自动”时各类文件按内容判断；写入“默认”时一般按读取时的编码写回。无法解码或不能原样写回的字节会写成 {\\xHH} 转义，写回时还原，不丢数据。",
                "Shared by every engine and every text file type. Automatic reading detects per file type; default writing usually writes back in the encoding that was read. Bytes that cannot be decoded or written back unchanged become {\\xHH} escapes and are restored on writing, so nothing is lost."
            )
            .into(),
        ),
    )
    .child(encoding_row(this, false, cx))
    .child(encoding_row(this, true, cx))
}

fn cache_pool(this: &Browser, cx: &mut Context<Browser>) -> Div {
    let stats = this.cache_stats.clone();
    let root_path = stats.as_ref().map(|s| s.root.clone()).or_else(|| vnab_core::cache::root_dir().ok());
    let root_text = root_path.as_ref().map_or_else(|| tr!("无法解析缓存目录", "Cannot resolve cache directory").to_owned(), |p| p.display().to_string());
    let usage_text = match &stats {
        Some(st) => format!("{} · {}", vnab_core::log::items(st.files, "个文件", "files"), human_size(st.bytes)),
        None if this.cache_stats_loading => tr!("统计中…", "Calculating…").to_owned(),
        None => tr!("暂无统计", "No statistics").to_owned(),
    };
    let cur_mb = this.settings.cache_max_mb;
    let mut presets = div().flex().flex_wrap().items_center().gap_1();
    for mb in [0u32, 256, 512, 1024, 2048] {
        let label = if mb == 0 { tr!("关闭 (0)", "Off (0)").to_owned() } else { format!("{mb} MB") };
        presets = presets.child(chip(SharedString::from(format!("cache-mb-{mb}")), label, cur_mb == mb).on_click(cx.listener(move |this, _, _, cx| {
            this.settings.cache_max_mb = mb;
            this.settings.apply_cache_limit();
            this.save_settings();
            if let Some(input) = this.num_inputs.get("cache_max_mb").cloned() {
                input.update(cx, |i, cx| {
                    i.set_text(mb.to_string(), cx);
                    i.set_invalid(false, cx);
                });
            }
            this.prune_cache_async(u64::from(mb) * 1024 * 1024);
            cx.notify();
        })));
    }
    let open_target = root_path.clone();
    card(
        tr!("本地缓存池", "Local cache pool"),
        Some(
            tr!(
                "按 host/ 与 engine/<引擎>/ 分域存放索引、分析与立绘缓存，避免重复解析大型封包；对应游戏目录删除后自动回收，超出容量上限时优先淘汰失效项与最旧条目。",
                "Stores index, analysis and gallery caches under host/ and engine/<id>/ to avoid re-scanning large archives; entries for deleted game folders are reclaimed automatically, and stale or oldest entries are pruned above the limit."
            )
            .into(),
        ),
    )
    .child(
        div().flex().items_center().gap_2().child(div().w(px(120.)).text_size(px(12.5)).child(tr!("缓存目录", "Cache directory"))).child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .font_family(MONO_FONT)
                .text_size(px(11.5))
                .text_color(rgb(secondary()))
                .child(root_text),
        ),
    )
    .child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .child(div().w(px(120.)).text_size(px(12.5)).child(tr!("当前占用", "Current usage")))
            .child(div().font_family(MONO_FONT).text_size(px(12.)).text_color(rgb(text())).child(usage_text)),
    )
    .child(div().flex().items_center().gap_2().child(div().w(px(120.)).text_size(px(12.5)).child(tr!("容量上限（MB）", "Max capacity (MB)"))).child(
        number_row(this, "cache_max_mb", tr!("0 = 关闭，最大 65536 MB；回车按新上限清理", "0 = disabled, max 65536 MB; Enter prunes to limit").to_owned()),
    ))
    .child(div().pl(px(128.)).child(presets))
    .child(
        div()
            .flex()
            .items_center()
            .gap_2()
            .pt(px(2.))
            .child(button("cache-open-dir", tr!("打开缓存目录", "Open cache folder"), false, open_target.is_some()).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(dir) = &open_target
                        && let Err(e) = open_dir_in_shell(dir, cx)
                    {
                        this.put(vnab_core::log::Line::error(vnab_core::log::Cat::Settings, format!("{e:#}")));
                    }
                    cx.notify();
                },
            )))
            .child(button("cache-prune-stale", tr!("清理失效缓存", "Prune stale"), false, true).on_click(cx.listener(|this, _, _, cx| {
                this.prune_stale_cache_async();
                cx.notify();
            })))
            .child(button("cache-clear", tr!("清空缓存", "Clear cache"), false, true).on_click(cx.listener(|this, _, _, cx| {
                this.clear_disk_cache_async();
                cx.notify();
            }))),
    )
}

fn port_export(this: &Browser) -> Div {
    let text_row = |label: &'static str, key: &str| {
        let mut row = div().flex().items_center().gap_2().child(div().w(px(150.)).text_size(px(12.5)).child(label));
        if let Some(input) = this.num_inputs.get(key) {
            row = row.child(div().flex_1().min_w_0().child(input.clone()));
        }
        row
    };
    card(
        tr!("移植包导出", "Port package export"),
        Some(
            tr!(
                "可选参数：当游戏自身数据未声明起始场景或源语言时，导出移植数据包会使用这里填的值；留空表示自动检测。",
                "Optional overrides for exporting port packages when the game data does not declare a starting scene or source language; leave empty for auto."
            )
            .into(),
        ),
    )
    .child(text_row(tr!("起始场景（--entry）", "Starting scene (--entry)"), "port_entry"))
    .child(text_row(tr!("源语言（--lang）", "Source language (--lang)"), "port_lang"))
}

pub fn view(this: &Browser, cx: &mut Context<Browser>) -> impl IntoElement {
    // 引擎的设置页（点插件那一行进来的）：只有这个引擎的，顶上有返回。
    let page = this.settings_engine.and_then(engine::by_id);
    let cards = match page.and_then(|e| engine_card(this, e, cx)) {
        Some(c) => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(div().flex().items_center().gap_2().child(button("settings-back", tr!("‹ 全部设置", "‹ All settings"), false, true).on_click(cx.listener(
                |this, _, _, cx| {
                    this.settings_engine = None;
                    cx.notify();
                },
            ))))
            .child(c),
        None => div()
            .flex()
            .flex_col()
            .gap_3()
            .child(language(vnab_core::i18n::zh(), cx))
            .child(browsing(this, cx))
            .child(touch(this, cx))
            .child(encodings(this, cx))
            .child(playback(this, cx))
            .child(cache_pool(this, cx))
            .child(port_export(this))
            .child(plugins_card(cx)),
    };
    deferred(
        div()
            .id("settings-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(scrim()))
            .flex()
            .items_center()
            .justify_center()
            .occlude()
            // 点击弹窗外部区域关闭设置窗口。
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| this.close_settings(cx)))
            .child(
                div()
                    .id("settings-window")
                    .w(px(680.))
                    .max_h(relative(0.86))
                    .flex()
                    .flex_col()
                    .bg(rgb(panel()))
                    .border_1()
                    .border_color(rgb(border()))
                    .rounded(px(10.))
                    .shadow_lg()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .px(px(16.))
                            .py(px(10.))
                            .border_b_1()
                            .border_color(rgb(border()))
                            .child(div().flex_1().font_weight(FontWeight::SEMIBOLD).child(tr!("设置", "Settings")))
                            .child(button("close-settings", tr!("关闭", "Close"), true, true).on_click(cx.listener(|this, _, _, cx| this.close_settings(cx)))),
                    )
                    .child(
                        crate::scrollbar::area_with("settings-body", &this.settings_scroll)
                            .flex_1()
                            .min_h_0()
                            .p(px(16.))
                            .pr(px(16. + crate::scrollbar::GUTTER))
                            .child(cards),
                    ),
            ),
    )
    .with_priority(Z_MODAL)
}

#[cfg(test)]
mod tests {
    use super::parse_number;

    #[test]
    fn typed_numbers() {
        assert_eq!(parse_number(" 12 ", 1, 60), Some(12));
        assert_eq!(parse_number("0", 1, 60), None);
        assert_eq!(parse_number("61", 1, 60), None);
        assert_eq!(parse_number("1.5", 1, 60), None);
        assert_eq!(parse_number("", 1, 60), None);
        assert_eq!(parse_number("-3", -5, 5), Some(-3));
    }
}
