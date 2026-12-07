# 移植数据包（vnab-port v2）

`vnab port` 把某个游戏的资源、脚本、文本整理成一个**引擎中立**的数据包：换一个引擎也能读懂的资产清单 + 场景脚本 + 翻译表。它是这个项目从"解包工具"走向"移植工具链"的那一步。

> 代码位置：`crates/vnab-core/src/port.rs`（953 行，含模型、校验、写出器）、`crates/vnab-cli/src/lib.rs:266`（`vnab port` 命令）

## 1. 格式标识

| 项 | 值 | 位置 |
| --- | --- | --- |
| 格式名 | `vnab-port` | `port.rs:15` |
| 版本 | `2` | `port.rs:16` |
| 写出者 | `format!("vnab {}", CARGO_PKG_VERSION)` | `port.rs:318` |
| 清单文件 | `manifest.toml` | `port.rs:576` |

清单里 `package.format`/`package.version` 与目录结构一起构成兼容性判定：导入端先读 `manifest.toml`，格式名或版本不认识就拒绝，不做"尽力读取"。

## 2. 命令行

```powershell
vnab port -g <游戏目录> [-o <输出目录>] [--no-ir] [--no-resources] [--entry <起始场景>] [--lang <源语言>]
```

| 参数 | 语义 | 代码 |
| --- | --- | --- |
| `-g/--game` | 游戏目录（必填） | `crates/vnab-cli/src/lib.rs:106` |
| `-o/--out` | 输出目录；默认 `<workplace>\port` | `lib.rs:279`（默认值取 `workplace::PORT`） |
| `--no-ir` | 不导出脚本 IR（只要资源清单时用） | `lib.rs:130` 置 `options.ir = false` |
| `--no-resources` | 不落盘资源文件（只出清单与场景） | `lib.rs:132` |
| `--entry` | 起始场景名（游戏自身数据没给时用） | `lib.rs:127` |
| `--lang` | 原文语言代码（同上） | `lib.rs:127` |

参数校验相当严格（`port_args`，`lib.rs:106-136`）：别名归一后查重（`-g` 与 `--game` 同时出现也算重复）、值不能以 `-` 开头、`-g` 必填。非法用例被测试钉死在 `lib.rs:300`。

## 3. 数据包结构

```text
<out>/
├─ manifest.toml             # package / source / screen / text / time
├─ resources/
│  ├─ index.toml             # 资源索引（id、path、kind、format、尺寸、偏移、哈希…）
│  └─ <path>                 # 实际资源文件（--no-resources 时省略）
├─ scenes/<name>.toml        # 场景事件流
├─ ir/<name>.toml            # 脚本 IR（--no-ir 时省略）
├─ characters.toml           # 角色与布局
├─ dialogue.toml             # 对话行
├─ text/<lang>.toml          # 各语言文本表
├─ variables.toml            # 变量表
├─ gallery.toml              # 图库索引
└─ ext/<engine id>/          # 引擎专有原始数据（不参与跨引擎语义）
```

写出器 `PortWriter`（`port.rs:282`）的分工：

| 方法 | 行为 |
| --- | --- |
| `new(root, engine, game, options)` | 初始化清单骨架 |
| `add_*` / 资源写入 | **资源即时落盘**（单项失败记 `task.item_failed` 后继续），同时登记索引并计算哈希 |
| `scene(name, …)` | 写 `scenes/<name>.toml` |
| `ir(name, …)` | 写 `ir/<name>.toml` |
| `ext_file(rel, data)` / `ext_toml` | 写 `ext/<engine>/<rel>`；文件名首字母大写或含 `..` 会被拒（`port.rs:850` 测试） |
| `finish(task)` | 统一写 `manifest.toml` 与所有索引表，返回一行摘要 |

"资源即时落盘 + 清单最后统一写"这个顺序是刻意的：大包导出中途取消时，磁盘上不会留下一个"清单说存在但文件不存在"的半成品包——**没有 manifest 就不是一个有效的包**。

## 4. 清单字段

`Manifest`（`port.rs:41`）五段：

| 段 | 字段 | 说明 |
| --- | --- | --- |
| `[package]` | `format`、`version`、`created_by` | 兼容性判定 |
| `[source]` | `engine`、`engine_version`、`game`、`title`、`entry`、`brand` | 来源；`title` 与 `entry` **必填**，`entry` 必须存在于场景列表 |
| `[screen]` | `width`、`height` | 画布尺寸 |
| `[text]` | `source_lang`、`languages`、`player_names` | 语言与可替换名字 |
| `[time]` | `unit`（默认 `ms`）、`native_tick` | 时间单位与引擎原生 tick |

资源记录 `Resource`（`port.rs:96`）的字段：`id`、`path`、`kind`、`format`，可选 `width`/`height`/`offset`/`canvas`/`scale`/单帧时长等。`kind` 必须取自固定表（`port.rs:597`，13 项）：

