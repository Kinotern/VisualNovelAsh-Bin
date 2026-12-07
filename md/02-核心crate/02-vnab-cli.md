# vnab-cli：命令分发、终端渲染与交互菜单

`vnab-cli` 是 `vnab.exe` 的「命令行大脑」，共 6 个源文件：`lib.rs`（310 行，`main` / `dispatch` / `port`）、`term.rs`（295 行，indicatif 进度条与五列日志）、`menu.rs`（431 行，交互菜单）、`search.rs`（202 行）、`unpack.rs`（107 行）、`pe.rs`（63 行）、`support.rs`（20 行）。它不解析引擎参数——引擎参数由各插件的 `vnab_kit::cli::Tool` 用 clap 解析——只负责「认出该谁执行」，并把任务、进度、取消、日志统一接到终端。

> 代码位置：`crates/vnab-cli/src/lib.rs`

## 1. 顶层结构

| 文件 | 行数 | 职责 | 对外符号 |
|---|---|---|---|
| `lib.rs` | 310 | 命令分发、`-g` 解析、`port` 参数校验、Ctrl+C 与退出码 | `main`、`run_engine`、`help`、`split_args`（重导出） |
| `menu.rs` | 431 | 交互菜单：选目录 → 选编号 → 回答提问 → 拼命令行 | `run`、`split_args` |
| `term.rs` | 295 | `task::Sink` 的终端实现：进度条 + 日志渲染 | `Terminal`、`render`、`Look` |
| `search.rs` | 202 | `vnab search` 的参数解析与执行 | `run`、`parse_args`、`SearchArgs` |
| `unpack.rs` | 107 | `vnab unpack`：静态识别并解壳 | `run`、`parse_args`、`UnpackArgs` |
| `pe.rs` | 63 | `vnab pe`：PE 静态检测 | `run`、`parse_args` |
| `support.rs` | 20 | `vnab support`：按已加载插件生成 Markdown 支持表 | `markdown` |

依赖只有 6 项（crates/vnab-cli/Cargo.toml:10-16）：`vnab-core`、`anyhow`、`console`、`ctrlc`、`indicatif`、`toml`。没有 clap——clap 在插件侧的 `vnab-kit`。

## 2. `main` 与退出码

```rust
pub fn main(args: &[String]) -> i32 {
    install_ctrl_c();
    vnab_core::plugin::on_failure(|title, error| { say(Line::error(Cat::Plugin, error.to_owned()).value(title.to_owned())); });
    match dispatch(args) {
        Ok(true) => 0,
        Ok(false) => 130,
        Err(e) => { print_error(&e); 1 }
    }
}
```

（crates/vnab-cli/src/lib.rs:194-208）

| 退出码 | 含义 | 产生位置 |
|---|---|---|
| `0` | 任务正常完成，或帮助/列表类命令执行完毕 | `Ok(true)`（lib.rs:201） |
| `130` | 被 Ctrl+C 取消（`dispatch` 返回 `Ok(false)`），或按下 Ctrl+C 时没有可取消的任务 | lib.rs:202；无任务时的 `std::process::exit(130)` 在 lib.rs:47 |
| `1` | 任意 `anyhow::Error`：参数错误、目录识别失败、任务失败等 | lib.rs:203-206 |

两点值得注意：

- 一进入 `main` 就先装好 Ctrl+C 处理与插件失败回调：`on_failure` 让「没有错误返回值的插件方法」（列表、文案、菜单）失败时也能即时打印，而不是静默返回默认值（lib.rs:196-199；回调语义见 crates/vnab-core/src/plugin/host.rs:156-185）。
- 错误输出走 `print_error`：首行是 `Line::error`，`anyhow` 的 `cause` 链逐条转成「原因：…」挂成缩进列表（lib.rs:143-147）。因此 `vnab port` 报错时用户能看到「识别失败 → 根因」的完整链条，而不是只一句。

## 3. `dispatch` 分支表

`dispatch`（crates/vnab-cli/src/lib.rs:218-264）用 `match args.first()` 逐项匹配，顺序即优先级：

