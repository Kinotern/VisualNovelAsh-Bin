# KiriKiri 脚本：TJS2 字节码、反编译/回编译与剧本方言

KiriKiri 的脚本层有三套东西：编译过的 **TJS2 字节码**（`TJS2100\0`，程序逻辑）、**KAG 剧本**（`.ks` 文本 + 宏，表现层）、**编译后的剧本**（`.scn`，M2 的 PSB 容器）以及立绘/动作定义（`.stand`、`.sinfo`、E-mote 的 `motion` PSB）。本文件说明本插件如何把字节码还原成可读源码并编回去、如何从三套剧本里取出「要翻译的文字」，以及回注时的保真边界。

> 代码位置：`engines/krkr/src/tjs2.rs`、`engines/krkr/src/tjs/`（TJS2 容器与流水线）、`engines/krkr/src/kag.rs`（KAG 宏语义）

本表中的 `文件:行` 一律相对 `engines/krkr/src/`。

---

## 1. 模块地图

| 文件 | 行数 | 职责 |
|---|---|---|
| `tjs2.rs` | 2351 | TJS2 字节码容器的读/写、反汇编文本、汇编回字节码、字串提取、字节码安全审计 |
| `tjs/mod.rs` | 80 | 子模块导出；`tjs` 命名空间只有词法/语法/代码生成/反编译/打印 |
| `tjs/lexer.rs` | 750 | 词法（照引擎 `tjsLex.cpp`），保留字表 55 个 |
| `tjs/parser.rs` | 810 | 语法（照 `tjs.y`），含运算符优先级表与 17 个前缀运算 |
| `tjs/ast.rs` | 266 | 语法树（`Value`/`Unary`/`Binary`/`Arg`/`Args`/`Expr`/`Stmt`/`Function`/`Property`/`Class`） |
| `tjs/compile.rs` | 1618 | 语法树 → TJS2 指令（照 `tjsInterCodeGen.cpp`），并提供 `compile_source` |
| `tjs/print.rs` | 631 | 语法树 → TJS 源码文本 |
| `tjs/decompile/mod.rs` | 605 | 字节码 → 语法树的总控与「编回去核对」 |
| `tjs/decompile/expr.rs` | 1270 | 式子：直线指令、条件归并 |
| `tjs/decompile/stmt.rs` | 819 | 语句 |
| `tjs/decompile/live.rs` | 173 | 寄存器与标志的活跃范围 |
| `tjs/decompile/scope.rs` | 193 | 变量作用域（`for` 的声明、看不见的大括号） |
| `tjs/decompile/vars.rs` | 450 | 变量声明与起名 |
| `tjs/decompile/tests.rs` | 268 | 源码 → 指令 → 源码的往返测试 |
| `kag.rs` | 2108 | KAG 宏/标签处理函数做什么：哪些字显示在哪 |
| `ks.rs` | 668 | `.ks` 剧本里要翻译的东西、写回 |
| `scn.rs` | 943 | `.scn`（PSB）剧本布局、取文字、写回 |
| `sinfo.rs` | 719 | 立绘定义 `.sinfo`、`.stand` |
| `psb.rs` | 2397 | PSB 容器（读/改/写 + 可读无损文本形式） |
| `emote/mod.rs` | 1345 | E-mote / M2 动作（PSB `id: "motion"`）：部件树、关键帧、网格、遮罩 |
| `emote/eval.rs` | 912 | 动作/时间/变量 → 各次绘制 |
| `emote/control.rs` | 605 | 变量随时间的变化（时间线、眨眼、摇摆） |
| `msg.rs` | 243 | 翻译文本（◇◆ 双行）读写 |
| `text.rs` | 514 | 引擎文本的编码与混淆、引擎读取编码/代际 |
| `tjsdata.rs` | 112 | `Scripts.evalStorage` 读的数据文件（`.stand`、`.pos` 等） |
| `ir.rs` | 345 | 脚本 → 通用 IR（`vnab_core::ir`） |
| `names/mod.rs` | 2627 | Hxv4 文件名恢复主流程 |
| `names/drawn.rs` | 739 | 从成员内容抽候选名（含缓存格式 `VNKD`） |
| `names/macros.rs` | 801 | KAG 宏参数/标签表达式拼出的名字 |
| `names/meta.rs` | 340 | 图、声音、程序、散文本里的字串 |
| `names/pool.rs` | 219 | 跨游戏名字池 `cache/engine/krkr/names/pool.txt` |
| `names/segments.rs` | 303 | 同目录分段重组（`_`/`-`），有组合数上限 |
| `keys/mod.rs` | 499 | 在 exe/dll/tpm 里静态找过滤器，Adler-32 定用哪个 |
| `keys/startup.rs` | 391 | Hxv4 启动链：盐、`STARTUP.TJS`、`BOOTSTRAP` |
| `keys/native.rs` | 345 | 从 x86 代码取资源的盐与封包种子 |
| `keys/plugin.rs` | 230 | 插件里注册的过滤器回调（`TVPSetXP3ArchiveExtractionFilter`） |

---

## 2. TJS2 字节码容器格式

记号 `TJS2100\0`（8 字节）（`tjs2.rs:47`）。文件是「记号 + 文件总长 + `DATA` 段 + `OBJS` 段」（`tjs2.rs:137-143`、`tjs2.rs:245-260`）。

