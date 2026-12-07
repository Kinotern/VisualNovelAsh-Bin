# 浏览模型与 VFS

`browse.rs` 定义所有前端与引擎插件共享的引擎无关浏览模型：位置（`Loc`）、列表项（`Item`）、已加载内容（`Content`）及其主体（`Body`），以及菜单、设置、动作三套契约。`engine.rs` 在此之上定义 `Engine` / `Game` 接口与目录识别流程；`tree.rs` 提供结构树，`inspect.rs` 提供元数据报告。

> 代码位置：`crates/vnab-core/src/browse.rs`、`crates/vnab-core/src/engine.rs`、`crates/vnab-core/src/tree.rs`、`crates/vnab-core/src/inspect.rs`

## 1. 位置：`Loc` 与 `EngineLoc`

`Loc` 只有两个变体（`crates/vnab-core/src/browse.rs:38-42`）：

| 变体 | 承载 | 由谁产生 |
| --- | --- | --- |
| `Path(PathBuf)` | 宿主磁盘上的真实路径（游戏根目录及其磁盘子目录、工作目录） | 宿主自己构造；`Game::children` 遇到磁盘目录时原样返回 |
| `Engine(Arc<dyn EngineLoc>)` | 引擎自定义位置：封包、封包内目录、封包内条目、虚拟分组 | 插件的 `Game::children` / `Game::load` 参数 |

`EngineLoc` 是插件侧必须实现的 trait（`browse.rs:13-35`），宿主只经下列通用方法访问，不认识具体类型：

| 方法 | 语义 |
| --- | --- |
| `key()` | 唯一键，文件未变化时保持稳定（宿主据此去重、缓存） |
| `cache_key()` | 缓存键，默认等于 `key()`；底层文件变化时插件应让它变 |
| `name()` | 路径风格的显示名（如 `bgm.arc\op.ogg`） |
| `file_name()` | 路径最后一段 |
| `raw_name()` | 原始字节对应的文件名；条目以别称展示时覆盖，默认等于 `file_name()` |
| `is_container()` | 是否是可展开列举的容器（类目录），而非可预览文件 |
| `game_root()` | 所属游戏根目录 |
| `read()` | 读取**已解密 / 解码**的原始字节 |
| `as_any()` | 供宿主 `Loc::engine::<T>()` 向下转型 |

`Loc` 上的便捷方法：`key`、`cache_key`、`name`、`file_name`、`raw_name`、`read`、`engine::<T>()`、`engine_is_container`（`browse.rs:50-117`）。两点值得注意：

- `Loc::Path` 的 `cache_key` 组合了「路径 + 修改时间纳秒」，元数据读不到时时间记为 `0`（`browse.rs:60-69`）。
- `Loc::Path::read` 走 `crate::fsx::read`，即统一套错误上下文（`browse.rs:96-101`）。

## 2. 列表项：`Item` 与 `Tag`

`Item`（`browse.rs:129-141`）：

| 字段 | 类型 | 含义 |
| --- | --- | --- |
| `name` | `String` | 显示名（封包内可能是 `dir/file.ext` 形式） |
| `kind` | `ItemKind` | 见下表 |
| `size` | `u64` | 字节数；目录 / 封包通常为 0 |
| `count` | `Option<usize>` | 已知子项数（目录 / 封包） |
| `time` | `i64` | 排序用时间戳，越大越新，未知为 0 |
| `loc` | `Loc` | 打开它时传给 `Game::load` / `Game::children` 的位置 |
| `tag` | `Tag` | 引擎在列举时给出的旁证 |

`ItemKind` 四个变体（`browse.rs:119-126`）：`Dir`；`Archive`；`Group`（工具构造的虚拟分组目录，原封包内并无该目录）；`File`。

`Tag`（`browse.rs:214-242`）由三部分组成：

| 字段 | 类型 | 填充者与含义 |
| --- | --- | --- |
| `media` | `Media` | 引擎列举时给出，决定菜单给不给「导出为 PNG / WAV / UTF-8 文本」等转换项，与是否预览过无关 |
| `refs` | `Refs` | 引擎按自己的引用关系算：`Used` / `Unused`（界面淡化，开启「隐藏未引用的文件」时不列出）/ `Unknown`（算不出，不猜） |
| `origin` | `Option<Origin>` | 条目来源说明，如 `update` / `update · 同原版` |
| `hashed` | `bool` | 名字是未恢复的哈希：界面淡色显示、悬停写明，不猜名字 |

