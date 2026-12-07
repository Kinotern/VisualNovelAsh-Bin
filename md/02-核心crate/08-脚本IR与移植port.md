# 脚本 IR 与移植数据包

`ir` 定义跨引擎的无损脚本中间表示：语义化操作族（`Operation`）、参数词表（`ArgName`）、语义限定符（`Qualifier`）与保真数据模型（`Script` / `Instruction` / `Value`），并提供文本渲染。`port.rs` 定义 `vnab-port` v2 数据包的写出器与格式校验。`media.rs` 在 core 中只留接口与轻量编解码，重型解码在 `vnab-media`。

> 代码位置：`crates/vnab-core/src/ir/`、`crates/vnab-core/src/port.rs`、`crates/vnab-core/src/media.rs`

## 1. `ir`：跨引擎脚本 IR

IR 版本 `VERSION = 5`（`crates/vnab-core/src/ir/model.rs:7`）。设计立场（`ir/mod.rs:1-2`、`ir/operation/mod.rs:1-2`）：

- **操作强类型**：`Category` 由枚举变体直接派生，消费端构造不出「类别与操作矛盾」的组合（`ir/operation/mod.rs:77-94`）。
- **原生 VM 自留词表**：无法映射到共享语义的指令走 `Operation::Native`，保留自己的 `namespace` / `code` / `native_mnemonic`，绝不硬套共享名（`model.rs:29-43`）。
- **无损**：`Section::raw` 完整保留填充字节与 VM 未使用的字段，`Value` 保留 IEEE 754 位模式（含 NaN 负载与负零）（`model.rs:16-21`、`:53-56`）。

### 1.1 数据模型

| 类型 | 字段 | 语义 | 位置 |
| --- | --- | --- | --- |
| `Span` | `offset`、`size` | 在已解码资源内的字节范围 | `model.rs:9-13` |
| `Section` | `name`、`span`、`raw` | 原始段与解码后的源字节 | `model.rs:15-21` |
| `Attribute` | `name`、`value: u64` | 指令 / 参数的附加键值 | `model.rs:23-27` |
| `Opcode` | `operation`（扁平化）、`variant`（可选 `Qualifier`）、`namespace`、`code: u32`、`native_mnemonic`（可选） | `namespace`/`code`/`native_mnemonic` 是引擎侧真实操作码；共享操作不可被其替代 | `model.rs:29-43` |
| `Token` | `opcode`、`span`、`args`、`raw` | 表达式里的一个操作 | `model.rs:72-78` |
| `Arg` | `name`（扁平化 `ArgName`）、`native_name`（可选，保留原始字段名含空名）、`span`、`value`、`attributes` | 一个实参 | `model.rs:80-90` |
| `Instruction` | `id: u64`、`span`、`source_line: Option<u32>`、`opcode`、`args`、`attributes` | 一条指令 | `model.rs:92-100` |
| `Script` | `ir_version`、`format`、`format_version`、`sections`、`instructions` | 一个脚本的完整保真层 | `model.rs:102-109` |

`Value` 的 14 个变体（`model.rs:45-70`）：

| 变体 | 承载 |
| --- | --- |
| `Nil` / `Boolean(bool)` / `Integer(i64)` / `Unsigned(u64)` | 基本值 |
| `Float64Bits(u64)` / `Float32Bits(u32)` | 原始位模式，不做有损转换 |
| `Text(String)` / `Bytes(Vec<u8>)` | 字符串与原始字节 |
| `CodeAddress(u64)` / `DataAddress(u64)` | 资源内的绝对字节偏移（**不是**指令序号） |
| `InstructionTarget(u64)` | 指令序号 |
| `ResourceInstructionTarget { resource, instruction, symbol }` | 跨资源跳转（资源名 + 指令序号 + 符号） |
| `Expression(Vec<Token>)` | 内联表达式（可嵌套操作） |
| `Group(Vec<Arg>)` | 结构化参数组 |

