//! 引擎插件体系。
//!
//! 每个引擎为独立 crate，实现 [`Engine`] 并经 [`register_engine!`] 注册。所有前端（GUI、CLI、
//! 交互式菜单）与识别逻辑均只遍历注册表（[`engines`]），不硬编码任何具体引擎。引擎以 DLL 形式
//! 在启动时加载（[`crate::plugin`]），新增引擎无需改动宿主代码。
//!
//! 引擎识别采用定向证据机制：各插件检查自身目录证据，唯一命中即选中，多重命中报冲突错误，
//! 无命中则判为未知；绝不通过逐一试跑解析器来猜测格式。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::Task;
use crate::browse::{Content, Edit, EngineSettings, ExportAction, ImportAction, Item, Loc, SettingField, Tool};
use crate::pe::PeImage;

/// 支持格式表，用于 `vnab support` 输出。各单元格采用统一记法
/// （`.ext`、`head("...")`、`hex("...")`、`<ffmpeg>`）。
#[derive(Debug, Clone, Default)]
pub struct Support {
    pub archive: Vec<&'static str>,
    pub audio: Vec<&'static str>,
    pub image: Vec<&'static str>,
    pub script: Vec<&'static str>,
    pub video: Vec<&'static str>,
}

/// 交互式终端菜单的单个条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuEntry {
    pub group: String,
    pub title: String,
    pub note: String,
    /// 引擎 ID 之后的命令参数。
    pub args: Vec<String>,
    /// 运行前的交互式提问；回答会拼接为额外命令行参数，确保该条目始终对应一条可复制执行的命令。
    pub asks: Vec<Ask>,
}

impl MenuEntry {
    /// 追加一个交互式提问。
    #[must_use]
    pub fn ask(mut self, a: Ask) -> Self {
        self.asks.push(a);
        self
    }
}

/// 菜单条目的交互式提问项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Ask {
    /// 从 [`Game::menu_choices`]`(source)` 中选择。`multi` 为多选（直接回车表示全选，不追加参数），
    /// 否则为单选；每个选中项按需冠以 `flag` 后追加到参数列表。
    Pick { prompt: String, source: String, multi: bool, flag: Option<String> },
    /// 是/否提问，按回答追加对应参数。`only_when_all` 表示仅在上一多选为全选时提问；
    /// `when_any` 表示仅在 [`Game::menu_choices`]`(when_any)` 非空时提问（例如游戏存在音频封包时）。
    YesNo { prompt: String, default: bool, if_yes: Vec<String>, if_no: Vec<String>, only_when_all: bool, when_any: Option<String> },
}

/// 引擎插件 trait。实现应保持无状态，单作状态保存在 [`Game`] 实例中。
pub trait Engine: Send + Sync + 'static {
    /// 简短引擎 ID：用作 CLI 子命令、配置节名与文档锚点（如 `params`、`cs`、`eagls` 等）。
    fn id(&self) -> &'static str;
    /// 引擎显示名。
    fn name(&self) -> &'static str;
    /// 当前界面语言下的单行简介。
    fn description(&self) -> String;
    /// 可执行文件证据（优先检查）：判断该 EXE / DLL 是否属于本引擎。请使用
    /// [`PeImage::has`](crate::pe::PeImage::has) 匹配引擎自身引用的特征串（类名、
    /// 封包命名模式、配置键等），切勿使用具体游戏标题。
    fn pe_evidence(&self, _pe: &PeImage) -> bool {
        false
    }
    /// 目录结构证据（仅当没有任何可执行文件命中任一引擎时检查）：若 `dir` 符合本引擎目录特征
    /// 则返回简短理由。仅允许读取文件名或小文件头，禁止解析封包内容来猜测。
    fn layout_evidence(&self, dir: &Path) -> anyhow::Result<Option<String>>;
    /// 严格属于本层游戏的布局证据（不包含其他游戏目录里的资源）。
    /// 默认未知；命中时本层身份优先于子游戏发现。只读文件名或小文件头。
    fn local_layout_evidence(&self, _dir: &Path) -> anyhow::Result<Option<String>> {
        Ok(None)
    }
    /// 资源子目录名列表（小写，支持 `parent/leaf` 和单层后缀 `*_data`）：
    /// 选中这些目录时向上归一化，其父目录仍须通过独立识别。
    fn subdirs(&self) -> &'static [&'static str] {
        &[]
    }
    /// 若与旧版引擎同时命中，声明本引擎所取代的旧引擎 ID。
    fn supersedes(&self) -> Option<&'static str> {
        None
    }
    /// 打开已通过识别的游戏根目录。
    fn open(&self, root: &Path) -> anyhow::Result<Arc<dyn Game>>;
    /// 带任务上下文的 [`Engine::open`]：耗时环节（读取封包索引、恢复文件名、解析可执行文件）
    /// 通过 `task` 上报阶段与进度并响应取消，结束时输出一行汇总（封包/成员/文件名统计）。
    /// 宿主打开游戏列表时调用本方法；
    /// 默认回退到 [`Engine::open`]，此时宿主显示不确定进度条。
    fn open_task(&self, root: &Path, _task: &Task) -> anyhow::Result<Arc<dyn Game>> {
        self.open(root)
    }
    /// 引擎格式支持表。
    fn support(&self) -> Support;
    /// 引擎专有设置项列表（展示为设置窗口中的卡片）。
    fn settings(&self) -> Vec<SettingField> {
        Vec::new()
    }
    /// 执行命令行（传入引擎 ID 之后的参数，如 `["-g", "D:\\game", "link", "extract"]`）；
    /// 输出、进度与取消均通过 `task` 传递。
    fn run(&self, args: &[String], task: &Task) -> anyhow::Result<()>;
    /// 当前界面语言下引擎命令的完整 `-h` 帮助文本。
    fn help(&self) -> String;
    /// 交互式终端菜单条目列表。
    fn menu(&self) -> Vec<MenuEntry>;
}

