//! 所有引擎插件与前端共享的引擎无关浏览模型。
//!
//! 前端在 [`Loc`] 下列出 [`Item`]，向所属 [`crate::engine::Game`] 请求 [`load`](crate::engine::Game::load)
//! 加载为 [`Content`]，并渲染其 [`Body`]。本模块不感知任何具体引擎。

pub mod mesh;
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// 游戏内由引擎定义的位置（封包、封包内目录、条目、虚拟分组等）。
pub trait EngineLoc: Send + Sync + 'static {
    /// 唯一键（文件未变化时保持稳定）。
    fn key(&self) -> String;
    /// 缓存键：底层文件变化时随之更新。
    fn cache_key(&self) -> String {
        self.key()
    }
    /// 显示名（路径风格，如 `bgm.arc\op.ogg`）。
    fn name(&self) -> String;
    /// 路径最后一段名称。
    fn file_name(&self) -> String;
    /// 原始字节对应的文件名（当条目以别称展示、与原始文件名不同时覆盖）。
    fn raw_name(&self) -> String {
        self.file_name()
    }
    /// 是否为可展开列举的容器（类目录），而非可预览文件。
    fn is_container(&self) -> bool;
    /// 该位置所属的游戏根目录。
    fn game_root(&self) -> Option<PathBuf>;
    /// 读取文件位置的原始（已解密/解码）字节。
    fn read(&self) -> anyhow::Result<Vec<u8>>;
    fn as_any(&self) -> &dyn Any;
}

/// 浏览位置：宿主磁盘路径或引擎自定义位置。
#[derive(Clone)]
pub enum Loc {
    Path(PathBuf),
    Engine(Arc<dyn EngineLoc>),
}

impl std::fmt::Debug for Loc {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key())
    }
}

impl Loc {
    #[must_use]
    pub fn key(&self) -> String {
        match self {
            Loc::Path(p) => p.display().to_string(),
            Loc::Engine(l) => l.key(),
        }
    }

    #[must_use]
    pub fn cache_key(&self) -> String {
        match self {
            Loc::Path(p) => {
                let t = std::fs::metadata(p).and_then(|m| m.modified()).ok();
                let t = t.and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
                format!("{}@{t}", p.display())
            }
            Loc::Engine(l) => l.cache_key(),
        }
    }

    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Loc::Path(p) => p.display().to_string(),
            Loc::Engine(l) => l.name(),
        }
    }

    #[must_use]
    pub fn file_name(&self) -> String {
        match self {
            Loc::Path(p) => p.file_name().map_or_else(|| p.display().to_string(), |n| n.to_string_lossy().into_owned()),
            Loc::Engine(l) => l.file_name(),
        }
    }

    /// 导出原始（未转换）副本时使用的文件名。
    #[must_use]
    pub fn raw_name(&self) -> String {
        match self {
            Loc::Path(_) => self.file_name(),
            Loc::Engine(l) => l.raw_name(),
        }
    }

    pub fn read(&self) -> anyhow::Result<Vec<u8>> {
        match self {
            Loc::Path(p) => crate::fsx::read(p),
            Loc::Engine(l) => l.read(),
        }
    }

    /// 将引擎位置向下转型为插件的具体类型。
    #[must_use]
    pub fn engine<T: 'static>(&self) -> Option<&T> {
        match self {
            Loc::Engine(l) => l.as_any().downcast_ref(),
            Loc::Path(_) => None,
        }
    }

    /// 是否为可列出子项的引擎位置（即使外观展示为普通文件）。
    #[must_use]
    pub fn engine_is_container(&self) -> bool {
        matches!(self, Loc::Engine(l) if l.is_container())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ItemKind {
    Dir,
    Archive,
    /// 工具构造的虚拟分组目录（原封包内并无该目录）。
    Group,
    File,
}

/// 浏览器列表中的一行条目。
#[derive(Debug, Clone)]
pub struct Item {
    pub name: String,
    pub kind: ItemKind,
    pub size: u64,
    /// 已知的子项数量（目录 / 封包）。
    pub count: Option<usize>,
    /// 用于排序的修改时间戳（越大越新，未知为 0）。
    pub time: i64,
    pub loc: Loc,
    /// 引擎知道的这一项的情况：内容种类、游戏引不引用、从哪来（exe 硬编码）。
    pub tag: Tag,
}

/// 文件的内容种类（引擎在列表时给出）：菜单按它给“导出为 PNG / WAV / UTF-8 文本”，不用先读出来、和预览的状态无关。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Media {
    /// 引擎没说：菜单不给转换项。
    #[default]
    Unknown,
    Image,
    Audio,
    Video,
    /// 本来就是文字（txt、ini、ks、csv、xml……），转换就是 UTF-8 文本。
    Text,
    /// 二进制脚本：文字形式是反汇编 / 反编译（引擎的工具给）。
    Script,
    /// 二进制数据表：文字形式由引擎的工具给。
    Data,
    /// 没有转换（程序、DLL、不认识的二进制）。
    Binary,
}

/// 游戏引不引用这一项（引擎按自己的引用关系算：脚本、表、配置、exe 硬编码……；算不出就是 Unknown，不猜）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Refs {
    #[default]
    Unknown,
    Used,
    /// 没被引用：界面淡化显示，开了“隐藏未引用的文件”时不列出。
    Unused,
}

/// 一项的来源说明（如 `update` / `update · 同原版`）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Origin {
    /// 短标签，显示在行尾（如 `update`、`update · 同原版`）。
    pub label: String,
    /// 悬停说明：来源封包或路径。
    pub detail: String,
    /// 游戏里找不到这个文件（这一行只是占位，读它报“缺失”）。
    pub missing: bool,
}

impl Origin {
    /// 来自 update 封包 / 补丁目录的条目来源；`same_as_base` 为真时在行尾标注“update · 同原版”。
    #[must_use]
    pub fn update(detail: impl Into<String>, same_as_base: bool) -> Self {
        let detail = detail.into();
        if same_as_base {
            Self {
                label: tr!("update · 同原版", "update · same").to_owned(),
                detail: format!("{detail}{}", tr!("（与原版内容一致）", " (identical to original)")),
                missing: false,
            }
        } else {
            Self { label: "update".to_owned(), detail, missing: false }
        }
    }

    /// 已有来源叠加 update 来源。
    #[must_use]
    pub fn merge_update(prev: Self, detail: impl Into<String>, same_as_base: bool) -> Self {
        let upd = Self::update(detail, same_as_base);
        Self { label: format!("{} · {}", prev.label, upd.label), detail: format!("{}\nupdate：{}", prev.detail, upd.detail), missing: prev.missing }
    }

    /// 是否为与原版内容一致的 update 条目。
    #[must_use]
    pub fn is_update_same(&self) -> bool {
        self.label.contains("同原版") || self.label.contains("· same")
    }
}

/// [`Item::tag`]。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Tag {
    pub media: Media,
    pub refs: Refs,
    pub origin: Option<Origin>,
    /// 名字是哈希、没恢复出来（封包里只存了名字的哈希，游戏的脚本、剧本、文本里没找到哈希匹配的名字）：界面淡色显示、
    /// 悬停写明，不猜名字。
    pub hashed: bool,
}

impl Tag {
    #[must_use]
    pub fn media(media: Media) -> Self {
        Self { media, ..Self::default() }
    }

    #[must_use]
    pub fn refs(mut self, refs: Refs) -> Self {
        self.refs = refs;
        self
    }

    /// 名字是没恢复的哈希（[`Tag::hashed`]）。
    #[must_use]
    pub fn hashed(mut self, hashed: bool) -> Self {
        self.hashed = hashed;
        self
    }
}

/// 信息行（预览标题下那一行）的固定写法：格式 · 编码 · 加密 / 混淆 · 压缩 · 大小，后面接别的（尺寸、时长……）。
/// 空的项不写。各项写真实的名字（算法、格式版本），不写“模式 1”这种编号。
#[must_use]
pub fn info_line(format: &str, encoding: &str, crypt: &str, compress: &str, size: Option<u64>, extra: &[String]) -> String {
    let size = size.map(crate::log::size);
    [format, encoding, crypt, compress]
        .into_iter()
        .map(str::to_owned)
        .chain(size)
        .chain(extra.iter().cloned())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 全局设置“虚拟路径”（顶栏的按钮）：开着时游戏目录列出合并全部封包、算上 update 之后引擎看到的资源。
/// 宿主放进每个引擎的设置里（和两项编码一样），没有就是关。
pub const VIRTUAL_PATHS: &str = "virtual_paths";

/// 虚拟路径开着没有。
#[must_use]
pub fn virtual_paths(s: &EngineSettings) -> bool {
    setting_bool(s, VIRTUAL_PATHS, false)
}

/// 全局设置“预览时拼合差分”（设置窗口的“浏览”）：引擎给了 [`Content::merged`]（差分图层叠上引擎定义的底图和其余
/// 默认图层的整图）时，预览默认显示它；关着时显示这一层自己。**由宿主做**（[`Content::for_preview`]），引擎不读它：
/// 引擎只要给出 `merged` 就自动支持。宿主放进设置里，没有就是开。
pub const FILL_DIFF: &str = "fill_diff";

/// 预览时拼合差分开着没有。
#[must_use]
pub fn fill_diff(s: &EngineSettings) -> bool {
    setting_bool(s, FILL_DIFF, true)
}

/// 解码后的图像帧：每通道 8-bit，`channels` 为 1、3 或 4，行顺序自顶向下。
#[derive(Debug, Clone, Default)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub channels: u8,
    pub pixels: Vec<u8>,
    /// 动画帧持续时长（毫秒；0 表示静图）。
    pub delay_ms: u32,
}

impl Frame {
    /// 校验图像帧：通道数为 1–4，且像素缓冲恰好为 `width × height × channels` 字节。
    pub fn check(&self) -> anyhow::Result<()> {
        let n = usize::from(self.channels);
        let need = (self.width as usize).checked_mul(self.height as usize).and_then(|p| p.checked_mul(n));
        anyhow::ensure!(
            (1..=4).contains(&n) && need == Some(self.pixels.len()),
            "{}",
            trf!(
                "图片数据不完整：{}×{}、{} 通道、{} 字节",
                "incomplete image data: {}×{}, {} channels, {} bytes",
                self.width,
                self.height,
                self.channels,
                self.pixels.len()
            )
        );
        Ok(())
    }

    /// 转为 RGBA8 像素（展开灰度 / 灰度+Alpha / RGB）。损坏帧（[`Frame::check`]）直接报错，
    /// 不回退为全黑或全透明。
    pub fn to_rgba(&self) -> anyhow::Result<Vec<u8>> {
        self.check()?;
        Ok(match self.channels {
            4 => self.pixels.clone(),
            3 => self.pixels.as_chunks::<3>().0.iter().flat_map(|&[r, g, b]| [r, g, b, 255]).collect(),
            2 => self.pixels.as_chunks::<2>().0.iter().flat_map(|&[g, a]| [g, g, g, a]).collect(),
            _ => self.pixels.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        })
    }