| 偏移（相对文件头） | 类型 | 含义 | 位置 |
|---|---|---|---|
| `0x00` | 8 × u8 | `"TJS2100\0"` | `tjs2.rs:47`、`tjs2.rs:139` |
| `0x08` | u32 | 文件总长；必须等于实际长度，否则报错 | `tjs2.rs:140-141` |
| `0x0C` | 4 × u8 | 段标记 `"DATA"` | `tjs2.rs:248` |
| `+4` | u32 | 段长（含这 8 字节头），`chunk()` 用 `len - 8` 取内容 | `tjs2.rs:131-135` |
| — | — | 常量池区（见 2.1） | `tjs2.rs:145-175` |
| 之后 | 4 × u8 + u32 | 段标记 `"OBJS"` + 段长 | `tjs2.rs:249` |
| 段内 `+0` | u32 | 顶层对象序号（`.top`） | `tjs2.rs:252` |
| 段内 `+4` | u32 | 对象个数 | `tjs2.rs:253` |
| 之后每项 | 4 × u8 + u32 + 体 | 标记 `"TJS2"`、对象长度、对象体 | `tjs2.rs:254-256` |

三段都必须恰好用完，多一个字节就报「多余的数据」（`tjs2.rs:173`、`tjs2.rs:250`、`tjs2.rs:258`）。

### 2.1 常量池

7 个池按固定顺序排列（`tjs2.rs:62`），下标是 `类型 - 3`（`tjs2.rs:85-87`）：

| 池 | 类型号 | 一项的大小 | 编码 | 位置 |
|---|---|---|---|---|
| 整数 1 字节 | 6 | 1 | 符号扩展进 `Lit::Bits(u64)` | `tjs2.rs:161` |
| 整数 2 字节 | 7 | 2 | i16 → i64 | `tjs2.rs:162` |
| 整数 4 字节 | 8 | 4 | i32 → i64 | `tjs2.rs:163` |
| 整数 8 字节 | 9 | 8 | 原样 | `tjs2.rs:164` |
| 实数 `REAL = 5` | 5 | 8 | 浮点位原样保存 | `tjs2.rs:18`、`tjs2.rs:164` |
| 字串 `STRING = 3` | 3 | 不定长 | u32 个数 + 每项 u16 个数 + UTF-16 码元，每项后 `align4` | `tjs2.rs:151-156` |
| 八位组 `OCTET = 4` | 4 | 不定长 | u32 个数 + 每项 u32 长度 + 字节，每项后 `align4` | `tjs2.rs:151-156` |
| 引用类型 | 0 / 1 / 2 / 10 | — | `void`、`null`、对象号、生成器，都不存在池里 | `tjs2.rs:53-59` |

### 2.2 对象体

对象头是固定 12 个 i32：`parent`、`name`、`kind`，再接 `FIELDS` 的 10 个字段（`vars`、`reserve`、`frame`、`args`、`unnamed`、`collapse`、`setter`、`getter`、`super`），缺省值是 `parent/-1`、`collapse/-1`、`setter/-1`、`getter/-1`、`super/-1`，其余 0（`tjs2.rs:65-66`、`tjs2.rs:182-193`）。

| 段 | 编码 | 位置 |
|---|---|---|
| 源码位置表 | u32 个数 `n`，`n*8` 字节：前 `n*4` 是代码位置（u32），后 `n*4` 是源码位置（i32） | `tjs2.rs:194-200` |
| 指令 | u32 个数 + 每个 i16（一个指令占若干 i16） | `tjs2.rs:201-202` |
| 对齐 | 写的时候 `align4` | `tjs2.rs:219`、`tjs2.rs:241-243` |
| 数据表 | u32 个数 + 每项 `(i16 类型, i16 池序号)` | `tjs2.rs:203` |
| 父类入口 | u32 个数 + 每个 i32 | `tjs2.rs:204` |
| 成员 | u32 个数 + 每项 `(i32 名字池序号, i32 对象号)` | `tjs2.rs:205` |

对象种类 8 种：`toplevel`、`function`、`expr`、`property`、`setter`、`getter`、`class`、`super`（`tjs2.rs:72`），另允许文本里写 `context<数字>`（`tjs2.rs:1546-1547`）。

---

## 3. `tjs2.rs`：反汇编流水线与文本形态

### 3.1 对外接口

| 函数 | 作用 | 位置 |
|---|---|---|
| `is_tjs2(head)` | 认记号 | `tjs2.rs:119-121` |
| `strings(bytes)` | 只读常量池里的全部字串（自动路径/覆盖规则的关键字预筛用它） | `tjs2.rs:363-367` |
| `disassemble(bytes)` | 字节码 → 反汇编文本 | `tjs2.rs:841` |
| `bodies(bytes)` | 字节码 → `(top, Vec<Body>)`，供反编译 | `tjs2.rs:888` |
| `units(bytes)` | 字节码 → 指令单元（每条指令的操作数、目标标号） | `tjs2.rs:1028` |
| `assemble(text)` | 反汇编文本 → 字节码 | `tjs2.rs:1624-1636` |
| `build_bodies(top, bodies)` | 已编译对象 → `TJS2100\0` 字节码 | `tjs2.rs:1651` |
| `concat_patterns(bytes)` | 提取字符串拼接模式（找名字用） | `tjs2.rs:2012` |
| `validate_bytecode(bytes)` | 字节码安全审计（`BytecodeAudit`） | `tjs2.rs:1817` |

