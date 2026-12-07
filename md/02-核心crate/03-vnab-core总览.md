# vnab-core 总览

`vnab-core` 是 vnab 的通用层：任务模型、界面语言、写保护、字素截断、脚本 IR、引擎无关浏览模型与移植数据包格式，全部与 GUI 无关，可被命令行、界面与引擎插件共同链接。本文给出模块清单与依赖方向、分层约束的真实强制点、错误模型约定、`tr!`/`trf!` 国际化机制与 `tests/wording.rs` 守卫规则，以及公开 API 面。

> 代码位置：`crates/vnab-core/src/`（相对仓库根；测试在 `crates/vnab-core/tests/`）

## 1. 规模

| 范围 | 文件 | 行数 | 说明 |
| --- | --- | --- | --- |
| `src/` 全部 | 110 | 38 409 | 含 PE 检测与脱壳子系统 |
| 本文档组覆盖（除 PE / 脱壳） | 40 | 15 762 | 本文 + `04`~`08` 五篇 |
| PE 检测（`pe.rs` / `pe_audit.rs` / `pe_icon.rs`） | 3 | 1 653 | 属 `09-PE检测与静态脱壳.md` |
| `unpack/` 脱壳 | 67 | 20 994 | 属 `09-PE检测与静态脱壳.md` |

依赖全部为第三方 crate（`anyhow`、`toml`、`serde`、`encoding_rs`、`rayon`、`regex`、`memchr`、`blake3`、`inventory`、`unicode-segmentation` 等），`crates/vnab-core/Cargo.toml:10-31` 中没有任何 `vnab-*` 条目，因此核心不会反向依赖命令行、界面或引擎。

## 2. 模块清单

「依赖」列取自各文件中 `crate::<模块>` 的实际引用（内部模块，不含第三方 crate）。

| 模块 | 文件 | 行数 | 职责 | 依赖 |
| --- | --- | --- | --- | --- |
| 根 | `lib.rs` | 46 | 模块清单、`tr!` / `trf!` 宏、重导出 | — |
| `i18n` | `i18n.rs` | 77 | 界面语言：全局原子开关 + 线程局部覆盖、系统语言探测、初始化优先级 | `fsx` |
| `text` | `text.rs` | 143 | 字素宽度、按列截断（首 / 尾 / 中）、工具注释判定 | — |
| `control` | `control.rs` | 147 | 译文与反汇编共用的控制码记法（`\n` / `\c` / `\p` / `\xHH`） | —（仅文档注释提到 `encoding`） |
| `encoding` | `encoding.rs` | 873 | 38 种编码的无损往返、`{\xHH}` 转义、转码、候选试探 | `log`、`i18n` |
| `diff` | `diff.rs` | 393 | 行级差异（Histogram 锚点 + 有界 Myers） | `text` |
| `inspect` | `inspect.rs` | 250 | 引擎中立的元数据检视报告（分组、画布参考、时间轴标记） | — |
| `search` | `search.rs` | 1 046 | 双正则全局搜索、SIMD 字节匹配、并行遍历 | `browse`、`encoding`、`engine`、`text` |
| `log` | `log.rs` | 1 127 | 终端 / 控制台记录 DSL（行、组、表、键值块）与数字格式 | `task`、`text`、`i18n` |
| `task` | `task.rs` | 524 | 进度、协作式取消、单项失败汇总 | `log`、`i18n` |
| `fsx` | `fsx.rs` | 415 | 全部文件写入与写保护、路径段校验、配置目录 | — |
| `cache` | `cache.rs` | 964 | 可移植缓存池：宿主 / 引擎分域、原子写、容量裁剪、源路径回收 | `fsx`、`plugin` |
| `tree` | `tree.rs` | 271 | 结构树视图模型（TOML / INI / 脚本 → 前序数组 + `end`） | `browse`、`i18n` |
| `workplace` | `workplace.rs` | 477 | 工作目录常量与标准化流水线（`txt` → `wk`） | `browse`、`engine`、`fsx`、`log`、`task` |
| `browse` | `browse.rs` | 2 091 | 浏览模型：`Loc` / `Item` / `Content` / `Body` / 菜单契约 / 设置项 | `diff`、`engine`、`fsx`、`inspect`、`log`、`tree`、`workplace` |
| `engine` | `engine.rs` | 1 043 | `Engine` / `Game` trait、注册表、目录识别、`Folder` 三态 | `browse`、`log`、`pe`、`plugin`、`port`、`workplace` |
| `media` | `media.rs` | 436 | 媒体解码提供者接口、WAV 编码、OGG 视频嗅探 | `browse`、`inspect` |
| `port` | `port.rs` | 953 | `vnab-port` v2 数据包模型与写出器 | `fsx`、`ir`、`log` |
| `ir` | `ir/`（16 文件） | 1 082 | 跨引擎脚本 IR：模型、参数词表、限定符、操作族、渲染 | — |
| `plugin` | `plugin/`（6 文件） | 3 404 | DLL 插件 ABI、宿主侧加载与消息编解码 | `browse`、`diff`、`engine`、`inspect`、`log`、`media`、`pe`、`port`、`task`、`tree` |
| `pe` / `pe_audit` / `pe_icon` | 3 文件 | 1 653 | PE 映像解析、审计、图标 | `plugin`、`log`、`unpack`、`i18n` |
| `unpack` | `unpack/`（67 文件） | 20 994 | 静态脱壳与 PE 检视 | `log`、`task`、`pe_audit`、`inspect` |