| 命令 | 参数要求 | 行为 | 代码位置 |
|---|---|---|---|
| （无参数） | — | `menu::run()` 进入交互菜单 | lib.rs:219-222 |
| `-h` / `--help` / `help` | 之后不得再有参数 | `eprint!("{}", help())` 到 stderr | lib.rs:224-228 |
| `support` | 不得再有参数 | `print!("{}", support::markdown())` 到 stdout | lib.rs:229-233 |
| `plugins` | 不得再有参数 | 表格列出引擎/名字/版本/文件，再逐条打印未加载项 | lib.rs:234-238、176-190 |
| `port` | 见第 4 节 | 导出移植数据包 `vnab-port` v2 | lib.rs:239、267-285 |
| `pe` | `<PE 文件>` | `pe_inspect::inspect_file` → `to_log_records` 逐条渲染 | lib.rs:240；pe.rs:32-45 |
| `unpack` | `<exe> [-o 输出] [--info]` | `--info` 只检测；否则 `unpack_file`（静态解壳，不运行目标） | lib.rs:241；unpack.rs:64-82 |
| `search` | `-g <目录>` + 关键词或 `--target` | 打开游戏或目录，`search::run_default` 逐文件回调 | lib.rs:242；search.rs:113-167 |
| `identify` | 恰好一个目录 | `engine::identify_folder` → `Folder::{Game,Games,Unknown}` 三种记录 | lib.rs:243-252 |
| 任一已加载引擎 ID | 其余参数原样给引擎 | `run_engine(e, args[1..])` | lib.rs:253 |
| 其他 | 必须能解析出 `-g DIR` | 识别目录所属引擎，再把**原始** `args` 交给引擎 | lib.rs:254-262 |

细节：

- `no_more(args, n)` 是「恰好接受 n 个位置参数」的守卫，第 n+1 个存在就报「{} 未知参数：{extra}（运行 vnab -h 查看用法）」（lib.rs:211-216）。`-h`/`support`/`plugins` 传 0，`identify` 传 1。
- `identify` 三个分支对应不同日志形状：单引擎用 `say(id.record())`，多引擎用 `Identified::games`，未识别用 `Identified::none`（lib.rs:246-250）。
- 引擎 ID 命中优先于「其它」分支：`id if let Some(e) = engine::by_id(id)` 放在通配分支之前（lib.rs:253）。因此 `vnab params pak list` 与 `vnab -g D:\game pak list` 走的是同一份引擎实现，只是 `-g` 的来源不同。
- 「其它」分支把 `args`（含 `-g`）整体传给引擎，而不是 `args[1..]`：第一个 token 就是引擎不认识的命令名，交给 clap 报「未知命令」（lib.rs:261，引擎侧解释见 crates/vnab-kit/src/cli.rs:294-316）。
- `vnab gui` 不在这里：它在 `vnab.exe` 的 `main` 就被拦下，根本进不到 `vnab_cli::main`（crates/vnab/src/main.rs:95）。

```mermaid
flowchart TD
    A[dispatch args] --> B{args.first()}
    B -- 无 --> M[menu::run]
    B -- -h/--help/help --> H[help → stderr]
    B -- support --> S[support::markdown → stdout]
    B -- plugins --> P[plugins 表格 + problems]
    B -- port --> PO[port: port_args 校验 → engine::identify → export_port]
    B -- pe --> PE[pe_inspect::inspect_file]
    B -- unpack --> U[--info? inspect : unpack_file]
    B -- search --> SE[parse_args → PreparedQuery → run_default]
    B -- identify --> ID[identify_folder → Game/Games/Unknown]
    B -- 引擎 ID --> R1[run_engine engine, rest]
    B -- 其他 --> G{game_arg 找到 -g?}
    G -- 否 --> E1[未知命令 first]
    G -- 是 --> E2{engine::identify}
    E2 -- None --> E3[不是已知的游戏目录]
    E2 -- Some --> R2[run_engine 引擎, args 原样]
```

## 4. `port` 参数的严格校验

`vnab port` 是唯一手写全部参数校验的子命令，实现分两半：`port_args`（crates/vnab-cli/src/lib.rs:106-136）管 `port` 自己的选项，`game_arg`（lib.rs:74-88）是全局 `-g` 的读取器。