### 3.2 文本形态

文本是「指示行 + 对象段 + 指令行」的混合体（`tjs2.rs:1-36`）。要点：

| 元素 | 写法 | 位置 |
|---|---|---|
| 版本 | `.tjs2 100`（只接受 100） | `tjs2.rs:4`、`tjs2.rs:1569-1572` |
| 顶层 | `.top @0` | `tjs2.rs:5`、`tjs2.rs:1573-1576` |
| 对象头 | `toplevel @0 "startup.tjs" frame=5`，字段等于缺省值不写 | `tjs2.rs:7`、`tjs2.rs:20-21`、`tjs2.rs:1554-1561` |
| 源码位置 | 行首的数（字符偏移，多个用逗号）；不合规律的整表写 `.source 代码位置:源码位置 …` | `tjs2.rs:8`、`tjs2.rs:22`、`tjs2.rs:1609-1616` |
| 寄存器 | `%n`；`-1` 是 `this`、`-2` 是 `this` 代理、`-3` 起是参数；`%2."name"` 成员、`%2.%3` 下标 | `tjs2.rs:23` |
| 常量 | `void`、`null`、`"字串"`、`123`、`1.5`、`<% 01 FF %>`、`@5`、`gen@5`；非常规整数写 `5:i32`；非常规浮点写 `0r` + 16 位十六进制；认不出的写 `raw(类型, 序号)` | `tjs2.rs:24-25`、`tjs2.rs:498-527` |
| 参数表 | `(%1, %2)`、`(...)`、`{%1, *%2, *}` | `tjs2.rs:26` |
| 跳转 | 目标写标号；不在指令开头的写 `.+3` | `tjs2.rs:26`、`tjs2.rs:1480-1487` |
| 未知指令 | 从那里起写成 `.word` | `tjs2.rs:27`、`tjs2.rs:1593-1596` |
| 错开的登记 | `.define`（编译器把函数/类的登记指令挪到对象开头） | `tjs2.rs:28-29`、`tjs2.rs:1589-1592` |
| 类成员/父类 | `.property "名字" @n`、`.super L3 …` | `tjs2.rs:30`、`tjs2.rs:1597-1608` |
| 不合规律的常量池 | `.pool`（整池）、`.data`（该对象数据表），非首现引用写 `#池序号` / `[数据表序号]` | `tjs2.rs:32-34`、`tjs2.rs:1577-1588` |

`.define` 的语义值得单独记住：编译器把对象的登记指令前置，常量却在源码里出现的位置进数据表，两者不同步；文本就用 `.define` 标出「从这里开始的一项登记对应开头的一项」，汇编时 `resolve()` 按 `registers` 切出的登记单元重排引用顺序（`tjs2.rs:1329-1352`、`tjs2.rs:753-780`）。

---

## 4. `tjs/*`：反编译流水线（lexer → parser → AST → decompile）

```mermaid
flowchart LR
  B[TJS2 字节码] --> U[tjs2::bodies: 对象/指令/常量池]
  U --> L[live.rs: 寄存器与标志活跃范围]
  L --> S[stmt.rs / expr.rs: 语句与式子]
  S --> C[条件跳转图 → && / || / ?:]
  C --> V[vars.rs / scope.rs: 声明与起名]
  V --> A[Vec&lt;Stmt&gt; 语法树]
  A --> P[print.rs: TJS 源码]
  A --> K[compile.rs: 编回指令]
  K --> E{逐条相同?}
  E -- 否 --> X[换写法重试 → 仍不同则报错]
  E -- 是 --> OK[采用]
```

### 4.1 各阶段的数据结构

| 阶段 | 数据结构 | 位置 |
|---|---|---|
| 词法 | `Token`: `Const(Value)`、`Symbol`、`Mark(&'static str)`、`RegExp{pattern, flags}`、`End`；保留字 55 个 | `tjs/lexer.rs:11-21`、`tjs/lexer.rs:23-79` |
| 语法 | `parser::script` / `code` / `expression`；`LEVELS`（10 层二元优先级）、`PREFIX`（17 个前缀） | `tjs/parser.rs:9-24`、`tjs/parser.rs:62`、`tjs/parser.rs:75` |
| 语法树（表达式） | `Expr` 21 个变体：`Const`、`Void`、`This`、`Super`、`Global`、`Symbol`、`Func`、`Array`、`Dict`、`ConstArray`、`ConstDict`、`RegExp`、`Unary`、`Binary`、`Assign(Option<Binary>, ..)`、`Swap`、`Cond`、`Comma`、`If`、`Member`、`Index`、`WithMember`、`Call`、`New` | `tjs/ast.rs:94-126` |
| 语法树（语句） | `Stmt`：`Empty`、`Expr`、`Var`、`Function`、`Property`、`Class`、`Block`、`If`、`While`、`DoWhile`、`For`、`Switch`、`Case`、`With`、`Try`、`Throw`、`Return`、`Break`、`Continue`、`Debugger` | `tjs/ast.rs:175-198` |
| 声明 | `Param{name, default}`、`Collapse::{Unnamed, Named}`、`Function{name, params, rest, body, object}`、`Property{name, setter, getter, setter_first, object}`、`Class{name, extends, body, object}` | `tjs/ast.rs:130-172` |
| 活跃范围 | 一条语句到「没有活着的临时寄存器」为止 | `tjs/decompile/mod.rs:3`、`tjs/decompile/live.rs:1` |
| 条件 | 条件跳转连成的图归并成 `&&`、`||`、`?:` | `tjs/decompile/mod.rs:3` |
| 输出 | `print::script` / `print::expression`，`is_name` 判断能否当标识符 | `tjs/print.rs:9`、`tjs/print.rs:16`、`tjs/print.rs:608` |