    /// O(1) 零分配查询 `(x, y)` 处的 RGBA8 像素；越界或帧数据不完整时返回 `None`。
    #[must_use]
    pub fn pixel_rgba(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let ch = usize::from(self.channels);
        if !(1..=4).contains(&ch) {
            return None;
        }
        let need = (self.width as usize).checked_mul(self.height as usize)?.checked_mul(ch)?;
        if need != self.pixels.len() {
            return None;
        }
        let idx = (y as usize).checked_mul(self.width as usize)?.checked_add(x as usize)?;
        let at = idx.checked_mul(ch)?;
        let px = self.pixels.get(at..at.checked_add(ch)?)?;
        Some(match px {
            [r, g, b, a] => [*r, *g, *b, *a],
            [r, g, b] => [*r, *g, *b, 255],
            [g, a] => [*g, *g, *g, *a],
            [g] => [*g, *g, *g, 255],
            _ => return None,
        })
    }
}

/// 解码后的音频：每声道一列 `f32` 采样（范围 -1..1）。
#[derive(Debug, Clone, Default)]
pub struct Audio {
    pub rate: u32,
    pub channels: Vec<Vec<f32>>,
    /// 格式定义的循环起止采样帧范围。
    pub loop_range: Option<(u64, u64)>,
}

impl Audio {
    #[must_use]
    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, Vec::len)
    }

    #[must_use]
    pub fn seconds(&self) -> f64 {
        self.frames() as f64 / f64::from(self.rate.max(1))
    }
}

/// 表格类别（决定表头列定义；脚本与 INI 同时支持折叠为结构树）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TableKind {
    /// 偏移、标签、指令、参数、文本 / 注释。
    Script,
    /// 行号、节名、键、值、注释。
    Kv,
    /// 编号、类别、占位、原文、译文。
    Message,
    /// 由数据自定义列（表头见 [`Table::columns`]，单元格见 [`Row::cells`]）：QDB、CSV 等。
    Grid,
}

/// 表格单行：五个固定列，或 [`TableKind::Grid`] 下的 `cells`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Row {
    pub pos: String,
    pub label: String,
    pub op: String,
    pub args: String,
    pub comment: String,
    /// 对应的文本视图行号（双击跳转到该行编辑）。
    pub line: usize,
    /// [`TableKind::Grid`] 行的各列单元格。
    pub cells: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Table {
    pub kind: TableKind,
    pub rows: Vec<Row>,
    /// [`TableKind::Grid`] 表格的自定义列头（固定五列类别为空）。
    pub columns: Vec<String>,
}

impl Table {
    /// 构造固定五列类型的表格。
    #[must_use]
    pub fn new(kind: TableKind, rows: Vec<Row>) -> Self {
        Self { kind, rows, columns: Vec::new() }
    }

    /// 构造数据自定义列表格；`rows` 为 `(文本行号, 单元格列表)`。
    #[must_use]
    pub fn grid(columns: Vec<String>, rows: Vec<(usize, Vec<String>)>) -> Self {
        let rows = rows.into_iter().map(|(line, cells)| Row { line, cells, ..Row::default() }).collect();
        Self { kind: TableKind::Grid, rows, columns }
    }

    /// 按当前界面语言返回列头名称。
    #[must_use]
    pub fn headers(&self) -> Vec<String> {
        let fixed: [&str; 5] = match self.kind {
            TableKind::Grid => return self.columns.clone(),
            TableKind::Script => {
                [tr!("偏移", "Offset"), tr!("标签", "Label"), tr!("指令", "Op"), tr!("参数", "Arguments"), tr!("原文 / 注释", "Text / comment")]
            }
            TableKind::Kv => [tr!("行", "Line"), tr!("节", "Section"), tr!("键", "Key"), tr!("值", "Value"), tr!("注释", "Comment")],
            TableKind::Message => [tr!("编号", "Id"), tr!("种类", "Kind"), "", tr!("原文（◇）", "Original (◇)"), tr!("译文（◆）", "Translation (◆)")],
        };
        fixed.iter().map(|s| (*s).to_owned()).collect()
    }

    /// 按列顺序返回单行各单元格文本。
    #[must_use]
    pub fn cells<'a>(&self, row: &'a Row) -> Vec<&'a str> {
        match self.kind {
            TableKind::Grid => row.cells.iter().map(String::as_str).collect(),
            _ => vec![&row.pos, &row.label, &row.op, &row.args, &row.comment],
        }
    }
}

/// 视频播放源：经 `vnab-media` 的 FFmpeg 解码器流式播放。
#[derive(Clone)]
pub enum MovieSource {
    /// 磁盘上的普通文件。
    File(PathBuf),
    /// 容器文件内的字节区间（未压缩存储）。
    Range { path: PathBuf, offset: u64, len: u64 },
    /// 内存中的完整字节。
    Bytes(Arc<Vec<u8>>),
    /// 引擎提供的按需打开器（如边读边解密的流）。
    Open(MovieOpener),
    /// 无音轨视频，与游戏同步配乐一起播放。
    WithAudio { video: Box<MovieSource>, audio: Arc<Audio>, looping: bool },
    /// 无音轨视频及其从脚本提取的多个候选配乐；查看器默认选第一首，也可切换或静音播放。
    Scored { video: Box<MovieSource>, scores: Vec<MovieScore> },
}

/// 无音轨视频的单个候选配乐。
#[derive(Clone)]
pub struct MovieScore {
    /// 配乐说明（如使用的音轨文件名）。
    pub label: String,
    /// 脚本中播放该配乐的位置列表（脚本名、场景位置）。
    pub places: Vec<String>,
    pub looping: bool,
    /// 选中时按需解码（或混音）音频。
    pub audio: AudioLoader,
}

/// 按需解码音频的回调类型。
pub type AudioLoader = Arc<dyn Fn() -> anyhow::Result<Arc<Audio>> + Send + Sync>;

impl std::fmt::Debug for MovieScore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MovieScore").field("label", &self.label).field("places", &self.places).field("looping", &self.looping).finish_non_exhaustive()
    }
}

/// 动画播放程序：作用在帧序列上的步骤表。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Animation {
    /// Optional synchronized, full-duration PCM. The plugin wire sends samples as blobs.
    #[serde(skip)]
    pub audio: Option<Arc<Audio>>,
    pub steps: Vec<AnimStep>,
    /// `AnimStep::ticks` 的每秒 tick 数。
    pub ticks_per_second: f64,
    /// 是否循环播放（否则停留在最后一步）。
    pub looping: bool,
    /// 循环重启的步骤索引（其前的步骤仅作为开场播放一次）。
    pub loop_from: usize,
}

/// 单个动画步骤：显示 `frame`（`None` 表示空白）持续 `ticks` 个 tick。
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct AnimStep {
    pub frame: Option<usize>,
    pub ticks: u32,
}

/// 按需打开可定位视频流的回调类型。
pub type MovieOpener = Arc<dyn Fn() -> anyhow::Result<Box<dyn MovieStream>> + Send + Sync>;

/// 可读且可定位的视频流 trait。
pub trait MovieStream: std::io::Read + std::io::Seek + Send {}
impl<T: std::io::Read + std::io::Seek + Send> MovieStream for T {}

impl std::fmt::Debug for MovieSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            MovieSource::File(p) => write!(f, "File({})", p.display()),
            MovieSource::Range { path, offset, len } => write!(f, "Range({}, {offset}, {len})", path.display()),
            MovieSource::Bytes(b) => write!(f, "Bytes({})", b.len()),
            MovieSource::Open(_) => f.write_str("Open"),
            MovieSource::WithAudio { video, audio, looping } => write!(f, "WithAudio({video:?}, {:.1} s, loop {looping})", audio.seconds()),
            MovieSource::Scored { video, scores } => write!(f, "Scored({video:?}, {} scores)", scores.len()),
        }
    }
}

/// 分层图的一个图层（或层组）。列表里的次序和引擎写的一样，同级的从上到下（和 Photoshop 的图层面板一样）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerInfo {
    pub name: String,
    /// 所在的层组（列表里的下标）；None 是最上一级。
    pub parent: Option<usize>,
    /// 是层组（自己不画东西，只管里面的层显不显示）。
    pub group: bool,
    /// 在画布上的位置（左上角，可以在画布外）。
    pub left: i64,
    pub top: i64,
    /// 在画布上占的大小（有图的层是图的大小；层组照引擎写的）。
    pub width: i64,
    pub height: i64,
    /// 不透明度 0–255。
    pub opacity: u8,
    /// 自己的默认显示状态（游戏的数据：文件里写的，或者游戏运行时按自己的规则定的，见 [`LayerInfo::exclusive`]）；
    /// 真正画不画还要看各级层组，规则在引擎里。
    pub visible: bool,
    /// 混合模式的名字（引擎自己的叫法，如 `ps_normal`；命令行、导出写它）。
    pub blend: String,
    /// 混合模式在 Photoshop 里的叫法（界面语言：正常、正片叠底、滤色……），图层面板显示它；引擎把自己的模式对到 PSD 的模式。
    pub blend_title: String,
    /// 有自己的图，能单独取像素（[`LayerSource::layer`]）。
    pub pixels: bool,
    /// 没有像素的层是什么（只有位置和大小的占位层……），图层面板的悬停说明；有图的层、层组是 None。
    pub note: Option<String>,
    /// 显示用的短名字（如引用它的条目），完整的 `name` 放进悬停；None 显示 `name`。
    pub label: Option<String>,
    /// 层组：里面的层互相替换、一次只显示一个（引擎按游戏的数据定，如界面控件按选中的一项显示一层）。
    /// 图层面板点亮其中一层时同组别的层熄灭（[`LayerTree::show`]）。
    pub exclusive: bool,
    /// 引擎从文件里读出的别的属性（名称、值，按界面语言），选中这一层时在图层面板顶上列出、悬停里也写；
    /// 文件里有、引擎不认识的字段原样写在这里（名称写明“未解析的字段”），不丢。
    pub props: Vec<(String, String)>,
    /// 纯定位 / 占位矩形层（如 UI-PSD 的 `#` / `rect` / `##`、`layer_id < 0`，仅记录画布矩形无像素）。
    pub placeholder: bool,
}

/// 游戏登记的一种分层图差分；`index` 是在图层面板点亮时对应的图层。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerVariant {
    pub key: String,
    pub label: String,
    pub index: usize,
}

