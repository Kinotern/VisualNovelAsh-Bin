//! 主浏览器配置，持久化至 `%APPDATA%\vnab\browser.toml`。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use serde::{Deserialize, Serialize};
use vnab_core::browse::EngineSettings;

/// 已解析的 `Settings::engine(id)` 缓存条目及其对应的输入快照。
#[derive(Debug, Clone)]
struct CachedEngine {
    raw: Option<EngineSettings>,
    read_encoding: String,
    write_encoding: String,
    virtual_paths: bool,
    fill_diff: bool,
    resolved: EngineSettings,
}

/// 起始位置栏最多记忆的目录数量。
pub const RECENT_MAX: usize = 12;
/// 控制台停靠栏高度上下限（逻辑像素）。
pub const CONSOLE_MIN: f32 = 120.;
pub const CONSOLE_MAX: f32 = 900.;
/// 控制台命令历史最大条数。
pub const HISTORY_MAX: usize = 100;

/// 分栏排序字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortKey {
    #[default]
    Name,
    Date,
    Size,
    Kind,
}

/// 分栏排序配置（字段与升降序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

/// 上次关闭时记录的主窗口尺寸与最大化状态。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WindowState {
    pub width: f32,
    pub height: f32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// 界面语言（`zh` / `en`；留空跟随系统）。
    pub lang: String,
    /// 起始位置列表（第 0 栏），最近添加项在末尾，最多保留 [`RECENT_MAX`] 项。
    pub roots: Vec<PathBuf>,
    /// 音频与视频播放结束后循环重播。
    pub looping: bool,
    /// 音频与视频播放结束后自动切换并播放当前栏下一项。
    pub auto_next: bool,
    /// 控制台停靠栏是否展开。
    pub console: bool,
    /// 控制台停靠栏展开时的高度。
    pub console_height: f32,
    /// 控制台历史命令列表（最早在前）。
    pub history: Vec<String>,
    /// 深色（`true`）或浅色主题（立绘查看器同步跟随）。
    pub dark: bool,
    /// 左键拖拽模拟触屏滚动（适配将触控映射为鼠标的远程控制软件）。
    pub mouse_pan: bool,
    /// 分层图预览旁的图层面板展开着。
    pub layer_panel: bool,
    /// 图层面板的宽度（主窗口的预览；立绘查看器自己记）。
    pub layer_panel_w: f32,
    /// 分层图画布上显示选中图层的虚线边框。
    pub layer_frame: bool,
    /// 类 Adobe 检视停靠面板展开状态（图片 / 音频 / 视频 / 字体）。
    pub studio_dock: bool,
    /// 类 Adobe 检视停靠面板宽度。
    pub studio_dock_w: f32,
    /// 图片 / 分层图画布显示顶部与左侧像素标尺。
    pub studio_rulers: bool,
    /// 图片 / 分层图画布显示定位框 / 热区 / 原点参考叠加层。
    pub studio_guides: bool,
    /// 图片 / 分层图画布右上角悬浮控制条（RGBA 通道、标尺、缩放）展开状态。
    pub studio_stage_bar: bool,
    /// 文本 / 脚本 update 预览默认显示红绿差异块。
    pub show_update_diff: bool,
    /// JSON 文件预览默认启用格式化显示。
    pub json_pretty: bool,
    /// Live2D 骨架分析面板展开着。
    pub live2d_panel: bool,
    /// Live2D 骨架分析面板的宽度。
    pub live2d_panel_w: f32,
    /// 选中动画后自动播放。
    pub anim_autoplay: bool,
    /// 强制循环播放动画；关闭时，非循环动画程序停留在最后一步。
    pub anim_loop: bool,
    /// 不按动画程序播放时使用的固定帧率（1–60 FPS）。
    pub anim_fps: f32,
    /// 选中音频与视频时自动开始播放。
    pub audio_autoplay: bool,
    /// 音频频谱图的频率轴模式。
    pub spectrum_scale: vnab_media::audio::Scale,
    /// 按位置键记忆的分栏排序方式。
    pub sort: BTreeMap<String, Sort>,
    /// 未手动设置过排序的位置所使用的默认排序（沿用上次选择）。
    pub last_sort: Sort,
    /// 上次关闭时的浏览路径：起始目录及后续各栏选中项名称。
    pub last_path: Vec<String>,
    /// 上次关闭时的主窗口尺寸状态。
    pub window: Option<WindowState>,
    /// 按引擎 ID 存储的引擎专属设置。
    pub engine: BTreeMap<String, EngineSettings>,
    /// 全局文本读取编码：留空则使用引擎默认编码（游戏外仅自动解码无歧义编码）。
    pub read_encoding: String,
    /// 全局文本写回编码：留空则遵循各文件类型默认规则（通常沿用读取编码）。
    pub write_encoding: String,
    /// 虚拟路径（顶栏按钮）：游戏目录列出合并全部封包、算上 update 之后引擎看到的资源。
    pub virtual_paths: bool,
    /// 图片目录栏使用缩略图网格视图（含图片的目录自动切换为缩略图卡片，其余目录保持列表）。
    pub image_thumbs: bool,
    /// 隐藏引擎报告为没被游戏引用的文件（不开时淡化显示）。
    pub hide_unreferenced: bool,
    /// 预览时拼合差分（差分图层叠上底图和其余默认图层显示；只影响预览）。
    pub fill_diff: bool,
    /// 无声影片按脚本配乐（脚本放影片时同时放着的声音配上；只影响预览）。
    pub movie_sound: bool,
    /// 预览信息行下面的属性区收起（所有文件共用，立绘查看器也用这一项）。
    pub props_folded: bool,
    /// 本地缓存池容量上限（MiB；0 表示关闭缓存写入）。
    pub cache_max_mb: u32,
    /// 移植包导出可选起始场景（`--entry`，留空则由游戏数据自动决定）。
    pub port_entry: String,
    /// 移植包导出可选源语言（`--lang`，留空则由游戏数据自动决定）。
    pub port_lang: String,
    /// 按引擎缓存的已解析设置，避免热路径反复调用 `engine::by_id` 与 FFI `e.settings()`。
    #[serde(skip)]
    engine_cache: Arc<Mutex<HashMap<String, CachedEngine>>>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            lang: String::new(),
            roots: Vec::new(),
            looping: false,
            auto_next: false,
            console: true,
            console_height: 220.,
            history: Vec::new(),
            dark: true,
            mouse_pan: false,
            layer_panel: true,
            layer_panel_w: crate::preview::layers::PANEL_W.2,
            layer_frame: true,
            studio_dock: true,
            studio_dock_w: 304.,
            studio_rulers: true,
            studio_guides: true,
            studio_stage_bar: true,
            show_update_diff: true,
            json_pretty: true,
            live2d_panel: true,
            live2d_panel_w: 360.,
            anim_autoplay: true,
            anim_loop: true,
            anim_fps: 12.0,
            audio_autoplay: true,
            spectrum_scale: vnab_media::audio::Scale::Log,
            sort: BTreeMap::new(),
            last_sort: Sort::default(),
            last_path: Vec::new(),
            window: None,
            engine: BTreeMap::new(),
            read_encoding: String::new(),
            write_encoding: String::new(),
            virtual_paths: false,
            image_thumbs: false,
            hide_unreferenced: false,
            fill_diff: true,
            movie_sound: true,
            props_folded: true,
            cache_max_mb: 512,
            port_entry: String::new(),
            port_lang: String::new(),
            engine_cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }
}