`Media`（`browse.rs:144-160`）：`Unknown`（默认，菜单不给转换项）、`Image`、`Audio`、`Video`、`Text`（本来就是文字）、`Script`（二进制脚本，文字形式是反汇编 / 反编译）、`Data`（二进制数据表）、`Binary`（程序、DLL、不认识的二进制）。

`Origin`（`browse.rs:173-211`）承载 `label`（行尾短标签）、`detail`（悬停说明：来源封包或路径）、`missing`（游戏里找不到，这一行只是占位，读它报「缺失」）；`Origin::update` / `merge_update` / `is_update_same` 是 update 封包的标准写法。

## 3. 内容：`Content` 与 `Body`

`Content` 是 `Game::load` 的返回值，表示「已加载完成的预览」（`browse.rs:845-868`）：

| 字段 | 类型 | 含义 / 谁填 |
| --- | --- | --- |
| `key` | `String` | 对应 `Loc::key()`，宿主用它判断是否同一项 |
| `name` | `String` | 显示名 |
| `bytes` | `Arc<Vec<u8>>` | 原始（已解码）字节，供「导出原件」使用；引擎填 |
| `info` | `String` | 单行摘要（格式、尺寸、时长），由 `info_line` 拼出 |
| `notes` | `Vec<String>` | 属性区一行一项；`prop` / `prop_hint` 写「标签\t值[\t悬停]」，其余是整句说明 |
| `body` | `Body` | 见下表 |
| `edit` | `Option<Edit>` | 文本类的保存与回编方案；`None` 表示只读 |
| `merged` | `Option<Box<Merged>>` | 拼合差分的整图（差分图层叠上底图与其余默认图层），由引擎填 |
| `diff` | `Option<Box<TextDiff>>` | 文本 / 脚本相对被替换原版的差异 |
| `inspect` | `Option<Box<InspectReport>>` | 结构化元数据报告 |

`Body` 的 8 个变体逐个说明（`browse.rs:760-821`）：

| 变体 | 承载什么 | 由谁填充 / 附加 |
| --- | --- | --- |
| `Image(Vec<Frame>)` | 静图单帧或按各帧 `delay_ms` 播放的帧序列 | 引擎解码；`Frame` 见 §4 |
| `Layered(Layered)` | 分层图：画布、图层树、按文件写的显隐合成好的整图，以及重新合成 / 取单层的 `LayerSource` | 引擎；宿主渲染图层面板 |
| `Live2d(Live2d)` | Live2D 模型包：原始字节、马赛克参数、预乘标记、导出目录 | 引擎；解析与渲染在 `vnab-model` |
| `Animation { frames, anim }` | 带独立播放程序的动画：帧表、空白步、tick 频率、循环控制 | 引擎 |
| `Audio(Arc<Audio>)` | 解码后的采样数据 | 引擎（可经 `media::decode_audio` 由宿主代解码） |
| `Text { lines, table, tree, syntax }` | 按行浏览 / 编辑的文本：行、可选表格视图、可选结构树、着色提示 | 引擎；`Body::text` 会自动由表格建树并推断语法 |
| `Video(MovieSource)` | 视频播放源（文件 / 区间 / 内存 / 按需打开 / 配乐） | 引擎；播放由 `vnab-media` 的 FFmpeg |
| `Info(Vec<String>)` | 只展示说明文本行（无预览体） | 引擎 |

`Body` 上的辅助方法：`text`、`text_with_tree`、`with_syntax`、`frames`（图片类帧的来源：`Image` / `Animation` 各帧，`Layered` 的合成图，其余 `None`）（`browse.rs:787-821`）。

`Content` 上两个宿主行为：

- `for_preview(fill_diff)`：仅当全局设置「预览时拼合差分」开着、当前是 `Image` / `Animation` 且 `merged` 带帧时，用整图替换 `info` / `notes` / `body`；字节、名字、编辑方式不变（`browse.rs:900-916`）。文本定义文件或分层图保留双视图供前端切页签。
- `with_inspect` / `merge_inspect`：空报告不附加，非空时按 `MetaSection::id` 合并（`browse.rs:918-935`）。