/// 分层图的合成和单层像素都回到引擎做（混合规则属于引擎，前端不自己合成）。
pub trait LayerSource: Send + Sync {
    /// 按各层（含层组）自己的显示状态 `own`（下标同 [`Layered::layers`]，长度必须相同）合成整张画布。
    /// 层组隐藏时里面的层画不画、各层怎么混合，都按引擎的规则。
    fn compose(&self, own: &[bool]) -> anyhow::Result<Frame>;
    /// 一层自己的像素（图自己的大小；放在画布上的位置是 [`LayerInfo::left`]、[`LayerInfo::top`]）。
    /// 层组、没有图的层报错。
    fn layer(&self, index: usize) -> anyhow::Result<Frame>;
    /// 引擎已知的差分选择规则；返回 None 时按普通图层开关处理。
    fn select(&self, _own: &[bool], _index: usize, _on: bool) -> Option<Vec<bool>> {
        None
    }
    /// 按游戏登记顺序列出的差分选项；普通分层图没有。
    fn variants(&self) -> &[LayerVariant] {
        &[]
    }
}

/// 分层图：画布、图层树、按文件里写的显示状态合成好的整图，和重新合成 / 取单层的来源。
#[derive(Clone)]
pub struct Layered {
    pub width: u32,
    pub height: u32,
    pub layers: Vec<LayerInfo>,
    /// 按各层的 [`LayerInfo::visible`] 合成的整图（画布大小）。
    pub composite: Frame,
    pub source: Arc<dyn LayerSource>,
    /// 导出的默认文件夹（引擎约定的工作目录里的位置）；None 由前端定。
    pub export_dir: Option<PathBuf>,
}

impl std::fmt::Debug for Layered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Layered")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("layers", &self.layers)
            .field("export_dir", &self.export_dir)
            .finish_non_exhaustive()
    }
}

impl Layered {
    /// 检查：合成图是画布大小；所在的层组在列表里、真的是层组、不绕圈。
    pub fn check(&self) -> anyhow::Result<()> {
        self.composite.check()?;
        anyhow::ensure!(
            (self.composite.width, self.composite.height) == (self.width, self.height),
            "{}",
            trf!(
                "分层图的合成图 {}×{} 和画布 {}×{} 不一样大",
                "the composite {}×{} of a layered picture is not the canvas size {}×{}",
                self.composite.width,
                self.composite.height,
                self.width,
                self.height
            )
        );
        for (i, l) in self.layers.iter().enumerate() {
            let (mut at, mut n) = (l.parent, 0);
            while let Some(p) = at {
                let g = self.layers.get(p).filter(|g| g.group);
                n += 1;
                anyhow::ensure!(
                    g.is_some() && p != i && n <= self.layers.len(),
                    "{}",
                    trf!("图层 {} 的层组不对（下标 {p}）", "layer {} has a bad group (index {p})", l.name)
                );
                at = g.and_then(|g| g.parent);
            }
        }
        Ok(())
    }

    /// 文件里写的各层自己的显示状态。
    #[must_use]
    pub fn own(&self) -> Vec<bool> {
        self.layers.iter().map(|l| l.visible).collect()
    }

    /// 图层树（上级层组、显示次序、只显示一层）。
    #[must_use]
    pub fn tree(&self) -> LayerTree<'_> {
        LayerTree(&self.layers)
    }
}

/// 图层列表上的树操作：[`Layered`] 和只有图层列表的地方（命令行）都用，规则只写一份。
#[derive(Debug, Clone, Copy)]
pub struct LayerTree<'a>(pub &'a [LayerInfo]);

impl LayerTree<'_> {
    /// 上级层组，从近到远。
    #[must_use]
    pub fn ancestors(&self, i: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let mut at = self.0.get(i).and_then(|l| l.parent);
        while let Some(p) = at.filter(|p| !out.contains(p) && out.len() < self.0.len()) {
            out.push(p);
            at = self.0.get(p).and_then(|l| l.parent);
        }
        out
    }

    /// 是不是在层组 `group` 里面（各级）。
    #[must_use]
    pub fn inside(&self, i: usize, group: usize) -> bool {
        self.ancestors(i).contains(&group)
    }

    /// 树形的显示次序：(下标, 深度)。最上一级照列表次序，层组后面紧跟它里面的层（也照列表次序）。
    #[must_use]
    pub fn rows(&self) -> Vec<(usize, usize)> {
        let mut kids: Vec<Vec<usize>> = vec![Vec::new(); self.0.len()];
        let mut top = Vec::new();
        for (i, l) in self.0.iter().enumerate() {
            match l.parent.and_then(|p| kids.get_mut(p)) {
                Some(k) => k.push(i),
                None => top.push(i),
            }
        }
        fn walk(i: usize, depth: usize, kids: &[Vec<usize>], out: &mut Vec<(usize, usize)>) {
            out.push((i, depth));
            for &k in kids.get(i).map(Vec::as_slice).unwrap_or_default() {
                walk(k, depth + 1, kids, out);
            }
        }
        let mut out = Vec::new();
        for i in top {
            walk(i, 0, &kids, &mut out);
        }
        out
    }

    /// Photoshop 的 Alt + 点眼睛：只显示这一层。这一层和它的各级层组显示，它里面的层（是层组时）保持原样，
    /// 别的都隐藏。
    #[must_use]
    pub fn solo(&self, own: &[bool], i: usize) -> Vec<bool> {
        let up = self.ancestors(i);
        (0..self.0.len()).map(|k| k == i || up.contains(&k) || (self.inside(k, i) && own.get(k) == Some(&true))).collect()
    }

    /// 点眼睛：第 `i` 层自己的显示状态换成 `on`。点亮的层在互相替换的层组（[`LayerInfo::exclusive`]）里时，同组别的层熄灭。
    #[must_use]
    pub fn show(&self, own: &[bool], i: usize, on: bool) -> Vec<bool> {
        let mut out = own.to_vec();
        let Some(slot) = out.get_mut(i) else { return out };
        *slot = on;
        let parent = self.0.get(i).and_then(|l| l.parent);
        if on && let Some(p) = parent.filter(|p| self.0.get(*p).is_some_and(|g| g.exclusive)) {
            for (k, l) in self.0.iter().enumerate() {
                if k != i
                    && l.parent == Some(p)
                    && let Some(slot) = out.get_mut(k)
                {
                    *slot = false;
                }
            }
        }
        out
    }
}

/// 引擎中立的 Live2D 模型包预览数据：原始包字节与引擎提供的马赛克/预乘/导出目录参数。
#[derive(Debug, Clone)]
pub struct Live2d {
    pub bytes: Arc<Vec<u8>>,
    pub mosaic_tag: Option<String>,
    pub mosaic_cell: f32,
    pub premultiplied: bool,
    pub export_dir: Option<PathBuf>,
}

/// 文本主体的通用语法高亮提示（引擎中立：只描述通用文本结构，不含任何引擎名）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextSyntax {
    /// 由前端按通用文件扩展名或格式化状态决定（JSON / INI / TOML / XML / JS 等）。
    #[default]
    Auto,
    /// 纯文本 / 剧本台词（关闭代码着色，保留普通文本与内联控制符高亮）。
    Plain,
    /// 类 C / JavaScript 源码（变量、函数、类、`//` 与 `/* */` 注释）。
    CStyle,
    /// 结构化键值 / 资源树文本（`key:`、类型后缀数值、`res(n)` 等）。
    ValueTree,
    /// 配置键值（`[section]`、`key = value`）。
    Config,
    /// 通用字节码 / 脚本反汇编（地址/行号前缀、指令助记符、操作数、标签与注释）。
    Disasm,
    /// 行首命令 + 原文混合脚本（`cmd`/`msg`/`name`/`page` 行结构，正文保持原色）。
    LineCmd,
    /// 标签脚本（`@tag`、`*label`、`key=val`、`;` 注释）。
    TagScript,
    /// JSON 文档。
    Json,
    /// XML / HTML 标记文本。
    Xml,
}

fn syntax_from_table(table: Option<&Table>) -> TextSyntax {
    match table.map(|t| t.kind) {
        Some(TableKind::Script) => TextSyntax::Disasm,
        Some(TableKind::Kv) => TextSyntax::Config,
        Some(TableKind::Message) => TextSyntax::Plain,
        Some(TableKind::Grid) | None => TextSyntax::Auto,
    }
}

/// 预览区展示的主体内容。
#[derive(Debug, Clone)]
pub enum Body {
    /// 可旋转的静态三角网格，原始封包字节独立保留。
    Mesh(Arc<mesh::Mesh>),
    /// 静图（单帧）或按各帧 `delay_ms` 播放的帧序列。
    Image(Vec<Frame>),
    /// 分层图：显示合成图，另有图层面板（显隐重新合成、单层像素经 [`LayerSource`] 回到引擎）。
    Layered(Layered),
    /// Live2D 动态模型包：主程序用 `vnab-model` 解析并渲染实时骨架与视图分析页。
    Live2d(Live2d),
    /// 带独立播放程序的动画（帧步骤、空白步、tick 频率、循环控制）。
    Animation {
        frames: Vec<Frame>,
        anim: Animation,
    },
    Audio(Arc<Audio>),
    /// 文本：按行浏览/编辑；`table` 附加表格视图，`tree` 附加折叠结构树视图，`syntax` 提示代码着色模式。
    Text {
        lines: Vec<String>,
        table: Option<Table>,
        tree: Option<Arc<crate::tree::Tree>>,
        syntax: TextSyntax,
    },
    Video(MovieSource),
    /// 仅展示说明文本行。
    Info(Vec<String>),
}

impl Body {
    /// 构造文本主体；脚本与配置自动由表格构建结构树并推断语法类别。
    #[must_use]
    pub fn text(lines: Vec<String>, table: Option<Table>) -> Self {
        let syntax = syntax_from_table(table.as_ref());
        let tree = table.as_ref().and_then(crate::tree::from_table).map(Arc::new);
        Body::Text { lines, table, tree, syntax }
    }

    /// 图片类的帧：图片、动画的各帧，分层图的合成图。别的给 None。
    #[must_use]
    pub fn frames(&self) -> Option<&[Frame]> {
        match self {
            Body::Image(f) | Body::Animation { frames: f, .. } => Some(f),
            Body::Layered(l) => Some(std::slice::from_ref(&l.composite)),
            _ => None,
        }
    }

    /// 构造带显式结构树的文本主体。
    #[must_use]
    pub fn text_with_tree(lines: Vec<String>, table: Option<Table>, tree: Option<crate::tree::Tree>) -> Self {
        let syntax = syntax_from_table(table.as_ref());
        Body::Text { lines, table, tree: tree.map(Arc::new), syntax }
    }

    /// 指定文本主体的语法着色提示（非文本主体原样返回）。
    #[must_use]
    pub fn with_syntax(mut self, hint: TextSyntax) -> Self {
        if let Body::Text { syntax, .. } = &mut self {
            *syntax = hint;
        }
        self
    }
}

/// PE 内嵌文本编辑的回编标识前缀：保存时直接经引擎将修改回写进输出的可执行文件 / DLL，
/// 而不另存散落的内嵌文本副本。
pub const EDIT_KIND_EMBEDDED_PREFIX: &str = "embedded:";