/// 已打开的游戏实例（由嵌套封包与所有预览共享）。
pub trait Game: Send + Sync {
    fn engine(&self) -> &'static dyn Engine;
    fn root(&self) -> &Path;
    /// 工作目录（所有输出位置；只读游戏目录内除 `workplace` 外绝不写入）。
    fn work(&self) -> PathBuf {
        crate::workplace::default_for(self.root())
    }
    /// 列出游戏内指定位置的子项（根目录下的磁盘目录使用 `Loc::Path`）。
    fn children(&self, loc: &Loc, settings: &EngineSettings) -> anyhow::Result<Vec<Item>>;
    /// 带任务上下文的 [`Game::children`]：首次列举需构建耗时视图（如多封包合并视图、
    /// 可执行文件内硬编码文件表）时用于上报进度并响应取消。宿主列举目录时调用本方法，
    /// 默认回退到 [`Game::children`]。
    fn children_task(&self, loc: &Loc, settings: &EngineSettings, _task: &Task) -> anyhow::Result<Vec<Item>> {
        self.children(loc, settings)
    }
    /// 判断宿主路径是否为本引擎可挂载的封包文件。
    fn is_archive(&self, path: &Path) -> bool;
    /// 加载指定位置的预览内容；耗时加载应定期检查 `task` 是否取消。
    fn load(&self, loc: &Loc, settings: &EngineSettings, task: &Task) -> anyhow::Result<Content>;
    /// 游戏级工具菜单列表。
    fn tools(&self, settings: &EngineSettings) -> Vec<Tool>;
    /// 针对单个列表项（封包成员、文件等）的右键工具菜单，执行方式同 [`Game::tools`]。
    /// 目标就是这一项（封包里的文件夹、虚拟文件夹只处理它里面的成员，存档只处理这一个）；每个工具只出现一次，
    /// 规矩见 [`crate::browse::check_tools`]。宿主在后台线程里调。
    fn item_tools(&self, _item: &Item, _settings: &EngineSettings) -> Vec<Tool> {
        Vec::new()
    }
    /// 全局搜索用：这一项可以搜的文字（反汇编、文本、数据表的文字形式），一行一个；没有文字形式的给 None。
    /// 十六进制、名字由宿主自己搜。默认：图、声音、影片、程序跳过，其余的预览是文字就用它的行。
    fn search_text(&self, item: &Item, settings: &EngineSettings, task: &Task) -> anyhow::Result<Option<Vec<String>>> {
        use crate::browse::{Body, Media};
        if matches!(item.tag.media, Media::Image | Media::Audio | Media::Video | Media::Binary) {
            return Ok(None);
        }
        Ok(match self.load(&item.loc, settings, task)?.body {
            Body::Text { lines, .. } => Some(lines),
            _ => None,
        })
    }
    /// 首次打开游戏时输出到控制台的概览信息列表 `(标题, 内容)`。
    fn analyze(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// 为菜单 [`Ask::Pick`] 提供可选项 `(参数值, 显示标签)`。`source` 为引擎自定义列表名，
    /// `work` 为本次命令使用的工作目录（`-w` 或 [`Game::work`]）。
    fn menu_choices(&self, _source: &str, _work: &Path) -> anyhow::Result<Vec<(String, String)>> {
        Ok(Vec::new())
    }
    /// 保存编辑后的文本并回编到工作目录，返回单行结果摘要。
    fn rebuild(&self, edit: &Edit, text: &str, settings: &EngineSettings, task: &Task) -> anyhow::Result<String>;
    /// 返回立绘 / CG 查看器数据源（引擎不支持时返回 `None`）。
    fn gallery(&self, _settings: &EngineSettings, _task: &Task) -> anyhow::Result<Option<Arc<dyn Gallery>>> {
        Ok(None)
    }
    /// 打开之后还要在后台接着做的事（如 KiriKiri 没有名字缓存时恢复哈希名）：控制台任务的标题；没有的给 None。
    fn background_title(&self) -> Option<String> {
        None
    }
    /// 做后台的事：宿主打开游戏之后起一个控制台任务调它（只有用户点停止、关窗口才取消）。做的过程中列出的内容会变，
    /// 每变一次 [`Game::revision`] 加一。
    fn background(&self, _task: &Task) -> anyhow::Result<()> {
        Ok(())
    }
    /// 列出的内容的版本：后台的事改了列出的东西（认出了名字）就加一；宿主看到变了就重新列出这个游戏显示着的栏。
    fn revision(&self) -> u64 {
        0
    }
    /// 导出移植数据包（`vnab-port` v2）至 `out`，返回单行摘要；
    /// 单个资源失败记入 `task` 后继续导出其余资源。
    fn export_port(&self, _out: &Path, _options: &crate::port::PortOptions, _settings: &EngineSettings, _task: &Task) -> anyhow::Result<String> {
        anyhow::bail!("{}", crate::trf!("{} 还不支持导出移植数据包", "{} cannot export a port package yet", self.engine().name()))
    }
    /// 单项导出动作列表（默认空）。
    fn export_actions(&self, _item: &Item, _settings: &EngineSettings) -> Vec<ExportAction> {
        Vec::new()
    }
    /// 执行一项单项导出动作到 `dest`；返回一行结果摘要。
    fn export_item(&self, _loc: &Loc, _action_id: &str, _dest: &Path, _settings: &EngineSettings, _task: &Task) -> anyhow::Result<String> {
        anyhow::bail!("{}", crate::trf!("{} 不支持这项导出操作", "{} does not support this export action", self.engine().name()))
    }
    /// 单项导入 / 替换动作列表（默认空）。
    fn import_actions(&self, _item: &Item, _settings: &EngineSettings) -> Vec<ImportAction> {
        Vec::new()
    }
    /// 执行一项单项导入 / 替换动作（不需要路径时 `source` 为 `None`）；返回一行结果摘要。
    fn import_item(&self, _loc: &Loc, _action_id: &str, _source: Option<&Path>, _settings: &EngineSettings, _task: &Task) -> anyhow::Result<String> {
        anyhow::bail!("{}", crate::trf!("{} 不支持这项导入操作", "{} does not support this import action", self.engine().name()))
    }
    /// 直接用内存字节/结构负载回写成员（如 GUI Hex 改字节 `"replace_raw"`、图层面板直存 `"save_layers"`、Live2D 直存 `"save_live2d"`）。
    fn write_item(&self, _loc: &Loc, _action_id: &str, _payload: &[u8], _settings: &EngineSettings, _task: &Task) -> anyhow::Result<String> {
        anyhow::bail!("{}", crate::tr!("此项不支持直接写回", "This item does not support direct write-back"))
    }
}

/// 立绘 / CG 查看器模型：按分组组织差分，每项可渲染为图像帧。
pub trait Gallery: Send + Sync {
    /// 二级索引：分类（各自归属 [`Shelf`] 分页）及其条目。仅加载分组所需元数据（索引表、名称、
    /// 图层定义），此处不解码图片。差分数量需打开大文件（如动态模型）方可知晓的条目返回 `count: None`，
    /// 由查看器在后台补全。
    fn index(&self) -> Vec<GalleryGroup>;
    /// 索引与差分数据的构建指纹，供查看器缓存差分列表、图层名与异常标记：源数据变动
    /// （如封包路径/大小/修改时间或引擎版本变化）时随之改变；返回 `None` 表示不缓存。
    fn stamp(&self) -> Option<String> {
        None
    }
    /// 获取指定条目的全部差分（表情、服装等），返回 `(差分键, 标签)`。
    fn variants(&self, item: &str) -> Vec<(String, String)>;
    /// 渲染单个差分（返回动画帧序列或单帧）。
    fn render(&self, item: &str, variant: &str, task: &Task) -> anyhow::Result<Vec<crate::browse::Frame>>;
    /// 可选背景图列表 `(键, 标签)`。
    fn backgrounds(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    fn background(&self, _key: &str) -> anyhow::Result<Option<crate::browse::Frame>> {
        Ok(None)
    }
    /// 将指定差分批量导出为 PNG 至 `out`；单项失败记录到 `task`。
    fn export(&self, items: &[(String, String)], out: &Path, task: &Task) -> anyhow::Result<usize>;
    /// 带选项导出（裁切透明边距、叠加背景）。默认实现忽略选项，由具体引擎覆盖支持。
    fn export_with(&self, items: &[(String, String)], out: &Path, _options: &GalleryExport, task: &Task) -> anyhow::Result<usize> {
        self.export(items, out, task)
    }
    /// 单个差分的信息面板详情：分组、画布尺寸、帧数与图层列表（自底向上）。
    fn info(&self, _item: &str, _variant: &str) -> Option<GalleryInfo> {
        None
    }
    /// 额外筛选维度（界面展示为筛选标签，如立绘尺寸、立绘文件）：`(键, 标题, [(值, 标签)])`；
    /// 选中条件用于过滤 [`Gallery::variants_with`]。
    fn facets(&self, _item: &str) -> Vec<Facet> {
        Vec::new()
    }
    /// Rebuild dependent choices for the current selection. Independent galleries
    /// retain their existing facets; callers pass saved choices before resolving defaults.
    fn facets_with(&self, item: &str, _selected: &std::collections::BTreeMap<String, String>) -> Vec<Facet> {
        self.facets(item)
    }
    /// 按选定筛选条件（`键 → 值`）过滤 `item` 的差分列表；默认返回全部差分。
    fn variants_with(&self, item: &str, _facets: &std::collections::BTreeMap<String, String>) -> Vec<(String, String)> {
        self.variants(item)
    }
    /// 获取差分中单个图层（[`GalleryInfo::layers`] 下标，最底层为 0）绘制在画布尺寸上的图像，
    /// 供“设为背景”功能使用；引擎无法提供时返回 `Ok(None)`。
    fn layer_image(&self, _item: &str, _variant: &str, _layer: usize) -> anyhow::Result<Option<crate::browse::Frame>> {
        Ok(None)
    }
    /// 以分层图像形式返回单个差分（复用浏览器预览的图层树、可见性切换与单层查看），
    /// 保留游戏默认可见性（立绘定义、`isShowLayer`、互斥组等）；非分层差分（单图/动画/动态模型）返回 `Ok(None)`。
    fn layered(&self, _item: &str, _variant: &str) -> anyhow::Result<Option<crate::browse::Layered>> {
        Ok(None)
    }
    /// 以富媒体载体返回单个差分（分层图 / 交互式 Live2D / 带原生播放与循环指令的序列帧动画 / 流式影片）。
    /// 默认回退至 [`Gallery::layered`]；返回 `Ok(None)` 时查看器改调 [`Gallery::render`]。
    fn media(&self, item: &str, variant: &str, _task: &Task) -> anyhow::Result<Option<GalleryMedia>> {
        Ok(self.layered(item, variant)?.map(GalleryMedia::Layered))
    }
    /// 生成单个差分的单帧缩略图（长边不超过 `max_px`），避免为视频/动画/Live2D 缩略图解码整段序列；
    /// 返回 `Ok(None)` 时查看器回退至 [`Gallery::render`] 的首帧。
    fn thumb(&self, _item: &str, _variant: &str, _max_px: u32) -> anyhow::Result<Option<crate::browse::Frame>> {
        Ok(None)
    }
}

/// 图库单个变体的富媒体预览载体（立绘 / CG 不局限于静态单图）。
pub enum GalleryMedia {
    /// Procedural scene sampled on demand, with bounded texture/frame caches.
    Scene(crate::scene::Scene),
    /// 交互式分层图（对接图层面板）。
    Layered(crate::browse::Layered),
    /// 交互式 Live2D 模型（对接完整 Live2D 骨骼/参数/驱动面板，可选预选动作名）。
    Live2d { live2d: crate::browse::Live2d, motion: Option<String> },
    /// 序列帧动画（`.amv`、`.asd`、`.ymv`、`.anm`、动态 GIF/WebP/APNG 等，含原生播放与循环程序）。
    Animation { frames: Vec<crate::browse::Frame>, anim: crate::browse::Animation },
    /// 流式影片（`.mpg`、`.mp4`、`.webm`、`.wmv` 等，对接 `vnab-media` 播放器与短循环缓存）。
    Video(crate::browse::MovieSource),
}

/// [`Gallery::index`] 中的单个分类。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GalleryGroup {
    /// 分类名（不含分页名；所属分页由 [`GalleryGroup::shelf`] 指定，查看器以标签页展示）。
    pub name: String,
    /// 所属查看器分页：由引擎依据游戏自身数据（立绘配置、CG 鉴赏、事件图等）决定。
    pub shelf: Shelf,
    pub items: Vec<GalleryItem>,
}

/// 分类下的单个条目（一组差分）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct GalleryItem {
    pub key: String,
    pub label: String,
    /// 差分数量；需打开大文件方可知晓时为 `None`（查看器在后台调用 [`Gallery::variants`] 补全）。
    pub count: Option<usize>,
}