### 3.1 `Edit`：可编辑文本的保存与回编

| 字段 | 含义 |
| --- | --- |
| `saved` | 编辑后文本的保存路径（普通脚本为工作副本；PE 内嵌为输出的 exe / DLL，均在工作目录内） |
| `kind` | 引擎专有回编标识，对前端透明 |
| `game` | 可选游戏根 |

`Edit::is_embedded()` 判断 `kind` 是否以 `EDIT_KIND_EMBEDDED_PREFIX = "embedded:"` 开头，即「保存即直接回写输出可执行文件」（`browse.rs:823-843`）。

## 4. 媒体与表格的公共结构

| 类型 | 内容 | 位置 |
| --- | --- | --- |
| `Frame` | `width` / `height` / `channels`（1、3、4，另支持 2 = 灰度+Alpha）/ `pixels`（8 bit，自顶向下）/ `delay_ms`（0 = 静图） | `browse.rs:280-348` |
| `Frame::check` | 通道 1–4 且像素缓冲恰为 `w×h×ch`，否则报错，不回退为全黑 | `browse.rs:291-309` |
| `Frame::to_rgba` / `pixel_rgba` | 展开为 RGBA8；后者 O(1) 零分配、越界或帧不完整返回 `None` | `browse.rs:311-347` |
| `Audio` | `rate`、`channels: Vec<Vec<f32>>`（每声道一列，-1..1）、`loop_range: Option<(u64, u64)>` | `browse.rs:350-369` |
| `Table` / `Row` / `TableKind` | 固定五列（`Script`：偏移 / 标签 / 指令 / 参数 / 原文·注释；`Kv`：行 / 节 / 键 / 值 / 注释；`Message`：编号 / 种类 / 占位 / 原文◇ / 译文◆）或 `Grid` 自定义列 | `browse.rs:371-442` |
| `MovieSource` | `File`、`Range{path,offset,len}`、`Bytes`、`Open(MovieOpener)`、`WithAudio`、`Scored`（无音轨 + 多个候选配乐） | `browse.rs:444-519` |
| `Animation` / `AnimStep` | 步骤表 + `ticks_per_second` + `looping` + `loop_from`（循环重启的步骤索引） | `browse.rs:482-499` |
| `TextSyntax` | 10 种着色提示：`Auto`、`Plain`、`CStyle`、`ValueTree`、`Config`、`Disasm`、`LineCmd`、`TagScript`、`Json`、`Xml` | `browse.rs:725-749` |
| `Live2d` | `bytes`、`mosaic_tag`、`mosaic_cell`、`premultiplied`、`export_dir` | `browse.rs:715-723` |

`TextSyntax` 由表格类别自动推断：`Script → Disasm`、`Kv → Config`、`Message → Plain`、`Grid` / 无表格 → `Auto`（`browse.rs:751-758`）。

### 4.1 分层图：`LayerInfo` / `LayerSource` / `Layered` / `LayerTree`

`LayerInfo`（`browse.rs:521-558`）描述一层或一个层组：`name`、`parent`（所在层组下标，`None` 为最上级）、`group`、`left` / `top`（左上角，可在画布外）、`width` / `height`、`opacity`（0–255）、`visible`（文件中写的自身默认显隐）、`blend`（引擎的混合模式名）、`blend_title`（Photoshop 对应叫法，按界面语言）、`pixels`（有无自己的像素）、`note`、`label`、`exclusive`（层组内互斥，一次只显示一层）、`props`（引擎读出的其它属性，含不认识的字段原样保留）、`placeholder`（纯定位 / 占位矩形层）。

合成与单层像素都回到引擎：`LayerSource::compose(&[bool]) -> Frame`、`LayerSource::layer(usize) -> Frame`（`browse.rs:560-568`）。`Layered` 持有画布尺寸、图层表、已合成整图、来源与默认导出目录（`browse.rs:570-637`）；`Layered::check()` 校验合成图等于画布、层组下标真实存在且是层组、不绕圈（`browse.rs:596-624`）。