模块清单来源：`crates/vnab-core/src/lib.rs:20-42`。

## 3. 分层与依赖方向

```mermaid
graph TD
    CLI["vnab-cli"] --> CORE["vnab-core"]
    GUI["vnab-gui"] --> CORE
    STUDIO["vnab-studio"] --> CORE
    KIT["vnab-kit"] --> CORE
    ENG["engines/*（cdylib）"] --> KIT
    ENG --> CORE
    ENG --> MODEL["vnab-model"]
    ENG --> MEDIA["vnab-media"]
    CORE -.->|"无 vnab-* 依赖"| X["第三方 crate"]
```

约束并非文档约定，而是由 `crates/vnab-core/tests/architecture.rs` 在测试时逐条扫描源码强制。

### 3.1 `host_knows_no_engine`（`tests/architecture.rs:100-124`）

宿主 crate 名单 `HOST`（8 个：`vnab`、`vnab-core`、`vnab-cli`、`vnab-gui`、`vnab-studio`、`vnab-media`、`vnab-media-dll`、`vnab-model`，`:9`）里任何一行（注释剥离后、去掉末尾测试模块）出现下列形态即失败（`:112-119`）：

| 禁止形态 | 判定代码 |
| --- | --- |
| 引擎 ID 字符串字面量（`"krkr"` 之类） | `line.contains(&format!("\"{id}\""))` |
| 引用引擎 crate 路径 | `line.contains(&format!("vnab_{id}::"))` |
| 引用引擎目录 | `line.contains(&format!("engines/{id}"))` |
| 引擎私有扩展名或格式头（23 条，`:74-98`） | 字符串字面量包含 `ENGINE_PRIVATE_LITERALS` 任一项 |
| 按引擎分支 | `line.contains(".id() == \"")` 或 `line.contains("match engine.id()")` |

23 条私有字面量覆盖 `".xp3"`、`".ypf"`、`".bsa"`、`".hg2"`、`".kcs"`、`".pimg"`、`".tjs2"`、`"BSXScript"`、`"#psb"`、`"#datapack"` 等（`:74-98`）。即：核心不能出现任何具体引擎的名字、扩展名或格式魔数，需要这类知识必须走插件接口。

### 3.2 `dependencies_point_one_way`（`tests/architecture.rs:126-137`）