/// 文本编辑的保存路径与回编方案；`kind` 的含义由对应引擎自定。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Edit {
    /// 编辑后文本的保存路径（普通脚本为工作副本路径；内嵌 PE 文件为输出的可执行文件 / DLL 路径，均位于工作目录内）。
    pub saved: PathBuf,
    /// 引擎专有回编标识（对前端透明）。
    pub kind: String,
    pub game: Option<PathBuf>,
}

impl Edit {
    /// 是否为 PE（`.exe` / `.dll`）内嵌文件编辑（保存即直接回写输出可执行文件）。
    #[must_use]
    pub fn is_embedded(&self) -> bool {
        self.kind.starts_with(EDIT_KIND_EMBEDDED_PREFIX)
    }
}

/// 已加载完成的预览内容。
#[derive(Debug, Clone)]
pub struct Content {
    pub key: String,
    pub name: String,
    /// 原始（已解码）文件字节，供“导出原件”使用。
    pub bytes: Arc<Vec<u8>>,
    /// 单行摘要：格式、尺寸、时长等。
    pub info: String,
    /// 属性：预览的信息行下面的属性区显示，不写进控制台。一项一行，`prop` / `prop_hint` 写的是“标签\t值[\t悬停说明]”
    /// （所在封包、偏移、存储方式、名称来源……），其余是整句的说明。
    pub notes: Vec<String>,
    pub body: Body,
    /// 文本类预览的保存与回编配置；`None` 表示只读。
    pub edit: Option<Edit>,
    /// 拼合差分：这一项是差分图层（表情、局部差分这类单独一层的图）时，引擎按游戏自己的定义叠好的整图（底图、其余
    /// 默认图层加这一层）。`body` / `info` / `notes` 还是这一层自己的。显示哪个由宿主按全局设置“预览时拼合差分”定
    /// （[`Content::for_preview`]）；引擎不读那个设置，给出这一项就自动支持。列表、导出一律用这一层自己。
    pub merged: Option<Box<Merged>>,
    /// 文本 / 脚本 update 相对被替换原版的差异（只存变更块；前端可按按钮显示或隐藏红绿差异块）。
    pub diff: Option<Box<crate::diff::TextDiff>>,
    /// 引擎或通用媒体检视器生成的结构化元数据报告（类 Adobe 面板：属性/块结构/通道/调色板/热区/循环与章节）。
    pub inspect: Option<Box<crate::inspect::InspectReport>>,
}

/// 一项属性（[`Content::notes`]）：标签和值，如 `prop("偏移", "0xB9FE85B")`。
#[must_use]
pub fn prop(label: &str, value: impl std::fmt::Display) -> String {
    format!("{label}\t{value}")
}

/// 带悬停说明的属性：说明是解释性的长句（依据、算法），不放进值里。
#[must_use]
pub fn prop_hint(label: &str, value: impl std::fmt::Display, hint: &str) -> String {
    format!("{label}\t{value}\t{hint}")
}

/// 属性拆开：(标签, 值, 悬停说明)。不是 `prop` 写的整句说明没有标签。
#[must_use]
pub fn split_prop(note: &str) -> (Option<&str>, &str, Option<&str>) {
    let mut it = note.splitn(3, '\t');
    match (it.next(), it.next(), it.next()) {
        (Some(l), Some(v), hint) => (Some(l), v, hint),
        _ => (None, note, None),
    }
}

/// [`Content::merged`]：拼好的整图和它的信息行、说明。
#[derive(Debug, Clone)]
pub struct Merged {
    pub info: String,
    pub notes: Vec<String>,
    pub body: Body,
}

impl Content {
    /// 预览显示的样子：`fill_diff`（全局设置“预览时拼合差分”）开着且当前为差分图（图片 / 动画）并附带拼合整图时换成它；
    /// 文本定义文件（如 `.dref` 附带合成图）或分层图（如 `.pimg` 附带 PSB 结构文本）保留双视图供前端切换页签。
    /// 原文件的字节、名字、编辑方式不变。
    #[must_use]
    pub fn for_preview(mut self, fill_diff: bool) -> Self {
        if fill_diff
            && matches!(self.body, Body::Image(_) | Body::Animation { .. })
            && self.merged.as_deref().is_some_and(|m| m.body.frames().is_some())
            && let Some(m) = self.merged.take()
        {
            self.info = m.info;
            self.notes = m.notes;
            self.body = m.body;
        }
        self
    }

    /// 附加或合并结构化媒体检视报告（空报告不附加）。
    #[must_use]
    pub fn with_inspect(mut self, report: crate::inspect::InspectReport) -> Self {
        self.merge_inspect(report);
        self
    }

    /// 合并一份结构化媒体检视报告进 `self.inspect`。
    pub fn merge_inspect(&mut self, report: crate::inspect::InspectReport) {
        if report.is_empty() {
            return;
        }
        match &mut self.inspect {
            Some(existing) => existing.merge(report),
            None => self.inspect = Some(Box::new(report)),
        }
    }
}

/// 游戏工具菜单的单个条目：在进程内执行与命令行一致的命令。
///
/// 右键菜单只用 [`Game::item_tools`](crate::engine::Game::item_tools) 给的（按这一项给，目标就是这一项）；
/// 标题不带对象的名字（菜单就是右键那一项的），用词照 [`words`]。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    pub group: String,
    pub title: String,
    /// 输出到哪（`→ workplace\archive\out`）：菜单里灰色显示在标题右边。
    pub note: String,
    /// 引擎 ID 之后的命令参数（如 `["link", "extract"]`）。
    pub args: Vec<String>,
    /// 菜单里放在哪一组。
    pub section: Section,
    /// 写回或会改东西（回编、回注、回封、压回存档、解锁）：菜单里单独一组、标成危险。
    pub danger: bool,
    /// 产出什么：宿主的同类导出（导出原文件…、导出 PNG…）引擎已经给了就不再给。
    pub produces: Produces,
}

/// [`Tool::section`]：菜单里的分组（组间有分隔线）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Section {
    /// 导出（只读，写到工作目录）。
    #[default]
    Export,
    /// 写回（回编、回注、回封……）。
    Write,
    /// 看信息（游戏信息、图库清单、名单）。
    Info,
}

/// [`Tool::produces`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Produces {
    #[default]
    Other,
    /// 原样的字节（解包）。
    Original,
    Png,
    Wav,
    /// 文字形式（反汇编、数据表文本、UTF-8 文本）。
    Text,
    /// 双行文本（◇◆）。
    Pairs,
}

impl Tool {
    /// 一项工具：标题、输出说明、命令参数（引擎 id 之后的）。
    #[must_use]
    pub fn new(title: impl Into<String>, note: impl Into<String>, args: Vec<String>) -> Self {
        Self { title: title.into(), note: note.into(), args, ..Self::default() }
    }

    /// 工具菜单（顶栏“工具 ▾”）里的组名。
    #[must_use]
    pub fn group(mut self, g: impl Into<String>) -> Self {
        self.group = g.into();
        self
    }

    /// 写回类：放进“写回”组，标成危险。
    #[must_use]
    pub fn write(mut self) -> Self {
        self.section = Section::Write;
        self.danger = true;
        self
    }

    #[must_use]
    pub fn info(mut self) -> Self {
        self.section = Section::Info;
        self
    }

    #[must_use]
    pub fn produces(mut self, p: Produces) -> Self {
        self.produces = p;
        self
    }
}

/// 插件与宿主共用的标准化动作 ID 常量（消除硬编码魔法字符串）。
pub mod action_id {
    // 单项导出
    pub const EXPORT_RAW: &str = "raw";
    pub const EXPORT_EDITABLE: &str = "editable";
    pub const EXPORT_PSD: &str = "psd";
    pub const EXPORT_DIFF_MERGED: &str = "diff_merged";
    pub const EXPORT_PROJECT: &str = "project";
    pub const EXPORT_THUMBNAIL: &str = "export_thumbnail";

    // 单项导入 / 写回
    pub const ADD_MEMBER: &str = "add_member";
    pub const DELETE_MEMBER: &str = "delete_member";
    pub const REPLACE_RAW: &str = "replace_raw";
    pub const REPLACE_IMAGE: &str = "replace_image";
    pub const REPLACE_THUMBNAIL: &str = "replace_thumbnail";
    pub const IMPORT_FRAMES: &str = "import_frames";
    pub const IMPORT_AUDIO: &str = "import_audio";
    pub const IMPORT_LAYERS: &str = "import_layers";
    pub const IMPORT_PSD: &str = "import_psd";
    pub const IMPORT_DIFF: &str = "import_diff";
    pub const IMPORT_PROJECT: &str = "import_project";
    pub const IMPORT_MOC3: &str = "import_moc3";
    pub const IMPORT_SAVE_DIR: &str = "import_save_dir";

    // 内存直写（`Game::write_item`；原始字节写回与 `REPLACE_RAW` 共用同一动作 ID）
    pub const WRITE_LAYERS: &str = "save_layers";
    pub const WRITE_LIVE2D: &str = "save_live2d";
}

/// 单项导出动作在导出组中的角色（替代基于 `id == "raw"` 的字符串猜测）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ExportRole {
    /// 首选可编辑导出（排在导出组最前，如 PSD / 可编辑图层 / PNG / 反汇编文本）。
    #[default]
    Canonical,
    /// 次选专项导出（紧随 Canonical，如全画布合图差分 / 存档缩略图）。
    Secondary,
    /// 原始字节导出（由宿主归位至“导出原文件…”统一槽位，不重复显示）。
    Raw,
}

/// 单项导出动作（引擎为某个条目提供的独立交互另存为入口）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportAction {
    pub id: String,
    pub label: String,
    /// 右侧灰色格式/产出说明（如 `.psd`、`layers.toml + PNG`）。
    pub note: String,
    pub suggested_name: String,
    pub is_dir: bool,
    pub role: ExportRole,
    /// 声明本动作产出类型，供宿主精确抑制同义通用转换导出。
    pub produces: Produces,
}

impl ExportAction {
    /// 原始文件导出（`role = Raw`，`id = action_id::EXPORT_RAW`，统一使用 `words::export_original()`）。
    #[must_use]
    pub fn raw(suggested_name: impl Into<String>) -> Self {
        Self {
            id: action_id::EXPORT_RAW.into(),
            label: words::export_original().into(),
            note: String::new(),
            suggested_name: suggested_name.into(),
            is_dir: false,
            role: ExportRole::Raw,
            produces: Produces::Original,
        }
    }