`LayerTree`（`browse.rs:639-713`）把树规则集中一份，`Layered` 与只有图层列表的命令行共用：

| 方法 | 语义 |
| --- | --- |
| `ancestors(i)` | 上级层组，从近到远 |
| `inside(i, group)` | 是否在层组 `group` 内（任意层级） |
| `rows()` | 树形显示次序 `(下标, 深度)`：最上级照列表次序，层组后紧跟其成员 |
| `solo(own, i)` | Photoshop 的 Alt+点眼睛：只显示这一层与各级层组，其内部层保持原样，其余隐藏 |
| `show(own, i, on)` | 点眼睛；在互斥层组里点亮一层时同组其余层熄灭（熄灭不连带） |

## 5. 设置：`EngineSettings` / `SettingField`

| 项 | 说明 | 位置 |
| --- | --- | --- |
| `EngineSettings = toml::Table` | 引擎当前设置值表，缺失键取字段默认值 | `browse.rs:1754-1755` |
| `SettingField` | `key`、`title`、`note`、`kind`（`Bool{default}` / `Choice{options, default}` / `Number{min,max,default}`），在设置窗口以卡片展示，存于 `browser.toml` 的 `[engine.<id>]` 下 | `browse.rs:1728-1752` |
| `ENCODING_KEYS` | `["read_encoding", "write_encoding"]`，空串表示用引擎默认规则 | `browse.rs:1757-1758` |
| `VIRTUAL_PATHS` | `"virtual_paths"`：开着时游戏目录列出合并全部封包、算上 update 后引擎看到的资源；表里没有即关 | `browse.rs:259-267` |
| `FILL_DIFF` | `"fill_diff"`：预览时是否用 `Content::merged` 顶替；表里没有即开；**由宿主读**，引擎不读 | `browse.rs:269-278` |
| `browser_settings()` | 读 `%APPDATA%\vnab\browser.toml`；文件不存在返回空表，语法坏 / 读不了报错 | `browse.rs:1760-1771` |
| `engine_settings(file, id)` | 取 `[engine.<id>]` 并补入两个编码键（未设置时空串），类型错报错 | `browse.rs:1773-1789` |
| `check_settings(fields, s)` | 类型、选项枚举、数值范围校验；`VIRTUAL_PATHS` / `FILL_DIFF` 必须是 bool，编码键必须是字符串；未声明的键忽略 | `browse.rs:1791-1824` |
| `setting_bool` / `setting_str` / `setting_int` | 缺失键回退默认值的读取器（宿主已先行 `check_settings`，故此处只处理缺失） | `browse.rs:1826-1842` |

## 6. 菜单与动作：`Tool` / `ExportAction` / `ImportAction`

`Tool` 是「游戏工具菜单」条目，实际上就是在进程内执行与命令行一致的命令（`browse.rs:937-1017`）：

| 字段 | 含义 |
| --- | --- |
| `group` | 顶栏「工具 ▾」里的组名 |
| `title` | 菜单标题（不带对象名，用词照 `words`） |
| `note` | 输出位置（`→ workplace\archive\out`），菜单里灰色显示在标题右 |
| `args` | 引擎 ID 之后的命令参数 |
| `section` | `Export`（只读导出，默认）/ `Write`（写回）/ `Info`（看信息） |
| `danger` | 会改东西：单独一组、标成危险 |
| `produces` | `Other` / `Original` / `Png` / `Wav` / `Text` / `Pairs`；宿主据此不再给同义通用导出 |

`ExportAction`（单项导出，`browse.rs:1060-1135`）由 `id`、`label`、`note`、`suggested_name`、`is_dir`、`role`、`produces` 组成；`ExportRole`（`browse.rs:1049-1059`）三态：`Canonical`（首选可编辑导出，排最前）、`Secondary`（次选专项导出）、`Raw`（原始字节导出，宿主归位到「导出原文件…」统一槽位）。构造函数 `raw` / `canonical` / `secondary` 已把 `id`、`label`、`role`、`produces` 绑定好。

`ImportAction`（单项导入 / 写回，`browse.rs:1146-1243`）由 `id`、`label`、`note`、`is_dir`、`needs_path`、`extensions`、`kind`（`Replace` / `Add` / `Delete`）、`danger`、`confirm` 组成；`replace` / `replace_raw` / `add` / `delete` 是带默认值的构造器。