| 规则 | 断言位置 |
| --- | --- |
| `HOST` 的每个 crate 的 `Cargo.toml` 只能依赖 `HOST` 内的 crate | `:128-131` |
| `vnab-kit` 的依赖集合必须**恰好**是 `{vnab-core}` | `:132` |
| 每个 `engines/<id>` 只能依赖 `FOR_ENGINES` = `{vnab-core, vnab-kit, vnab-model, vnab-media}`（`:11`） | `:133-136` |

引擎之间不得互相依赖，公共代码只能下沉到 `vnab-kit`。

### 3.3 `every_engine_is_complete`（`tests/architecture.rs:139-165`）

对每个引擎 crate 检查：已在工作区 `members` 中（`:148`）；有 `docs/engines/<id>.md`（仓库无 `docs/` 时跳过，`:142-151`）；源码含 `register_engine!`、`plugin::verify::`、`vnab_kit::cli::check(`、`fn export_port(`（`:152-159`）；并且**不得**自带 `help_template(`、`clap::error::`、`render_help(`（命令行骨架归 `vnab-kit`，`:160-163`）。

### 3.4 `workplace_paths_come_from_one_place`（`tests/architecture.rs:238-277`）

工作目录的目录名 / 文件名只能经 `vnab_core::workplace` 取：扫描引擎与 `vnab`、`vnab-cli`、`vnab-gui`、`vnab-kit`、`vnab-core` 的源码与 `test/*.rs`，命中以下两类即失败。

| 类别 | 内容 | 位置 |
| --- | --- | --- |
| 旧目录名（11 个，一律不再读写） | `archive_unpack`、`archive_out`、`scr_txt`、`scr_src`、`scr_out`、`msg_txt`、`pic_layers`、`save_out`、`save_txt`、`cfg_out`、`viewer_orig` | `:202-203` |
| 受管目录 / 文件名（30 个） | `archive`、`unpack`、`out`、`scr`、`txt`、`wk`、`src`、`msg`、`data`、`cfg`、`pic`、`png`、`fix`、`fix_pre`、`fix_do`、`fix_finish`、`new`、`layers`、`gallery`、`character`、`save`、`model`、`flow`、`port`、`analysis`、`exe.toml`、`natives.toml`、`names.txt`、`orig`、`workplace` | `:205-236` |

判定方式是按 `("名字")` 定位，再回溯调用者是否为 `.join` 或以 `work` 结尾的接收者（`:261-269`）。定义处豁免：`crates/vnab-core/src/workplace.rs` 与任意 `fsx.rs`（`:254`）。

### 3.5 `cache_scopes_belong_to_their_owner`（`tests/architecture.rs:297-334`）

| 规则 | 位置 |
| --- | --- |
| 宿主 crate 不得出现 `Scope::engine(` / `Scope::Engine`（只能用 `Scope::host`） | `:310-311` |
| 引擎 crate 不得出现 `Scope::host(` / `Scope::Host` | `:320-321` |
| 引擎的 `Scope::engine(` 首参必须是 `"<自己的 id>"` | `:323-329` |

### 3.6 `engines_do_not_copy_each_other`（`tests/architecture.rs:336-348`）

把每个函数体去空白后比较，同一 `(函数名, 函数体)` 出现在两个以上引擎即失败；阈值 `DUPLICATE = 400` 字符（`:13`）。公共实现只能放进 `vnab-kit`。

## 4. 错误模型：anyhow 上下文约定

全 crate 统一用 `anyhow::Result` / `anyhow::Error`，并遵循以下可核对的写法。

| 约定 | 例子 |
| --- | --- |
| 面向用户的文案一律经 `tr!` / `trf!`，不带英文内部标识 | `crates/vnab-core/src/fsx.rs:167-171` |
| 带路径的 IO 错误补 context，写清「动作 + 路径」 | `crates/vnab-core/src/fsx.rs:317`、`crates/vnab-core/src/browse.rs:1768` |
| 汇总错误用 `{e:#}` 展开完整链，不用 `{}` 丢上下文 | `crates/vnab-core/src/task.rs:343`、`crates/vnab-core/src/engine.rs:626` |
| 「不存在」与「存在但不可用」严格区分，后者一律报错 | `crates/vnab-core/src/fsx.rs:284-291`、`crates/vnab-core/src/workplace.rs:284-291` |
| 取消是哨兵错误，可被链式识别 | `crates/vnab-core/src/task.rs:19-33` |
| 契约违反用 `ensure!`，一句话说明「哪一项、为什么」 | `crates/vnab-core/src/browse.rs:1550-1564` |
| IO 错误在并行扫描中按类型分流：IO 致命、解析可疑降级为「无法判断」 | `crates/vnab-core/src/engine.rs:621-628` |