### 4.2 「编回去核对」是硬约束

`decompile` 的契约写在模块头：**每个函数反编译完都用 `compile` 编回去，和原来的指令逐条相同才算数，否则报错**（`tjs/decompile/mod.rs:1-4`）。实现上：

1. 编译器会把「跳到跳转上」的跳转接着跳，所以找跳转原目标时按这条规则逐个试，编得回去的那个就是原目标（`tjs/decompile/mod.rs:4`、`tjs/compile.rs:1296-1297`）。
2. 语句与式子都会「几种写法挨个试」（`tjs/decompile/mod.rs:500-531`）；起名之后再核一次，失败报「起名以后编回去不一样」（`tjs/decompile/mod.rs:582`）。
3. 静态分析用的快速通道 `decompile_for_analysis` 跳过起名后的二次回验，并支持任务取消（`tjs/decompile/mod.rs:39-42`）。
4. 递归深，统一在专用的大栈线程池上跑；已在池内则内联，跨 Rayon 池时经普通作用域线程桥接以免自死锁（`tjs/decompile/mod.rs:48-90`）。

输出文本形态：`scr source` 写文件时统一 `\r\n` 并加 BOM（引擎把它当 UTF-8 读）（`cmd/mod.rs:1295-1297`）。

---

## 5. `tjs/compile.rs`：回编译怎么保证字节一致

结论先说：源码承诺的是**指令逐条相同**（`tjs/decompile/mod.rs:1`）；整文件字节一致靠下面 12 条序列化规则的确定性。任何一条被破坏都会让「编回去」失败或写出不同字节。

| # | 策略 | 说明 | 位置 |
|---|---|---|---|
| 1 | 指令选择照引擎 | 一句一句照 `tjsInterCodeGen.cpp`，`compile()` 的收尾永远是 `srv %0` + `ret` | `tjs/compile.rs:1`、`tjs/compile.rs:274-276` |
| 2 | 顶层/函数/类的开头形状 | `Kind::Top` 直接走语句；`Kind::Class` 先 `const/addci/cl/…`；`Super` 每个父类 `srv`+`ret`+`nop` | `tjs/compile.rs:225-252`、`tjs/compile.rs:227-236` |
| 3 | 参数默认值与剩余参数 | 形参从 `%-3` 起，`cdeq`+`jnf` 生成默认值分支；`Collapse` 只登记名字 | `tjs/compile.rs:253-272` |
| 4 | 寄存器基准 | `frame` 从 1 开始；`-1` this、`-2` this 代理、`-3` 起参数 | `tjs/compile.rs:217`、`tjs2.rs:23` |
| 5 | 条件是标志寄存器 | `FLAG = i32::MIN`、`FLAG_I = i32::MIN + 1`，正反两态 | `tjs/compile.rs:76-80` |
| 6 | 跳转先记指令下标 | `Operand::Target(usize)` 是「第几条指令」，序列化时才换成字偏移；没填的目标报错 | `tjs/compile.rs:35-37`、`tjs/compile.rs:388` |
| 7 | 跳转追链 | `thread()` 复现「跳到跳转上就接着跳」，决定条件与循环的归并目标 | `tjs/compile.rs:1296-1297` |
| 8 | 片段重编 | `Place { frame, slots, withs, tries, base }` 让式子/语句在任意上下文单独重编（试写法的核心） | `tjs/compile.rs:289-320` |
| 9 | 常量池顺序 | 按对象顺序的「名字、数据表、成员」去重（`Object::refs`），首现为准；`Pool::put` 有 hint 就用、否则查重、再否则追加 | `tjs2.rs:32-34`、`tjs2.rs:229-233`、`tjs2.rs:336-345` |
| 10 | 数据表顺序 | 按指令里出现的顺序；与最近 `WINDOW = 20` 项相同则重用 | `tjs2.rs:32-34`、`tjs2.rs:49-50`、`tjs2.rs:827-839`、`tjs2.rs:1364` |
| 11 | `.define` 重排 | 有 `.define` 时按登记单元重排引用顺序，再逐项落到数据表 | `tjs2.rs:1329-1368`、`tjs2.rs:753-780` |
| 12 | 字串与对齐 | 字串按 UTF-16 码元存，每项后 `align4`；整数按最短宽度存（`int_kind`）；浮点存原始位 | `tjs2.rs:151-156`、`tjs2.rs:241-243`、`tjs2.rs:498-508`、`tjs2.rs:18` |

补充约束：