`action_id` 模块（`browse.rs:1019-1047`）集中标准化动作 ID，消除魔法字符串：导出 `raw`、`editable`、`psd`、`diff_merged`、`project`、`export_thumbnail`；导入 `add_member`、`delete_member`、`replace_raw`、`replace_image`、`replace_thumbnail`、`import_frames`、`import_audio`、`import_layers`、`import_psd`、`import_diff`、`import_project`、`import_moc3`、`import_save_dir`；内存直写 `save_layers`、`save_live2d`。

### 6.1 `check_tools` 的规则

`check_tools(name, &[Tool])` 同时用于整游戏 `Game::tools` 与单条目 `Game::item_tools`（`browse.rs:1548-1564`），逐条断言：

| # | 规则 | 位置 |
| --- | --- | --- |
| 1 | 标题非空、`args` 非空 | `:1554` |
| 2 | 标题归一化（去空白、去末尾 `…` / `...`、小写）后不重复 | `:1555`、`:1532-1534` |
| 3 | 标题不含 `" · "` | `:1556` |
| 4 | 标题不重复对象名：含扩展名的文件名不得出现在标题中，无扩展名的目录名只禁前缀重复 | `:1557`、`:1540-1546` |
| 5 | `section == Write` 与 `danger` 必须同真同假 | `:1558` |
| 6 | 非导出组（`section != Export`）的 `produces` 必须是 `Other` | `:1559` |
| 7 | `args` 不得含 `-g` / `--game`（工作目录与游戏根由宿主给） | `:1560` |
| 8 | 命令行工具标题不得以 `…` 结尾（只有弹出路径框的单项动作才带 `…`） | `:1561` |

`check_export_actions`（`browse.rs:1566-1598`）与 `check_import_actions`（`:1600-1648`）补充：缺失占位条目（`origin.missing`）三个通道必须全空；`id` / 归一化 `label` 不重复；导出以 `…` 结尾、`suggested_name` 合法；`Raw` 角色必须用 `action_id::EXPORT_RAW`、不得是容器、不得是 `Media::Binary`，且最多一条；导入动作必须 `danger = true`、`note` 含 `→ workplace\`、`needs_path` 与 `…` 一致、`Delete` 必须给 `confirm`、扩展名过滤必须小写无点、`Media::Binary` 不得暴露通用 `replace_raw`。`check_item_menu`（`:1650-1677`）再把三通道合并做「可见标签零碰撞」校验；`check_item_menu_bilingual`（`:1679-1726`）在 `i18n::with_zh(true)` 与 `with_zh(false)` 下各跑一次，核对结构 100% 同构。

## 7. 引擎识别流程

```mermaid
flowchart TD
    A["identify_with(path)"] --> B{"metadata 可读?"}
    B -->|否| E1["报错：无法读取"]
    B -->|是| C["dir = 目录或文件父目录"]
    C --> D["identify_in(dir)"]
    D --> F["exe_hits：根目录 + plugin/ + plugins/ 的 exe/dll"]
    F --> G{"有命中?"}
    G -->|有命中| H["decide：按 supersedes 剔除被取代者"]
    G -->|无命中且有可疑文件| E2["报错：无法判断"]
    G -->|无命中且无可疑| I["逐个 layout_evidence"]
    I --> J{"有命中?"}
    J -->|是| K["games_below：子目录各自凭 exe 识别"]
    K --> L{"有独立子游戏?"}
    L -->|是| M["Folder::Games"]
    L -->|否| H
    J -->|否| N["Folder::Unknown → 尝试 normalize_root 父目录"]
    H --> O{"命中数"}
    O -->|1| P["Folder::Game(Identified)"]
    O -->|0| N
    O -->|>1| E3["报错：引擎证据互相冲突"]