/// 进程级缓存各引擎插件声明的设置键列表，避免反复查询 FFI `e.settings()`。
fn declared_keys(id: &str) -> Option<Vec<&'static str>> {
    static KEYS: OnceLock<Mutex<HashMap<String, Vec<&'static str>>>> = OnceLock::new();
    let map = KEYS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(keys) = map.lock().unwrap_or_else(PoisonError::into_inner).get(id) {
        return Some(keys.clone());
    }
    let e = vnab_core::engine::by_id(id)?;
    let keys: Vec<&'static str> = e.settings().iter().map(|f| f.key).collect();
    map.lock().unwrap_or_else(PoisonError::into_inner).insert(id.to_owned(), keys.clone());
    Some(keys)
}

/// 只留引擎声明了的设置键（旧版的键：改成全局设置的、去掉的，不迁移）。没加载这个引擎时不动。
fn declared_only(id: &str, t: &mut EngineSettings) {
    if t.is_empty() {
        return;
    }
    if let Some(declared) = declared_keys(id) {
        t.retain(|k, _| declared.iter().any(|d| **d == *k));
    }
}

fn path() -> anyhow::Result<PathBuf> {
    vnab_core::fsx::settings_file("browser.toml")
}

impl Settings {
    /// 读取 `browser.toml`（文件不存在时返回默认值）。解析失败时先重命名备份为 `browser.toml.bad`
    /// （防止下次保存覆盖原配置）再返回错误说明。
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&path()?)
    }

    fn load_from(p: &Path) -> anyhow::Result<Self> {
        let text = match std::fs::read_to_string(p) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(anyhow::Error::new(e).context(p.display().to_string())),
        };
        Self::parse(&text).map_err(|e| {
            let bad = p.with_extension("toml.bad");
            let kept = std::fs::rename(p, &bad).map_or_else(
                |r| trf!("改名备份也失败了：{r}", "renaming it for backup failed too: {r}"),
                |()| trf!("原文件已重命名为 {}，当前使用默认设置", "The file was renamed to {}; default settings are in use", bad.display()),
            );
            e.context(trf!("设置文件 {} 已损坏（{kept}）", "The settings file {} is broken ({kept})", p.display()))
        })
    }

    /// 解析设置文本：各引擎仅保留自身声明的设置键（[`Settings::engine`]），未声明的历史键直接丢弃不作迁移。
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let mut s: Self = toml::from_str(text)?;
        s.sanitize();
        Ok(s)
    }

    /// 将手动编辑后的设置数值钳制到合法范围。
    pub fn sanitize(&mut self) {
        self.anim_fps = if self.anim_fps.is_finite() { self.anim_fps.clamp(1., 60.) } else { 12. };
        self.console_height = if self.console_height.is_finite() { self.console_height.clamp(CONSOLE_MIN, CONSOLE_MAX) } else { 220. };
        let w = crate::preview::layers::PANEL_W;
        self.layer_panel_w = if self.layer_panel_w.is_finite() { self.layer_panel_w.clamp(w.0, w.1) } else { w.2 };
        self.studio_dock_w = if self.studio_dock_w.is_finite() { self.studio_dock_w.clamp(w.0, w.1) } else { w.2 };
        self.live2d_panel_w = if self.live2d_panel_w.is_finite() { self.live2d_panel_w.clamp(260., 680.) } else { 360. };
        self.cache_max_mb = self.cache_max_mb.min(65_536);
        if self.roots.len() > RECENT_MAX {
            self.roots.drain(..self.roots.len() - RECENT_MAX);
        }
        if self.history.len() > HISTORY_MAX {
            self.history.drain(..self.history.len() - HISTORY_MAX);
        }
    }

    /// 将当前缓存容量上限同步到 `vnab_core::cache`（0 表示关闭写入）。
    pub fn apply_cache_limit(&self) {
        vnab_core::cache::set_max_bytes(u64::from(self.cache_max_mb) * 1024 * 1024);
    }

    /// 使已解析的引擎设置缓存失效（在设置变更或保存时调用）。
    pub fn invalidate_engine_cache(&self) {
        self.engine_cache.lock().unwrap_or_else(PoisonError::into_inner).clear();
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.invalidate_engine_cache();
        // 引擎没声明的键（旧版留下的）不写回：读到就丢。
        let mut kept = self.clone();
        for (id, t) in &mut kept.engine {
            declared_only(id, t);
        }
        kept.engine.retain(|_, t| !t.is_empty());
        let text = toml::to_string_pretty(&kept)?;
        let p = path()?;
        if let Some(dir) = p.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(p, text)?;
        Ok(())
    }

    /// 获取单个引擎的有效设置（缺省值来自引擎插件自身声明的字段默认值）。
    #[must_use]
    pub fn engine(&self, id: &str) -> EngineSettings {
        let raw = self.engine.get(id);
        {
            let cache = self.engine_cache.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(entry) = cache.get(id)
                && entry.raw.as_ref() == raw
                && entry.read_encoding == self.read_encoding
                && entry.write_encoding == self.write_encoding
                && entry.virtual_paths == self.virtual_paths
                && entry.fill_diff == self.fill_diff
            {
                return entry.resolved.clone();
            }
        }
        let mut t = raw.cloned().unwrap_or_default();
        declared_only(id, &mut t);
        // 读写文本编码为全局设置，统一通过这两个键透传给引擎（空串表示自动/默认）。
        t.insert("read_encoding".into(), toml::Value::String(self.read_encoding.clone()));
        t.insert("write_encoding".into(), toml::Value::String(self.write_encoding.clone()));
        t.insert(vnab_core::browse::VIRTUAL_PATHS.into(), toml::Value::Boolean(self.virtual_paths));
        t.insert(vnab_core::browse::FILL_DIFF.into(), toml::Value::Boolean(self.fill_diff));
        self.engine_cache.lock().unwrap_or_else(PoisonError::into_inner).insert(
            id.to_owned(),
            CachedEngine {
                raw: raw.cloned(),
                read_encoding: self.read_encoding.clone(),
                write_encoding: self.write_encoding.clone(),
                virtual_paths: self.virtual_paths,
                fill_diff: self.fill_diff,
                resolved: t.clone(),
            },
        );
        t
    }

    /// 游戏目录之外使用的设置：仅包含全局读写编码。
    #[must_use]
    pub fn global(&self) -> EngineSettings {
        let mut t = EngineSettings::new();
        t.insert("read_encoding".into(), toml::Value::String(self.read_encoding.clone()));
        t.insert("write_encoding".into(), toml::Value::String(self.write_encoding.clone()));
        t
    }

    /// 记录起始目录；超出 [`RECENT_MAX`] 时淘汰最早一项。
    pub fn add_root(&mut self, p: PathBuf) {
        if !self.roots.iter().any(|r| r == &p) {
            self.roots.push(p);
        }
        if self.roots.len() > RECENT_MAX {
            self.roots.drain(..self.roots.len() - RECENT_MAX);
        }
    }

    /// 获取某位置的排序方式：优先用其专属记忆，否则沿用最近一次全局选择。
    #[must_use]
    pub fn sort_for(&self, key: &str) -> Sort {
        self.sort.get(key).copied().unwrap_or(self.last_sort)
    }

    pub fn set_sort(&mut self, key: &str, sort: Sort) {
        self.sort.insert(key.to_owned(), sort);
        self.last_sort = sort;
    }

    /// 向控制台历史追加一条命令（重复项移至末尾）。
    pub fn push_history(&mut self, line: &str) {
        let line = line.trim();
        if line.is_empty() {
            return;
        }
        self.history.retain(|h| h != line);
        self.history.push(line.to_owned());
        if self.history.len() > HISTORY_MAX {
            self.history.drain(..self.history.len() - HISTORY_MAX);
        }
    }
}