取消哨兵 `Cancelled` 是零尺寸类型，`Display` 输出「已取消 / cancelled」，`task::is_cancelled(&Error)` 遍历整条 `chain()` 判断（`crates/vnab-core/src/task.rs:19-33`）。所有批量接口在条目边界调用 `Task::check()`，单项失败经 `Task::item_failed` 记录后继续，末尾 `Task::summary` 汇总并返回错误（`crates/vnab-core/src/task.rs:339-397`）。

## 5. `tr!` / `trf!` 与 `tests/wording.rs` 守卫

### 5.1 机制

| 组件 | 说明 | 位置 |
| --- | --- | --- |
| `tr!(中文, English)` | 按当前界面语言选择，两个分支都是表达式 | `crates/vnab-core/src/lib.rs:5-10` |
| `trf!(中文, English, 参数…)` | 格式化版；两个模板必须是**字面量**，保证键可静态检查 | `crates/vnab-core/src/lib.rs:13-18` |
| 全局开关 | `static ZH: AtomicBool`（`Relaxed`） | `crates/vnab-core/src/i18n.rs:8`、`:15-22` |
| 线程局部覆盖 | `THREAD_ZH: Cell<Option<bool>>`，供双语契约测试与 FFI 分发使用 | `crates/vnab-core/src/i18n.rs:10-13` |
| `with_zh(on, f)` | 用 `Drop` 守卫恢复，panic 展开时同样恢复 | `crates/vnab-core/src/i18n.rs:25-35` |
| 语言来源优先级 | `VNAB_LANG`（`LANG_ENV`）→ `%APPDATA%\vnab\browser.toml` 的 `lang` → 系统界面语言 | `crates/vnab-core/src/i18n.rs:38`、`:68-76` |
| 系统语言探测 | Windows 取 `GetUserDefaultUILanguage() & 0x3FF == 0x04`；其他平台看 `LANG` 前缀 `zh` | `crates/vnab-core/src/i18n.rs:48-59` |

### 5.2 `tests/wording.rs` 强制什么

| 测试 | 规则 | 位置 |
| --- | --- | --- |
| `no_colloquial_words_in_strings` | 扫描 `crates/` 与 `engines/` 全部 `.rs` 的**字符串字面量**（注释、字符字面量跳过），命中 44 组口语词即失败 | `tests/wording.rs:148-166` |
| `no_paren_s_plurals_in_strings` | 禁止 `byte(s)` / `file(s)` 这类 `(s)` 英文复数写法，改用 `vnab_core::log::{items, noun, verb}` | `tests/wording.rs:170-194` |
| `literal_scanner` | 自检扫描器：注释、`r#"…"#`、字符字面量必须不误报 | `tests/wording.rs:141-145` |

术语表 `BANNED`（`tests/wording.rs:8-53`）的构成规律，归纳成四类：

| 类别 | 禁用示例 → 规定说法 |
| --- | --- |
| 口语否定可能式 | `读不了` / `读不到` / `读不出` → 无法读取；`打不开` → 无法打开；`认不出` → 无法识别；`解不出` → 无法解码 |
| 口语判断式 | `对上` / `对得上` → 匹配 / 一致；`对不上` → 不匹配 / 不一致；`哈希对` → 哈希匹配 / 哈希校验一致 |
| 含糊动词 | `写着` → 标明 / 记录 / 出现；`被顶掉` / `盖过` → update；`东西` → 内容 / 项目；`点一下` → 单击 |
| 口语量词与方向 | `给了两次` → 重复指定；`后面缺` → 缺少参数值；`没地方` → 无可用位置 |