序列化形态：`Value` 用 `tag = "kind", content = "value"`、变体名 `snake_case`（`model.rs:47`）；`Opcode` 把 `Operation` 扁平化为 `{category, operation}` 两个键（`ir/operation/mod.rs:115-122`），`variant` 缺省不写；`ArgName` 序列化为 `{category, name, index?}`（`ir/argument.rs:304-313`）。

### 1.2 参数词表 `ArgName`

`ArgName` 由 `arguments!` 宏按域生成（`ir/argument.rs:44-79`），每个名字带 `category()`、`name()`、`index()`（索引参数如 `value[3]`、`constant[0]` 保留序号，其余返回 `None`）。每个域都额外带一个 `Native(NativeArg)` 出口，容纳共享词表之外的原生字段名（`ir/argument.rs:7-42`，`NativeArg::{Named, A, B, C, K, VB, VC, SJ, Ax, Bx, SBx, SB, SC}`）。

| 域 | 典型参数（节选） |
| --- | --- |
| `Basic` | `value` / `value[i]`、`values`、`left`、`right`、`value_type`、`left_type`、`right_type`、`operator`、`count`、`byte_count`、`mode`、`flags`、`mask`、`precedence`、`duration`、`start_time`、`enabled`、`minimum`、`maximum` |
| `Storage` | `destination`、`source`、`variable`、`variable_id`、`flag_id`、`context_id`、`register`、`upvalue`、`function_index`、`constant_index`、`string_index`、`local_offset` / `local_index` / `local_descriptor`、`data_offset`、`dimension[i]`、`scope`、`storage`、`dimensions`、`initial_length` … |
| `ControlFlow` | `target`、`resolved_target`、`condition`、`next_branch_target`、`end_target`、`label_id`、`choice_id`、`default_choice`、`callee`、`argument_count`、`arguments`、`return_type`、`return_code`、`overload`、`argument_type[i]`、`case[i]` … |
| `Text` | `text`、`text_id`、`message_index`、`speaker_id`、`voice_id`、`voice_speaker_id`、`glyph_id`、`character_set`、`alignment`、`style_id`、`message`、`title`、`title_length` |
| `Audio` | `channel`、`volume` |
| `Image` | `resource`、`resource_id`、`image_frame`、`frame_count`、`offset_x` / `offset_y`、`origin_x` / `origin_y`、`rect_left` / `rect_top` / `rect_right` / `rect_bottom`、`color`、`layer`、`scale_x` / `scale_y`、`rotation`、`priority`、`width` / `height`、`opacity`、`red` / `green` / `blue` |
| `Effect` | `easing`、`easing_parameter`、`effect_id` |
| `Data` | `source_file` / `source_line` / `source_path` / `source_offset`、`properties`、`path`、`constants`、`messages`、`resources`、`labels`、`targets`、`return_targets`、`choice_targets`、`command_targets`、`signature`、`string_pool`、`padding`、`command`、`command_count`、`error_count`、`version`、`state`、`rows`、`frames`、`constant[i]`、`row[i]`、`column[i]` … |
| `Unknown` | `unknown[i]` |

### 1.3 指令集

`Operation` 是 10 个强类型域 + `Native` + `Unknown`（`ir/operation/mod.rs:59-75`）；`Category` 与之对应（`:40-57`）。下表「IR 名」即 `name()` 的返回值，也是 JSON 里 `operation` 字段的值。