    /// 首选可编辑导出（`role = Canonical`）。
    #[must_use]
    pub fn canonical(id: impl Into<String>, label: impl Into<String>, suggested_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            note: String::new(),
            suggested_name: suggested_name.into(),
            is_dir: false,
            role: ExportRole::Canonical,
            produces: Produces::Other,
        }
    }

    /// 次选专项导出（`role = Secondary`）。
    #[must_use]
    pub fn secondary(id: impl Into<String>, label: impl Into<String>, suggested_name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            note: String::new(),
            suggested_name: suggested_name.into(),
            is_dir: false,
            role: ExportRole::Secondary,
            produces: Produces::Other,
        }
    }

    #[must_use]
    pub fn note(mut self, note: impl Into<String>) -> Self {
        self.note = note.into();
        self
    }

    #[must_use]
    pub fn dir(mut self) -> Self {
        self.is_dir = true;
        self
    }

    #[must_use]
    pub fn produces(mut self, p: Produces) -> Self {
        self.produces = p;
        self
    }
}

/// 单项导入 / 写回动作的语义种类（决定写回组排序与二次确认策略）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ImportKind {
    #[default]
    Replace,
    Add,
    Delete,
}

/// 单项导入 / 替换动作（引擎为某个条目提供的独立交互写回入口）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportAction {
    pub id: String,
    pub label: String,
    pub note: String,
    pub is_dir: bool,
    pub needs_path: bool,
    pub extensions: Vec<String>,
    pub kind: ImportKind,
    pub danger: bool,
    /// `needs_path == false` 时的二次确认提示文案。
    pub confirm: Option<String>,
}

impl ImportAction {
    /// 替换类写回动作（默认 `kind = Replace`, `danger = true`, `needs_path = true`）。
    #[must_use]
    pub fn replace(id: impl Into<String>, label: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            note: note.into(),
            is_dir: false,
            needs_path: true,
            extensions: Vec::new(),
            kind: ImportKind::Replace,
            danger: true,
            confirm: None,
        }
    }

    /// 替换为原文件（统一 `id = action_id::REPLACE_RAW` 与 `words::replace_original()`）。
    #[must_use]
    pub fn replace_raw(note: impl Into<String>) -> Self {
        Self::replace(action_id::REPLACE_RAW, words::replace_original(), note)
    }

    /// 添加成员动作（`id = action_id::ADD_MEMBER`, `kind = Add`, `danger = true`）。
    #[must_use]
    pub fn add(label: impl Into<String>, note: impl Into<String>) -> Self {
        Self {
            id: action_id::ADD_MEMBER.into(),
            label: label.into(),
            note: note.into(),
            is_dir: false,
            needs_path: true,
            extensions: Vec::new(),
            kind: ImportKind::Add,
            danger: true,
            confirm: None,
        }
    }

    /// 删除成员动作（`id = action_id::DELETE_MEMBER`, `kind = Delete`, `needs_path = false`, 带默认确认文案）。
    #[must_use]
    pub fn delete(note: impl Into<String>) -> Self {
        Self {
            id: action_id::DELETE_MEMBER.into(),
            label: words::delete_member().into(),
            note: note.into(),
            is_dir: false,
            needs_path: false,
            extensions: Vec::new(),
            kind: ImportKind::Delete,
            danger: true,
            confirm: Some(words::delete_confirm().into()),
        }
    }

    #[must_use]
    pub fn dir(mut self) -> Self {
        self.is_dir = true;
        self
    }

    #[must_use]
    pub fn extensions<I, S>(mut self, exts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.extensions = exts.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn needs_path(mut self, needs: bool) -> Self {
        self.needs_path = needs;
        self
    }

    #[must_use]
    pub fn confirm(mut self, msg: impl Into<String>) -> Self {
        self.confirm = Some(msg.into());
        self
    }
}

/// 各引擎共用的菜单用词：同一个动作同一个词（中英都统一）。引擎自己特有的（反编译成 TJS 源码、导出宿主函数表）
/// 自己写，但照这里的句式：动词开头、不带对象名、输出位置写在 note 里。
pub mod words {
    // 这一项（成员、文件、文件夹）。
    #[must_use]
    pub fn export_disasm() -> &'static str {
        tr!("导出反汇编", "Export disassembly")
    }
    #[must_use]
    pub fn export_data() -> &'static str {
        tr!("导出数据表文本", "Export data tables as text")
    }
    #[must_use]
    pub fn export_pairs() -> &'static str {
        tr!("导出双行文本（◇◆）", "Export two-line text (◇◆)")
    }
    #[must_use]
    pub fn export_png() -> &'static str {
        tr!("导出 PNG", "Export PNG")
    }
    /// 动态模型（Live2D 的包）：拆开、moc3 和 JSON 写成可改的 TOML。
    #[must_use]
    pub fn export_model() -> &'static str {
        tr!("导出模型结构（TOML）", "Export the model structure (TOML)")
    }
    #[must_use]
    pub fn model_info() -> &'static str {
        tr!("模型概览", "Model overview")
    }
    /// 参数 → 变形器 → 网格的影响关系。
    #[must_use]
    pub fn model_flow() -> &'static str {
        tr!("模型的信息流", "Model information flow")
    }
    // 整个封包、整个游戏。
    #[must_use]
    pub fn export_all_models() -> &'static str {
        tr!("导出全部模型结构（TOML）", "Export all model structures (TOML)")
    }
    #[must_use]
    pub fn unpack_all() -> &'static str {
        tr!("导出全部原文件", "Export all originals")
    }
    #[must_use]
    pub fn export_all_disasm() -> &'static str {
        tr!("导出全部反汇编", "Export all disassembly")
    }
    #[must_use]
    pub fn export_all_data() -> &'static str {
        tr!("导出全部数据表文本", "Export all data tables as text")
    }
    #[must_use]
    pub fn export_all_pairs() -> &'static str {
        tr!("导出全部双行文本（◇◆）", "Export all two-line text (◇◆)")
    }
    #[must_use]
    pub fn export_all_png() -> &'static str {
        tr!("导出全部 PNG", "Export all PNG")
    }
    // 写回。
    #[must_use]
    pub fn build_scripts() -> &'static str {
        tr!("回编脚本", "Rebuild scripts")
    }
    #[must_use]
    pub fn build_data() -> &'static str {
        tr!("回编数据表", "Rebuild data tables")
    }
    /// 模型的工作稿（TOML）编回、重新打包。
    #[must_use]
    pub fn build_models() -> &'static str {
        tr!("回编模型", "Rebuild models")
    }
    #[must_use]
    pub fn import_pairs() -> &'static str {
        tr!("回注双行文本", "Import two-line text")
    }
    /// `pic\fix_finish` 里的 PNG 按原成员的格式转回，写到 `pic\new`。
    #[must_use]
    pub fn convert_png() -> &'static str {
        tr!("PNG 转回引擎格式", "Convert PNG back to the engine format")
    }
    /// 用 `pic\new` 里的图替换原图回封。
    #[must_use]
    pub fn import_png() -> &'static str {
        tr!("用 pic\\new 的图回封", "Repack with the pictures in pic\\new")
    }
    #[must_use]
    pub fn repack() -> &'static str {
        tr!("重新封包", "Repack")
    }
    // 存档。
    #[must_use]
    pub fn save_export() -> &'static str {
        tr!("解开存档", "Decode the save")
    }
    #[must_use]
    pub fn save_import() -> &'static str {
        tr!("压回存档", "Encode the save")
    }
    #[must_use]
    pub fn save_export_all() -> &'static str {
        tr!("解开全部存档", "Decode all saves")
    }
    #[must_use]
    pub fn save_import_all() -> &'static str {
        tr!("压回全部存档", "Encode all saves")
    }
    // 信息。
    #[must_use]
    pub fn game_info() -> &'static str {
        tr!("游戏信息", "Game info")
    }
    #[must_use]
    pub fn gallery_list() -> &'static str {
        tr!("列出图库的分类和条目", "List the gallery categories and entries")
    }
    /// 写回类的 note：`<来源> → workplace\archive\out`。
    #[must_use]
    pub fn into_archive_out(from: &str) -> String {
        format!("{from} → {}", crate::workplace::ARCHIVE_OUT.note())
    }
    /// 输出位置的 note：`→ workplace\pic\png`。
    #[must_use]
    pub fn into(dir: crate::workplace::Dir) -> String {
        format!("→ {}", dir.note())
    }
    /// 输出到 `workplace\archive\out` 的标准备注。
    #[must_use]
    pub fn into_archive_out_dir() -> String {
        into(crate::workplace::ARCHIVE_OUT)
    }
    /// 增量回封至 `workplace\archive\out` 的标准备注。
    #[must_use]
    pub fn into_archive_out_inc() -> String {
        format!("{} → {}", tr!("增量回封", "incremental repack"), crate::workplace::ARCHIVE_OUT.note())
    }
    /// 输出到 `workplace\save\out` 的标准备注。
    #[must_use]
    pub fn into_save_out() -> String {
        into(crate::workplace::SAVE_OUT)
    }

    // 单条目交互导出（均带 `…`，弹出路径选择框）。
    #[must_use]
    pub fn export_original() -> &'static str {
        tr!("导出原文件…", "Export original…")
    }
    #[must_use]
    pub fn export_png_as() -> &'static str {
        tr!("导出为 PNG…", "Export as PNG…")
    }
    #[must_use]
    pub fn export_wav_as() -> &'static str {
        tr!("导出为 WAV…", "Export as WAV…")
    }
    #[must_use]
    pub fn export_audio_as() -> &'static str {
        tr!("导出标准音频…", "Export standard audio…")
    }
    #[must_use]
    pub fn export_editable_text() -> &'static str {
        tr!("导出可编辑文本…", "Export editable text…")
    }
    #[must_use]
    pub fn export_disasm_as() -> &'static str {
        tr!("导出反汇编文本…", "Export disassembly text…")
    }
    #[must_use]
    pub fn export_data_as() -> &'static str {
        tr!("导出数据表文本…", "Export data table…")
    }
    #[must_use]
    pub fn export_pairs_as() -> &'static str {
        tr!("导出双行文本（◇◆）…", "Export two-line text (◇◆)…")
    }
    #[must_use]
    pub fn export_frames_dir() -> &'static str {
        tr!("导出动画帧目录…", "Export frames folder…")
    }
    #[must_use]
    pub fn export_layers_dir() -> &'static str {
        tr!("导出可编辑图层目录…", "Export editable layers folder…")
    }
    #[must_use]
    pub fn export_psd() -> &'static str {
        tr!("导出为 Photoshop PSD…", "Export as Photoshop PSD…")
    }
    #[must_use]
    pub fn export_diff_dir() -> &'static str {
        tr!("导出差分切片目录…", "Export diff cutout folder…")
    }
    #[must_use]
    pub fn export_diff_merged_dir() -> &'static str {
        tr!("导出全画布合图差分目录…", "Export merged full-canvas diff folder…")
    }
    #[must_use]
    pub fn export_live2d_project() -> &'static str {
        tr!("导出 Live2D 模型工程目录…", "Export Live2D model project folder…")
    }
    #[must_use]
    pub fn export_moc3_toml() -> &'static str {
        tr!("导出可编辑 TOML…", "Export editable TOML…")
    }
    #[must_use]
    pub fn export_save_as() -> &'static str {
        tr!("导出存档数据…", "Export save data…")
    }
    #[must_use]
    pub fn export_save_dir() -> &'static str {
        tr!("导出存档目录…", "Export save folder…")
    }
    #[must_use]
    pub fn export_save_thumb() -> &'static str {
        tr!("导出存档缩略图…", "Export save thumbnail…")
    }
    #[must_use]
    pub fn export_config_as() -> &'static str {
        tr!("导出配置文本…", "Export configuration text…")
    }

    // 单条目交互写回 / 导入。
    #[must_use]
    pub fn replace_original() -> &'static str {
        tr!("替换为原文件…", "Replace with original file…")
    }
    #[must_use]
    pub fn replace_image() -> &'static str {
        tr!("用图片替换…", "Replace with image…")
    }
    #[must_use]
    pub fn replace_audio() -> &'static str {
        tr!("替换音频…", "Replace audio…")
    }
    #[must_use]
    pub fn replace_save_thumb() -> &'static str {
        tr!("替换存档缩略图…", "Replace save thumbnail…")
    }
    #[must_use]
    pub fn import_frames_dir() -> &'static str {
        tr!("从帧目录重建…", "Rebuild from frames folder…")
    }
    #[must_use]
    pub fn import_layers_dir() -> &'static str {
        tr!("导入图层目录…", "Import layers folder…")
    }
    #[must_use]
    pub fn import_psd() -> &'static str {
        tr!("导入 Photoshop PSD…", "Import Photoshop PSD…")
    }
    #[must_use]
    pub fn import_diff_dir() -> &'static str {
        tr!("导入差分目录…", "Import diff folder…")
    }
    #[must_use]
    pub fn import_live2d_project() -> &'static str {
        tr!("导入 Live2D 模型工程目录…", "Import Live2D model project folder…")
    }
    #[must_use]
    pub fn import_moc3_toml() -> &'static str {
        tr!("导入编辑后的 TOML…", "Import edited TOML…")
    }
    #[must_use]
    pub fn import_save_dir() -> &'static str {
        tr!("从存档目录写回…", "Import from save folder…")
    }
    #[must_use]
    pub fn add_member() -> &'static str {
        tr!("向封包添加成员…", "Add member to archive…")
    }
    #[must_use]
    pub fn add_member_dir() -> &'static str {
        tr!("向此目录添加成员…", "Add member to this folder…")
    }
    #[must_use]
    pub fn delete_member() -> &'static str {
        tr!("从封包删除此成员", "Delete member from archive")
    }
    #[must_use]
    pub fn delete_confirm() -> &'static str {
        tr!(
            "将从工作区的新封包中移除该成员（原游戏封包保持只读不受影响）。确定继续？",
            "This removes the member from the rebuilt archive in the work folder (the original game archive stays read-only). Continue?"
        )
    }
}