impl GalleryItem {
    #[must_use]
    pub fn new(key: impl Into<String>, label: impl Into<String>, count: Option<usize>) -> Self {
        Self { key: key.into(), label: label.into(), count }
    }
}

/// 立绘查看器的三个分页（见 [`GalleryGroup::shelf`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum Shelf {
    /// 角色立绘（含表情/服装差分）。
    Sprite,
    /// 事件 CG（CG 鉴赏与剧情插画）。
    Cg,
    /// 其余图像：背景、头像、UI 部件、特效等。
    #[default]
    Other,
}

impl Shelf {
    pub const ALL: [Shelf; 3] = [Shelf::Sprite, Shelf::Cg, Shelf::Other];

    /// 当前界面语言下的分页标题。
    #[must_use]
    pub fn title(self) -> &'static str {
        match self {
            Shelf::Sprite => crate::tr!("立绘", "Sprites"),
            Shelf::Cg => "CG",
            Shelf::Other => crate::tr!("其他", "Other"),
        }
    }
}

/// 图库筛选维度：`(键, 标题, [(值, 标签)])`。
pub type Facet = (String, String, Vec<(String, String)>);

/// [`Gallery::export_with`] 的导出选项。
#[derive(Debug, Clone, Default)]
pub struct GalleryExport {
    /// 裁切透明边距（同一差分的所有帧共用同一裁剪框）。
    pub trim: bool,
    /// 合成到指定背景图上而非保留透明导出（启用时不做裁边）。
    pub background: Option<crate::browse::Frame>,
}