与文案相关的**结构化**约定在 `log` 与 `browse` 中，并由单元测试与契约函数保证：

| 约定 | 位置 |
| --- | --- |
| 类别词固定 27 个，界面上占固定宽度 `CAT_WIDTH = 8`（四个汉字列宽） | `crates/vnab-core/src/log.rs:125-153`、`:163` |
| 计数千分位用空格（`18 562`）、大小按 1024 进位一位小数、用时 `3 min 05 s`、哈希缩写头 8 尾 5 | `crates/vnab-core/src/log.rs:712-764` |
| 中文量词不重复拼「个」（`5 份文本` / `3 个成员`），英文按数量切单复数 | `crates/vnab-core/src/log.rs:784-835` |
| 同一动作同一个词：`words::export_original()` 等集中定义，菜单标题动词开头、不带对象名、输出位置写 `note` | `crates/vnab-core/src/browse.rs:1245-1530` |
| 信息行固定顺序：格式 · 编码 · 加密 / 混淆 · 压缩 · 大小 · 其余 | `crates/vnab-core/src/browse.rs:244-257` |
| 菜单标题 / 导出标签不得重复对象名、不得带 `· ` 前缀、导出以 `…` 结尾、写回不得以 `…` 结尾 | `crates/vnab-core/src/browse.rs:1540-1546`、`:1555-1561`、`:1583-1585`、`:1620-1629` |

## 6. 公开 API 面

`lib.rs` 直接重导出只有三项（`crates/vnab-core/src/lib.rs:44-46`）：

| 导出 | 形式 | 用途 |
| --- | --- | --- |
| `task::{Cancelled, Task}` | `pub use` | 所有长耗时接口的必填参数 |
| `inventory` | `pub use` | `register_engine!` 展开时需要 |
| `tr!` / `trf!` / `register_engine!` | `#[macro_export]` | 双语文案与引擎注册（`lib.rs:6`、`:14`、`engine.rs:391`） |

其余为按模块公开的稳定入口，前端与插件真正依赖的集合如下：