fn norm_menu_label(s: &str) -> String {
    s.trim().trim_end_matches('…').trim_end_matches("...").trim().to_lowercase()
}

fn valid_suggested_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.chars().any(|c| matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control())
}

fn repeats_object_name(title: &str, stem: &str) -> bool {
    if stem.is_empty() {
        return false;
    }
    // 文件名（含扩展名）不允许出现在标题中；无扩展名的普通目录名（如 `save` / `text`）只禁止前缀重复，避免误伤 `"Decode all saves"`。
    if stem.contains('.') { title.contains(stem) } else { title.starts_with(stem) }
}

/// 右键菜单工具通道校验（整游戏 `tools()` 与单条目 `item_tools()` 共用）：
/// 标题非空/无重复/无 `· ` 前缀/不重复对象名、`Write == danger`、`args` 非空且不含 `-g`/`--game`、非导出项 `produces == Other`。
pub fn check_tools(name: &str, tools: &[Tool]) -> anyhow::Result<()> {
    let mut seen = std::collections::HashSet::new();
    let stem = name.rsplit(['\\', '/']).next().unwrap_or(name);
    for t in tools {
        anyhow::ensure!(!t.title.trim().is_empty() && !t.args.is_empty(), "{name}: empty menu entry {:?}", t.title);
        anyhow::ensure!(seen.insert(norm_menu_label(&t.title)), "{name}: duplicate menu title {:?}", t.title);
        anyhow::ensure!(!t.title.contains(" · "), "{name}: menu title {:?} has a “· ” prefix", t.title);
        anyhow::ensure!(!repeats_object_name(&t.title, stem), "{name}: menu title {:?} repeats the object's name", t.title);
        anyhow::ensure!((t.section == Section::Write) == t.danger, "{name}: {:?} is in the write group without danger or the other way", t.title);
        anyhow::ensure!(t.section == Section::Export || t.produces == Produces::Other, "{name}: non-export tool {:?} sets produces={:?}", t.title, t.produces);
        anyhow::ensure!(!t.args.iter().any(|a| a == "-g" || a == "--game"), "{name}: tool {:?} args must not contain -g/--game", t.title);
        anyhow::ensure!(!t.title.ends_with('…') && !t.title.ends_with("..."), "{name}: CLI tool {:?} should not end with ellipsis", t.title);
    }
    Ok(())
}

/// 单项导出动作契约校验。
pub fn check_export_actions(item: &Item, actions: &[ExportAction]) -> anyhow::Result<()> {
    let mut seen_ids = std::collections::HashSet::new();
    let mut seen_labels = std::collections::HashSet::new();
    let mut raw_count = 0usize;
    let stem = item.name.rsplit(['\\', '/']).next().unwrap_or(&item.name);
    let missing = item.tag.origin.as_ref().is_some_and(|o| o.missing);
    let container = matches!(item.kind, ItemKind::Dir | ItemKind::Archive | ItemKind::Group);
    if missing {
        anyhow::ensure!(actions.is_empty(), "{}: missing placeholder must not expose export_actions: {actions:?}", item.name);
        return Ok(());
    }
    for a in actions {
        anyhow::ensure!(!a.id.trim().is_empty(), "{}: empty export action id", item.name);
        anyhow::ensure!(seen_ids.insert(a.id.as_str()), "{}: duplicate export action id {:?}", item.name, a.id);
        anyhow::ensure!(!a.label.trim().is_empty(), "{}: empty export action label for {:?}", item.name, a.id);
        anyhow::ensure!(seen_labels.insert(norm_menu_label(&a.label)), "{}: duplicate export action label {:?}", item.name, a.label);
        anyhow::ensure!(!a.label.contains(" · "), "{}: export label {:?} has a “· ” prefix", item.name, a.label);
        anyhow::ensure!(!repeats_object_name(&a.label, stem), "{}: export label {:?} repeats the object's name", item.name, a.label);
        anyhow::ensure!(a.label.ends_with('…'), "{}: export action {:?} ({:?}) must end with '…'", item.name, a.id, a.label);
        anyhow::ensure!(valid_suggested_name(&a.suggested_name), "{}: invalid suggested_name {:?} on {:?}", item.name, a.suggested_name, a.id);
        if a.role == ExportRole::Raw {
            raw_count += 1;
            anyhow::ensure!(a.id == action_id::EXPORT_RAW, "{}: ExportRole::Raw must use id {:?}", item.name, action_id::EXPORT_RAW);
            anyhow::ensure!(!container, "{}: container/archive must not expose Raw export action", item.name);
            anyhow::ensure!(item.tag.media != Media::Binary, "{}: Media::Binary must not expose Raw export action", item.name);
        } else {
            anyhow::ensure!(a.id != action_id::EXPORT_RAW, "{}: id {:?} must use ExportRole::Raw", item.name, action_id::EXPORT_RAW);
        }
    }
    anyhow::ensure!(raw_count <= 1, "{}: at most one ExportRole::Raw action allowed", item.name);
    Ok(())
}

/// 单项导入 / 写回动作契约校验。
pub fn check_import_actions(item: &Item, actions: &[ImportAction]) -> anyhow::Result<()> {
    let mut seen_ids = std::collections::HashSet::new();
    let mut seen_labels = std::collections::HashSet::new();
    let stem = item.name.rsplit(['\\', '/']).next().unwrap_or(&item.name);
    let missing = item.tag.origin.as_ref().is_some_and(|o| o.missing);
    if missing {
        anyhow::ensure!(actions.is_empty(), "{}: missing placeholder must not expose import_actions: {actions:?}", item.name);
        return Ok(());
    }
    for a in actions {
        anyhow::ensure!(!a.id.trim().is_empty(), "{}: empty import action id", item.name);
        anyhow::ensure!(seen_ids.insert(a.id.as_str()), "{}: duplicate import action id {:?}", item.name, a.id);
        anyhow::ensure!(!a.label.trim().is_empty(), "{}: empty import action label for {:?}", item.name, a.id);
        anyhow::ensure!(seen_labels.insert(norm_menu_label(&a.label)), "{}: duplicate import action label {:?}", item.name, a.label);
        anyhow::ensure!(!a.label.contains(" · "), "{}: import label {:?} has a “· ” prefix", item.name, a.label);
        anyhow::ensure!(!repeats_object_name(&a.label, stem), "{}: import label {:?} repeats the object's name", item.name, a.label);
        anyhow::ensure!(a.danger, "{}: import/write action {:?} must set danger = true", item.name, a.id);
        anyhow::ensure!(a.note.contains("→ workplace\\"), "{}: import action {:?} note {:?} must contain '→ workplace\\'", item.name, a.id, a.note);
        if a.needs_path {
            anyhow::ensure!(a.label.ends_with('…'), "{}: path-picking import action {:?} ({:?}) must end with '…'", item.name, a.id, a.label);
        } else {
            anyhow::ensure!(
                !a.label.ends_with('…') && !a.label.ends_with("..."),
                "{}: immediate import action {:?} ({:?}) must not end with ellipsis",
                item.name,
                a.id,
                a.label
            );
            anyhow::ensure!(!a.is_dir && a.extensions.is_empty(), "{}: immediate import action {:?} must not set is_dir or extensions", item.name, a.id);
        }
        if a.kind == ImportKind::Delete {
            anyhow::ensure!(a.confirm.as_deref().is_some_and(|c| !c.trim().is_empty()), "{}: delete action {:?} must provide confirm text", item.name, a.id);
        }
        for ext in &a.extensions {
            anyhow::ensure!(
                !ext.is_empty() && !ext.starts_with('.') && ext.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()),
                "{}: invalid extension filter {:?} on {:?}",
                item.name,
                ext,
                a.id
            );
        }
        if item.tag.media == Media::Binary && a.id == action_id::REPLACE_RAW {
            anyhow::bail!("{}: Media::Binary must not expose generic replace_raw", item.name);
        }
    }
    Ok(())
}