### 4.1 规则（从代码逐条读出）

| 规则 | 实现 | 代码位置 |
|---|---|---|
| 只认 `-g`/`--game`、`-o`/`--out`、`--no-ir`、`--no-resources`、`--entry`、`--lang` | 其余一律 `bail!`「vnab port 未知参数：{a}」+ 用法 | lib.rs:112-117 |
| 别名归一后再判重：`-g` 与 `--game` 视为同一项 `--game`，`-o`/`--out` 归为 `--out` | `let name = match a.as_str() { "-g" \| "--game" => "--game", … }` | lib.rs:112-115 |
| 同一项不可出现两次（含混写别名） | `seen.contains(&name)` → 「参数 {a} 重复指定」 | lib.rs:118-119 |
| `-g`/`-o` 的值必须存在且**不以 `-` 开头** | `it.next().filter(\|v\| !v.starts_with('-'))`，否则「{a} 缺少目录路径」 | lib.rs:121-124 |
| `--entry`/`--lang` 的值必须存在、非空、不以 `-` 开头 | `filter(\|v\| !v.starts_with('-') && !v.is_empty())`，否则「{a} 缺少参数值」 | lib.rs:126-129 |
| `--no-ir` 关 `options.ir`；`--no-resources` 关 `options.resources` | 顺序无关，两者都写进 `PortOptions` | lib.rs:130-131 |
| `-g` 必填，缺失时直接吐用法 | `game.with_context(\|\| port_usage().to_owned())` | lib.rs:134 |
| 不认识位置参数（如 `vnab port G`） | 落到 `_ => bail!` 分支 | lib.rs:116 |

`port` 的用法行也是硬编码字符串，与校验一一对应（lib.rs:98-103）：

```text
用法：vnab port -g <游戏目录> [-o <输出目录>] [--no-ir] [--no-resources] [--entry <起始场景>] [--lang <源语言>]
```

### 4.2 合法 / 非法用例表

用例来自 `port_arguments_are_strict`（crates/vnab-cli/src/lib.rs:295-309），每条都被测试固定下来：

| 输入 | 结果 | 断言内容 |
|---|---|---|
| `-g G --no-ir -o O` | 合法 | `game=G`、`out=O`、`ir=false`、`resources=true`（lib.rs:297-298） |
| `--game G --no-resources` | 合法 | `out.is_none()`，`resources=false`（lib.rs:299） |
| `""`（无参数） | 非法 | 缺 `-g`，回吐用法（lib.rs:300-301） |
| `-o O` | 非法 | 缺 `-g` |
| `-g` | 非法 | `-g` 缺值 |
| `-g G -o` | 非法 | `-o` 缺值 |
| `-g G -o --no-ir` | 非法 | `-o` 的值以 `-` 开头 → 视为缺值 |
| `-g G --no-resource` | 非法 | 拼错的选项按未知参数报错，不做前缀匹配 |
| `-g G -g H` | 非法 | 重复指定（别名归一后同一项） |
| `-g G --no-ir --no-ir` | 非法 | 重复指定（布尔开关也查重） |
| `G` | 非法 | 位置参数不被接受 |

`game_arg` 的用例另有一组（lib.rs:303-307）：

| 输入 | 结果 |
|---|---|
| `x -g D y` | `Some(D)`——`-g` 可出现在任意位置 |
| `x -g=D y` / `x --game=D y` | `Some(D)`——`=` 形式 |
| `x -g=` / `x --game=` | 报错（`=` 后为空） |
| `x -g` / `x -g -w` | 报错（缺值 / 值以 `-` 开头） |
| `x` | `Ok(None)`——没有 `-g`，交由调用方决定 |

这组用例说明 `port` 与全局 `-g` 是两套解析器：`game_arg` 宽松（任意位置、只返回第一个），`port_args` 严格（只认已知项、查重、必填）。`port` 用后者，其余命令用前者。

## 5. `port` 的执行链