| 模块 | 主要公开项 |
| --- | --- |
| `i18n` | `zh`、`set_zh`、`with_zh`、`lang_code`、`system_zh`、`system_lang`、`init`、`LANG_ENV` |
| `task` | `Task`、`Sink`、`Silent`、`Level`、`ItemError`、`Progress`、`Cancelled`、`is_cancelled` |
| `log` | `Cat`、`Line`、`Pair`、`Pairs`、`Table`、`Group`、`Record`、`RowKind`、`Row`、`rows`、`count`、`size`、`secs`、`ratio`、`hash`、`path`、`items`、`noun`、`verb`、`overview` |
| `browse` | `Loc`、`EngineLoc`、`Item`、`ItemKind`、`Media`、`Refs`、`Origin`、`Tag`、`Content`、`Body`、`Frame`、`Audio`、`Layered`、`LayerInfo`、`LayerSource`、`LayerTree`、`Table`、`Row`、`TableKind`、`MovieSource`、`Animation`、`TextSyntax`、`Live2d`、`Edit`、`Tool`、`Section`、`Produces`、`ExportAction`、`ExportRole`、`ImportAction`、`ImportKind`、`action_id`、`check_tools`、`check_export_actions`、`check_import_actions`、`check_item_menu`、`check_item_menu_bilingual`、`SettingField`、`SettingKind`、`EngineSettings`、`browser_settings`、`engine_settings`、`check_settings`、`setting_bool` / `setting_str` / `setting_int`、`VIRTUAL_PATHS`、`FILL_DIFF`、`ENCODING_KEYS`、`info_line`、`prop` / `prop_hint` / `split_prop`、`EDIT_KIND_EMBEDDED_PREFIX` |
| `engine` | `Engine`、`Game`、`Gallery`、`GalleryMedia`、`GalleryGroup`、`GalleryItem`、`GalleryInfo`、`GalleryLayer`、`GalleryExport`、`Shelf`、`Facet`、`Support`、`MenuEntry`、`Ask`、`Plugin`、`engines`、`by_id`、`identify`、`identify_folder`、`normalize_root`、`own_game`、`Folder`、`Identified`、`support_section` |
| `encoding` | `Codepage`（`ALL`、`name`、`windows_codepage`、`parse`、`label`、`description`）、`decode`、`encode`、`encode_plain`、`recode`、`clean`、`strict`、`probe`、`undecodable`、`unencodable`、`char_len` |
| `search` | `Query`、`PreparedQuery`、`Where`、`FileHits`、`Progress`、`Start`、`run_default`、`run_with_lister`、`list_loc`、`starts`、`dir_starts`、`check_file_prepared`、`compile_query_regex`、`compile_target_regex`、`find_bytes`、`find_bytes_first`、`find_utf16le`、`find_utf16le_first`、`parse_hex`、`text_patterns`、`MAX_PER_FILE`、`MAX_BYTES` |
| `diff` | `TextDiff`、`DiffHunk`、`diff_lines` |
| `encoding` 之外的文本 | `text::{grapheme_width, width, truncate, truncate_start, truncate_middle, pad, is_tool_comment}`、`control::{Codes, Piece}` |
| `tree` | `Tree`、`Node`、`Value`、`from_toml`、`from_table` |
| `inspect` | `InspectReport`、`MetaSection`、`MetaRow`、`CanvasGuide`、`GuideKind`、`TimelineMarker`、`MarkerKind`、`hex_preview` |
| `cache` | `Scope`、`kind`、`Stamp`、`read_bytes`、`write_bytes`、`write_bytes_for`、`dir`、`stats`、`prune`、`prune_stale`、`clear`、`clear_scope`、`clear_engine`、`clear_for_path`、`root_dir`、`max_bytes`、`set_max_bytes`、`wrap_source`、`unwrap_source`、`CacheStats`、`DEFAULT_MAX_BYTES`、`CACHE_DIR_ENV` |
| `fsx` | `protect`、`check_writable`、`check_path_part`、`check_rel_path`、`create_dir`、`write`、`write_new`、`write_atomic_with`、`create`、`read`、`read_text`、`settings_dir`、`settings_file` |
| `workplace` | `Dir` 及全部常量、`Text`、`gallery`、`default_for`、`join_rel`、`join_member`、`files_under`、`wk_dir`、`wk_file`、`png_name`、`pic_png`、`pic_png_dir`、`pic_new`、`make_pic_dirs`、`localized`、`localized_note`、`originals_only`、`ORIG_ENV` |
| `port` | `PortWriter`、`PortOptions`、`Manifest` 及全部数据表类型、`Scene`、`Resource`、`KINDS`、`OPERATORS`、`TRANSITIONS`、`check_event`、`check_text`、`logical`、`checked`、`FORMAT`、`VERSION` |
| `ir` | `Script`、`Instruction`、`Opcode`、`Arg`、`ArgName`、`NativeArg`、`Qualifier`、`Value`、`Token`、`Section`、`Span`、`Attribute`、`Operation`、`Category` 及 10 个操作族、`VERSION` |
| `media` | `Provider`、`Linked`、`VideoInfo`、`VideoProbe`、`VideoStreamInfo`、`VideoChapter`、`decode_audio`、`decode_audio_inspect`、`probe_video`、`video_frame`、`inspect_media`、`try_inspect_media`、`is_ogg_video`、`encode_wav_f32`、`encode_wav_pcm16` |
| `plugin` | `Plugin`、`Problem`、`folder`、`load`、`on_failure`、`plugins`、`problems`、`module_path`、`abi`、`guest`、`wire` |

## 7. 阅读顺序

`04-浏览模型与VFS.md`（数据模型与引擎识别）→ `05-缓存与写保护.md`（磁盘契约）→ `06-文本编码与搜索.md`（文本层）→ `07-任务日志与差异.md`（输出与差异）→ `08-脚本IR与移植port.md`（IR 与数据包）。