- 对象头的 12 个 i32 永远是满的（缺省值也写），所以 `build()` 逐个 `to_le_bytes` 写 12 个字，不能省（`tjs2.rs:210-227`）。
- 版本号固定 100，`.tjs2` 只接受 100（`tjs2.rs:1569-1572`）。
- 对象名是常量池里的字串，汇编时把名字绑进池（`bind`）（`tjs2.rs:1656-1657`、`tjs2.rs:355-359`）。
- 不合规律的文件（例：常量池顺序异常、数据表显式写出）用 `.pool` / `.data` 显式表达，改过的常量找不到就补在末尾（`tjs2.rs:33-34`）。
- 编译完成后可做字节码审计：`validate_bytecode` 检查可执行对象、`reserve` 等；测试明确要求每个可执行对象的 `reserve >= 2`（`tjs2.rs:1817`、`tjs/compile.rs:1593-1617`）。
- `compile_source` 是「源码 → 语法树 → 指令 → 字节码」的一站式入口，`scr compile` 用它（`tjs/compile.rs:1537-1551`）。

**不能保证的**：变量名、注释、空白、原始缩进——反编译是重新起名与重新打印的（`tjs/decompile/vars.rs:1`、`tjs/print.rs:9`）。所以「字节一致」的对象是指令与常量池，不是源码文本。整文件是否与原字节完全相同，源码只给了「指令逐条相同 + 池顺序重建」这两条依据（`tjs/decompile/mod.rs:1`、`tjs2.rs:32-34`），更强的整文件等价断言未在源码中出现——**未确认**。

---

## 6. `kag.rs`：KAG 标签解析与文本抽取

`kag.rs` 不解「剧本语法」，它解**宏做什么**：把游戏自己的宏、标签处理函数、TJS 函数当作程序，跟着参数算出「哪个字显示在哪」（`kag.rs:1-8`）。

| 概念 | 含义 | 位置 |
|---|---|---|
| `World` | 汇总宏、TJS 函数、层定义，供 `ks::entries` 查询 | `kag.rs:259` |
| `Shows` | 一次使用显示什么：`stops`（一句话到此为止）、`clears`（清正文层）等 | `kag.rs:134-140` |
| `Name` | 名字的两种来法（写死的 / 由宏参数算的） | `kag.rs:150` |
| `Way` | 显示方式：`Ch`（消息层字）、`Draw`（画在图层上）、`Link`（选项）、`History`（只进履历） | `kag.rs:98-108` |
| `Sink` | 一处显示：值、方式、层（`Entry` 或 `Named`）、走到这里的条件 | `kag.rs:110-118` |
| `Info` | 一个宏的效果：`stops`/`clears`/`flows`/`jumps`/`sinks`/`last`/`unknown` | `kag.rs:120-132` |

判定规则（模块头，`kag.rs:1-8`）：

- 写到**正文层以外**的消息层、或单独进履历（`historyLayer.store`）的字 → 说话人；写到正文层、`drawText` 画的、`link` 里的 → 要显示的字；没显示出来的（立绘名、音声名、文件名）不算给人看的。
- 宏里有换页、等点击、清掉正文层的 → 一句话到它为止（`STOPS = ["p","l","s","ct","cm"]`，`kag.rs:25`）。
- 改流程的标签：`FLOW = ["jump","call","return","s"]`（`kag.rs:28`）。
- KAG 自己给人看的参数共 8 组：`ch.text`、`ruby.text`、`link.hint`、`button.hint`、`clickable.hint`、`title.name`、`input.prompt`、`input.title`（`kag.rs:31-32`）。
- 正文层的定义：宏开始时的当前层；宏里换过当前层的，是结束时的当前层。只认 KAG 标签、消息层方法与 `kag.current`，其余照脚本执行——分支都走、循环走一遍（`kag.rs:7-8`）。
- 有上限：调用深度 40、单次分析步数 8000，防大型 KAGEX 类库的同名方法组合爆炸（`kag.rs:19-22`）。

## 7. `ks.rs`：`.ks` 剧本的要翻译项与写回

| 项 | 规则 | 位置 |
|---|---|---|
| 条目种类 | `Kind::{Name, Msg, Title, Str}`，标签写 `name`/`msg`/`title`/`str` | `ks.rs:17-35` |
| `Entry` | `kind`、`text`、`span`（整份文本里的位置，写不回去的标签名是 `None`）、`joints`（换行写法）、`attr`（属性值原文是否带引号） | `ks.rs:37-49` |
| 逐项切分 | `items()` 按行扫：`;` 注释、`*标签|标题`、`@标签`、正文里的 `[…]`，`iscript` 块整段归 `Script` | `ks.rs:184-243`、`ks.rs:165-182` |
| 非剧本判定 | 第一个未闭合的 `[`（`[[`、注音不算）→ 不是能执行的剧本（样本里是给脚本读的数据文件叫了 `.ks`） | `ks.rs:245-264` |
| 正文规则 | 一句话到换页、等点击、清屏、换说话人、改流程为止；中间的标签与注释原样留在文字里，换行写成 `\n`；`[r]` 后的换行不给人看，写回时还原；`[漢字'かんじ]` 注音是正文的一部分 | `ks.rs:1-8` |
| 说话人 | 写到正文层以外消息层的参数；宏里写死的（`[伊知花 vo=…]`）、变量只给看 | `ks.rs:3-4` |
| 不吃的东西 | `iscript` 块、宏定义里的不算；写回只换对应那一段，其余逐字不变 | `ks.rs:6-7` |
| 写回 | `apply(text, &[(Range, String)])`：按起点排序、跳过非法区间、其余原样拼接 | `ks.rs:510-526` |
| 保真测试 | 每个有 `span` 的条目「原样写回必须等于原文切片」 | `ks.rs:544-550` |