**Basic（`ir/operation/basic.rs:3-31`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| Basic | `Evaluate` | `evaluate` | 求值（表达式入口） |
| Basic | `Add` / `Subtract` / `Multiply` / `Divide` / `Power` / `Remainder` | `add` / `subtract` / `multiply` / `divide` / `power` / `remainder` | 四则、幂、取余 |
| Basic | `Negate` / `Absolute` | `negate` / `absolute` | 取负 / 绝对值 |
| Basic | `BitAnd` / `BitOr` / `BitXor` / `BitNot` | `bit_and` / `bit_or` / `bit_xor` / `bit_not` | 按位与 / 或 / 异或 / 取反 |
| Basic | `ShiftLeft` / `ShiftRight` | `shift_left` / `shift_right` | 左移 / 右移 |
| Basic | `Convert` | `convert` | 类型转换 |
| Basic | `Concatenate` | `concatenate` | 拼接（字符串 / 数组） |
| Basic | `Length` / `TypeOf` / `IsValid` | `length` / `type_of` / `is_valid` | 长度 / 类型 / 有效性 |
| Basic | `CharacterCode` / `CharacterFromCode` | `character_code` / `character_from_code` | 字符 ↔ 码位 |
| Basic | `Minimum` / `Maximum` | `minimum` / `maximum` | 取小 / 取大 |
| Basic | `Random` | `random` | 随机数 |
| Basic | `PackColor` | `pack_color` | 打包颜色分量 |

**Storage（`ir/operation/storage.rs:3-25`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| Storage | `Push` / `Pop` / `Duplicate` | `push` / `pop` / `duplicate` | 栈操作 |
| Storage | `Declare` | `declare` | 声明变量 |
| Storage | `Load` / `Store` | `load` / `store` | 读 / 写存储 |
| Storage | `Reference` / `Invalidate` | `reference` / `invalidate` | 取引用 / 失效引用 |
| Storage | `BindContext` | `bind_context` | 绑定存储上下文 |
| Storage | `GetStackPointer` / `SetStackPointer` / `AdjustStackPointer` | `get_stack_pointer` / `set_stack_pointer` / `adjust_stack_pointer` | 栈指针读 / 写 / 调整 |
| Storage | `EnterFrame` / `LeaveFrame` | `enter_frame` / `leave_frame` | 进入 / 离开调用帧 |
| Storage | `GetArguments` / `GetArgument` / `GetArgumentCount` | `get_arguments` / `get_argument` / `get_argument_count` | 取全部 / 单个 / 数量参数 |
| Storage | `IndexBegin` / `IndexEnd` / `IndexSeparator` | `index_begin` / `index_end` / `index_separator` | 索引结构的起止与分隔 |

**ControlFlow（`ir/operation/control_flow.rs:3-25`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| ControlFlow | `Equal` / `NotEqual` / `Less` / `Greater` / `LessEqual` / `GreaterEqual` | `equal` / `not_equal` / `less` / `greater` / `less_equal` / `greater_equal` | 比较 |
| ControlFlow | `InstanceOf` | `instance_of` | 类型归属判断 |
| ControlFlow | `LogicalAnd` / `LogicalOr` / `LogicalXor` / `LogicalNot` | `logical_and` / `logical_or` / `logical_xor` / `logical_not` | 逻辑运算 |
| ControlFlow | `Jump` / `Branch` | `jump` / `branch` | 无条件 / 条件跳转 |
| ControlFlow | `Call` / `Return` / `Halt` | `call` / `return` / `halt` | 调用 / 返回 / 停止 |
| ControlFlow | `AddChoice` / `ShowChoices` | `add_choice` / `show_choices` | 追加选项 / 显示选项 |
| ControlFlow | `RegisterException` / `UnregisterException` | `register_exception` / `unregister_exception` | 注册 / 注销异常处理 |

**Text（`ir/operation/text.rs:3-14`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| Text | `Show` / `Clear` / `Configure` | `show_text` / `clear_text` / `configure_text` | 显示 / 清空 / 配置文本 |
| Text | `Wait` | `wait_text` | 等待文本（如等点击） |
| Text | `LineBreak` | `text_line_break` | 文本换行 |
| Text | `BeginSpan` / `EndSpan` | `begin_text_span` / `end_text_span` | 文本片段起止（注音、样式） |
| Text | `End` | `end_text` | 结束当前文本块 |
| Text | `AppendHistory` | `append_text_history` | 追加历史记录 |