/// 图库单个差分的信息面板数据。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GalleryInfo {
    pub group: String,
    pub kind: String,
    pub canvas: (u32, u32),
    pub frames: usize,
    /// 图层列表（自底向上）。
    pub layers: Vec<GalleryLayer>,
    /// 无需解码即可判定的无法合成原因（无像素图层、缺失成员等）；
    /// 开启“隐藏无法合成的图片”时查看器会过滤此类差分。
    pub problem: Option<String>,
}

/// 图库单个差分的图层信息。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GalleryLayer {
    /// 完整名称（成员名或图层名）。
    pub name: String,
    pub offset: (i32, i32),
    pub size: (u32, u32),
    /// 给人看的标签（空 = 用 `name`）：`name` 是引擎里的真名（如 `.dpak` 的资源键，一串十六进制），标签写它是谁的哪一层
    /// （KiriKiri：引用它的 `.dref`，`cg001_01 · 差分（dpak 资源 0fb511b9…）`）。
    pub label: String,
    /// 标签的依据（悬停、属性区显示的长说明）；空 = 没有。
    pub note: String,
    /// 该图层所属的封包或目录。
    pub source: String,
}

/// 引擎注册表项（见 [`register_engine!`]）。
#[derive(Clone, Copy)]
pub struct Plugin(pub &'static dyn Engine);

impl std::fmt::Debug for Plugin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0.id())
    }
}

inventory::collect!(Plugin);

/// 注册引擎插件：`register_engine!(MyEngine);`（`MyEngine` 为单元结构体值）。
/// 自动导出 DLL 入口点（[`crate::plugin`]），在 crate 单元测试中直接注册到 [`engines`]。
#[macro_export]
macro_rules! register_engine {
    ($e:expr) => {
        $crate::inventory::submit! { $crate::engine::Plugin(&$e) }

        /// 插件 DLL 入口点。
        ///
        /// # Safety
        /// `host` 必须为空指针或宿主函数表指针，且在整个进程生命周期内保持有效。
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn vnab_plugin(host: *const $crate::plugin::abi::Api, peer: u64) -> *const $crate::plugin::abi::Api {
            // SAFETY: passed on.
            unsafe { $crate::plugin::guest::entry(&$e, env!("CARGO_PKG_VERSION"), host, peer) }
        }

        /// 供本 crate 单元测试直接注册的入口项。
        #[cfg(test)]
        pub(crate) const PLUGIN: $crate::plugin::abi::Entry = vnab_plugin;
    };
}

/// 所有可用引擎（已加载插件与静态链接引擎），按 ID 排序。
#[must_use]
pub fn engines() -> Vec<&'static dyn Engine> {
    let mut v: Vec<&'static dyn Engine> = inventory::iter::<Plugin>.into_iter().map(|p| p.0).collect();
    v.extend(crate::plugin::engines());
    v.sort_by_key(|e| e.id());
    v
}

/// 按 ID 查找引擎。
#[must_use]
pub fn by_id(id: &str) -> Option<&'static dyn Engine> {
    engines().into_iter().find(|e| e.id().eq_ignore_ascii_case(id))
}

/// 生成该引擎的格式支持表段落。
#[must_use]
pub fn support_section(e: &dyn Engine) -> String {
    let cell = |v: &[&str]| if v.is_empty() { "—".to_owned() } else { v.iter().map(|f| format!("`{f}`")).collect::<Vec<_>>().join("、") };
    let sup = e.support();
    let mut s = format!("\n## {}\n\n详细说明见 [engines/{}.md](engines/{}.md)。\n\n", e.name(), e.id(), e.id());
    s.push_str("| 类型 | 格式 |\n| --- | --- |\n");
    for (k, v) in [("封包", &sup.archive), ("音频", &sup.audio), ("图片", &sup.image), ("脚本", &sup.script), ("视频", &sup.video)] {
        s.push_str(&format!("| {k} | {} |\n", cell(v)));
    }
    s
}

/// 目录识别结果。
#[derive(Clone)]
pub struct Identified {
    pub engine: &'static dyn Engine,
    pub root: PathBuf,
    pub evidence: Vec<String>,
}

impl std::fmt::Debug for Identified {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identified").field("engine", &self.engine.id()).field("root", &self.root).field("evidence", &self.evidence).finish()
    }
}

impl Identified {
    /// 控制台展示格式：“识别 · 认出 <引擎名> · 游戏目录名”，证据折叠在其下。
    #[must_use]
    pub fn record(&self) -> crate::log::Record {
        use crate::log::{Cat, Group, Line};
        let name = self.root.file_name().map_or_else(|| self.root.display().to_string(), |n| n.to_string_lossy().into_owned());
        let head = Line::ok(Cat::Identify, crate::trf!("认出 {}", "Identified {}", self.engine.name())).value(name).full(self.root.display().to_string());
        Group::new(head).list(&self.evidence).into()
    }

    /// `dir` 包含多个游戏（[`Folder::Games`]）时的展示格式：“识别 · 这里有 5 个游戏，各自分开 · 目录名”，每作一行。
    #[must_use]
    pub fn games(dir: &Path, games: &[Identified]) -> crate::log::Record {
        use crate::log::{Cat, Group, Line, items};
        let name = dir.file_name().map_or_else(|| dir.display().to_string(), |n| n.to_string_lossy().into_owned());
        let text = crate::trf!("这里有 {}，各自分开识别", "{} here, each identified on its own", items(games.len(), "个游戏", "games"));
        let head = Line::ok(Cat::Identify, text).value(name).full(dir.display().to_string());
        let lines: Vec<String> = games
            .iter()
            .map(|g| {
                let n = g.root.file_name().map_or_else(|| g.root.display().to_string(), |n| n.to_string_lossy().into_owned());
                format!("{n} · {} · {}", g.engine.name(), g.evidence.join(crate::tr!("；", "; ")))
            })
            .collect();
        Group::new(head).list(&lines).into()
    }

    /// `dir` 未识别出任何引擎时的控制台记录。
    #[must_use]
    pub fn none(dir: &Path) -> crate::log::Record {
        use crate::log::{Cat, Line};
        Line::warn(Cat::Identify, crate::tr!("没认出引擎", "No engine identified")).value(dir.display().to_string()).into()
    }
}