```rust
let a = port_args(args)?;
let task = Task::new(term::Terminal::default());
with_current(&task, || {
    let Some(id) = engine::identify(&a.game, &task)? else { bail!(…) };
    let es = vnab_core::browse::engine_settings(&vnab_core::browse::browser_settings()?, id.engine.id())?;
    let game = id.engine.open_task(&id.root, &task)?;
    vnab_core::fsx::protect(&id.root);
    let out = a.out.unwrap_or_else(|| vnab_core::workplace::PORT.under(&game.work()));
    let summary = game.export_port(&out, &a.options, &es, &task)?;
    task.summary()?;
    task.total(Line::ok(Cat::Port, summary).to(&out, &[&work, &id.root]));
    Ok(())
})
```

（crates/vnab-cli/src/lib.rs:267-285）

顺序上有四处刻意安排：

1. 用 `&task` 而不是 `Task::silent()` 做识别：识别过程（读 exe、比对特征）本身会报阶段与进度（lib.rs:271）。
2. 复用资源浏览器的同一份引擎设置，配置文件损坏时直接报错，不当成「无设置」（lib.rs:274-275）。
3. `fsx::protect(&id.root)` 把游戏目录标记为只读保护，之后的写入都会被 `check_writable` 拦下（lib.rs:277）。
4. 输出目录默认是工作目录下的移植包位置（lib.rs:279）。

## 6. `term.rs`：进度条与日志渲染

`Terminal` 同时是 `task::Sink` 的实现和一个 `indicatif::ProgressBar` 的持有者（crates/vnab-cli/src/term.rs:134-137）。

### 6.1 外观决策：`Look`

| 字段 | 含义 | 取值 | 代码位置 |
|---|---|---|---|
| `color` | 是否上色 | 终端下取 `console::colors_enabled_stderr()` | term.rs:39-42 |
| `width` | 右侧数值右对齐的目标行宽 | 终端下取 `Term::stderr().size().1`；非终端 `None` | term.rs:39-42 |
| `Look::PLAIN` | 纯文本模式（日志、管道、单元测试） | `color=false, width=None` | term.rs:37 |

非终端（重定向到文件、CI、测试）时退化为纯文本：没有 ANSI 颜色，级别圆点换成 `·` `✓` `!` `✗`（term.rs:59-68）；`width=None` 时 `with_value` 只用两个空格分隔正文与值（term.rs:71-81）。

### 6.2 五列日志格式

```text
HH:MM:SS ● 类别     正文 ……………… 值
```

- 前导宽度常量 `LEAD = 8 + 1 + 1 + 1 + CAT_WIDTH + 1`（term.rs:26）：时间 8 列、空格、圆点、空格、类别列、空格。
- `render` 把 `Record` 展平成若干 `Row`，再按 `RowKind` 分派（term.rs:98-131）：`Line` / `Title` / `Columns` / `Cells` / `Pair` / `More`。缩进是 `depth * 2` 个空格（term.rs:103）。
- 顶层「无类别的纯文本行」（帮助、用法）原样独立输出，不加时间戳（term.rs:106-113）。
- 分组的成员被折叠时输出「另外 N 个」（`RowKind::More`，term.rs:127）。
- 断言样例见测试：`12:00:00 ✓ <类别> data → archive/out/data  1 806 个成员`（term.rs:233-235），以及 `width(&out[0]) == 59` 的右对齐（term.rs:237-240）。

### 6.3 进度条

| 阶段 | 行为 | 代码位置 |
|---|---|---|
| `stage(title, total)` | `total == 0` 用 spinner 模板，否则用进度条模板；终端下 `ProgressDrawTarget::stderr_with_hz(12)`，非终端 `hidden()`；`enable_steady_tick(120ms)`；若已有旧条先 `finish_and_clear` | term.rs:183-192 |
| `progress(done, total)` | `total > 0` 且长度变化时 `set_length` 并把样式切回 `bar_style`（从 spinner 升级为确定进度） | term.rs:194-203 |
| `detail(text)` | 写入 `msg`，终端模式下按 `width - 74`（最少 16）截断 | term.rs:205-214 |
| `end_stage(line)` | `finish_and_clear` 后把可选的一行记录正常打印 | term.rs:216-223 |
| `Drop` | 兜底 `finish_and_clear`，异常路径不留残条 | term.rs:156-162 |

模板字符串（term.rs:16-23）：