```text
bg, cg, sprite-part, ui, bgm, se, voice, video, mask, font, anim, image, other
```

不在表里的 `kind` 会被 `finish` 的校验记为问题（`port.rs:459`）。

## 5. 场景事件格式

`scenes/<name>.toml` 是一串 `[[event]]`，每条必须有 `op`。`check_event`（`port.rs:604`）按 op 逐项校验类型，**允许规范外扩展字段（导入端忽略），但不可替代必填字段**。

| `op` | 必填 | 可选/说明 |
| --- | --- | --- |
| `label` | `name` | 跳转标签 |
| `line` | 见 `port.rs:642` | 一句对话（关联 `dialogue` 与 `text`） |
| `choice` | 见 `port.rs:646` | 选项分支 |
| `show` | 见 `port.rs:657` | 显示；`transition` 取 `TRANSITIONS` 之一，`layers` 是图层数组 |
| `clear` | — | `layers` 为整数数组时按层清除 |
| `music` / `sound` | 见 `port.rs:678-682` | 配乐 / 音效 |
| `wait` | 见 `port.rs:683` | 等待 |
| `set` | 见 `port.rs:689` | 赋值；运算符取 `OPERATORS` |
| `if` | 见 `port.rs:690` | 条件跳转 |
| `movie` | `resource` | 播放影片 |
| `native` | `name` | 引擎原生调用（`core` 布尔标出是否为内核调用） |

两张固定表：

| 表 | 值 |
| --- | --- |
| `OPERATORS`（`port.rs:710`，9 项） | `=`, `+=`, `-=`, `*=`, `/=`, `%=`, `&=`, `\|=`, `^=` |
| `TRANSITIONS`（`port.rs:712`，6 项） | `cut`, `crossfade`, `mosaic`, `rule`, `flash`, `move` |

## 6. 文本标记语法

`check_text`（`port.rs:714` 起）约束文本里的花括号用法：

| 写法 | 含义 |
| --- | --- |
| 真实换行符 | 换行（不是 `\n` 字面量） |
| `{{` / `}}` | 字面花括号 |
| `{player:N}` | 第 N 个可替换名字 |
| `{var:名字}` | 变量插值 |
| `{r:字\|读音}` | 注音 |
| `{wait}` | 等待（点击继续） |
| `{native:原文}` | 保留原文（不翻译） |

其他 `{…}` 一律报错；落单的 `}` 也报错（提示写成 `}}`）。这套语法的目的是让**翻译文本能在不同引擎之间无损搬运**，同时把引擎专有的控制符挤到 `{native:…}` 里。

## 7. 失败语义（两级）

| 情况 | 行为 |
| --- | --- |
| 清单必填项缺失（`title`/`entry`/`engine`/`game`），或 `entry` 不在场景列表 | `finish` 直接 `bail!`，**不写清单**（`port.rs:557`）——包无效 |
| 资源引用悬空（`Ref::Resource` 指向不存在的 id） | 记 `task.item_failed`，包照常写出，但命令以失败结束（`port.rs:572`） |
| 单个资源添加失败 | 记入任务，继续导出其余资源（`add_*` 内） |
| 引擎不支持移植导出 | 默认实现直接 `bail!("{} 还不支持导出移植数据包")`（`crates/vnab-core/src/engine.rs:182`） |

这种"致命 vs 可继续"的分级和整个项目的任务模型一致：能继续的就继续并把问题收集起来，最后统一报告。

## 8. 导出之后

数据包本身只是"可被另一个工具读的中间格式"。当前仓库里已有 `vnab port` 的**导出侧**（7 个引擎的 `port.rs` 各自填充），但**导入侧（把它装回另一个引擎）不在本仓库范围内**——`port.rs` 只提供模型与写出器。

| 想做什么 | 怎么做 |
| --- | --- |
| 检查包是否合法 | 读 `manifest.toml` 的 `package.format/version`，再看 `resources/index.toml` 是否自洽 |
| 只想要资源清单 | `vnab port -g GAME --no-ir` |
| 只想看脚本结构 | `vnab port -g GAME --no-resources`（清单与场景有，资源文件不落盘） |
| 引擎专有数据 | 看 `ext/<engine id>/`，那部分不保证跨引擎可读 |

## 9. 与脚本 IR 的关系

`ir/` 目录的内容由 `crates/vnab-core/src/ir/` 定义（操作域：basic/control_flow/text/image/audio/video/effect/storage/data/runtime）。IR 是"脚本的结构化表示"，`scenes/` 是"可直接播放的事件流"，两者互补：前者保留引擎语义细节，后者面向移植后的运行时。细节见 `02-核心crate/08-脚本IR与移植port.md`。