**Audio / Video（`ir/operation/audio.rs:3-11`、`video.rs:3-7`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| Audio | `Play` / `Stop` | `play_audio` / `stop_audio` | 播放 / 停止 |
| Audio | `SetVolume` | `set_audio_volume` | 设置音量 |
| Audio | `Wait` | `wait_audio` | 等待播放结束 |
| Audio | `Control` / `Configure` | `control_audio` / `configure_audio` | 通用控制 / 配置 |
| Video | `Play` / `Stop` | `play_video` / `stop_video` | 播放 / 停止视频 |

**Image / Effect（`ir/operation/image.rs:3-12`、`effect.rs:2-12`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| Image | `Load` / `Clear` | `load_image` / `clear_image` | 载入 / 清除图像 |
| Image | `SetRegion` / `SetVisibility` | `set_image_region` / `set_image_visibility` | 设置区域 / 显隐 |
| Image | `Capture` / `Draw` | `capture_image` / `draw_image` | 截取 / 绘制 |
| Image | `Configure` | `configure_image` | 配置图像层 |
| Effect | `Configure` / `Transition` | `configure_effect` / `transition` | 配置特效 / 场景转场 |
| Effect | `Fade` / `StopFade` | `fade` / `stop_fade` | 淡入淡出 / 停止 |
| Effect | `Blur` / `StopBlur` | `blur` / `stop_blur` | 模糊 / 停止 |
| Effect | `Shake` / `Flash` | `shake` / `flash` | 震动 / 闪白 |

**Runtime / Data（`ir/operation/runtime.rs:3-13`、`data.rs:3-7`）**

| 域 | 变体 | IR 名 | 语义 |
| --- | --- | --- | --- |
| Runtime | `NoOp` | `no_op` | 空操作（占位） |
| Runtime | `SetFrameDuration` | `set_frame_duration` | 设置帧时长 |
| Runtime | `MarkSeen` | `mark_seen` | 标记已读（跳过用） |
| Runtime | `StopSkip` | `stop_skip` | 停止跳过 |
| Runtime | `Wait` / `Yield` | `wait` / `yield` | 等待 / 让出 |
| Runtime | `EngineCall` | `engine_call` | 调用引擎原生函数 |
| Runtime | `Save` | `save_game` | 存档 |
| Data | `SourceLocation` | `source_location` | 源位置信息 |
| Data | `Record` | `record` | 结构化记录（表 / 行 / 命令） |

`Native` 与 `Unknown` 的名字固定为 `"native"` / `"unknown"`（`ir/operation/mod.rs:109-111`）。

### 1.4 语义限定符 `Qualifier`

封闭集合（`ir/qualifier.rs:4-102`），用于在共享操作上补充歧义，例如值类型（`Integer` / `Integers` / `Float64` / `Float32` / `Text` / `Bytes` / `Many`）、地址语义（`LocalAddress` / `DataAddress` / `CodeAddress` / `AddressValue` / `ValueAddress`）、更新方式（`Assign` / `AddAssign` / `SubtractAssign` / `MultiplyAssign` / `DivideAssign` / `RemainderAssign` / `BitAndAssign` / `BitOrAssign` / `BitXorAssign` / `ShiftLeftAssign` / `ShiftRightAssign` / `LogicalNotAssign` / `UnknownUpdate`）、检查策略（`Checked` / `Unchecked` / `Strict`）、对象种类（`Speaker` / `Flag` / `Glyph` / `Ruby` / `History` / `Label` / `Music` / `Ambient` / `Looping` / `Fade` / `Layer` / `Image` / `Animation` / `Frame` / `Command` …）与各类表（`CommandTable` / `ErrorTable` / `ScriptTable` / `LabelTable` / `MessageTable` / `ResourceTable` / `ConstantTable` / `ReturnTable` / `ChoiceTable` / `AddressTable` / `WordTable` / `DataTable` / `VariableTable` / `ConfigurationTable`）。原生 VM 直接用自身助记符与字段，不需要限定符（`qualifier.rs:1-3`）。