/// 单条目三通道（`item_tools` + `export_actions` + `import_actions`）联合契约校验。
pub fn check_item_menu(item: &Item, tools: &[Tool], exports: &[ExportAction], imports: &[ImportAction]) -> anyhow::Result<()> {
    let missing = item.tag.origin.as_ref().is_some_and(|o| o.missing);
    if missing {
        anyhow::ensure!(
            tools.is_empty() && exports.is_empty() && imports.is_empty(),
            "{}: missing placeholder must have empty menu across all channels",
            item.name
        );
        return Ok(());
    }
    check_tools(&item.name, tools)?;
    check_export_actions(item, exports)?;
    check_import_actions(item, imports)?;

    // 跨通道零可见标签碰撞校验（防止“静默吞并”或重复菜单项）。
    let mut visible = std::collections::HashSet::new();
    for a in exports {
        anyhow::ensure!(visible.insert(norm_menu_label(&a.label)), "{}: cross-channel duplicate export label {:?}", item.name, a.label);
    }
    for t in tools {
        anyhow::ensure!(visible.insert(norm_menu_label(&t.title)), "{}: cross-channel label collision with tool {:?}", item.name, t.title);
    }
    for a in imports {
        anyhow::ensure!(visible.insert(norm_menu_label(&a.label)), "{}: cross-channel label collision with import {:?}", item.name, a.label);
    }
    Ok(())
}

/// 中英双语同构与契约全量校验：自动在中文与英文界面下各运行一次 `fetch`，核对两边结构 100% 同构且均满足 `check_item_menu`。
pub fn check_item_menu_bilingual<F>(item: &Item, mut fetch: F) -> anyhow::Result<()>
where
    F: FnMut() -> (Vec<Tool>, Vec<ExportAction>, Vec<ImportAction>),
{
    let (zh_tools, zh_exp, zh_imp) = crate::i18n::with_zh(true, || {
        let res = fetch();
        check_item_menu(item, &res.0, &res.1, &res.2).map(|()| res)
    })?;

    let (en_tools, en_exp, en_imp) = crate::i18n::with_zh(false, || {
        let res = fetch();
        check_item_menu(item, &res.0, &res.1, &res.2).map(|()| res)
    })?;

    anyhow::ensure!(zh_tools.len() == en_tools.len(), "{}: ZH/EN item_tools count mismatch ({} vs {})", item.name, zh_tools.len(), en_tools.len());
    for (z, e) in zh_tools.iter().zip(&en_tools) {
        anyhow::ensure!(
            (z.section, z.danger, z.produces, &z.args) == (e.section, e.danger, e.produces, &e.args),
            "{}: ZH/EN tool structural mismatch ({:?} vs {:?})",
            item.name,
            z.title,
            e.title
        );
    }
    anyhow::ensure!(zh_exp.len() == en_exp.len(), "{}: ZH/EN export_actions count mismatch ({} vs {})", item.name, zh_exp.len(), en_exp.len());
    for (z, e) in zh_exp.iter().zip(&en_exp) {
        anyhow::ensure!(
            (&z.id, z.is_dir, z.role, z.produces, &z.suggested_name) == (&e.id, e.is_dir, e.role, e.produces, &e.suggested_name),
            "{}: ZH/EN export_action structural mismatch ({:?} vs {:?})",
            item.name,
            z.id,
            e.id
        );
    }
    anyhow::ensure!(zh_imp.len() == en_imp.len(), "{}: ZH/EN import_actions count mismatch ({} vs {})", item.name, zh_imp.len(), en_imp.len());
    for (z, e) in zh_imp.iter().zip(&en_imp) {
        anyhow::ensure!(
            (&z.id, z.is_dir, z.needs_path, &z.extensions, z.kind, z.danger, z.confirm.is_some())
                == (&e.id, e.is_dir, e.needs_path, &e.extensions, e.kind, e.danger, e.confirm.is_some()),
            "{}: ZH/EN import_action structural mismatch ({:?} vs {:?})",
            item.name,
            z.id,
            e.id
        );
    }
    Ok(())
}

/// 单个引擎专有设置项：在设置窗口中以卡片展示，保存于 `browser.toml` 的 `[engine.<id>]` 下。
#[derive(Debug, Clone)]
pub struct SettingField {
    pub key: &'static str,
    pub title: String,
    pub note: String,
    pub kind: SettingKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SettingKind {
    Bool {
        default: bool,
    },
    /// 单选列表 `(值, 标签)`；值 `""` 通常表示“自动”。
    Choice {
        options: Vec<(String, String)>,
        default: String,
    },
    Number {
        min: i64,
        max: i64,
        default: i64,
    },
}

/// 引擎当前设置值表（缺失键取字段默认值）。
pub type EngineSettings = toml::Table;

/// 每个引擎共享的两个全局文本编码设置键（字符串；空值表示使用引擎默认规则）。
pub const ENCODING_KEYS: [&str; 2] = ["read_encoding", "write_encoding"];

/// 读取浏览器配置文件（`%APPDATA%\vnab\browser.toml`）为 TOML 表：文件不存在返回空表；
/// 无法读取或 TOML 语法无效时报错。
pub fn browser_settings() -> anyhow::Result<toml::Table> {
    use anyhow::Context as _;
    let path = crate::fsx::settings_file("browser.toml")?;
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(toml::Table::new()),
        Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取设置文件 {}", "cannot read the settings file {}", path.display()))),
    };
    toml::from_str(&text).with_context(|| trf!("设置文件 {} 已损坏", "the settings file {} is broken", path.display()))
}

/// 组装各前端传入引擎的设置表：取配置文件中的 `[engine.<id>]` 并补入两个全局编码键
/// （[`ENCODING_KEYS`]，未设置时为空串）；值类型错误时报错。
pub fn engine_settings(file: &toml::Table, id: &str) -> anyhow::Result<EngineSettings> {
    let bad = |what: &str| anyhow::anyhow!("{}", trf!("设置文件里的 {what} 类型不对", "{what} in the settings file has the wrong type"));
    let mut out = match file.get("engine").map(|e| e.as_table().ok_or_else(|| bad("engine"))).transpose()?.and_then(|e| e.get(id)) {
        Some(t) => t.as_table().cloned().ok_or_else(|| bad(&format!("engine.{id}")))?,
        None => EngineSettings::new(),
    };
    for key in ENCODING_KEYS {
        let v = match file.get(key) {
            Some(v) => v.as_str().ok_or_else(|| bad(key))?.to_owned(),
            None => String::new(),
        };
        out.insert(key.into(), toml::Value::String(v));
    }
    Ok(out)
}

/// 对照字段定义校验引擎设置值：类型不符、选项不在枚举内、数值越界均报错并指明键名。
/// 宿主在向插件传参前调用此校验，因此下方 `setting_*` 读取器仅需处理缺失键（回退默认值）。
/// 未在字段表中声明的键默认忽略，但全局编码键必须为字符串。
pub fn check_settings(fields: &[SettingField], s: &EngineSettings) -> anyhow::Result<()> {
    let bad = |key: &str, v: &toml::Value, want: String| {
        anyhow::anyhow!("{}", trf!("设置 {key} 的值 {v} 不对：应当是{want}", "setting {key} = {v} is invalid: expected {want}"))
    };
    for key in ENCODING_KEYS {
        if let Some(v) = s.get(key).filter(|v| !v.is_str()) {
            return Err(bad(key, v, tr!("文字（编码名）", "a string (an encoding name)").to_owned()));
        }
    }
    // 宿主给的全局开关。
    for key in [VIRTUAL_PATHS, FILL_DIFF] {
        if let Some(v) = s.get(key).filter(|v| !v.is_bool()) {
            return Err(bad(key, v, tr!(" true 或 false", "true or false").to_owned()));
        }
    }
    for f in fields {
        let Some(v) = s.get(f.key) else { continue };
        match &f.kind {
            SettingKind::Bool { .. } if !v.is_bool() => return Err(bad(f.key, v, tr!(" true 或 false", "true or false").to_owned())),
            SettingKind::Choice { options, .. } if !v.as_str().is_some_and(|x| options.iter().any(|o| o.0 == x)) => {
                let list: Vec<String> = options.iter().map(|o| format!("\"{}\"", o.0)).collect();
                return Err(bad(f.key, v, trf!("其中之一：{}", "one of {}", list.join(", "))));
            }
            SettingKind::Number { min, max, .. } if !v.as_integer().is_some_and(|n| (*min..=*max).contains(&n)) => {
                return Err(bad(f.key, v, trf!(" {min} 到 {max} 的整数", "an integer from {min} to {max}")));
            }
            _ => {}
        }
    }
    Ok(())
}

/// 读取布尔设置项（缺失时返回默认值）。
#[must_use]
pub fn setting_bool(s: &EngineSettings, key: &str, default: bool) -> bool {
    s.get(key).and_then(toml::Value::as_bool).unwrap_or(default)
}

/// 读取字符串设置项（缺失时返回默认值）。
#[must_use]
pub fn setting_str<'a>(s: &'a EngineSettings, key: &str, default: &'a str) -> &'a str {
    s.get(key).and_then(toml::Value::as_str).unwrap_or(default)
}