#[cfg(test)]
mod tests {
    use vnab_media::audio::Scale;

    use super::*;

    #[test]
    fn round_trip() {
        let mut s = Settings {
            anim_fps: 24.,
            spectrum_scale: Scale::Mel,
            audio_autoplay: false,
            anim_loop: false,
            cache_max_mb: 1024,
            port_entry: "start".into(),
            port_lang: "ja".into(),
            ..Settings::default()
        };
        s.set_sort("D:\\game", Sort { key: SortKey::Size, desc: true });
        s.last_path = vec!["D:\\game".into(), "bgm.arc".into()];
        s.window = Some(WindowState { width: 1200., height: 800., maximized: true });
        s.push_history("msg export");
        s.engine.entry("sample_engine".into()).or_default().insert("source_lang".into(), toml::Value::String("ja".into()));
        let text = toml::to_string_pretty(&s).unwrap();
        let back = Settings::parse(&text).unwrap();
        assert!((back.anim_fps - 24.).abs() < f32::EPSILON);
        assert_eq!(back.spectrum_scale, Scale::Mel);
        assert!(!back.audio_autoplay && !back.anim_loop);
        assert_eq!(back.cache_max_mb, 1024);
        assert_eq!(back.port_entry, "start");
        assert_eq!(back.port_lang, "ja");
        assert_eq!(back.sort_for("D:\\game"), Sort { key: SortKey::Size, desc: true });
        assert_eq!(back.sort_for("elsewhere"), Sort { key: SortKey::Size, desc: true }, "unsorted places take the last order");
        assert_eq!(back.last_path, s.last_path);
        assert_eq!(back.window, s.window);
        assert_eq!(back.history, vec!["msg export".to_owned()]);
        assert_eq!(back.engine("sample_engine").get("source_lang").and_then(toml::Value::as_str), Some("ja"));
        assert_eq!(Settings::parse("").unwrap().cache_max_mb, 512);
    }