### 1.5 渲染 `render.rs`

| 接口 | 输出 | 位置 |
| --- | --- | --- |
| `Opcode::display_name()` | 共享操作返回语义名；`Native` 返回 `native_mnemonic`，没有则 `OP_<两位大写十六进制>` | `ir/render.rs:5-15` |
| `Instruction::opcode_name()` | 同上，转为 `String` | `render.rs:28-33` |
| `Instruction::args_disassembly()` | 操作数列表 `name=value, …`（含限定符与原生脚注），可直接填表格 | `render.rs:35-49` |
| `Value::disassembly()` | 单个值的语法 | `render.rs:17-26` |

值的渲染细节（`render.rs:73-151`）：`Unsigned` 写 `0x{X:X}`；`Bytes` 写 `hex[..]`；`InstructionTarget` 写 `@000123`；`CodeAddress` / `DataAddress` 写 `code@0x..` / `data@0x..`；`ResourceInstructionTarget` 写 `资源:@000123 (符号)`；`Expression` 写 `[op{细节}(k=v) …]`；`Group` 写 `{name:value, …}`。操作码细节（`render.rs:51-71`）：有 `variant` 时写 `variant=…`；`EngineCall` 与 `Unknown` 追加 `native=<namespace>:0x<code>`（有助记符时再附 `("…")`）；`Data::Record` 有助记符时写 `command="…"`。

## 2. `port.rs`：`vnab-port` v2 数据包

格式标识 `FORMAT = "vnab-port"`、`VERSION = 2`（`crates/vnab-core/src/port.rs:15-16`）。写出模型：插件向 `PortWriter` 填充数据，**资源随添加即时落盘**（单项失败记入任务），TOML 清单与索引表在 `finish` 时统一写出，引擎专有扩展写进 `ext/<engine id>/`（`port.rs:1-5`）。

### 2.1 目录结构

```mermaid
graph TD
    R["&lt;包根&gt;"] --> MF["manifest.toml<br/>[package] [source] [screen] [text] [time]"]
    R --> RES["resources/ 目录"]
    RES --> RI["index.toml<br/>[[resource]] + [[unresolved]]"]
    RES --> RF["&lt;path&gt;<br/>资源本体（resources=true 时）"]
    R --> SC["scenes/&lt;scene&gt;.toml<br/>有序事件 [[event]]"]
    R --> IR["ir/&lt;name&gt;.toml<br/>保真层 Script（ir=true 时）"]
    R --> TX["text/&lt;lang&gt;.toml<br/>[names] [lines] [choices] [titles]"]
    R --> CH["characters.toml<br/>[[character]] + [[layout]]"]
    R --> DL["dialogue.toml<br/>[[line]]"]
    R --> VA["variables.toml<br/>[[var]]"]
    R --> GA["gallery.toml<br/>[[cg_group]] [[replay]] [[music]] [[ending]]"]
    R --> EX["ext/&lt;engine id&gt;/…<br/>引擎专有原始文件 / TOML"]
```

`scenes/` 与 `ir/` 是**边写边落**（`port.rs:397-411`、`:413-421`），其余在 `finish` 时一次写出（`:576-584`）。

### 2.2 `PortOptions` 语义

| 字段 | 默认 | 语义 | 位置 |
| --- | --- | --- | --- |
| `resources` | `true` | 是否把资源字节写到 `resources/<path>` 并计算 `blake3`；`false` 时只登记索引条目不落盘 | `port.rs:29-33`、`:373-379`、`:383-389` |
| `ir` | `true` | 是否写 `ir/<name>.toml`；`false` 时仍占用路径（防冲突）但不写文件 | `port.rs:417-420` |
| `entry` | `None` | 起始场景名，**当游戏自身数据未显式指定时**使用（对应 `vnab port --entry`） | `port.rs:23-24` |
| `language` | `None` | 原文语言代码，**当游戏自身数据未显式指定时**使用（对应 `vnab port --lang`） | `port.rs:25-26` |