/// 收集用于提取特征证据的可执行文件：根目录及 `plugin/`、`plugins/` 下的 `*.exe` / `*.dll`。
/// 根目录无法读取时报错；`plugin/` 与 `plugins/` 不存在则跳过，其余 IO 错误照常上报。
fn executables(root: &Path) -> anyhow::Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    for (n, dir) in [root.to_path_buf(), root.join("plugin"), root.join("plugins")].into_iter().enumerate() {
        let cannot = || crate::trf!("无法读取目录 {}", "cannot read the folder {}", dir.display());
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) if n > 0 && e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(anyhow::Error::from(e).context(cannot())),
        };
        for e in rd {
            let p = e.with_context(cannot)?.path();
            let exe = p.extension().is_some_and(|x| x.eq_ignore_ascii_case("exe") || x.eq_ignore_ascii_case("dll"));
            if exe && std::fs::metadata(&p).with_context(|| p.display().to_string())?.is_file() {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 若选中目录匹配插件声明的资源子目录（[`Engine::subdirs`]），则归一化为其父目录，否则原样返回。
/// 仅插件声明的名称生效，[`identify`] 仍需在父目录中找到有效证据。
#[must_use]
pub fn normalize_root(dir: &Path) -> PathBuf {
    normalize_with(&engines(), dir)
}

fn normalize_with(all: &[&'static dyn Engine], dir: &Path) -> PathBuf {
    let name_is = |p: &Path, s: &str| p.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(s));
    let leaf_matches = |p: &Path, s: &str| {
        s.strip_prefix('*').filter(|suffix| !suffix.is_empty()).map_or_else(
            || name_is(p, s),
            |suffix| {
                p.file_name().is_some_and(|n| {
                    let n = n.to_string_lossy();
                    n.len() > suffix.len() && n.to_ascii_lowercase().ends_with(&suffix.to_ascii_lowercase())
                })
            },
        )
    };
    let declared: Vec<&'static str> = all.iter().flat_map(|e| e.subdirs().iter().copied()).collect();
    for sub in &declared {
        if let Some((parent, leaf)) = sub.split_once('/')
            && name_is(dir, leaf)
            && let Some(p) = dir.parent().filter(|p| name_is(p, parent))
            && let Some(grand) = p.parent()
        {
            return grand.to_path_buf();
        }
    }
    if declared.iter().filter(|s| !s.contains('/')).any(|s| leaf_matches(dir, s))
        && let Some(parent) = dir.parent()
    {
        return parent.to_path_buf();
    }
    dir.to_path_buf()
}

/// 选中目录的识别分类结果（见 [`identify_folder`]）。
#[derive(Debug, Clone)]
pub enum Folder {
    /// 单个游戏根目录。
    Game(Identified),
    /// 多作合集目录：目录自身可执行文件无引擎证据，但其子目录各自凭可执行文件识别为独立游戏。
    /// 各子目录视作独立游戏，合集目录本身按普通磁盘目录列出而不合并。仅当目录结构证据原本会命中时
    /// （例如某引擎会向下探查一层封包）才执行该检查。
    Games(Vec<Identified>),
    /// 未识别出任何支持的游戏。
    Unknown,
}

/// 识别选中的游戏目录（或其内部文件）；多作合集目录（[`Folder::Games`]）同样返回 `Ok(None)`。
/// 详见 [`identify_folder`]。
pub fn identify(path: &Path, task: &crate::Task) -> anyhow::Result<Option<Identified>> {
    Ok(match identify_folder(path, task)? {
        Folder::Game(g) => Some(g),
        Folder::Games(_) | Folder::Unknown => None,
    })
}

/// 识别选中的目录（或其内部文件）。
///
/// 先检查目录自身；若无证据且属于某插件声明的资源子目录，则检查其父目录（[`normalize_root`]，
/// 父目录亦须具独立证据）。单目录判定流程（沿袭 vnlens）：优先可执行文件证据；仅当无可执行文件命中时
/// 才回退目录结构证据；本层布局拥有独立证据时保留本层身份，否则检查子游戏（返回 [`Folder::Games`]）；
/// 按 `supersedes` 剔除被取代的旧引擎，若仍存在多重命中则报冲突错误。不从封包内容猜测，不启用兜底引擎。
/// 路径不可读、可执行文件无法扫描，或在无命中情况下遇到损坏/截断的可执行文件，均返回错误。
pub fn identify_folder(path: &Path, task: &crate::Task) -> anyhow::Result<Folder> {
    identify_with(&engines(), path, task)
}

fn identify_with(all: &[&'static dyn Engine], path: &Path, task: &crate::Task) -> anyhow::Result<Folder> {
    task.check()?;
    let meta = std::fs::metadata(path).with_context(|| crate::trf!("无法读取 {}", "cannot read {}", path.display()))?;
    let dir = if meta.is_dir() { path } else { path.parent().unwrap_or(path) };
    let found = identify_in(all, dir, task)?;
    if !matches!(found, Folder::Unknown) {
        return Ok(found);
    }
    let parent = normalize_with(all, dir);
    if parent != dir {
        return identify_in(all, &parent, task);
    }
    Ok(Folder::Unknown)
}

/// 判断 `dir` 是否仅凭自身可执行文件（目录及 `plugin/`、`plugins/` 下的 `*.exe` / `*.dll`，
/// 同 [`identify`]）即可认定为 `engine` 的游戏根目录。供向下探查一层子目录的引擎区分独立子游戏；
/// 若未命中且存在无法完整扫描的可执行文件则返回错误。
pub fn own_game(dir: &Path, engine: &dyn Engine) -> anyhow::Result<bool> {
    let (hits, doubts) = exe_hits(&[engine], dir, &crate::Task::silent())?;
    if hits.is_empty() && !doubts.is_empty() {
        anyhow::bail!("{}", undecided(&doubts));
    }
    Ok(!hits.is_empty())
}

fn undecided(doubts: &[String]) -> String {
    crate::trf!(
        "没有程序匹配引擎，且以下程序未能完整检测，无法判断：{}",
        "no executable matched an engine, and these could not be searched whole: {}",
        doubts.join(crate::tr!("；", "; "))
    )
}

/// 凭 `root` 下可执行文件命中的 `(引擎, 命中理由)` 列表，以及无法完整扫描的可执行文件列表。
type Hits<'a> = (Vec<(&'a dyn Engine, String)>, Vec<String>);

fn exe_hits<'a>(all: &[&'a dyn Engine], root: &Path, task: &crate::Task) -> anyhow::Result<Hits<'a>> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let exes = executables(root)?;
    if exes.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    if exes.len() == 1 {
        let exe = &exes[0];
        task.check()?;
        let mut hits: Vec<(&'a dyn Engine, String)> = Vec::new();
        let mut doubts: Vec<String> = Vec::new();
        let pe = match PeImage::open(exe) {
            Ok(Some(pe)) => pe,
            Ok(None) => return Ok((hits, doubts)),
            Err(e) if e.chain().any(|c| c.is::<std::io::Error>()) => return Err(e),
            Err(e) => {
                doubts.push(format!("{e:#}"));
                return Ok((hits, doubts));
            }
        };
        // 跳过放在游戏目录中的 vnab 自身。
        if pe.has(crate::plugin::mark()) {
            return Ok((hits, doubts));
        }
        if pe.truncated {
            doubts.push(crate::trf!("{} 不完整（节的数据超出了文件末尾）", "{} is cut short (section data past the end of the file)", exe.display()));
        }
        let file = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        for e in all {
            if hits.iter().any(|(h, _)| h.id() == e.id()) {
                continue;
            }
            let found = e.pe_evidence(&pe);
            if let Some(f) = pe.fault() {
                anyhow::bail!("{}", crate::trf!("{} 无法检测：{f}", "cannot search {}: {f}", exe.display()));
            }
            if found {
                hits.push((*e, crate::trf!("{file} 里有引擎特征", "engine markers in {file}")));
            }
        }
        return Ok((hits, doubts));
    }

    struct ExeResult<'a> {
        hits: Vec<(&'a dyn Engine, String)>,
        doubt: Option<String>,
    }

    // 记录每个引擎最早命中的可执行文件下标，后续文件可跳过重复扫描，
    // 同时在并行工作线程间保持确定性的首次命中顺序。
    let earliest_hit: Vec<AtomicUsize> = (0..all.len()).map(|_| AtomicUsize::new(usize::MAX)).collect();
    let abort = AtomicBool::new(false);

    let per_exe: Vec<anyhow::Result<ExeResult<'a>>> = exes
        .par_iter()
        .enumerate()
        .map(|(idx, exe)| {
            if abort.load(Ordering::Relaxed) {
                return Ok(ExeResult { hits: Vec::new(), doubt: None });
            }
            if let Err(c) = task.check() {
                abort.store(true, Ordering::Relaxed);
                return Err(c.into());
            }
            let pe = match PeImage::open(exe) {
                Ok(Some(pe)) => pe,
                Ok(None) => return Ok(ExeResult { hits: Vec::new(), doubt: None }),
                Err(e) if e.chain().any(|c| c.is::<std::io::Error>()) => {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
                Err(e) => return Ok(ExeResult { hits: Vec::new(), doubt: Some(format!("{e:#}")) }),
            };
            // 跳过放在游戏目录中的 vnab 自身。
            if pe.has(crate::plugin::mark()) {
                return Ok(ExeResult { hits: Vec::new(), doubt: None });
            }
            let doubt = pe
                .truncated
                .then(|| crate::trf!("{} 不完整（节的数据超出了文件末尾）", "{} is cut short (section data past the end of the file)", exe.display()));
            let mut local_hits = Vec::new();
            let file = exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            for (ei, e) in all.iter().enumerate() {
                if abort.load(Ordering::Relaxed) {
                    break;
                }
                if let Err(c) = task.check() {
                    abort.store(true, Ordering::Relaxed);
                    return Err(c.into());
                }
                if earliest_hit[ei].load(Ordering::Relaxed) < idx {
                    continue;
                }
                let found = e.pe_evidence(&pe);
                if let Some(f) = pe.fault() {
                    abort.store(true, Ordering::Relaxed);
                    anyhow::bail!("{}", crate::trf!("{} 无法检测：{f}", "cannot search {}: {f}", exe.display()));
                }
                if found {
                    earliest_hit[ei].fetch_min(idx, Ordering::Relaxed);
                    local_hits.push((*e, crate::trf!("{file} 里有引擎特征", "engine markers in {file}")));
                }
            }
            Ok(ExeResult { hits: local_hits, doubt })
        })
        .collect();

    task.check()?;
    let mut hits: Vec<(&'a dyn Engine, String)> = Vec::new();
    let mut doubts: Vec<String> = Vec::new();
    for res in per_exe {
        let r = res?;
        if let Some(d) = r.doubt {
            doubts.push(d);
        }
        for (e, reason) in r.hits {
            if !hits.iter().any(|(h, _)| h.id() == e.id()) {
                hits.push((e, reason));
            }
        }
    }
    Ok((hits, doubts))
}

/// 从命中列表中决出唯一引擎：按 `supersedes` 移除被取代引擎，仍余多个则报冲突错误。
fn decide(root: &Path, mut hits: Vec<(&'static dyn Engine, String)>) -> anyhow::Result<Option<Identified>> {
    let replaced: Vec<&str> = hits.iter().filter_map(|(e, _)| e.supersedes()).collect();
    hits.retain(|(e, _)| !replaced.contains(&e.id()));
    match hits.as_slice() {
        [] => Ok(None),
        [(engine, reason)] => Ok(Some(Identified { engine: *engine, root: root.to_path_buf(), evidence: vec![reason.clone()] })),
        _ => {
            let names: Vec<&str> = hits.iter().map(|(e, _)| e.name()).collect();
            anyhow::bail!("{}", crate::trf!("{} 的引擎证据互相冲突：{}", "conflicting engine evidence in {}: {}", root.display(), names.join(", ")))
        }
    }
}

/// 找出 `root` 下凭自身可执行文件识别为独立游戏的子目录（跳过以 `.` 开头的隐藏目录）。
fn games_below(all: &[&'static dyn Engine], root: &Path, task: &crate::Task) -> anyhow::Result<Vec<Identified>> {
    use rayon::prelude::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    let cannot = || crate::trf!("无法读取目录 {}", "cannot read the folder {}", root.display());
    let mut subs = Vec::new();
    for e in std::fs::read_dir(root).with_context(cannot)? {
        let e = e.with_context(cannot)?;
        let p = e.path();
        if !e.file_name().to_string_lossy().starts_with('.') && e.file_type().with_context(|| p.display().to_string())?.is_dir() {
            subs.push(p);
        }
    }
    subs.sort();
    if subs.is_empty() {
        return Ok(Vec::new());
    }
    if subs.len() == 1 {
        let sub = &subs[0];
        task.check()?;
        let (hits, doubts) = exe_hits(all, sub, task)?;
        if hits.is_empty() && !doubts.is_empty() {
            anyhow::bail!("{}", undecided(&doubts));
        }
        return Ok(decide(sub, hits)?.into_iter().collect());
    }

    let abort = AtomicBool::new(false);
    let per_sub: Vec<anyhow::Result<Option<Identified>>> = subs
        .par_iter()
        .map(|sub| {
            if abort.load(Ordering::Relaxed) {
                return Ok(None);
            }
            if let Err(c) = task.check() {
                abort.store(true, Ordering::Relaxed);
                return Err(c.into());
            }
            let (hits, doubts) = match exe_hits(all, sub, task) {
                Ok(v) => v,
                Err(e) => {
                    abort.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            };
            if hits.is_empty() && !doubts.is_empty() {
                abort.store(true, Ordering::Relaxed);
                anyhow::bail!("{}", undecided(&doubts));
            }
            match decide(sub, hits) {
                Ok(v) => Ok(v),
                Err(e) => {
                    abort.store(true, Ordering::Relaxed);
                    Err(e)
                }
            }
        })
        .collect();

    task.check()?;
    let mut out = Vec::with_capacity(per_sub.len());
    for res in per_sub {
        if let Some(id) = res? {
            out.push(id);
        }
    }
    Ok(out)
}

fn identify_in(all: &[&'static dyn Engine], root: &Path, task: &crate::Task) -> anyhow::Result<Folder> {
    // 存在无法完整扫描的可执行文件：仅在无任何引擎命中时作为错误上报。
    let (mut hits, doubts) = exe_hits(all, root, task)?;
    if hits.is_empty() && !doubts.is_empty() {
        anyhow::bail!("{}", undecided(&doubts));
    }
    if hits.is_empty() {
        for engine in all {
            task.check()?;
            if let Some(reason) = engine.local_layout_evidence(root)? {
                hits.push((*engine, reason));
            }
        }
        if !hits.is_empty() {
            return Ok(decide(root, hits)?.map_or(Folder::Unknown, Folder::Game));
        }
        for engine in all {
            task.check()?;
            if let Some(reason) = engine.layout_evidence(root)? {
                hits.push((*engine, reason));
            }
        }
        if !hits.is_empty() {
            let games = games_below(all, root, task)?;
            if !games.is_empty() {
                return Ok(Folder::Games(games));
            }
        }
    }
    Ok(decide(root, hits)?.map_or(Folder::Unknown, Folder::Game))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用模拟引擎：可执行文件含 `FAKE-ENGINE`，目录证据为当前层或下一层的 `.fak` 文件
    /// （模拟同时挂载子目录封包的引擎）。
    struct Fake;

    impl Engine for Fake {
        fn id(&self) -> &'static str {
            "fake"
        }
        fn name(&self) -> &'static str {
            "Fake"
        }
        fn description(&self) -> String {
            String::new()
        }
        fn pe_evidence(&self, pe: &PeImage) -> bool {
            pe.has(b"FAKE-ENGINE")
        }
        fn layout_evidence(&self, dir: &Path) -> anyhow::Result<Option<String>> {
            let fak = |d: &Path| std::fs::read_dir(d).into_iter().flatten().flatten().any(|e| e.path().extension().is_some_and(|x| x == "fak"));
            let below = std::fs::read_dir(dir)?.flatten().any(|e| e.path().is_dir() && fak(&e.path()));
            Ok((fak(dir) || below).then(|| "fak".to_owned()))
        }
        fn local_layout_evidence(&self, dir: &Path) -> anyhow::Result<Option<String>> {
            Ok(std::fs::read_dir(dir)?.flatten().any(|e| e.path().extension().is_some_and(|x| x == "fak")).then(|| "local fak".to_owned()))
        }
        fn open(&self, _root: &Path) -> anyhow::Result<Arc<dyn Game>> {
            anyhow::bail!("not for opening")
        }
        fn support(&self) -> Support {
            Support::default()
        }
        fn run(&self, _args: &[String], _task: &Task) -> anyhow::Result<()> {
            Ok(())
        }
        fn help(&self) -> String {
            String::new()
        }
        fn menu(&self) -> Vec<MenuEntry> {
            Vec::new()
        }
    }

    static FAKE: Fake = Fake;

    /// 构造 `PeImage::parse` 可接受的最小 PE 映像：仅含一个存放 `marker` 的节。
    pub(crate) fn pe_with(marker: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 0x80];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        // 节表位于 0x58（COFF 0x44 + 20，无 Optional Header）：写入 RawSize 与 PointerToRawData。
        b[0x58..0x5E].copy_from_slice(b".data\0");
        b[0x68..0x6C].copy_from_slice(&u32::try_from(marker.len()).unwrap().to_le_bytes());
        b[0x6C..0x70].copy_from_slice(&0x80u32.to_le_bytes());
        b.extend_from_slice(marker);
        b
    }

    struct Temp(PathBuf);

    impl Temp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("vnab-identify-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
        fn put(&self, rel: &str, bytes: &[u8]) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 包含多个游戏（各自带引擎 exe 与封包）的合集目录不是单个游戏：虽下一层目录布局会命中，
    /// 但各子目录各自为独立游戏，应分别识别且互不合并。
    #[test]
    fn a_folder_of_games_is_not_merged_into_one() {
        let t = Temp::new("series");
        for g in ["01#A", "02#B"] {
            t.put(&format!("{g}/game.exe"), &pe_with(b"FAKE-ENGINE"));
            t.put(&format!("{g}/data.fak"), b"x");
        }
        t.put("notes/readme.txt", b"x");
        t.put("launcher.exe", &pe_with(b"UNRELATED-LAUNCHER"));
        let all: Vec<&'static dyn Engine> = vec![&FAKE];
        let task = Task::silent();
        let Folder::Games(games) = identify_with(&all, &t.0, &task).unwrap() else { panic!("a folder of games") };
        let roots: Vec<PathBuf> = games.iter().map(|g| g.root.clone()).collect();
        assert_eq!(roots, [t.0.join("01#A"), t.0.join("02#B")]);
        assert!(games.iter().all(|g| g.engine.id() == "fake" && g.evidence[0].contains("game.exe")));
        // 分别识别各独立子游戏。
        let Folder::Game(a) = identify_with(&all, &t.0.join("01#A"), &task).unwrap() else { panic!("a game") };
        assert_eq!(a.root, t.0.join("01#A"));
        // 引擎自检：含对应 exe 的子目录属于另一款游戏。
        assert!(own_game(&t.0.join("02#B"), &FAKE).unwrap());
        assert!(!own_game(&t.0.join("notes"), &FAKE).unwrap());
    }

    /// 无子目录为独立游戏时（如封包在 `arc/` 子目录且无 exe）目录布局证据仍生效；
    /// 自带 exe 的游戏根目录即便下含另一子游戏，自身仍保持为单作。
    #[test]
    fn layout_and_exe_roots_still_identify() {
        let t = Temp::new("layout");
        t.put("arc/data.fak", b"x");
        let all: Vec<&'static dyn Engine> = vec![&FAKE];
        let task = Task::silent();
        assert!(matches!(identify_with(&all, &t.0, &task).unwrap(), Folder::Game(g) if g.root == t.0 && g.evidence == ["fak"]));
        t.put("main.exe", &pe_with(b"FAKE-ENGINE"));
        t.put("bonus/bonus.exe", &pe_with(b"FAKE-ENGINE"));
        assert!(matches!(identify_with(&all, &t.0, &task).unwrap(), Folder::Game(g) if g.root == t.0));
        let empty = Temp::new("empty");
        assert!(matches!(identify_with(&all, &empty.0, &task).unwrap(), Folder::Unknown));
    }

    #[test]
    fn local_layout_keeps_its_game_even_with_independent_children() {
        let t = Temp::new("local-with-children");
        t.put("data.fak", b"x");
        for child in ["CE", "Futuro"] {
            t.put(&format!("{child}/game.exe"), &pe_with(b"FAKE-ENGINE"));
            t.put(&format!("{child}/data.fak"), b"x");
        }
        let all: Vec<&'static dyn Engine> = vec![&FAKE];
        let task = Task::silent();
        assert!(matches!(identify_with(&all, &t.0, &task).unwrap(), Folder::Game(g) if g.root == t.0));
        for child in ["CE", "Futuro"] {
            let selected = t.0.join(child);
            assert!(matches!(identify_with(&all, &selected, &task).unwrap(), Folder::Game(g) if g.root == selected));
        }
    }

    struct LayoutEngine {
        id: &'static str,
        local: bool,
        replaces: Option<&'static str>,
    }
    impl Engine for LayoutEngine {
        fn id(&self) -> &'static str {
            self.id
        }
        fn name(&self) -> &'static str {
            self.id
        }
        fn description(&self) -> String {
            String::new()
        }
        fn layout_evidence(&self, dir: &Path) -> anyhow::Result<Option<String>> {
            FAKE.layout_evidence(dir)
        }
        fn local_layout_evidence(&self, dir: &Path) -> anyhow::Result<Option<String>> {
            if self.local { FAKE.local_layout_evidence(dir) } else { Ok(None) }
        }
        fn supersedes(&self) -> Option<&'static str> {
            self.replaces
        }
        fn open(&self, root: &Path) -> anyhow::Result<Arc<dyn Game>> {
            FAKE.open(root)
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
        fn menu(&self) -> Vec<MenuEntry> {
            vec![]
        }
    }

    #[test]
    fn local_evidence_excludes_descendant_hits_and_preserves_specializations() {
        static DESCENDANT: LayoutEngine = LayoutEngine { id: "descendant", local: false, replaces: None };
        static GENERIC: LayoutEngine = LayoutEngine { id: "generic", local: true, replaces: None };
        static SPECIAL: LayoutEngine = LayoutEngine { id: "specialized", local: true, replaces: Some("generic") };
        let t = Temp::new("mixed-local");
        t.put("data.fak", b"x");
        t.put("CE/child.fak", b"x");
        let task = Task::silent();
        assert!(matches!(identify_with(&[&FAKE, &DESCENDANT], &t.0, &task).unwrap(), Folder::Game(g) if g.engine.id() == "fake"));
        assert!(matches!(identify_with(&[&GENERIC, &SPECIAL, &DESCENDANT], &t.0, &task).unwrap(), Folder::Game(g) if g.engine.id() == "specialized"));
        assert!(identify_with(&[&FAKE, &GENERIC], &t.0, &task).is_err(), "two genuine local engines must still conflict");
    }

    #[test]
    fn normalize_two_level_subdir_steps_up_two_levels() {
        struct Nested;
        impl Engine for Nested {
            fn id(&self) -> &'static str {
                "nested"
            }
            fn name(&self) -> &'static str {
                "Nested"
            }
            fn description(&self) -> String {
                String::new()
            }
            fn layout_evidence(&self, _: &Path) -> anyhow::Result<Option<String>> {
                Ok(None)
            }
            fn subdirs(&self) -> &'static [&'static str] {
                &["data/cg", "movie", "*_data"]
            }
            fn open(&self, _: &Path) -> anyhow::Result<Arc<dyn Game>> {
                anyhow::bail!("unused")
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
            fn menu(&self) -> Vec<MenuEntry> {
                Vec::new()
            }
        }
        let all: Vec<&'static dyn Engine> = vec![&Nested];
        let root = Path::new("game_root");
        assert_eq!(normalize_with(&all, &root.join("data").join("cg")), root);
        assert_eq!(normalize_with(&all, &root.join("DATA").join("CG")), root);
        assert_eq!(normalize_with(&all, &root.join("movie")), root);
        assert_eq!(normalize_with(&all, &root.join("Example_DATA")), root);
        assert_eq!(normalize_with(&all, &root.join("_data")), root.join("_data"));
        assert_eq!(normalize_with(&all, &root.join("Example_data").join("Nested")), root.join("Example_data").join("Nested"));
        assert_eq!(normalize_with(&all, &root.join("other").join("cg")), root.join("other").join("cg"));
    }

    #[test]
    fn exe_hits_parallel_deterministic_and_cancellable() {
        let t = Temp::new("par-hits");
        t.put("a_first.exe", &pe_with(b"FAKE-ENGINE"));
        t.put("b_second.exe", &pe_with(b"FAKE-ENGINE"));
        t.put("c_other.dll", &pe_with(b"OTHER"));
        t.put("d_empty.dll", b"");
        let all: Vec<&'static dyn Engine> = vec![&FAKE];
        let (hits, doubts) = exe_hits(&all, &t.0, &Task::silent()).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0.id(), "fake");
        assert!(hits[0].1.contains("a_first.exe"), "deterministic first exe: {}", hits[0].1);
        assert!(doubts.is_empty());

        let cancelled = Task::silent();
        cancelled.cancel();
        assert!(exe_hits(&all, &t.0, &cancelled).is_err());
    }

    #[test]
    fn games_below_parallel_sorted_and_cancellable() {
        let t = Temp::new("par-below");
        for g in ["03#C", "01#A", "02#B", "04#D"] {
            t.put(&format!("{g}/game.exe"), &pe_with(b"FAKE-ENGINE"));
        }
        t.put("00#not_a_game/readme.txt", b"hi");
        t.put(".hidden/game.exe", &pe_with(b"FAKE-ENGINE"));

        let all: Vec<&'static dyn Engine> = vec![&FAKE];
        let games = games_below(&all, &t.0, &Task::silent()).unwrap();
        let roots: Vec<PathBuf> = games.iter().map(|g| g.root.clone()).collect();
        assert_eq!(roots, [t.0.join("01#A"), t.0.join("02#B"), t.0.join("03#C"), t.0.join("04#D")]);

        let cancelled = Task::silent();
        cancelled.cancel();
        assert!(games_below(&all, &t.0, &cancelled).is_err());
    }
}