/// 读取整数设置项（缺失时返回默认值）。
#[must_use]
pub fn setting_int(s: &EngineSettings, key: &str, default: i64) -> i64 {
    s.get(key).and_then(toml::Value::as_integer).unwrap_or(default)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broken_frames_are_errors() {
        let f = |channels: u8, n: usize| Frame { width: 2, height: 1, channels, pixels: vec![7; n], delay_ms: 0 };
        assert_eq!(f(3, 6).to_rgba().unwrap(), [7, 7, 7, 255, 7, 7, 7, 255]);
        assert_eq!(f(2, 4).to_rgba().unwrap(), [7, 7, 7, 7, 7, 7, 7, 7]);
        assert_eq!(f(1, 2).to_rgba().unwrap().len(), 8);
        assert!(f(3, 5).to_rgba().is_err() && f(4, 9).to_rgba().is_err() && f(5, 10).to_rgba().is_err() && f(0, 0).to_rgba().is_err());
    }

    struct Flat;

    impl LayerSource for Flat {
        fn compose(&self, _: &[bool]) -> anyhow::Result<Frame> {
            Ok(Frame { width: 1, height: 1, channels: 1, pixels: vec![0], delay_ms: 0 })
        }

        fn layer(&self, _: usize) -> anyhow::Result<Frame> {
            anyhow::bail!("no")
        }
    }

    fn layer(name: &str, parent: Option<usize>, group: bool, visible: bool) -> LayerInfo {
        LayerInfo {
            name: name.into(),
            parent,
            group,
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            opacity: 255,
            visible,
            blend: "normal".into(),
            blend_title: "Normal".into(),
            pixels: !group,
            note: None,
            label: None,
            exclusive: false,
            props: Vec::new(),
            placeholder: false,
        }
    }

    fn layered(layers: Vec<LayerInfo>) -> Layered {
        let composite = Frame { width: 1, height: 1, channels: 1, pixels: vec![0], delay_ms: 0 };
        Layered { width: 1, height: 1, layers, composite, source: Arc::new(Flat), export_dir: None }
    }

    #[test]
    fn layer_tree_and_solo() {
        // 列表次序：组里的层可以写在组前面；显示次序是组后面紧跟它里面的层。
        let l = layered(vec![
            layer("a", Some(2), false, false),
            layer("b", Some(3), true, true),
            layer("组", None, true, false),
            layer("内组", Some(2), true, true),
            layer("c", None, false, true),
            layer("d", Some(1), false, true),
        ]);
        l.check().unwrap();
        assert_eq!(l.tree().rows(), [(2, 0), (0, 1), (3, 1), (1, 2), (5, 3), (4, 0)]);
        assert_eq!(l.tree().ancestors(5), [1, 3, 2]);
        assert!(l.tree().inside(5, 2) && !l.tree().inside(4, 2));
        assert_eq!(l.own(), [false, true, false, true, true, true]);
        // 只显示 a：它和它的组显示，别的隐藏；只显示组 b：里面的 d 保持原样。
        assert_eq!(l.tree().solo(&l.own(), 0), [true, false, true, false, false, false]);
        assert_eq!(l.tree().solo(&l.own(), 1), [false, true, true, true, false, true]);
        assert_eq!(l.tree().solo(&[false; 6], 1), [false, true, true, true, false, false]);
        assert_eq!(Body::Layered(l.clone()).frames().map(<[Frame]>::len), Some(1));
        // 点眼睛：普通层组里只换这一层；互相替换的层组里点亮一层，同组别的熄灭，熄灭不连带。
        assert_eq!(l.tree().show(&l.own(), 0, true), [true, true, false, true, true, true]);
        let mut x = l.clone();
        x.layers[2].exclusive = true;
        assert_eq!(x.tree().show(&x.own(), 0, true), [true, true, false, false, true, true]);
        assert_eq!(x.tree().show(&x.own(), 3, false), [false, true, false, false, true, true]);
        // 组不是组、越界、绕圈、合成图不是画布大小都报错。
        for bad in [
            layered(vec![layer("x", Some(1), false, true), layer("y", None, false, true)]),
            layered(vec![layer("x", Some(7), false, true)]),
            layered(vec![layer("x", Some(1), true, true), layer("y", Some(0), true, true)]),
        ] {
            assert!(bad.check().is_err());
        }
        let mut big = layered(Vec::new());
        big.width = 2;
        assert!(big.check().is_err());
    }

    #[test]
    fn settings_of_the_wrong_type_are_errors() {
        let field = |key: &'static str, kind: SettingKind| SettingField { key, title: String::new(), note: String::new(), kind };
        let fields = [
            field("on", SettingKind::Bool { default: true }),
            field("pick", SettingKind::Choice { options: vec![("a".into(), "A".into())], default: "a".into() }),
            field("n", SettingKind::Number { min: 1, max: 9, default: 3 }),
        ];
        let table = |t: &str| -> EngineSettings { toml::from_str(t).unwrap() };
        assert!(check_settings(&fields, &table("on = false\npick = \"a\"\nn = 9\nread_encoding = \"\"\nother = 1")).is_ok());
        for bad in ["on = 1", "pick = \"b\"", "pick = 1", "n = 10", "n = \"3\"", "read_encoding = 932", "write_encoding = false"] {
            let e = check_settings(&fields, &table(bad)).unwrap_err().to_string();
            assert!(e.contains(bad.split(' ').next().unwrap()), "{bad}: {e}");
        }
    }

    #[test]
    fn engine_settings_come_with_the_encodings() {
        let file: toml::Table = toml::from_str("read_encoding = \"gbk\"\n[engine.x]\ngroup = true\n").unwrap();
        let s = engine_settings(&file, "x").unwrap();
        assert_eq!((s["group"].as_bool(), s["read_encoding"].as_str(), s["write_encoding"].as_str()), (Some(true), Some("gbk"), Some("")));
        assert_eq!(engine_settings(&file, "y").unwrap().len(), 2);
        for bad in ["read_encoding = 932", "engine = 1", "[engine]\nx = 1"] {
            assert!(engine_settings(&toml::from_str(bad).unwrap(), "x").is_err(), "{bad}");
        }
    }

    #[test]
    fn frame_pixel_rgba_and_short_own_show() {
        let rgba = Frame { width: 2, height: 1, channels: 4, pixels: vec![1, 2, 3, 4, 5, 6, 7, 8], delay_ms: 0 };
        assert_eq!(rgba.pixel_rgba(0, 0), Some([1, 2, 3, 4]));
        assert_eq!(rgba.pixel_rgba(1, 0), Some([5, 6, 7, 8]));
        assert_eq!(rgba.pixel_rgba(2, 0), None);
        assert_eq!(rgba.pixel_rgba(0, 1), None);
        let rgb = Frame { width: 1, height: 1, channels: 3, pixels: vec![10, 20, 30], delay_ms: 0 };
        assert_eq!(rgb.pixel_rgba(0, 0), Some([10, 20, 30, 255]));
        let ga = Frame { width: 1, height: 1, channels: 2, pixels: vec![40, 128], delay_ms: 0 };
        assert_eq!(ga.pixel_rgba(0, 0), Some([40, 40, 40, 128]));
        let gray = Frame { width: 1, height: 1, channels: 1, pixels: vec![77], delay_ms: 0 };
        assert_eq!(gray.pixel_rgba(0, 0), Some([77, 77, 77, 255]));
        let broken = Frame { width: 2, height: 2, channels: 4, pixels: vec![0; 4], delay_ms: 0 };
        assert_eq!(broken.pixel_rgba(0, 0), None);

        // `LayerTree::show` 收到较短的 `own` 切片时不得 panic。
        let mut g = LayerInfo {
            name: "g".into(),
            parent: None,
            group: true,
            left: 0,
            top: 0,
            width: 1,
            height: 1,
            opacity: 255,
            visible: true,
            blend: String::new(),
            blend_title: String::new(),
            pixels: false,
            note: None,
            label: None,
            exclusive: true,
            props: Vec::new(),
            placeholder: false,
        };
        let mut a = g.clone();
        a.name = "a".into();
        a.parent = Some(0);
        a.group = false;
        a.exclusive = false;
        let mut b = a.clone();
        b.name = "b".into();
        g.visible = true;
        let layers = [g, a, b];
        let tree = LayerTree(&layers);
        assert_eq!(tree.show(&[true, false], 1, true), [true, true]);
    }

    #[test]
    fn origin_update_and_merge_helpers() {
        let changed = Origin::update("patch.arc", false);
        assert_eq!(changed.label, "update");
        assert_eq!(changed.detail, "patch.arc");
        assert!(!changed.missing);
        assert!(!changed.is_update_same());

        let same = Origin::update("patch.arc", true);
        assert_eq!(same.label, tr!("update · 同原版", "update · same"));
        assert_eq!(same.detail, format!("patch.arc{}", tr!("（与原版内容一致）", " (identical to original)")));
        assert!(!same.missing);
        assert!(same.is_update_same());

        let prev = Origin { label: "来源标签".into(), detail: "source".into(), missing: true };
        let merged_same = Origin::merge_update(prev.clone(), "patch.arc", true);
        assert_eq!(merged_same.label, format!("来源标签 · {}", tr!("update · 同原版", "update · same")));
        assert_eq!(merged_same.detail, format!("source\nupdate：patch.arc{}", tr!("（与原版内容一致）", " (identical to original)")));
        assert!(merged_same.missing);
        assert!(merged_same.is_update_same());

        let merged_diff = Origin::merge_update(Origin { missing: false, ..prev }, "patch.arc", false);
        assert_eq!(merged_diff.label, "来源标签 · update");
        assert_eq!(merged_diff.detail, "source\nupdate：patch.arc");
        assert!(!merged_diff.missing);
        assert!(!merged_diff.is_update_same());

        assert!(Origin { label: "update · 同原版".into(), detail: String::new(), missing: false }.is_update_same());
        assert!(Origin { label: "extra · update · same".into(), detail: String::new(), missing: false }.is_update_same());
        assert!(!Origin { label: "update".into(), detail: String::new(), missing: false }.is_update_same());
    }

    #[test]
    fn check_item_menu_enforces_contracts_and_bilingual_parity() {
        let img = Item {
            name: "cg01.tlg".into(),
            kind: ItemKind::File,
            size: 64,
            count: None,
            time: 0,
            loc: Loc::Path(PathBuf::from("cg01.tlg")),
            tag: Tag::media(Media::Image),
        };
        check_item_menu_bilingual(&img, || {
            (
                vec![],
                vec![
                    ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), "cg01.png").produces(Produces::Png),
                    ExportAction::raw("cg01.tlg"),
                ],
                vec![
                    ImportAction::replace(action_id::REPLACE_IMAGE, words::replace_image(), words::into_archive_out_dir()).extensions(["png"]),
                    ImportAction::replace_raw(words::into_archive_out_dir()),
                    ImportAction::delete(words::into_archive_out_dir()),
                ],
            )
        })
        .unwrap();

        // Cross-channel label collision (`导出为 PNG…` vs tool `导出为 PNG`) must fail.
        let dup_tool = vec![Tool::new(words::export_png_as().trim_end_matches('…'), words::into_archive_out_dir(), vec!["pic".into()]).produces(Produces::Png)];
        let dup_exp = vec![ExportAction::canonical(action_id::EXPORT_EDITABLE, words::export_png_as(), "cg01.png").produces(Produces::Png)];
        assert!(check_item_menu(&img, &dup_tool, &dup_exp, &[]).is_err());

        // 缺失占位条目在所有通道上均应返回空菜单。
        let mut missing = img.clone();
        missing.tag.origin = Some(Origin { label: "missing".into(), detail: "test".into(), missing: true });
        assert!(check_item_menu(&missing, &[], &[ExportAction::raw("cg01.tlg")], &[]).is_err());
        assert!(check_item_menu(&missing, &[], &[], &[]).is_ok());

        // 二进制 EXE 不得暴露通用原始导出或 replace_raw。
        let exe = Item { name: "game.exe".into(), tag: Tag::media(Media::Binary), ..img.clone() };
        assert!(check_item_menu(&exe, &[], &[ExportAction::raw("game.exe")], &[]).is_err());
        assert!(check_item_menu(&exe, &[], &[], &[ImportAction::replace_raw(words::into_archive_out_dir())]).is_err());

        // 封包条目不得暴露 ExportRole::Raw。
        let arc = Item { name: "data.ypf".into(), kind: ItemKind::Archive, tag: Tag::default(), ..img };
        assert!(check_item_menu(&arc, &[], &[ExportAction::raw("data.ypf")], &[]).is_err());
    }
}