注意实现的边界：core 内的 `PortWriter` 只读 `resources` 与 `ir`（全文仅 `:373`、`:386`、`:417` 三处引用 `options`）；`entry` / `language` 由命令行解析后交给插件，插件据此填 `manifest.source.entry` 与 `text.source_lang`，例如 `engines/bishop/src/port.rs:321`、`engines/yuris/src/port.rs:763`。

### 2.3 清单与索引表

`Manifest`（`port.rs:35-91`）：

| 表 | 字段 | 说明 |
| --- | --- | --- |
| `[package]` | `format`、`version`、`created_by` | 写出时固定为 `vnab-port` / `2` / `vnab <版本>`（`port.rs:318`） |
| `[source]` | `engine`、`engine_version`、`game`、`title`、`entry`、`brand` | `engine` 供导入端路由；`title` / `entry` 必填 |
| `[screen]` | `width`、`height` | 画面尺寸，`0` 视为缺失 |
| `[text]` | `source_lang`、`languages`、`player_names` | 源语言必须在 `languages` 中，且每种语言都要有 `text/<lang>.toml` |
| `[time]` | `unit`、`native_tick` | `unit` 只能是 `ms`（默认） |

`resources/index.toml`（`port.rs:229-235`、`:94-132`）：

| 表 | 字段 | 说明 |
| --- | --- | --- |
| `[[resource]]` | `id`、`path`、`kind`、`format`、`width`、`height`、`offset`、`canvas`、`scale`、`frames`、`blake3`、`source` | `kind` 必须在 `KINDS` 的 13 类内；`frames` 每项 `path` / `delay_ms` / `offset` |
| `[[unresolved]]` | `ref`（序列化为 `ref`）、`where`（`where`） | 声明「引用了但不在包里」的目标，免于悬空检查 |

资源类别 `KINDS`（`port.rs:596-597`）：`bg`、`cg`、`sprite-part`、`ui`、`bgm`、`se`、`voice`、`video`、`mask`、`font`、`anim`、`image`、`other`。

其余表：`characters.toml` = `[[character]]`（`id`、`names`、`prefix`、`layout`）+ 顶层 `[[layout]]`（不归属任何角色的组合布局），`Layout` 含 `id`、`name`、`canvas`、`parts`，`Part` 含 `resource`、`role`（`body` / `face` / `overlay` / `mosaic` / `effect`）、`offset`（`port.rs:134-164`、`:237-244`）；`dialogue.toml` = `[[line]]`（`id`、`speaker`、`voices`、`source`，`port.rs:166-175`）；`text/<lang>.toml` = `Strings`（`names` / `lines` / `choices` / `titles` 四张映射，`:177-184`）；`variables.toml` = `[[var]]`（`id`、`name`、`scope` ∈ `game` / `system` / `unknown`、`values`，`:207-215`）；`gallery.toml`（`:217-227`）。

### 2.4 场景事件

`Scene` 是「有序事件列表，每条事件为含 `op` 键的 TOML 表」（`port.rs:186-205`）；`Scene::push(op, [("k", v)…])` 是唯一构造入口。`scene()` 逐条 `check_event`，错误定位到「场景 X 的第 N 个事件」（`port.rs:397-411`）。

`check_event`（`port.rs:599-707`）支持的 `op` 与必填字段：