## 8. `scn.rs` / `psb.rs` / `sinfo.rs` / `emote/*`

### 8.1 `.scn`（KAGEX 编译剧本，PSB）

根字典 `scenes` 是场景列表；`title` 是标题（字串或各语言列表）、`label` 是标签、`texts` 是正文、`selects` 是选项（`scn.rs:1-15`）。正文有两种布局，靠场景有没有 `version` 区分（`scn.rs:186-190`）：

| 布局 | 一条正文的结构 | 位置 |
|---|---|---|
| 无 `version`（旧） | `[说话人, 显示名, 正文, 语音, 标志, 状态, 不等待时间, 读音用的, 检索用的]`；正文也可为各语言列表，一种语言是 `[显示名, 正文, 读音用的, 检索用的]` | `scn.rs:1-10`、`scn.rs:132-160` |
| 有 `version`（新） | `[说话人, [各语言], 语音, 标志, 状态, 不等待时间]`；一种语言是 `[显示名, 正文, 字数, 读音用的, 检索用的]` | `scn.rs:9-12`、`scn.rs:135-140` |

判定「是不是剧本」只看根上 `scenes` 是不是字典列表（`scn.rs:75-78`）。取文字时按路径（`Step::Key/At`）记录每一处的位置，写回用 `BTreeMap<Vec<Step>, String>` 精确替换（`scn.rs:705`）。派生的 `Derived` 字段（字数、读音、检索用）是编译时从正文算的，没写的引擎拿正文本身（`scn.rs:12-14`、`scn.rs:37`）。另有 `plain`（去标记）、`length`（字数）、`markup`（控制码规范化写法）（`scn.rs:454-471`）。

### 8.2 `psb.rs`（容器，所有 `.scn`/`.pimg`/E-mote 的底座）

| 项 | 内容 | 位置 |
|---|---|---|
| 记号 | `"PSB\0"`；外壳 `mdf\0`（zlib）、`PSZ\0`（有保留字的 zlib）；`mzs\0`（Zstandard）不支持 | `psb.rs:16`、`psb.rs:177-185`、`psb.rs:382-396` |
| 头大小 | v1/v2 = 40、v3 = 44、v4+ = 56 字节 | `psb.rs:252-258` |
| 头字段 | `length`、`names`、`strings`、`strings_data`、`chunk_offsets`、`chunk_lengths`、`chunk_data`、`entries`，v3 起加 `checksum`，v4 起加 `extra_offsets`/`extra_lengths`/`extra_data` | `psb.rs:236-250`、`psb.rs:262-279` |
| 加密 | xorshift128 流，密钥是第 4 个状态字；`Crypt { key, header, body }`，可只加密头、只加密正文、或两者 | `psb.rs:187-233` |
| 正文加密范围 | 结构区到资源块表之前；v4 的 `extra_first` 布局须止于 `chunk_offsets.min(extra_offsets)` | `psb.rs:330-335` |
| 值 | `Void`/`Null`/`Bool`/`Int(i64, 宽度)`/`Float`/`Double`/`Array`/`Str`/`Res`/`Extra`/`List`/`Dict`，深度上限 200 | `psb.rs:21-40`、`psb.rs:18-19` |
| 路径 | `Step::{Key, At}`，`Display` 成 `.key`/`[i]` | `psb.rs:161-175` |
| 无损写回 | `Layout` 记住键名表原字节、头长度字段、CESU-8、字典是否排序、资源对齐、附加块是否在前、资源是否共用 | `psb.rs:357-374` |
| 文本形式 | 可读无损的文本形式（`to_text`/`from_text`），供导出与回注 | `psb.rs:1`、`datapack.rs:470-479` 同风格 |