```text
{prefix:>10.cyan.bold} [{bar:32.green/black}] {pos:>6}/{len:<6} {percent:>3}% {msg:.dim} {elapsed:.dim}
{prefix:>10.cyan.bold} {spinner} {msg} {elapsed:.dim}
```

进度条字符是 `━╸ `（term.rs:18）。`prefix` 用 `truncate(title, 10)` 截到 10 列（term.rs:187）。

### 6.4 与日志互不破坏：`suspend`

`print` 与 `stdout` 都在持锁状态下检查有没有活跃进度条，有则走 `pb.suspend(out)`，由 indicatif 临时清掉进度条、写完再重绘（term.rs:146-153、169-181）。这是「进度条 + 控制台日志」能同时可读的关键：所有输出都经过同一个 `Mutex<Option<ProgressBar>>`。

## 7. Ctrl+C 取消链

两个函数构成闭环（crates/vnab-cli/src/lib.rs:36-65）：

```rust
static CURRENT: Mutex<Option<Task>> = Mutex::new(None);

fn install_ctrl_c() {
    let _ = ctrlc::set_handler(|| {
        let cur = CURRENT.lock()...clone();
        match cur {
            Some(t) if !t.is_cancelled() => { eprintln!("\n{}", style("正在停止……").yellow()); t.cancel(); }
            _ => std::process::exit(130),
        }
    });
}

pub(crate) fn with_current(task: &Task, f: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<bool> {
    *CURRENT.lock()... = Some(task.clone());
    let r = f();
    *CURRENT.lock()... = None;
    match r {
        Ok(()) => Ok(true),
        Err(err) if vnab_core::task::is_cancelled(&err) => { task.put(Line::warn(Cat::Task, "已停止")...); Ok(false) }
        Err(err) => Err(err),
    }
}
```

| 环节 | 行为 | 代码位置 |
|---|---|---|
| 按下 Ctrl+C（任务进行中、未取消过） | 打印「正在停止……」，`task.cancel()`，进程不退出 | lib.rs:42-46 |
| 按下第二次 Ctrl+C | 走 `_` 分支 `exit(130)`，强制退出 | lib.rs:47 |
| 没有任务时按 Ctrl+C | 同上，`exit(130)` | lib.rs:47 |
| 任务正常结束 | `CURRENT` 清空，返回 `Ok(true)` | lib.rs:55-58 |
| 任务因取消失败 | 记一行 warn「已停止」+ 耗时，返回 `Ok(false)` → 退出码 130 | lib.rs:59-62 |
| 其它错误 | 原样上抛 → `print_error` + 退出码 1 | lib.rs:63 |

`CURRENT` 用 `PoisonError::into_inner` 兜底（lib.rs:41、54、56）：即使某次持锁期间 panic，Ctrl+C 处理仍能读到句柄，不会因中毒锁而吞掉取消请求。

`run_engine` 是这套机制的常规入口（lib.rs:68-71）：

```rust
pub fn run_engine(e: &'static dyn Engine, args: &[String]) -> anyhow::Result<bool> {
    let task = Task::new(term::Terminal::default());
    with_current(&task, || e.run(args, &task).and_then(|()| task.summary()))
}
```

任务结束后一定调 `task.summary()`——引擎自身不打印总计行，总计由这里统一补（`port`、`search`、`unpack` 各自也遵循同一形状）。

## 8. `menu.rs`：交互菜单树

### 8.1 结构

菜单不是写死的清单，而是由插件提供、CLI 渲染（crates/vnab-cli/src/menu.rs:329-403）：

```text
choose_game()                         ← 选目录（当前目录是游戏时先问要不要用它）
  → items = s.game.engine.menu()      ← Vec<MenuEntry>，来自插件（menu.rs:333）
  → show(&s, &items)                  ← 渲染分组、编号、说明
  → loop { read_line → split_args → 分派 }
```

`MenuEntry` 的字段决定菜单长什么样（crates/vnab-core/src/engine.rs:32-41）：`group`（分组标题）、`title`、`note`（右侧灰字）、`args`（引擎 ID 之后的命令参数）、`asks`（运行前的提问）。`show` 先按 `group` 变化插入分组标题，再逐项输出 `编号 title note`，最后固定追加三项「其他」：切换游戏、资源浏览器、立绘查看器，以及 `0` 退出（menu.rs:262-295）。行宽取 stderr 终端宽度并 clamp 到 40..100，非终端固定 60（menu.rs:257-260）。