| `op` | 必填 / 可选 | 语义 |
| --- | --- | --- |
| `label` | `name` | 标签 |
| `line` | `id`；可选 `append` | 一句台词（文本在 `text/<lang>.toml` 里按 `id` 查） |
| `choice` | `id`、`options`（表数组，每项 `id`，可选 `goto`、`set`） | 选项分支 |
| `show` | `layers`（每层 `layer` + `resource` 或 `layout` 二选一，可选 `pos`）；可选 `transition{kind, ms}` | 显示图层 |
| `clear` | 可选 `layers`（非负整数数组） | 清除图层 |
| `music` / `sound` | 有 `resource` 时必须同时有 `loop`；可选 `fade_ms`；`sound` 另需 `channel` | 音乐 / 音效 |
| `wait` | `ms` 或 `until`（`click` / `voice` / `music` / `sound`）至少一项 | 等待 |
| `set` | `var`、`operator`、`value` | 变量赋值 |
| `if` | `cond{var, cmp, value}`、`goto` | 条件跳转（`cmp` ∈ `== != < <= > >=`） |
| `goto` / `call` | `target` | 跳转 / 调用 |
| `return` / `end` / `save_point` | 无 | 流程控制 |
| `title` / `scene_name` | `id` | 标题 / 场景名 |
| `movie` | `resource` | 播放影片 |
| `native` | `name`；可选 `core` | 原生调用（导入端忽略或转发） |

配套常量：`OPERATORS`（`= += -= *= /= %= &= |= ^=`，`port.rs:709-710`）、`TRANSITIONS`（`cut`、`crossfade`、`mosaic`、`rule`、`flash`、`move`，`:711-712`）。规范外扩展字段允许存在（导入端忽略），但不可替代必填字段（`port.rs:599-601`）。

### 2.5 文本标记

`check_text`（`port.rs:714-746`）：换行用真实换行符，`{{` / `}}` 表示字面花括号；其余 `{…}` 仅允许 `{player:N}`（N 为数字）、`{var:名字}`、`{native:原文}`、`{r:字|读音}`、`{wait}`；孤立 `}`、未闭合 `{`、未知标记都报错。

### 2.6 路径规则与冲突检测

| 函数 | 规则 | 位置 |
| --- | --- | --- |
| `logical(path)` | 统一 `/` 分隔、丢空段与 `.` 段，**保留 `..` 原样**（绝不静默消解，以免把不同路径误合为一条） | `port.rs:258-264` |
| `checked(path)` | `logical` 后立即拒绝含 `..` 或为空的路径 | `:266-272` |
| `check_path(rel)` | 委托 `fsx::check_rel_path`：Windows 禁止 / 歧义字符（如 ADS 流 `a:b`）、不以点或空格结尾、非保留设备名 | `:274-278` |
| `PortWriter::take(rel, what)` | 申请独占包内路径：非法或已占用（**含仅大小写不同**）即报「`<what>` 和 `<first>` 都要写到包里的 `<rel>`」 | `:342-351` |

### 2.7 导出流程与校验

| 阶段 | 行为 | 位置 |
| --- | --- | --- |
| 构造 | `PortWriter::new(root, engine, game, options)`；`root` 通常是工作目录的 `port`（`workplace::PORT`） | `port.rs:313-340` |
| 加资源 | `resource(Resource, data)`：校验 id 逻辑路径、去重、`take("resources/<path>")`、写字节并算 `blake3` | `:358-380` |
| 加附属文件 | `resource_file(path, data)`：不单独生成索引条目（如动画分帧） | `:382-390` |
| 文本 | `strings(lang)` 取该语言的 `Strings` 并就地填 | `:392-394` |
| 场景 | `scene(&Scene)`：`check_event` 全部通过才写；登记 `scene_ids` 并抽取事件里任意层级的 `resource` / `layout` 引用 | `:396-411`、`:748-763` |
| IR | `ir(name, &Script)` | `:413-421` |
| 扩展 | `ext_file(rel, data)` / `ext_toml(rel, v)` 写到 `ext/<engine>/` | `:423-433` |
| 收尾 | `finish(task)`，见下 | `:552-593` |

`finish` 的顺序与失败语义（`port.rs:552-593`）：