`.stand` / `.pbd` 这类数据包（PackinOne `saveDataPack`）走 `datapack.rs`：头 16 字节 `TJS/` 或 `TJS\`、压缩方式（`n`/`4` LZ4）、`s0\0`、种子 u32、加密方式 u16、IV 长度 u16，后面是 IV；内容是「先压缩后加密」，末尾 4 字节是类型字节的校验和（`datapack.rs:1-8`、`datapack.rs:23-43`、`datapack.rs:395-468`）。加密 1–3 是 ChaCha8/12/20 带扩展块，4–6 同样轮数但只出一块（`datapack.rs:28`）。

### 8.3 `.sinfo`（立绘定义）

语法照模块头（`sinfo.rs:1-20`）：

```text
common 图层                                var  变量  数
dress  服装  base  图层                     rename  dress|diff|pose|face  新名  旧名
dress  服装  diff  差分  图层  表情的组      dress  服装  diffface  差分  默认表情
face   表情  图层  条件                      target 对象
addgroup 组  add  追加  图层  条件
```

- 条件是该游戏的 TJS 式子，在 `var` 定义的变量与 `dress`/`pose` 里求值；`eye2` 是 `(int)eye==+2` 的简写（`sinfo.rs:14-15`）。
- 追加图层（脸红等）由剧本逐次指定，默认不显示（`sinfo.rs:15`）。
- 引擎不认的行不管；引擎认而这里没做的（`facegroup`、`fgname`、`fgalias`、`ondress`、`onpose`、`onface`、带 `$条件` 的图层名）**报错**（`sinfo.rs:16-17`）。
- `Sinfo` 的结构：`commons`、`dresses`（各含 `poses`）、`faces`、`adds`（组 → 各追加）、`variables`（`sinfo.rs:59-67`）。
- `.stand`（`Scripts.evalStorage` 的数组）解析成 `StandEntry{name, filename, sinfo, extra}`（`sinfo.rs:69-113`）；`sinfo` 没写时默认 `<filename>.sinfo`，再不行 `<filename>_info.txt`（`sinfo.rs:76-77`）。

### 8.4 E-mote（`emote/*`）

一份 `motion` PSB 有若干「角色」（`object`），每个角色若干动作（`motion`），动作是一棵图层树；图层内容是图（`src/…`）、空白框（`blank/宽:高:原点x:原点y`）、另一个动作（`motion/角色/动作`）或形状；总动作在 `metadata.base`（`emote/mod.rs:1-8`）。

| 结构 | 含义 | 位置 |
|---|---|---|
| `Model` / `Motion` / `Layer` / `Frame` / `Parameter` / `Icon` / `Curve` | 角色、动作、图层、关键帧、变量、图标、曲线 | `emote/mod.rs:79`、`emote/mod.rs:189-271` |
| `is_motion(psb)` | 认「是不是动作 PSB」 | `emote/mod.rs:271` |
| `Play` | 播放状态机 | `emote/mod.rs:379` |
| `Package` / `cached` | 解析缓存 | `emote/mod.rs:719-741` |
| `View` / `describe` / `inspect` | 预览数据、概览文本、检视报告 | `emote/mod.rs:742-899` |
| 求值 | 每层找关键帧、插值 → 叠父层位置/矩阵/不透明度 → 子动作 → 网格（贝塞尔面、沿父层面再变形）→ 按优先级列绘制、按深度稳定排序 → 模板遮罩 | `emote/eval.rs:1-5` |
| 时间变化 | 时间线、眼睛/眉毛过渡、眨眼、胸与头发摇摆（缓动是进度的幂） | `emote/control.rs:1-8` |

---

## 9. 翻译文本（`msg`）通路

`.ks` 与 `.scn` 共用同一种导出格式（`msg.rs:1-4`）：

```text
◇编号◇种类◇原文
◆编号◆种类◆译文
```

- 种类：`name` 说话人、`disp` 单独写的显示名、`msg` 正文、`select` 选项、`title` 标题、`str` 其他给人看的参数（`msg.rs:3-4`）。
- 正文里的控制符（`[r]`、`\n`、`%150;`）是引擎自己的写法，原样留着；真正的换行字符写成 `{\x0A}`、`{\x0D}`（`msg.rs:4`、`msg.rs:34-40`）。
- `Source::{Ks, Scn}` 决定来源：`.scn` 按内容认（`scn::is_scn`），`.ks` 按扩展名认（`msg.rs:42-61`）。
- 每条带 `editable`：标签名这类写不回去的是 `false`（`msg.rs:24-32`、`msg.rs:63-67`）。
- 命令：`msg export` 写 `msg\txt\<封包>\<成员>.txt`；`msg import` 从 `msg\wk` 回注并回封到 `archive\out\`（`cmd/msg.rs:20-33`）。

TJS2 与文本的导出走另一条：`ops::to_text_opts` 按内容认种类后分别调 `tjs2::disassemble` / `text::decode`（`ops.rs:165-190`）；`scr export` 写到 `scr\txt\<封包>\<成员>.txt`，`scr source` 只处理 TJS2 字节码（`cmd/mod.rs:1288-1302`）。

---

## 10. `names/*` 文件名还原与 `keys/*` 密钥/启动解析

### 10.1 名字还原

封包里只有目录哈希（8 字节）与文件哈希（32 字节），插件从游戏自身与历史数据里找候选，算哈希对上才认（`names/mod.rs:1-16`）。

| 来源 | 说明 | 位置 |
|---|---|---|
| `Script` | 脚本、剧本、数据表、文本、图/声音带的文字、exe 与插件里的字串（含拼接与引擎补扩展名） | `names/mod.rs:33-34`、`names/meta.rs:1-2`、`names/macros.rs:1-13` |
| `Numbered` | 已认出的名字换一段同宽编号 | `names/mod.rs:35-36` |
| `Pool` | 跨游戏名字池（`cache/engine/krkr/names/pool.txt`，只存名字不存来处） | `names/mod.rs:37-38`、`names/pool.rs:1-6` |
| `Segments` | 同目录已认出名字按 `_`/`-` 分段做笛卡尔积，超过 `LIMIT` 就跳过并记录 | `names/mod.rs:39-40`、`names/segments.rs:1-5` |
| `List` | 导入的名单（`names import` / `analysis\names.txt`） | `names/mod.rs:41-42` |

候选抽取有缓存：一个封包一个文件，`cache/engine/krkr/names/drawn/<大小>-<修改时间>.<VERSION>.bin`，格式 `VNKD` + 个数 + 每项（位置、大小、Adler-32、是否图层表、三段字串表），小端；成员按数据位置找，大小与 Adler-32 也对上才用（`names/drawn.rs:1-6`）。认出一个名字可能带出更多名字，反复到没有新的为止；之后依次试编号变体、名字池、分段重组，哪一步有新的就回去接着找（`names/mod.rs:1-16`）。

### 10.2 密钥与启动解析（Hxv4）

启动链全静态：exe 资源里的盐、`RCDATA/STARTUP.TJS`（一段 TJS 字节码，调用 `_bootStrap`）、`RCDATA/BOOTSTRAP`（压着的 DLL，含 PARAMS / WARNING / UNIQUE 记录与种子）（`keys/startup.rs:1-4`）。

| 步骤 | 做法 | 位置 |
|---|---|---|
| 定位 | `RCDATA/STARTUP.TJS` + `TEXT/127` 里的 `bres://./…/` 路径 | `keys/startup.rs:39-56` |
| 解启动脚本 | `hxv4::resource(密文, 路径, 盐)` | `keys/startup.rs:54` |
| 解 `BOOTSTRAP` | 同样解密后读「存长、原长」再 `inflate` | `keys/startup.rs:59-69` |
| 字节码分析 | 只做常量传播，不执行；从 `_bootStrap` 的调用参数取 PARAMS/UNIQUE/种子 | `keys/startup.rs:1-2`、`keys/startup.rs:18-24` |
| 产出 | `Recovered::{Hxv4(Keys), Cxdec(Vec<Filter>)}` | `keys/startup.rs:84-88` |
| 兜底 | 插件（tpm/dll）里 `TVPSetXP3ArchiveExtractionFilter` 的回调（认得滚动异或）；认不出就报 | `keys/plugin.rs:1-8` |
| 再兜底 | 由成员已知文件头反推简单异或，Adler-32 只允许唯一命中 | `keys/mod.rs:6-7`、`xp3.rs:490-519` |

---

## 11. 工作流示例（导出 → 编辑 → 回注）与可验证性

```text
# 1) 看游戏：过滤器、密钥、封包
vnab krkr -g <游戏目录> info

# 2) 解包 + 导出可编辑文本（脚本/PSB/文本 → scr\txt）
vnab krkr -g <游戏目录> pak extract
vnab krkr -g <游戏目录> scr export --encoding auto

# 3) 只要 TJS2 源码
vnab krkr -g <游戏目录> scr source

# 4) 翻译文本（◇◆ 双行）
vnab krkr -g <游戏目录> msg export

# 5) 编辑工作稿：<工作目录>\scr\wk、<工作目录>\msg\wk
# 6) 回注并回封（写到 archive\out\）
vnab krkr -g <游戏目录> msg import
vnab krkr -g <游戏目录> scr import
```

目录约定（`cmd/mod.rs:48`、`crates/vnab-core/src/workplace.rs` 的 `Dir`）：`archive\unpack`、`archive\out`、`scr\txt`、`scr\src`、`scr\wk`、`msg\txt`、`msg\wk`、`pic\png`、`pic\new`、`pic\layers`、`save\out`、`analysis`。

### 可验证性

| 层面 | 怎么验 | 位置 |
|---|---|---|
| TJS2 反编译正确性 | 每个函数编回去必须与指令逐条相同，否则报错 | `tjs/decompile/mod.rs:1-4`、`tjs/decompile/mod.rs:500-531` |
| TJS2 回编译安全性 | `validate_bytecode` 审计；测试要求 `reserve >= 2` 与可执行对象数 | `tjs2.rs:1817`、`tjs/compile.rs:1593-1617` |
| 往返测试 | `源码 → 指令 → 源码` 的用例集 | `tjs/decompile/tests.rs:1`、`tjs/compile.rs:1557-1590` |
| `.ks` 写回保真 | 有 `span` 的条目原样写回必须等于原文切片 | `ks.rs:544-550` |
| `.scn` 写回保真 | 按 `Step` 路径精确替换，只动命中的那几格 | `scn.rs:705` |
| `.sinfo` 严格性 | 引擎认而这里没做的命令直接报错，不静默忽略 | `sinfo.rs:16-17`、`sinfo.rs:391` |
| 字节码字串抽取 | `tjs2::strings` 只读 `DATA` 段的字串池，供关键字预筛 | `tjs2.rs:363-367`、`autopath.rs:53-74` |

### 限制

| 限制 | 位置 |
|---|---|
| 只支持 TJS2 版本 100（`TJS2100\0`） | `tjs2.rs:47`、`tjs2.rs:1569-1572` |
| 认不出的指令只能写成 `.word`，不解释语义 | `tjs2.rs:27` |
| 反编译报告错时不降级输出（宁可失败也不写错源码） | `tjs/decompile/mod.rs:1`、`tjs/decompile/mod.rs:531`、`tjs/decompile/mod.rs:582` |
| 快速通道 `decompile_for_analysis` 不做出名后的二次回验（分析用，不用于产出源码） | `tjs/decompile/mod.rs:39-42` |
| KAG 宏分析有深度与步数上限，到限即按「没走完」处理 | `kag.rs:19-22` |
| 会话 `iscript` 块与宏定义里的文字不进翻译 | `ks.rs:6-7` |
| PSB 的 `mzs`（Zstandard）外壳不支持 | `psb.rs:394` |
| `.sinfo` 的 `facegroup`/`fgname`/`fgalias`/`ondress`/`onpose`/`onface`/`$条件` 未实现 | `sinfo.rs:16-17` |
| `.stand` 里八位组常量、非常规一元运算不支持 | `tjsdata.rs:64`、`tjsdata.rs:91` |
| 分段重组有组合数上限，超限的那一组不做并记 `Skipped` | `names/segments.rs:1-5` |