```

### 7.1 可执行文件证据（`pe_evidence`）

`executables(root)` 收集根目录及 `plugin/`、`plugins/` 下的 `*.exe` / `*.dll`；根目录读不了报错，后两个目录不存在则跳过（`crates/vnab-core/src/engine.rs:488-509`）。

`exe_hits` 负责实际匹配（`engine.rs:605-732`）：

| 步骤 | 行为 | 位置 |
| --- | --- | --- |
| 无 exe | 直接返回空命中、空可疑 | `:613-615` |
| 单 exe | 顺序 `PeImage::open` 后逐个 `e.pe_evidence(&pe)`，首次命中即记 | `:616-651` |
| 多 exe | `rayon` 并行；`earliest_hit[idx]` 记录每个引擎最早命中的文件下标，后续文件跳过重复扫描，保证结果确定性 | `:658-715` |
| 跳过自身 | `pe.has(plugin::mark())` 为真则跳过（vnab 可能就放在游戏目录里） | `:631`、`:684` |
| 可疑而非致命 | 非 IO 的解析失败、`pe.truncated`（节数据超出文件末尾）记入 `doubts`；IO 错误直接返回 `Err` | `:621-636`、`:674-689` |
| 取消 | 并行分支每步 `task.check()`，一旦取消置 `abort` 并向上传递 | `:670-673`、`:696-699` |

**关键约束**：可疑文件只在「没有任何引擎命中」时才升格为错误（`identify_in` 的 `:820-823`、`games_below` 的 `:770-772`），错误文案由 `undecided()` 统一生成（`engine.rs:597-603`）。

### 7.2 目录结构证据（`layout_evidence`）与 `games_below`

只有在**所有** exe 都没命中时才回退到目录结构证据（`engine.rs:824-837`）。若布局证据命中，还要先做一次 `games_below(root)`：把根目录下的每个非 `.` 开头子目录单独 `exe_hits` + `decide`，只要有任一子目录凭 exe 识别成功，就返回 `Folder::Games` 而不是把整个合集目录当成一个游戏（`engine.rs:748-816`）。这一步同样是并行 + 取消 + 确定性排序（子目录先排序）。

### 7.3 冲突、替代与 `supersedes`

`decide(root, hits)`（`engine.rs:734-746`）：

1. 收集所有命中引擎声明的 `supersedes()`，从命中集合里剔除这些 ID（被取代的旧引擎让位给新版）；
2. 空 → `Ok(None)`；
3. 恰好一个 → `Identified { engine, root, evidence: [理由] }`；
4. 仍多于一个 → 报错「`<目录>` 的引擎证据互相冲突：<名字列表>」。

绝不通过试跑解析器猜格式，也不启用兜底引擎（模块文档 `engine.rs:1-8`）。

### 7.4 `folder` 三态与归一化

| 类型 | 语义 | 位置 |
| --- | --- | --- |
| `Folder::Game(Identified)` | 单个游戏根目录 | `engine.rs:540-549` |
| `Folder::Games(Vec<Identified>)` | 多作合集：目录自身无 exe 证据，但子目录各自凭 exe 识别为独立游戏；合集目录本身按普通磁盘目录列出而不合并 | `engine.rs:544-546` |
| `Folder::Unknown` | 未识别 | `engine.rs:547-548` |

`normalize_root` / `normalize_with`（`engine.rs:511-536`）把「资源子目录」向上归一：插件声明的 `subdirs()` 支持 `parent/leaf` 两级写法，命中 `data/cg` 之类时先退到父目录再退一级；单级名字只退一级；大小写不敏感。归一化后仍必须在父目录中找到独立证据（`identify_with` 的 `:579-583`）。

`identify`（`engine.rs:551-558`）是 `identify_folder` 的窄接口：只认单作，`Games` 与 `Unknown` 都返回 `None`。`own_game(dir, engine)` 供「向下探查一层」的引擎判断某个子目录是否自身就是一个游戏根目录（`engine.rs:586-595`）。

### 7.5 识别结果的控制台形态

`Identified` 自带三种记录构造（`engine.rs:453-486`）：`record()` 输出「识别 · 认出 <引擎名> · 游戏目录名」并把证据折叠在下面；`Identified::games(dir, &[..])` 输出「这里有 N 个游戏，各自分开识别」；`Identified::none(dir)` 输出警告行「没认出引擎」。

## 8. `Game` trait 的关键方法语义

`Game` 表示已打开的游戏实例，由嵌套封包与所有预览共享（`engine.rs:112-205`）。以下为语义要点（其余为带默认实现的可选扩展）。

| 方法 | 语义 |
| --- | --- |
| `engine()` / `root()` | 所属引擎与游戏根目录 |
| `work()` | 工作目录，默认 `workplace::default_for(root)`；**只读游戏目录内除 `workplace` 外绝不写入** |
| `children(loc, settings)` | 列出该位置的子项；根目录下的磁盘目录用 `Loc::Path` 返回 |
| `children_task(loc, settings, task)` | 带任务上下文的版本，首次列举需构建耗时视图（多封包合并、exe 硬编码文件表）时上报进度并响应取消；默认回退 `children` |
| `is_archive(path)` | 宿主路径是否为本引擎可挂载的封包 |
| `load(loc, settings, task)` | 加载预览内容，返回 `Content`；耗时加载应定期检查 `task` |
| `tools(settings)` | 游戏级工具菜单 |
| `item_tools(item, settings)` | 单条目右键工具；目标就是这一项（封包里的文件夹只处理其中的成员），规矩见 `check_tools`，宿主在后台线程调用 |
| `search_text(item, settings, task)` | 全局搜索用「这一项可以搜的文字」，一行一个，没有文字形式给 `None`；默认实现跳过图 / 声 / 影 / 程序，其余取预览 `Body::Text` 的行 |
| `analyze()` | 首次打开时输出到控制台的概览 `(标题, 内容)` 列表；经 `log::overview::parse` 可解析出顶栏徽章等元数据 |
| `menu_choices(source, work)` | 为 `Ask::Pick` 提供 `(参数值, 显示标签)` |
| `rebuild(edit, text, settings, task)` | 保存编辑后的文本并回编，返回单行摘要 |
| `export_actions` / `export_item` | 单项导出动作列表与执行（默认报「不支持这项导出操作」） |
| `import_actions` / `import_item` | 单项导入 / 写回动作列表与执行（默认报「不支持这项导入操作」） |
| `write_item(loc, action_id, payload, …)` | 用内存字节 / 结构负载直写成员（Hex 改字节 `replace_raw`、图层面板直存 `save_layers`、Live2D 直存 `save_live2d`） |
| `export_port(out, options, settings, task)` | 导出 `vnab-port` v2 数据包；单个资源失败记入 `task` 后继续其余资源；默认报「还不支持导出移植数据包」 |
| `gallery(settings, task)` | 立绘 / CG 查看器数据源，可不支持 |
| `background_title()` / `background(task)` / `revision()` | 打开后仍在后台做的事（如恢复哈希名）：控制台任务标题、任务体、内容版本号（变了宿主重新列出） |

`Engine` 侧要点（`engine.rs:63-110`）：`id` / `name` / `description` / `support` / `settings` / `run(args, task)` / `help` / `menu`；可选 `pe_evidence`（默认 false）、`layout_evidence`（**无默认实现，必须写**）、`subdirs`、`supersedes`、`open` / `open_task`。注册经 `register_engine!` 宏，展开为 `inventory::submit!` 与 DLL 入口 `vnab_plugin`（`engine.rs:388-409`）；`engines()` 合并静态注册与已加载插件并按 ID 排序（`:411-424`）。

## 9. 虚拟路径（VFS）在宿主侧的通用约定

「虚拟路径」是宿主侧的**表现约定**，不是内核里的路径解析器：

1. 引擎替身：插件用 `Loc::Engine(Arc<dyn EngineLoc>)` 把封包、封包内目录、虚拟分组伪装成目录树，宿主只经 `EngineLoc` 的通用方法访问，永不 `downcast` 除非明确要插件专有数据（`browse.rs:13-35`）。
2. 键与缓存：`key()` 稳定、`cache_key()` 随底层文件变化；宿主据此判断「同一项」并给缓存分桶（`browse.rs:50-69`）。
3. 字节来源唯一：所有读取都走 `Loc::read()`（`Path` 走 `fsx::read`，`Engine` 走插件实现），宿主从不自己打开封包（`browse.rs:96-101`）。
4. 合并视图开关：`VIRTUAL_PATHS`（`"virtual_paths"`）开着时，游戏目录列出合并全部封包、算上 update 之后引擎看到的资源；未设置即关（`browse.rs:259-267`）。
5. 磁盘与虚拟的边界由 `search::list_loc` 体现：`Loc::Path` 在游戏根内且不在 `work()` 内时仍交给 `game.children_task`，否则自己 `read_dir`（`crates/vnab-core/src/search.rs:697-726`）。
6. 写回一律不落到虚拟位置：输出的唯一出口是工作目录（见 `05-缓存与写保护.md`），`Content::edit.saved` 也只是工作目录内的路径（`browse.rs:828-835`）。

## 10. `tree.rs`：结构树模型

`Tree` 把 TOML / INI / 脚本折叠成**前序数组**，每节点用 `end` 表示子树结束下标（不含），`end == 自己 + 1` 表示无子节点（`crates/vnab-core/src/tree.rs:18-37`）。

| 类型 / 函数 | 说明 |
| --- | --- |
| `Value` | 值列的四种形态：`Text`（文字）、`Fields(n)`（n 个字段）、`Items(n)`、`Ops(n)` |
| `Node` | `depth`、`ty`（object / list / string / int / … ；脚本里是指令名）、`name`、`value`、`note`（注释列）、`end`、`line`（对应文本行，双击进修改模式） |
| `Node::container(i)` | 是否有子节点（`end > i+1` 或 value 是计数形态） |
| `from_toml(text)` | `toml::Table` → 树；解析失败显式报错，不静默退回 |
| `from_table(&Table)` | 脚本（按标签 / 指令分组）与 INI（按节分组）建树；`Message` / `Grid` 不建树 |
| `Tree::visible(open)` | 仅展开 `open` 中节点时可见的行下标 |
| `Tree::node_text(i)` | 单节点用于全文搜索的拼接文本（类型 + 名字 + 值 + 注释） |

TOML 建树对「不超过 4 个标量的小对象」会在 `note` 里写出 `k = v` 摘要，超长字符串截断到 300 字并把换行写成 `⏎`（`tree.rs:66-91`）。脚本建树规则：`S<数字>` 形式的存档点标签不当作分组，显示在字段列（`tree.rs:141-144`）；`@` / `.` 开头的指令按文件头 / 各节分组（`tree.rs:146-204`）。

## 11. `inspect.rs`：引擎中立的元数据报告

| 类型 | 内容 |
| --- | --- |
| `MetaRow` | `key`、`value`、`detail`（悬停补充：原始偏移、字节长、枚举解释）、`warn`（面板高亮告警） |
| `MetaSection` | `id`（稳定标识，如 `header` / `color` / `chunks` / `tags` / `streams` / `chapters` / `engine` / `unknown`）、`title`（按界面语言）、`rows` |
| `GuideKind` / `CanvasGuide` | 画布参考：`Origin`（原点 / 基准偏移）、`Placeholder`（纯定位占位矩形层）、`Hitbox`（碰撞 / 裁剪 / 触发热区）、`Frame`（多帧单帧偏移区）、`GuideLine`（Photoshop 参考线） |
| `MarkerKind` / `TimelineMarker` | 时间轴标记：`Loop`、`Cue`、`Chapter`、`Label`；同时可给秒与采样帧 |
| `InspectReport` | `sections`、`palette`（RGBA8 调色板）、`dpi`、`color_summary`、`guides`、`markers`、`warnings` |
| `InspectReport::push_section` | 空节丢弃；同 `id` 合并且按 `(key, value)` 去重，重复项补 `detail`、或用 OR 合并 `warn` |
| `InspectReport::merge` | 合并两份报告（如引擎私有报告 + 宿主通用块报告），`palette` / `dpi` / `color_summary` 各取先到者，参考与标记去重 |
| `hex_preview(bytes, max)` | 非零保留字节的十六进制摘要，超长标注总字节数 |

`InspectReport` 的上游有两条：引擎在 `Game::load` 里直接填（经 `Content::with_inspect` / `merge_inspect`，`browse.rs:918-935`），或宿主用 `media::try_inspect_media` / `inspect_media` 得到通用报告（`crates/vnab-core/src/media.rs:281-304`；`VideoProbe::to_inspect` 在 `media.rs:85-208` 把封装、视频流、音频流、全部轨道、章节、标签转成同一套 `MetaSection`）。
