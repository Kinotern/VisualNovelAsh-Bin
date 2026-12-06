//! 移植数据包模型与写出器（格式 `vnab-port` v2）。
//!
//! 引擎插件向 [`PortWriter`] 填充数据：资源随添加即时落盘（单项失败记入任务），
//! TOML 清单与索引表在 [`PortWriter::finish`] 时统一写出；引擎专有扩展数据经
//! [`PortWriter::ext_file`] 写入 `ext/<engine id>/`。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};

use crate::Task;

pub const FORMAT: &str = "vnab-port";
pub const VERSION: u32 = 2;

/// 移植导出选项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PortOptions {
    pub resources: bool,
    pub ir: bool,
    /// 起始场景名（当游戏自身数据未显式指定时使用，对应 `vnab port --entry`）。
    pub entry: Option<String>,
    /// 原文语言代码（当游戏自身数据未显式指定时使用，对应 `vnab port --lang`）。
    pub language: Option<String>,
}

impl Default for PortOptions {
    fn default() -> Self {
        Self { resources: true, ir: true, entry: None, language: None }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Manifest {
    pub package: Package,
    pub source: Source,
    pub screen: Screen,
    pub text: TextInfo,
    pub time: TimeInfo,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Package {
    pub format: String,
    pub version: u32,
    pub created_by: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Source {
    /// 供导入端路由使用的引擎标识。
    pub engine: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub engine_version: String,
    pub game: String,
    /// 游戏标题（必填）。
    pub title: String,
    /// 游戏入口场景（必填，须存在于数据包场景列表中）。
    pub entry: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub brand: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TextInfo {
    pub source_lang: String,
    pub languages: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub player_names: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeInfo {
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_tick: Option<f64>,
}

impl Default for TimeInfo {
    fn default() -> Self {
        Self { unit: "ms".into(), native_tick: None }
    }
}

/// 单条导出资源记录。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Resource {
    pub id: String,
    pub path: String,
    pub kind: String,
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<[i32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<[u32; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<AnimFrame>,
    pub blake3: String,
    pub source: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AnimFrame {
    pub path: String,
    /// 单帧显示时长；若引擎使用独立播放程序控制帧序则为 `None`（详见引擎 `ext/` 目录）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_ms: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<[i32; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Unresolved {
    #[serde(rename = "ref")]
    pub reference: String,
    #[serde(rename = "where")]
    pub location: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Character {
    pub id: String,
    pub names: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prefix: String,
    #[serde(default, rename = "layout", skip_serializing_if = "Vec::is_empty")]
    pub layouts: Vec<Layout>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Layout {
    pub id: String,
    /// 游戏赋予该组合的名称（如姿势/预设名，若存在）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<[u32; 2]>,
    pub parts: Vec<Part>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Part {
    pub resource: String,
    /// 可选语义标签：`body` / `face` / `overlay` / `mosaic` / `effect`。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub role: String,
    /// 部件左上角在布局画布上的绝对坐标（不叠加资源自身偏移）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset: Option<[i32; 2]>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Line {
    pub id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub speaker: String,
    /// 随该台词按序播放的语音资源 ID 列表（通常为 1 条）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<String>,
    pub source: String,
}

/// 单一语言的文本表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Strings {
    pub names: BTreeMap<String, String>,
    pub lines: BTreeMap<String, String>,
    pub choices: BTreeMap<String, String>,
    pub titles: BTreeMap<String, String>,
}

/// 单个场景：有序事件列表，每条事件为含 `op` 键的 TOML 表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Scene {
    pub scene: String,
    pub source: String,
    #[serde(default, rename = "event")]
    pub events: Vec<toml::Table>,
}

impl Scene {
    /// 追加一条场景事件，如 `scene.push("line", [("id", "m:1".into())])`。
    pub fn push<const N: usize>(&mut self, op: &str, fields: [(&str, toml::Value); N]) {
        let mut t = toml::Table::new();
        t.insert("op".into(), op.into());
        for (k, v) in fields {
            t.insert(k.into(), v);
        }
        self.events.push(t);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Variable {
    pub id: String,
    pub name: String,
    /// 变量作用域：`game`（单周目）、`system`（全局跨周目）或 `unknown`（引擎数据未标明）。
    pub scope: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub values: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Gallery {
    #[serde(default, rename = "cg_group", skip_serializing_if = "Vec::is_empty")]
    pub cg_groups: Vec<toml::Table>,
    #[serde(default, rename = "replay", skip_serializing_if = "Vec::is_empty")]
    pub replays: Vec<toml::Table>,
    #[serde(default, rename = "music", skip_serializing_if = "Vec::is_empty")]
    pub music: Vec<toml::Table>,
    #[serde(default, rename = "ending", skip_serializing_if = "Vec::is_empty")]
    pub endings: Vec<toml::Table>,
}

#[derive(Default, Serialize)]
struct ResourceIndex<'a> {
    #[serde(rename = "resource")]
    resources: &'a [Resource],
    #[serde(rename = "unresolved", skip_serializing_if = "<[Unresolved]>::is_empty")]
    unresolved: &'a [Unresolved],
}

#[derive(Serialize)]
struct Characters<'a> {
    #[serde(rename = "character")]
    characters: &'a [Character],
    /// 不归属任何角色的组合布局（景物、UI 等）。
    #[serde(rename = "layout", skip_serializing_if = "<[Layout]>::is_empty")]
    layouts: &'a [Layout],
}

#[derive(Serialize)]
struct Dialogue<'a> {
    #[serde(rename = "line")]
    lines: &'a [Line],
}

#[derive(Serialize)]
struct Variables<'a> {
    #[serde(rename = "var")]
    vars: &'a [Variable],
}

/// 规范化逻辑路径：统一 `/` 分隔符并移除空段与 `.` 段；保留 `..` 原样（绝不静默消解，
/// 以免将不同路径误合为同一路径）。[`PortWriter`] 会拒绝含 `..` 或为空的 ID/路径，
/// 防止静默出错；[`checked`] 在规范化的同时立即校验这些错误。
#[must_use]
pub fn logical(path: &str) -> String {
    path.split(['\\', '/']).filter(|s| !s.is_empty() && *s != ".").collect::<Vec<_>>().join("/")
}

/// 执行 [`logical`] 并立即拒绝含 `..`（越出包目录）或为空的路径。
pub fn checked(path: &str) -> anyhow::Result<String> {
    let out = logical(path);
    anyhow::ensure!(!out.split('/').any(|s| s == ".."), "{}", trf!("路径 {path} 里有 ..", "the path {path} contains .."));
    anyhow::ensure!(!out.is_empty(), "{}", trf!("路径“{path}”是空的", "the path \"{path}\" is empty"));
    Ok(out)
}

/// 校验包内相对路径在各文件系统下均可原样保留：不含 Windows 禁止或歧义字符（如 ADS 流 `a:b`）、
/// 不以点或空格结尾、不含保留设备名。
fn check_path(rel: &str) -> anyhow::Result<()> {
    crate::fsx::check_rel_path(rel)
}

/// 移植数据包收集器与写出器。
#[derive(Debug)]
pub struct PortWriter {
    pub root: PathBuf,
    pub options: PortOptions,
    pub manifest: Manifest,
    pub resources: Vec<Resource>,
    pub unresolved: Vec<Unresolved>,
    pub characters: Vec<Character>,
    /// 不归属任何角色的组合布局。
    pub layouts: Vec<Layout>,
    pub lines: Vec<Line>,
    pub strings: BTreeMap<String, Strings>,
    pub variables: Vec<Variable>,
    pub gallery: Gallery,
    scenes: usize,
    /// 已写入的场景 ID 集合（小写）。
    scene_ids: HashSet<String>,
    /// 已占用的包内路径（小写，适配 Windows 大小写不敏感）→ 占用来源描述。
    paths: Mutex<HashMap<String, String>>,
    /// 已注册的资源 ID 集合（小写）。
    ids: HashSet<String>,
    /// 场景事件引用的资源与布局：`(引用目标, 所在场景)`。
    scene_refs: Vec<(Ref, String)>,
}

/// 场景事件中的目标引用。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Ref {
    Resource(String),
    Layout(String),
}

impl PortWriter {
    /// 在 `root` 目录下为引擎 `engine` 初始化移植数据包写出器。
    #[must_use]
    pub fn new(root: &Path, engine: &str, game: &str, options: PortOptions) -> Self {
        let manifest = Manifest {
            package: Package { format: FORMAT.into(), version: VERSION, created_by: format!("vnab {}", env!("CARGO_PKG_VERSION")) },
            source: Source { engine: engine.into(), game: game.into(), ..Default::default() },
            ..Default::default()
        };
        Self {
            root: root.to_path_buf(),
            options,
            manifest,
            resources: Vec::new(),
            unresolved: Vec::new(),
            characters: Vec::new(),
            layouts: Vec::new(),
            lines: Vec::new(),
            strings: BTreeMap::new(),
            variables: Vec::new(),
            gallery: Gallery::default(),
            scenes: 0,
            scene_ids: HashSet::new(),
            paths: Mutex::new(HashMap::new()),
            ids: HashSet::new(),
            scene_refs: Vec::new(),
        }
    }

    /// 为 `what` 申请独占包内路径：非法路径或已占用路径（含仅大小写不同）均报错，确保绝不相互覆盖。
    fn take(&self, rel: &str, what: &str) -> anyhow::Result<()> {
        check_path(rel)?;
        let mut paths = self.paths.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(first) = paths.get(&rel.to_lowercase()) {
            anyhow::bail!("{}", trf!("{what} 和 {first} 都要写到包里的 {rel}", "{what} and {first} both go to {rel} in the package"));
        }
        paths.insert(rel.to_lowercase(), what.to_owned());
        Ok(())
    }

    fn write_toml<T: Serialize>(&self, rel: &str, v: &T) -> anyhow::Result<()> {
        let text = toml::to_string(v)?;
        crate::fsx::write(&self.root.join(rel), text.as_bytes())
    }

    /// 添加资源文件：将 `data` 写入 `resources/<path>` 并登记索引（在此计算哈希）；
    /// 未启用资源导出时仅登记不落盘。ID 为空、非合法逻辑路径、或 ID/路径重复时报错。
    pub fn resource(&mut self, mut r: Resource, data: &[u8]) -> anyhow::Result<()> {
        anyhow::ensure!(
            checked(&r.id).is_ok_and(|id| id == r.id),
            "{}",
            trf!(
                "资源 id“{}”不对：不能是空的，用 / 分隔，不能有 .、.. 和空的段",
                "bad resource id \"{}\": not empty, / separated, no ., .. or empty parts",
                r.id
            )
        );
        anyhow::ensure!(!self.ids.contains(&r.id.to_lowercase()), "{}", trf!("资源 id {} 重复", "duplicate resource id {}", r.id));
        r.path = checked(&r.path)?;
        self.take(&format!("resources/{}", r.path), &r.source)?;
        if self.options.resources {
            r.blake3 = blake3::hash(data).to_hex().to_string();
            crate::fsx::write(&self.root.join("resources").join(&r.path), data)?;
        }
        self.ids.insert(r.id.to_lowercase());
        self.resources.push(r);
        Ok(())
    }

    /// 写入附属资源文件（如动画分帧），不单独生成索引条目。
    pub fn resource_file(&self, path: &str, data: &[u8]) -> anyhow::Result<()> {
        let rel = checked(path)?;
        self.take(&format!("resources/{rel}"), path)?;
        if self.options.resources {
            crate::fsx::write(&self.root.join("resources").join(rel), data)?;
        }
        Ok(())
    }

    pub fn strings(&mut self, lang: &str) -> &mut Strings {
        self.strings.entry(lang.to_owned()).or_default()
    }

    /// 立即写出单个场景文件（场景体积可能较大）；其对资源与布局的引用留待 [`PortWriter::finish`] 统一校验。
    pub fn scene(&mut self, s: &Scene) -> anyhow::Result<()> {
        let name = checked(&s.scene)?;
        for (n, e) in s.events.iter().enumerate() {
            check_event(e).map_err(|x| anyhow::anyhow!("{}", trf!("场景 {} 的第 {n} 个事件：{x}", "scene {}, event {n}: {x}", s.scene)))?;
        }
        let rel = format!("scenes/{name}.toml");
        self.take(&rel, &s.source)?;
        self.write_toml(&rel, s)?;
        self.scenes += 1;
        self.scene_ids.insert(s.scene.to_lowercase());
        for e in &s.events {
            refs(&toml::Value::Table(e.clone()), &mut |r| self.scene_refs.push((r, s.scene.clone())));
        }
        Ok(())
    }

    /// 写出单个脚本的保真层 IR。
    pub fn ir(&self, name: &str, script: &crate::ir::Script) -> anyhow::Result<()> {
        let rel = format!("ir/{}.toml", checked(name)?);
        self.take(&rel, name)?;
        if !self.options.ir {
            return Ok(());
        }
        self.write_toml(&rel, script)
    }

    /// 在 `ext/<engine>/` 下写入引擎专有原始文件。
    pub fn ext_file(&self, rel: &str, data: &[u8]) -> anyhow::Result<()> {
        let path = format!("ext/{}/{}", self.manifest.source.engine, checked(rel)?);
        self.take(&path, rel)?;
        crate::fsx::write(&self.root.join(path), data)
    }

    /// 在 `ext/<engine>/` 下写入引擎专有 TOML 表。
    pub fn ext_toml<T: Serialize>(&self, rel: &str, v: &T) -> anyhow::Result<()> {
        self.ext_file(rel, toml::to_string(v)?.as_bytes())
    }

    /// 检查清单与各表是否缺失 `vnab-port` v2 必填项，每条缺失返回一句说明。
    fn missing(&self) -> Vec<String> {
        let m = &self.manifest;
        let mut out = Vec::new();
        if m.source.engine.is_empty() || m.source.game.is_empty() {
            out.push(tr!("manifest 的 [source] 没有 engine 或 game", "[source] in the manifest has no engine or game").to_owned());
        }
        if m.source.title.is_empty() {
            out.push(tr!("没有游戏的标题（[source] title）", "no game title ([source] title)").to_owned());
        }
        if m.source.entry.is_empty() {
            out.push(
                tr!(
                    "没有起始场景（[source] entry；游戏数据里定不了时用 --entry 指定）",
                    "no starting scene ([source] entry; give --entry when the game data does not say)"
                )
                .to_owned(),
            );
        } else if !self.scene_ids.contains(&m.source.entry.to_lowercase()) {
            out.push(trf!("起始场景 {} 不是包里的场景", "the starting scene {} is not a scene of the package", m.source.entry));
        }
        for v in self.variables.iter().filter(|v| !matches!(v.scope.as_str(), "game" | "system" | "unknown")) {
            out.push(trf!("变量 {} 的 scope“{}”只能是 game、system、unknown", "variable {}: scope \"{}\" must be game, system or unknown", v.id, v.scope));
        }
        for r in self.resources.iter().filter(|r| !KINDS.contains(&r.kind.as_str())) {
            out.push(trf!("资源 {} 的 kind“{}”不在规范里", "resource {}: kind \"{}\" is not in the specification", r.id, r.kind));
        }
        if m.screen.width == 0 || m.screen.height == 0 {
            out.push(trf!(
                "画面大小是 {}×{}（游戏的设置里没读到）",
                "the screen size is {}×{} (not read from the game's settings)",
                m.screen.width,
                m.screen.height
            ));
        }
        if m.time.unit != "ms" {
            out.push(trf!("[time] unit 是“{}”，只能是 ms", "[time] unit is \"{}\", it must be ms", m.time.unit));
        }
        let t = &m.text;
        if t.source_lang.is_empty() {
            out.push(tr!("没有源语言（[text] source_lang）", "no source language ([text] source_lang)").to_owned());
        } else if !t.languages.contains(&t.source_lang) {
            out.push(trf!("源语言 {} 不在 [text] languages 里", "the source language {} is not in [text] languages", t.source_lang));
        }
        let mut seen = HashSet::new();
        for l in &t.languages {
            if l.is_empty() || checked(l).is_err() || check_path(l).is_err() || !seen.insert(l.to_lowercase()) {
                out.push(trf!("[text] languages 里的“{l}”是空的、不能当文件名或重复了", "\"{l}\" in [text] languages is empty, not a file name or repeated"));
            }
            if !self.strings.contains_key(l) {
                out.push(trf!("没有 {l} 的文本", "there is no {l} text"));
            }
        }
        for l in self.strings.keys().filter(|l| !t.languages.contains(l)) {
            out.push(trf!("有 {l} 的文本，但 {l} 不在 [text] languages 里", "there is {l} text, but {l} is not in [text] languages"));
        }
        if self.scenes == 0 {
            out.push(tr!("一个场景都没有", "there is no scene").to_owned());
        }
        let mut ids = HashSet::new();
        for l in &self.lines {
            if !ids.insert(l.id.as_str()) {
                out.push(trf!("台词 id {} 重复（{}）", "duplicate line id {} ({})", l.id, l.source));
            }
        }
        out
    }

    /// 收集既不在数据包中又未列入 `[[unresolved]]` 的悬空资源/布局引用：`(目标, 来源场景)`。
    fn dangling(&self) -> Vec<(String, String)> {
        let unresolved: HashSet<&str> = self.unresolved.iter().map(|u| u.reference.as_str()).collect();
        let resources: HashSet<&str> = self.resources.iter().map(|r| r.id.as_str()).collect();
        let layouts: HashSet<&str> = self.characters.iter().flat_map(|c| &c.layouts).chain(&self.layouts).map(|l| l.id.as_str()).collect();
        let ok = |r: &Ref| match r {
            Ref::Resource(id) => resources.contains(id.as_str()) || unresolved.contains(id.as_str()),
            Ref::Layout(id) => layouts.contains(id.as_str()) || unresolved.contains(id.as_str()),
        };
        let mut found: BTreeMap<Ref, (String, usize)> = BTreeMap::new();
        let mut add = |r: Ref, at: String| {
            if !ok(&r) {
                found.entry(r).or_insert_with(|| (at, 0)).1 += 1;
            }
        };
        for (r, scene) in &self.scene_refs {
            add(r.clone(), trf!("场景 {scene}", "scene {scene}"));
        }
        for c in &self.characters {
            for p in c.layouts.iter().flat_map(|l| l.parts.iter().map(move |p| (l, p))) {
                add(Ref::Resource(p.1.resource.clone()), trf!("角色 {} 的组合 {}", "layout {1} of character {0}", c.id, p.0.id));
            }
        }
        for l in &self.layouts {
            for p in &l.parts {
                add(Ref::Resource(p.resource.clone()), trf!("组合 {}", "layout {}", l.id));
            }
        }
        for l in &self.lines {
            for v in &l.voices {
                add(Ref::Resource(v.clone()), trf!("台词 {} 的语音", "the voice of line {}", l.id));
            }
        }
        for m in &self.gallery.music {
            refs(&toml::Value::Table(m.clone()), &mut |r| add(r, tr!("鉴赏的音乐", "gallery music").to_owned()));
        }
        found
            .into_iter()
            .map(|(r, (at, n))| {
                let what = match r {
                    Ref::Resource(id) => trf!("资源 {id}", "resource {id}"),
                    Ref::Layout(id) => trf!("组合 {id}", "layout {id}"),
                };
                let more = if n > 1 { trf!("（共 {n} 处）", " ({n} places)") } else { String::new() };
                (what, format!("{at}{more}"))
            })
            .collect()
    }

    /// 校验并写出清单与全部索引表，返回单行汇总。
    ///
    /// 若清单缺少 `vnab-port` v2 要求的必填项（分辨率、语言表含源语言、各语言文本、至少一个场景）
    /// 或存在重复台词 ID，则直接报错且不写出清单。未落盘且未登记为 `[[unresolved]]` 的悬空引用
    /// 会作为失败项记入 `task`（数据包仍照常写出，命令以失败结束）。
    pub fn finish(self, task: &Task) -> anyhow::Result<String> {
        task.check()?;
        let missing = self.missing();
        if !missing.is_empty() {
            anyhow::bail!("{}", trf!("移植包不完整：{}", "the port package is incomplete: {}", missing.join(tr!("；", "; "))));
        }
        for (lang, s) in &self.strings {
            for (table, map) in [("names", &s.names), ("lines", &s.lines), ("choices", &s.choices), ("titles", &s.titles)] {
                for (k, v) in map {
                    if let Err(e) = check_text(v) {
                        task.item_failed(format!("text/{lang}.toml [{table}] {k}"), &e)?;
                    }
                }
            }
        }
        for (what, at) in self.dangling() {
            let e = anyhow::anyhow!("{}", trf!("{what} 不在包里，也没列进 [[unresolved]]", "{what} is not in the package and not listed as [[unresolved]]"));
            task.item_failed(at, &e)?;
        }
        self.write_toml("manifest.toml", &self.manifest)?;
        self.write_toml("resources/index.toml", &ResourceIndex { resources: &self.resources, unresolved: &self.unresolved })?;
        self.write_toml("characters.toml", &Characters { characters: &self.characters, layouts: &self.layouts })?;
        self.write_toml("dialogue.toml", &Dialogue { lines: &self.lines })?;
        for (lang, s) in &self.strings {
            self.write_toml(&format!("text/{lang}.toml"), s)?;
        }
        self.write_toml("variables.toml", &Variables { vars: &self.variables })?;
        self.write_toml("gallery.toml", &self.gallery)?;
        Ok(trf!(
            "{}，{}，{}，{}",
            "{}, {}, {}, {}",
            crate::log::items(self.resources.len(), "个资源", "resources"),
            crate::log::items(self.characters.len(), "个角色", "characters"),
            crate::log::items(self.lines.len(), "句台词", "lines"),
            crate::log::items(self.scenes, "个场景", "scenes")
        ))
    }
}

/// 资源类别表（`vnab-port` v2）。
pub const KINDS: [&str; 13] = ["bg", "cg", "sprite-part", "ui", "bgm", "se", "voice", "video", "mask", "font", "anim", "image", "other"];

/// 校验单条场景事件：确认 `op` 合法且各字段类型正确；
/// 允许存在规范外扩展字段（导入端忽略），但不可替代必填字段。
pub fn check_event(e: &toml::Table) -> anyhow::Result<()> {
    use toml::Value as V;
    let op = e.get("op").and_then(V::as_str).ok_or_else(|| anyhow::anyhow!("{}", tr!("没有 op", "no op")))?;
    let need = |t: &toml::Table, k: &str, ok: fn(&V) -> bool| -> anyhow::Result<()> {
        match t.get(k) {
            Some(v) if ok(v) => Ok(()),
            Some(_) => anyhow::bail!("{}", trf!("{op} 的 {k} 类型不对", "{op}: {k} has the wrong type")),
            None => anyhow::bail!("{}", trf!("{op} 没有 {k}", "{op}: no {k}")),
        }
    };
    let may = |t: &toml::Table, k: &str, ok: fn(&V) -> bool| -> anyhow::Result<()> {
        match t.get(k) {
            Some(v) if !ok(v) => anyhow::bail!("{}", trf!("{op} 的 {k} 类型不对", "{op}: {k} has the wrong type")),
            _ => Ok(()),
        }
    };
    let s = |v: &V| v.as_str().is_some_and(|s| !s.is_empty());
    let int = |v: &V| v.as_integer().is_some_and(|n| n >= 0);
    let b = |v: &V| v.as_bool().is_some();
    let pair = |v: &V| v.as_array().is_some_and(|a| a.len() == 2 && a.iter().all(|x| x.as_integer().is_some()));
    let operator = |v: &V| v.as_str().is_some_and(|o| OPERATORS.contains(&o));
    let set = |t: &toml::Table| -> anyhow::Result<()> {
        need(t, "var", s)?;
        need(t, "operator", operator)?;
        anyhow::ensure!(t.contains_key("value"), "{}", trf!("{op} 的 set 没有 value", "{op}: set has no value"));
        Ok(())
    };
    let tables =
        |v: Option<&V>| -> Vec<toml::Table> { v.and_then(V::as_array).map(|a| a.iter().filter_map(|x| x.as_table().cloned()).collect()).unwrap_or_default() };
    let all_tables = |v: &V| v.as_array().is_some_and(|a| a.iter().all(|x| x.as_table().is_some()));
    // 有资源的声音要写明循环不循环。
    let sound = |e: &toml::Table| -> anyhow::Result<()> {
        may(e, "fade_ms", int)?;
        if e.contains_key("resource") {
            need(e, "resource", s)?;
            need(e, "loop", b)?;
        }
        Ok(())
    };
    match op {
        "label" => need(e, "name", s),
        "line" => {
            need(e, "id", s)?;
            may(e, "append", b)
        }
        "choice" => {
            need(e, "id", s)?;
            need(e, "options", all_tables)?;
            for o in tables(e.get("options")) {
                need(&o, "id", s)?;
                may(&o, "goto", s)?;
                may(&o, "set", all_tables)?;
                tables(o.get("set")).iter().try_for_each(set)?;
            }
            Ok(())
        }
        "show" => {
            need(e, "layers", all_tables)?;
            for l in tables(e.get("layers")) {
                need(&l, "layer", int)?;
                anyhow::ensure!(
                    l.contains_key("resource") != l.contains_key("layout"),
                    "{}",
                    tr!("show 的每一层要有 resource 或 layout（只能一个）", "show: every layer has resource or layout (one of them)")
                );
                may(&l, "resource", s)?;
                may(&l, "layout", s)?;
                may(&l, "pos", pair)?;
            }
            if let Some(t) = e.get("transition") {
                let t = t.as_table().ok_or_else(|| anyhow::anyhow!("{}", tr!("show 的 transition 不是表", "show: transition is not a table")))?;
                need(t, "kind", |v| v.as_str().is_some_and(|k| TRANSITIONS.contains(&k)))?;
                may(t, "ms", int)?;
            }
            Ok(())
        }
        "clear" => may(e, "layers", |v| v.as_array().is_some_and(|a| a.iter().all(|x| x.as_integer().is_some_and(|n| n >= 0)))),
        "music" => sound(e),
        "sound" => {
            anyhow::ensure!(e.contains_key("channel"), "{}", tr!("sound 没有 channel", "sound: no channel"));
            sound(e)
        }
        "wait" => {
            may(e, "ms", int)?;
            may(e, "until", |v| v.as_str().is_some_and(|u| matches!(u, "click" | "voice" | "music" | "sound")))?;
            anyhow::ensure!(e.contains_key("ms") || e.contains_key("until"), "{}", tr!("wait 没有 ms 也没有 until", "wait: neither ms nor until"));
            Ok(())
        }
        "set" => set(e),
        "if" => {
            let c = e.get("cond").and_then(V::as_table).ok_or_else(|| anyhow::anyhow!("{}", tr!("if 没有 cond 表", "if: no cond table")))?;
            need(c, "var", s)?;
            need(c, "cmp", |v| v.as_str().is_some_and(|o| matches!(o, "==" | "!=" | "<" | "<=" | ">" | ">=")))?;
            anyhow::ensure!(c.contains_key("value"), "{}", tr!("if 的 cond 没有 value", "if: cond has no value"));
            need(e, "goto", s)
        }
        "goto" | "call" => need(e, "target", s),
        "return" | "end" | "save_point" => Ok(()),
        "title" | "scene_name" => need(e, "id", s),
        "movie" => need(e, "resource", s),
        "native" => {
            need(e, "name", s)?;
            may(e, "core", b)
        }
        op => anyhow::bail!("{}", trf!("未知的 op“{op}”", "unknown op \"{op}\"")),
    }
}

/// `set` 事件支持的赋值运算符列表。
pub const OPERATORS: [&str; 9] = ["=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^="];
/// `show` 事件支持的转场效果类型列表。
pub const TRANSITIONS: [&str; 6] = ["cut", "crossfade", "mosaic", "rule", "flash", "move"];

/// 校验单条文本标记：换行用真实换行符，`{{` / `}}` 表示字面花括号，
/// 其余 `{…}` 仅允许 `{player:N}`、`{var:名字}`、`{r:字|读音}`、`{wait}`、`{native:原文}`。
pub fn check_text(s: &str) -> anyhow::Result<()> {
    let mut rest = s;
    while let Some(i) = rest.find(['{', '}']) {
        let tail = &rest[i..];
        if tail.starts_with("{{") || tail.starts_with("}}") {
            rest = &tail[2..];
            continue;
        }
        anyhow::ensure!(
            tail.starts_with('{'),
            "{}",
            trf!("文字里有单独的 }}（字面的花括号写成 }}}}）：{s}", "a lone }} in the text (write a literal brace as }}}}): {s}")
        );
        let end = tail.find('}').ok_or_else(|| anyhow::anyhow!("{}", trf!("{{ 没有闭合：{s}", "unclosed {{: {s}")))?;
        let tag = &tail[1..end];
        let ok = match tag.split_once(':') {
            Some(("player", n)) => !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()),
            Some(("var" | "native", x)) => !x.is_empty() && !x.contains('{'),
            Some(("r", x)) => x.split_once('|').is_some_and(|(a, b)| !a.is_empty() && !b.is_empty() && !b.contains('|') && !x.contains('{')),
            None => tag == "wait",
            _ => false,
        };
        anyhow::ensure!(
            ok,
            "{}",
            trf!("未知的标记写法 {{{tag}}}（字面花括号请写作 {{{{ }}}}）：{s}", "unknown markup {{{tag}}} (write literal braces as {{{{ }}}}): {s}")
        );
        rest = &tail[end + 1..];
    }
    Ok(())
}

/// 递归提取事件任意层级（图层、转场等）中的 `resource` 与 `layout` 引用。
fn refs(v: &toml::Value, f: &mut impl FnMut(Ref)) {
    match v {
        toml::Value::Table(t) => {
            for (k, x) in t {
                match (k.as_str(), x) {
                    ("resource", toml::Value::String(s)) => f(Ref::Resource(s.clone())),
                    ("layout", toml::Value::String(s)) => f(Ref::Layout(s.clone())),
                    _ => refs(x, f),
                }
            }
        }
        toml::Value::Array(a) => a.iter().for_each(|x| refs(x, f)),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Dir(PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn dir(name: &str) -> Dir {
        let d = std::env::temp_dir().join(format!("vnab-port-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        Dir(d)
    }

    fn writer(d: &Dir) -> PortWriter {
        let mut w = PortWriter::new(&d.0, "test", "game", PortOptions::default());
        w.manifest.screen = Screen { width: 640, height: 480 };
        w.manifest.text = TextInfo { source_lang: "ja".into(), languages: vec!["ja".into()], player_names: Vec::new() };
        w.manifest.source.title = "T".into();
        w.manifest.source.entry = "s".into();
        w
    }

    fn layer(k: &str, v: &str) -> toml::Value {
        toml::Value::Table(toml::Table::from_iter([("layer".to_owned(), 0.into()), (k.to_owned(), v.into())]))
    }

    fn res(id: &str, path: &str) -> Resource {
        Resource { id: id.into(), path: path.into(), kind: "bg".into(), format: "png".into(), ..Default::default() }
    }

    #[test]
    fn writes_a_small_package() {
        let d = dir("small");
        let mut w = writer(&d);
        w.resource(res("bg/a", "bg\\a.png"), b"x").unwrap();
        w.lines.push(Line { id: "m:1".into(), speaker: "a".into(), source: "msg#1".into(), ..Default::default() });
        w.strings("ja").lines.insert("m:1".into(), "こんにちは".into());
        let mut s = Scene { scene: "s".into(), source: "s1.scr".into(), events: Vec::new() };
        s.push("line", [("id", "m:1".into())]);
        s.push("show", [("layers", toml::Value::Array(vec![layer("resource", "bg/a")]))]);
        w.scene(&s).unwrap();
        let task = Task::silent();
        let summary = w.finish(&task).unwrap();
        assert!(summary.contains('1') && task.errors().is_empty(), "{:?}", task.errors());
        let index = std::fs::read_to_string(d.0.join("resources/index.toml")).unwrap();
        assert!(index.contains("path = \"bg/a.png\""));
        assert!(d.0.join("resources/bg/a.png").is_file());
        let scene: Scene = toml::from_str(&std::fs::read_to_string(d.0.join("scenes/s.toml")).unwrap()).unwrap();
        assert_eq!(scene.events[0]["op"].as_str(), Some("line"));
    }

    #[test]
    fn logical_paths() {
        assert_eq!((logical("a\\b//./c"), logical("a/../b")), ("a/b/c".to_owned(), "a/../b".to_owned()));
        assert!(checked("a/../b").is_err() && checked("").is_err() && checked("./").is_err() && checked("a/./b").is_ok());
    }

    #[test]
    fn nothing_is_written_twice() {
        let d = dir("twice");
        let mut w = writer(&d);
        w.resource(res("bg/a", "bg/a.png"), b"x").unwrap();
        // 大小写不同的重复 ID、重复路径，以及非法 ID 与非法路径均应拒绝。
        assert!(w.resource(res("BG/A", "bg/other.png"), b"y").is_err());
        assert!(w.resource(res("bg/b", "BG/A.png"), b"y").is_err());
        for id in ["", "bg/../x", "bg//x", "bg\\x", "./x"] {
            assert!(w.resource(res(id, "x/y.png"), b"y").is_err(), "{id:?}");
        }
        for path in ["x/../../y.png", "x/a:b.png", "x/con.png", "x/a.", "x/a?"] {
            assert!(w.resource(res("ok/x", path), b"y").is_err(), "{path:?}");
        }
        assert_eq!(std::fs::read(d.0.join("resources/bg/a.png")).unwrap(), b"x");
        assert!(w.resource_file("bg/a.png", b"z").is_err());
        let s = Scene { scene: "s".into(), source: "1".into(), events: Vec::new() };
        w.scene(&s).unwrap();
        assert!(w.scene(&Scene { scene: "S".into(), ..s.clone() }).is_err());
        assert!(w.scene(&Scene { scene: "..".into(), ..s }).is_err());
        let ir = crate::ir::Script { ir_version: 1, format: "t".into(), format_version: 1, sections: Vec::new(), instructions: Vec::new() };
        w.ir("a", &ir).unwrap();
        assert!(w.ir("A", &ir).is_err());
        w.ext_file("x.toml", b"").unwrap();
        assert!(w.ext_file("X.toml", b"").is_err() && w.ext_file("../x", b"").is_err());
    }

    #[test]
    fn an_incomplete_package_is_refused() {
        type Spoil = fn(&mut PortWriter);
        let cases: [(&str, Spoil); 11] = [
            ("title", |w| w.manifest.source.title.clear()),
            ("entry", |w| w.manifest.source.entry.clear()),
            ("nowhere", |w| w.manifest.source.entry = "nowhere".into()),
            ("scope", |w| w.variables.push(Variable { id: "v".into(), scope: "some".into(), ..Default::default() })),
            ("×480", |w| w.manifest.screen.width = 0),
            ("source_lang", |w| w.manifest.text.source_lang.clear()),
            ("zh", |w| w.manifest.text.source_lang = "zh".into()),
            ("en", |w| w.manifest.text.languages.push("en".into())),
            ("ko", |w| {
                w.strings("ko");
            }),
            ("m:1", |w| w.lines.push(Line { id: "m:1".into(), ..Default::default() })),
            ("ms", |w| w.manifest.time.unit = "s".into()),
        ];
        for (n, (what, spoil)) in cases.into_iter().enumerate() {
            let d = dir(&format!("bad{n}"));
            let mut w = writer(&d);
            w.strings("ja").lines.insert("m:1".into(), "x".into());
            w.lines.push(Line { id: "m:1".into(), ..Default::default() });
            w.scene(&Scene { scene: "s".into(), ..Default::default() }).unwrap();
            spoil(&mut w);
            let e = format!("{:#}", w.finish(&Task::silent()).unwrap_err());
            assert!(e.contains(what), "{what}: {e}");
            assert!(!d.0.join("manifest.toml").exists());
        }
        // 缺少场景时 finish 应报错。
        let d = dir("noscene");
        let mut w = writer(&d);
        w.strings("ja");
        assert!(w.finish(&Task::silent()).is_err());
    }

    #[test]
    fn dangling_references_fail_the_task() {
        let d = dir("dangling");
        let mut w = writer(&d);
        w.strings("ja");
        w.resource(res("bg/a", "bg/a.png"), b"x").unwrap();
        w.unresolved.push(Unresolved { reference: "lost".into(), location: "s".into() });
        let mut s = Scene { scene: "s".into(), source: "s".into(), events: Vec::new() };
        for r in ["bg/a", "lost", "bg/missing", "bg/missing"] {
            s.push("music", [("resource", r.into()), ("loop", true.into())]);
        }
        s.push("show", [("layers", toml::Value::Array(vec![layer("layout", "x/1")]))]);
        w.scene(&s).unwrap();
        w.lines.push(Line { id: "m:1".into(), voices: vec!["v/1".into()], ..Default::default() });
        w.strings("ja").lines.insert("m:1".into(), "x".into());
        let task = Task::silent();
        w.finish(&task).unwrap();
        let errors: Vec<String> = task.errors().into_iter().map(|e| format!("{} {}", e.item, e.error)).collect();
        assert_eq!(errors.len(), 3, "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("bg/missing") && e.contains('2')), "{errors:?}");
        assert!(errors.iter().any(|e| e.contains("x/1")) && errors.iter().any(|e| e.contains("v/1")), "{errors:?}");
        assert!(d.0.join("manifest.toml").is_file());
    }

    #[test]
    fn events_follow_the_specification() {
        let ev = |s: &str| check_event(&toml::from_str::<toml::Table>(s).unwrap());
        for good in [
            "op = \"line\"\nid = \"m:1\"\nappend = true",
            "op = \"music\"\nresource = \"bgm/a\"\nloop = true\nfade_ms = 500",
            "op = \"music\"",
            "op = \"sound\"\nchannel = 1",
            "op = \"choice\"\nid = \"c\"\noptions = [{ id = \"c/0\", goto = \"a\", set = [{ var = \"f1\", operator = \"=\", value = 1 }] }]",
            "op = \"show\"\nlayers = [{ layer = 1, layout = \"x\", pos = [0, -10] }]\ntransition = { kind = \"crossfade\", ms = 500 }",
            "op = \"wait\"\nuntil = \"click\"",
            "op = \"if\"\ngoto = \"a\"\ncond = { var = \"f\", cmp = \">=\", value = 2 }",
            "op = \"native\"\nname = \"x\"\ncore = true\nextra = 1",
        ] {
            ev(good).unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }
        for bad in [
            "op = \"nothing\"",
            "op = \"music\"\nresource = \"bgm/a\"",
            "op = \"sound\"\nresource = \"se/a\"\nloop = false",
            "op = \"show\"\nlayers = [{ layer = 1, resources = [\"a\", \"b\"] }]",
            "op = \"show\"\nlayers = [{ layer = 1, resource = \"a\", layout = \"b\" }]",
            "op = \"choice\"\nid = \"c\"\noptions = [{ id = \"c/0\", result_var = \"f\" , set = [{ var = \"f\", value = 1 }] }]",
            "op = \"wait\"",
            "op = \"show\"\nlayers = []\ntransition = { kind = \"spin\" }",
        ] {
            assert!(ev(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn text_markup() {
        for good in ["a\nb", "{{x}}", "{player:0}さん", "{r:漢字|かんじ}", "{var:f.name}", "{wait}", "{native:%150;}"] {
            check_text(good).unwrap_or_else(|e| panic!("{good}: {e:#}"));
        }
        for bad in ["{", "}", "{x}", "{r:漢字}", "{player:a}", "a}b", "{native:}"] {
            assert!(check_text(bad).is_err(), "{bad}");
        }
    }
}