    #[test]
    fn defaults_and_clamps() {
        // 非法配置值必须报错，不能静默重置为默认值。
        assert!(Settings::parse("console_height = \"tall\"").is_err());
        let s = Settings::parse("anim_fps = 500.0\nconsole_height = 5.0").unwrap();
        assert!((s.anim_fps - 60.).abs() < f32::EPSILON);
        assert!((s.console_height - CONSOLE_MIN).abs() < f32::EPSILON);
        assert!(s.anim_autoplay && s.anim_loop && s.audio_autoplay);
        // 文件损坏时报错并更名保留原文件，确保下次保存不会覆盖。
        let dir = std::env::temp_dir().join(format!("vnab-gui-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("browser.toml");
        assert!(Settings::load_from(&p).is_ok(), "no file = defaults");
        std::fs::write(&p, "lang = [").unwrap();
        assert!(Settings::load_from(&p).is_err());
        assert_eq!(std::fs::read_to_string(dir.join("browser.toml.bad")).unwrap(), "lang = [");
        assert!(!p.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_global_settings_default_on_and_old_engine_keys_do_nothing() {
        let d = Settings::parse("").unwrap();
        assert!(d.fill_diff && d.movie_sound);
        // 旧版的引擎键不迁移：不影响全局设置。
        let s = Settings::parse("[engine.cs]\ncomplete_diff = false\n[engine.eagls]\nmovie_sound = false\n").unwrap();
        assert!(s.fill_diff && s.movie_sound);
        assert_eq!(s.engine("cs").get(vnab_core::browse::FILL_DIFF).and_then(toml::Value::as_bool), Some(true));
    }

    #[test]
    fn recent_roots_and_history() {
        let mut s = Settings::default();
        for i in 0..20 {
            s.add_root(PathBuf::from(format!("D:\\g{i}")));
        }
        s.add_root(PathBuf::from("D:\\g19"));
        assert_eq!(s.roots.len(), RECENT_MAX);
        assert_eq!(s.roots.first(), Some(&PathBuf::from("D:\\g8")));
        s.push_history("a");
        s.push_history("b");
        s.push_history("a");
        s.push_history("  ");
        assert_eq!(s.history, vec!["b".to_owned(), "a".to_owned()]);
    }
}

/// 来自其他窗口（如立绘查看器）的设置变更补丁。
#[derive(Debug, Clone, PartialEq)]
pub enum Patch {
    Dark(bool),
}

impl Patch {
    pub fn apply(&self, s: &mut Settings) {
        match self {
            Patch::Dark(d) => s.dark = *d,
        }
    }
}

static PATCHES: std::sync::Mutex<Vec<Patch>> = std::sync::Mutex::new(Vec::new());

/// 由其他窗口修改设置：立即落盘到 `browser.toml` 并入队通知主窗口，在主窗口下一次 tick 时同步合并。
pub fn patch(p: Patch) -> anyhow::Result<()> {
    let mut s = Settings::load()?;
    p.apply(&mut s);
    s.save()?;
    PATCHES.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(p);
    Ok(())
}

/// 取出自上次调用以来其他窗口提交的设置补丁。
pub fn take_patches() -> Vec<Patch> {
    std::mem::take(&mut *PATCHES.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    #[test]
    fn patches_apply() {
        let mut s = Settings::default();
        Patch::Dark(false).apply(&mut s);
        assert!(!s.dark);
    }
}