1. `task.check()`；
2. `missing()` 汇总清单缺失项——`[source]` 的 `engine` / `game` / `title` / `entry`（`entry` 还必须真的出现在已写场景中）、`variable.scope` 非法、`resource.kind` 不在规范内、`screen` 为 0、`[time] unit != "ms"`、`source_lang` 为空或不在 `languages` 里、某语言没有 `text/<lang>.toml` 或多出未声明的语言、一个场景都没有、`line.id` 重复（`:436-501`）。**任一缺失直接 `bail!`「移植包不完整：…」，清单不写出**；
3. 逐条 `check_text` 校验各语言文本，失败项经 `task.item_failed` 记入（不中断）；
4. `dangling()` 找出「既不在包里、也没列入 `[[unresolved]]`」的资源 / 布局引用（场景事件、角色组合部件、独立布局部件、台词语音、鉴赏音乐），逐项经 `task.item_failed` 记录——数据包仍照常写出，但命令以失败结束（`:503-550`）；
5. 依次写 `manifest.toml`、`resources/index.toml`、`characters.toml`、`dialogue.toml`、`text/<lang>.toml`、`variables.toml`、`gallery.toml`；
6. 返回单行汇总 `<资源数>，<角色数>，<台词数>，<场景数>`。

## 3. `media.rs` 在 core 中的角色

core 只保留**引擎侧可见的接口与轻量编解码**；重型解码器（FFmpeg、OGG/WAV/ADPCM/MP3/AAC/WMA、完整二进制元数据检视）在 `vnab-media` + `lib/vnab_media.dll`，引擎插件不直接链接 FFmpeg，而是经插件接口由宿主代解码，保证进程内只加载一份 FFmpeg（`crates/vnab-core/src/media.rs:1-6`）。

| 接口 | 语义 | 位置 |
| --- | --- | --- |
| `Provider` trait | `decode_audio`、`decode_audio_inspect`、`probe_video`、`video_frame`、`inspect_media`；后三者有默认实现（不支持时返回 `Ok(None)` 或报「当前媒体后端不支持提取视频首帧」） | `media.rs:223-242` |
| `Linked(&'static dyn Provider)` + `inventory::collect!` | 静态链接到当前二进制的提供者注册项 | `media.rs:244-247` |
| `set_provider(Box<dyn Provider>)` | 未静态链接时由宿主桥接注入的后备提供者（插件进程用） | `media.rs:249-254` |
| `provider()` | 优先取 `inventory` 的静态项，其次取 `OnceLock` 里的后备；都没有则报「没有媒体解码器」 | `media.rs:256-259` |
| 自由函数 | `decode_audio`、`decode_audio_inspect`、`probe_video`、`video_frame`、`try_inspect_media`（错误原样上抛）、`inspect_media`（失败时转成带 `warn` 的报告，不抛错） | `media.rs:261-304` |
| `is_ogg_video(bytes)` | 检查 `OggS` 首个逻辑包是否为视频流（`\x80theora`、`fishead\0`、`\x4fVP80`、`BBCD\0`、`KW-DIRAC`、`YUV4MPEG`），并顺带扫前 4 个 `OggS` 页，避免 `.ogv` 被误判成纯音频 | `media.rs:306-346` |
| `encode_wav_f32` / `encode_wav_pcm16` | 把 `browse::Audio` 编码为 WAV（tag 3 / 32 位浮点、tag 1 / 16 位 PCM），有 `Audio::loop_range` 时嵌入标准 `smpl` 循环块 | `media.rs:348-436` |
| `VideoProbe::to_inspect` | 把 FFmpeg 探测结果转成统一的 `InspectReport`（封装、视频流参数、音频流参数、全部轨道、章节、容器标签，章节同时生成 `TimelineMarker{kind: Chapter}`） | `media.rs:83-208` |

`media` 与 `browse` 的边界：`Audio` 与 `MovieSource` 定义在 `browse.rs`（`crates/vnab-core/src/browse.rs:350-519`），`media` 只消费它们；`VideoInfo` 把 `VideoProbe` 作为可选 `detail` 附带（`media.rs:211-221`）。