### 8.2 输入分派

`read_line` 从 stdin 读一行并 trim，EOF 返回 `None`（menu.rs:11-23）；`split_args` 按空白切分且双引号内的空白不切（menu.rs:25-50，测试见 menu.rs:427-430）。

`first.parse::<usize>()` 之后有五种去向（menu.rs:342-397）：

| 输入 | 行为 | 代码位置 |
|---|---|---|
| `0` | 退出菜单 | menu.rs:343 |
| `items.len() + 1` | 重新 `choose_game()`，换游戏/工作目录并重画菜单 | menu.rs:344-350 |
| `items.len() + 2` / `+3` | 以独立进程启动资源浏览器 / 立绘查看器 | menu.rs:351-354 |
| `1..=items.len()` | 执行该菜单项（见 8.3） | menu.rs:355-383 |
| 非数字 | 当完整命令行处理（见 8.4） | menu.rs:384-397 |

### 8.3 编号项 → 命令行

```text
c = globals(&s)            // ["-g", <游戏根>, ("-w", <工作目录>)]
  + it.args                // 插件给的命令，如 ["pak", "extract"]
  + extra                  // 提问回答拼出的参数
  + args[1..]              // 用户在编号后自己补的参数
```

（menu.rs:376-382）

- **提问只在需要时进行**：`it.asks.is_empty() || args.len() > 1` 时跳过提问（menu.rs:361-363）。也就是说「3 --encoding gbk」不会再去问「要处理哪些封包」，用户显式给的参数优先。
- 执行前打印一行「这一项等于：vnab <引擎ID> <参数…>」，含空格的参数加引号显示（menu.rs:376-377）。设计意图写在插件侧注释里：提问的答案都变成命令行参数，所以这行可以照抄（engines/params/src/cmd/menu.rs:1-3）。
- `globals` 由 `Session` 生成：`-g <root>` 必有，`-w <work>` 仅在用户指定过工作目录时出现（menu.rs:320-327）。

### 8.4 提问如何拼成参数

`answer(game, work, asks)` 顺序遍历 `Ask`，把答案追加到 `out`（crates/vnab-cli/src/menu.rs:101-162）：

| `Ask` 变体 | 交互 | 追加的参数 | 代码位置 |
|---|---|---|---|
| `Pick { prompt, source, multi, flag }` | 用 `game.menu_choices(source, work)` 取候选并编号列出，读一行 | 每个选中项 `flag…` + `value`；`multi` 且直接回车 = 全选，**不追加任何参数** | menu.rs:106-146 |
| `Pick`（无可选项） | 打印「没有可选的{prompt}」，放弃本次 | 返回 `Ok(None)` | menu.rs:108-111 |
| `YesNo { prompt, default, if_yes, if_no, only_when_all, when_any }` | `y`/`n`，回车取默认（`（Y/n，回车 = 是）` 之类提示按语言与默认值生成） | 是 → `if_yes`，否 → `if_no` | menu.rs:147-158、82-98 |
| `YesNo`（`only_when_all`） | 只有当上一个多选是「全选」时才问 | — | menu.rs:148-150 |
| `YesNo`（`when_any`） | 只有当 `menu_choices(when_any)` 非空时才问 | — | menu.rs:151-155 |

`parse_picks` 是选择解析的核心（menu.rs:54-79）：

1. 按 `,`、`，`、空格切分，逐段匹配；
2. 每段既可当 1 基序号（`n.checked_sub(1)` 且落在范围内），也可当「值或标签」（小写比较）；
3. 两者都命中但指向不同项 → 整句拒绝：「“{part}”既是第 X 项的编号，又是第 Y 项的名字」；
4. 有任一段匹配不上 → 整句拒绝：「没有这些项：…」。不做「部分执行」，避免按半懂的输入误操作。

测试覆盖了序号/名称混用与冲突场景（menu.rs:409-417）：`"1, cg.arc 3"` → `[0,1,2]`；某项的名字恰好是另一项的序号时 `"2"` 报错，而 `"1"`、`"two"` 仍能唯一解析。

### 8.5 完整命令行输入

当首个 token 不是数字时（menu.rs:384-397），允许省略开头可选的 `vnab` 与引擎 ID：

- 先剥掉大小写不敏感的 `vnab`（menu.rs:387-389），再剥掉引擎 ID（menu.rs:390-392）；
- 若剩余参数里已有 `-g`/`--game`/`-g=`/`--game=`，则**不**注入 `globals`；否则补上 `-g <当前会话游戏>`（menu.rs:393-395）。

因此菜单里既能 `pak list` 这种简写，也能 `vnab params -g D:\other pak list` 这种整行粘贴。

### 8.6 GUI 从菜单启动

菜单第 `len+2` / `len+3` 项不直接调用 GUI 代码，而是用 `current_exe()` 以 `gui [--viewer] <root> [-w <work>]` 为参数 spawn 一个新进程（crates/vnab-cli/src/menu.rs:298-318）：

```rust
let started = std::env::current_exe().and_then(|exe| std::process::Command::new(exe).args(gui_args(root, work, viewer)).spawn());
```

原因是 CLI 侧不能静态链接 GPUI：它只借 `vnab.exe` 的 `gui` 分支去 `libloading` 加载 `lib/vnab_gui.dll`（crates/vnab/src/main.rs:95）。菜单本身继续在原终端里运行，直到用户输入 `0`（menu.rs:311 的注释与 `Ok(_) => eprintln!("已在新窗口中打开")`）。参数顺序由 `gui_args` 固定并有测试（menu.rs:298-309、419-424）。

## 9. 三个自备子命令的实现要点

| 子命令 | 参数校验 | 与 GUI 共享的核心逻辑 | 关键区别 |
|---|---|---|---|
| `pe` | 只接受一个位置参数；`-h` 返回 `None` 打印用法；多余参数/未知选项报错（pe.rs:15-30） | `vnab_core::unpack::pe_inspect::inspect_file`（pe.rs:38） | 纯静态，不建 `Task`，直接 `term.record` 逐条输出（pe.rs:40-43） |
| `unpack` | `-o`/`--out`、`-o=`/`--out=`、`--info`；`-o` 与 `--info` 各自查重；多余位置参数报错（unpack.rs:23-62） | `vnab_core::unpack::unpack_file`（unpack.rs:81） | `--info` 走 `pe_inspect` 只报告不写文件；实际解壳包在 `with_current` 里可取消 |
| `search` | 逐项 match，未知 `-x` 报错；`-g` 查重；`--limit` 解析为 `usize`；位置参数最多一个（search.rs:31-111） | `vnab_core::search::{starts, dir_starts, run_default}`（search.rs:131-140） | 打开游戏/封包**之前**先 `PreparedQuery::try_new` 校验正则（search.rs:118-120）；回调里按文件聚合并汇总命中数（search.rs:140-157） |

`search` 的 `-g` 也支持 `-g=DIR` / `--game=DIR` 写法（search.rs:55-60），与 `game_arg` 行为一致但实现独立——它需要在解析阶段就拿到目录，而不是让 `dispatch` 先识别引擎。

## 10. 帮助文本与插件列表

`help()`（crates/vnab-cli/src/lib.rs:151-164）是顶层 `-h` 的唯一来源：一段固定用法说明 + 遍历 `engine::engines()` 输出 `id`（左对齐 8 列）、`name`、`description`。没有任何引擎时追加一条提示，告诉用户把 `vnab_*.dll` 放到哪个目录（lib.rs:167-173）——目录由 `vnab_core::plugin::folder()` 给出，取不到时打印错误链。

`plugins()`（lib.rs:176-190）用 `Table` 输出四列「引擎 / 名字 / 版本 / 文件」，表头是一条 `Line::info(Cat::Plugin, "N 个引擎插件")` 组成的 Group；随后把 `plugin::problems()` 里每条加载失败打成 `Line::error(Cat::Plugin, "未加载：{error}")`，`value` 是 DLL 路径。这让 `vnab plugins` 同时承担「能用什么」与「为什么没加载」两个问题。
