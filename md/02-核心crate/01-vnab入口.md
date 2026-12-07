# vnab 入口程序（vnab.exe）

`vnab` 是整个仓库唯一的可执行入口，共 107 行：它先判断这次启动是「双击 / `gui` 子命令」还是「命令行任务」，前者按需动态加载 `lib/vnab_gui.dll` 打开 GPUI 桌面界面，后者直接调用 `vnab-cli`，不加载图形栈。程序自身不含业务逻辑，只做三件事：控制台探测、DLL 加载与 C ABI 调用、把命令行交给 `vnab_cli::main` 并透传退出码。

> 代码位置：`crates/vnab/src/main.rs`

## 1. 启动决策树

`main` 只读 `args.first()`，随后分三支（crates/vnab/src/main.rs:92-107）：

| 条件 | 判断代码 | 走的路径 | 加载 GUI | 进程退出码 |
|---|---|---|---|---|
| 第一个参数是 `gui` | `Some("gui")`（main.rs:95） | `launch_gui(args[1..], false)` | 是 | `vnab_gui_run` 的返回值（成功 0） |
| 没有任何参数且是双击 | `None if winconsole::double_clicked()`（main.rs:96） | 先 `winconsole::release()`，再 `launch_gui(&[], true)` | 是 | 同上，加载失败为 1 |
| 其余全部情况 | `_`（main.rs:100-105） | `i18n::init()` → `vnab_media::link()` → `vnab_core::plugin::load()` → `vnab_cli::main(&args)` | 否 | `vnab_cli::main` 的返回值（0 / 130 / 1） |

要点：

- `gui` 的匹配是精确字符串比较，`GUI` / `Gui` 会落到 CLI 分支，被当作未知命令处理（main.rs:94 的 `match args.first().map(String::as_str)`）。
- `args` 是 `std::env::args().skip(1)`，即已去掉程序名（main.rs:93）；`gui` 之后的参数原样交给 DLL，不做解析（main.rs:95）。
- 只有「无参数 + 双击」这一支会 `release()` 控制台：双击启动时窗口程序不应留下黑框；命令行启动时控制台是用户的终端，绝不能释放（main.rs:96-99）。
- 非 Windows 平台由一份空实现兜底：`double_clicked()` 恒为 `false`，`release()` / `attach_new()` 是空函数（main.rs:36-43），因此非 Windows 永远走 CLI 分支（`vnab gui` 仍会尝试加载 `libvnab_gui.so`）。

```mermaid
flowchart TD
    A[main: args = env::args().skip(1)] --> B{args.first()}
    B -- Some("gui") --> G[launch_gui args[1..], double_clicked=false]
    B -- None 且 GetConsoleProcessList==1 --> C[winconsole::release]
    C --> H[launch_gui [], double_clicked=true]
    B -- 其他 --> D[i18n::init]
    D --> E[vnab_media::link]
    E --> F[vnab_core::plugin::load]
    F --> I[vnab_cli::main args]
    I --> J[exit 0 / 130 / 1]
    G --> K{lib/vnab_gui.dll 存在且可加载}
    H --> K
    K -- 是 --> L[vnab_gui_run GUI_ABI=1]
    K -- 否 --> M[打印错误；双击时重新分配控制台并等回车]
    M --> N[exit 1]
```

## 2. 控制台探测：`GetConsoleProcessList`

```rust
pub fn double_clicked() -> bool {
    let mut ids = [0u32; 4];
    unsafe { GetConsoleProcessList(ids.as_mut_ptr(), 4) == 1 }
}
```

（crates/vnab/src/main.rs:19-23）

- 判据：附着在当前控制台上的进程数为 1，说明控制台是随本进程创建的，即「资源管理器双击」。从终端（cmd / PowerShell / Windows Terminal）启动时，父 Shell 进程也附着在同一控制台，返回值 ≥ 2（main.rs:18 的注释）。
- 缓冲区容量硬编码为 4，函数只用到返回值，不读 `ids` 内容；因此在超过 4 个进程附着的控制台上，返回值是实际数量（>1），判定同样正确。
- `windows_sys::Win32::System::Console` 只在 `cfg(windows)` 下引入（main.rs:14-16，依赖见 crates/vnab/Cargo.toml:23-24），非 Windows 不打这个依赖。

`release()` / `attach_new()` 分别封装 `FreeConsole()` 与 `AllocConsole()`（main.rs:25-33）。后者只在一处使用：GUI 加载失败且本次是双击时，重新开一个控制台把错误打出来，并 `read_line` 等用户按键，避免错误窗口一闪而过（main.rs:82-88）。

## 3. `lib/vnab_gui.dll` 的动态加载

### 3.1 路径推导

```rust
let file = format!("{}vnab_gui{}", std::env::consts::DLL_PREFIX, std::env::consts::DLL_SUFFIX);
let dir = exe.parent()...;
Ok(dir.join("lib").join(file))
```

（crates/vnab/src/main.rs:45-50）

- 基准永远是「当前可执行文件的目录」，不是当前工作目录：`std::env::current_exe()` 失败、或路径没有父目录时报错返回（main.rs:47-48）。
- 文件名按平台拼：Windows 得 `vnab_gui.dll`，Unix 得 `libvnab_gui.so` / `.dylib`；目录固定为 `lib/`，与 `crates/vnab-plugins/build.rs` 的复制目标一致（crates/vnab-plugins/build.rs:71-94）。
- 先判 `path.is_file()` 再加载；不存在时报「未找到 …」，不去猜别的路径（main.rs:56）。

### 3.2 `vnab_gui_run` 的 C ABI

```rust
type GuiRunFn = unsafe extern "C" fn(
    abi: u32, argc: usize, argv: *const *const u8, lens: *const usize, double_clicked: u8,
) -> i32;
```

（crates/vnab/src/main.rs:53）

| 参数 | 含义 | 调用方如何产生 | 被调方如何消费 |
|---|---|---|---|
| `abi` | 接口版本，入口侧常量 `GUI_ABI: u32 = 1`（main.rs:12） | 恒传 `GUI_ABI`（main.rs:70） | 与 `vnab_gui::GUI_ABI` 比，不等则打印「接口版本不匹配」并返回 2（crates/vnab-gui/src/lib.rs:30、235-238） |
| `argc` | 参数个数 | `ptrs.len()`（main.rs:70） | `Vec::with_capacity(argc)`（vnab-gui/src/lib.rs:239） |
| `argv` | 指向「参数字节指针」数组的指针 | `args.iter().map(|s| s.as_ptr())` 收集成 `Vec<*const u8>`（main.rs:67） | `*argv.add(i)` 取第 i 项（vnab-gui/src/lib.rs:246） |
| `lens` | 每项字节长度的数组 | `args.iter().map(String::len)`（main.rs:68） | `*lens.add(i)`；`len == 0` 直接当空串（vnab-gui/src/lib.rs:247-249） |
| `double_clicked` | 是否双击启动，`0`/`1` | `u8::from(double_clicked)`（main.rs:70） | 非 0 时忽略参数，改为识别 exe 所在目录并打开浏览器（vnab-gui/src/lib.rs:270-272） |

ABI 设计的三条约束，都能从两侧代码读出来：

1. **不传 `argv: *const *const c_char`、不用 `CString`**：参数是「指针 + 长度」成对传递，字符串不需要 NUL 结尾，也不需要调用方做 UTF-8 校验之外的转换。接收侧按 `from_raw_parts(ptr, len)` 重建切片并 `std::str::from_utf8`，非 UTF-8 时打印第 i 项并返回 2（vnab-gui/src/lib.rs:255-262）。
2. **指针有效性只覆盖调用期间**：`ptrs` / `lens` 是 `launch_gui` 内的局部 `Vec`，`args: &[String]` 由调用方持有；安全注释明确写「remain valid for the entire FFI call」（main.rs:69）。接收侧在 `vnab_gui_run` 开头就把所有参数复制成 `Vec<String>`（vnab-gui/src/lib.rs:239-265），不会保存任何外部指针。
3. **返回值即退出码**：`launch_gui` 成功路径直接 `return unsafe { func(...) }`（main.rs:70），没有再包一层；`main` 用 `std::process::exit` 把它作为进程退出码（main.rs:95、98）。

### 3.3 `std::mem::forget(lib)` 的必要性

```rust
let func = *sym;
// 保持 GUI 运行库常驻到进程退出，避免 Windows 下 GPUI / Direct3D 线程局部析构在 DLL 卸载时崩溃。
std::mem::forget(lib);
```

（crates/vnab/src/main.rs:64-66）

- `libloading::Library` 的 `Drop` 会释放库里导出的函数指针所依附的模块（等价 `FreeLibrary`）。`launch_gui` 一旦从 `vnab_gui_run` 返回，局部 `lib` 就离开作用域；若不 `forget`，DLL 会在 GUI 跑完之后被卸载。
- 卸载时机正是问题所在：GPUI / Direct3D 在 DLL 里创建了线程局部存储与后台线程，DLL 卸载时这些析构尚未完成，Windows 下会崩。因此这里主动泄漏一个句柄，让模块活到进程退出。
- `forget` 之后 `func` 仍然有效：`sym` 已解引用成裸函数指针 `func`（main.rs:64），而模块不再被卸载，指针永不悬空。
- 这段只在「DLL 已被加载且符号已取到」的分支执行；`Library::new` 或 `get` 失败时走 `Err` 分支拼错误字符串（main.rs:72-75），不会泄漏。

### 3.4 失败路径

加载库、取符号、执行任一步失败，都会落到同一段收尾（crates/vnab/src/main.rs:81-89）：

1. `vnab_core::i18n::init()`——错误文案要按界面语言输出，必须先初始化 i18n（main.rs:81）。
2. 双击启动时 `winconsole::attach_new()` 重新分配控制台（main.rs:82-84）。
3. `eprintln!` 一行「无法加载桌面界面库 lib/vnab_gui.dll：{err}」，`err` 形如 `<dll 路径>: <加载错误>`（main.rs:72-75、85）。
4. 双击启动时阻塞等一行输入，然后返回 `1`（main.rs:86-89）。

另有一条独立错误码：ABI 不匹配由 DLL 自己返回 `2`（crates/vnab-gui/src/lib.rs:235-238），入口侧不检查、原样透传。

## 4. 初始化顺序：`link()` 与 `load()`

命令行分支严格按三步执行（crates/vnab/src/main.rs:101-104）：

```text
i18n::init()          →  vnab_media::link()  →  vnab_core::plugin::load()  →  vnab_cli::main(&args)
```

`vnab_gui_run` 内部重复同一顺序（crates/vnab-gui/src/lib.rs:267-269），所以 GUI 与 CLI 两条路径的前置条件完全一致。

| 调用 | 实现 | 为什么必须在这里 |
|---|---|---|
| `vnab_core::i18n::init()` | i18n 初始化 | 后续所有 `tr!` / `trf!` 与 `engine::*` 的文案都依赖当前界面语言；`vnab_cli::main` 一开始就装 Ctrl+C 并注册插件失败回调，回调里直接打印中文/英文（crates/vnab-cli/src/lib.rs:195-199） |
| `vnab_media::link()` | 空函数体，只写 `{}`（crates/vnab-media/src/lib.rs:47） | 它存在的唯一目的是让链接器保留本 crate。`Decoders` 通过 `vnab_core::inventory::submit!{ vnab_core::media::Linked(&Decoders) }` 把自己注册进核心的 provider 表（crates/vnab-media/src/lib.rs:44），而入口从不直接调用 `vnab_media` 的任何函数；不显式引用，这个注册符号会被优化/丢弃，之后引擎任务里 `vnab_core::media` 就没有解码器 |
| `vnab_core::plugin::load()` | 扫 `<exe>/plugin` 下 `vnab_*.dll` 并逐个 `load_one`，失败记入 `problems()`（crates/vnab-core/src/plugin/host.rs:104-135） | 引擎表在加载前是空的。`dispatch` 里 `engine::by_id` / `engine::identify` / `menu` 都依赖这张表（crates/vnab-cli/src/lib.rs:253、258、333），所以必须在 `vnab_cli::main` 之前完成 |

顺序上的硬约束有两条：

- `link()` 必须在任何引擎代码运行之前：插件在 `open` / `run` 里会用 `vnab_core::media`（例如 `vnab_kit::preview::video_body` 走 `vnab_core::media::probe_video`，crates/vnab-kit/src/preview.rs:99-100），provider 没注册就会失败。
- `load()` 必须在 `vnab_cli::main` 之前：`main` 只是安装 Ctrl+C、注册失败回调再 `dispatch`（crates/vnab-cli/src/lib.rs:194-208），没有第二次加载机会。`load()` 本身不做去重判断，重复调用会再加载一遍（crates/vnab-core/src/plugin/host.rs:127-135），因此入口只调一次。

`link()` 与 `load()` 之间没有数据依赖，实参为空、无返回值；顺序是「先静态注册、再动态加载」的表达，而不仅仅是巧合。

## 5. 构建期资源：`build.rs` 与 `vnab.rc`

`crates/vnab/build.rs` 共 12 行，只做一件事：在 Windows 目标上把 `.rc` 编进 exe（crates/vnab/build.rs:8-10）。

```rust
println!("cargo:rerun-if-changed=vnab.rc");
println!("cargo:rerun-if-changed=../vnab-gui/assets/vnab.ico");
println!("cargo:rerun-if-changed=../../third_party/gpui/resources/windows/gpui.manifest.xml");
if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
    embed_resource::compile("vnab.rc", embed_resource::NONE).manifest_required()...
}
```

| 项 | 内容 | 作用 |
|---|---|---|
| 图标 | `1 ICON "../vnab-gui/assets/vnab.ico"`（crates/vnab/vnab.rc:2） | Explorer、任务栏显示的程序图标 |
| 应用清单 | `1 RT_MANIFEST "../../third_party/gpui/resources/windows/gpui.manifest.xml"`（crates/vnab.rc:3，`RT_MANIFEST` 定义为 24，vnab.rc:1） | SxS 激活上下文：Common Controls v6 + PerMonitorV2 DPI |
| 编译调用 | `embed_resource::compile("vnab.rc", embed_resource::NONE).manifest_required()`（build.rs:9） | `NONE` 表示不额外传 `windres` 参数；`manifest_required()` 声明清单必须随资源一起嵌入 |

两个设计细节：

- 图标与清单都放在 `crates/vnab-gui/assets/` 与 `third_party/gpui/` 下，而不是复制两份。`build.rs` 顶部注释说明了理由：按需加载的 `lib/vnab_gui.dll` 与 `vnab.exe` 共用同一个图标和 SxS 激活上下文（crates/vnab/build.rs:1-2）。
- `rerun-if-changed` 只列这三个文件。`build.rs` 自身不需要列（Cargo 对构建脚本本身有内建跟踪），而 `Cargo.toml` 的改动本身也会触发重编。非 Windows 目标只执行三条 `rerun-if-changed`、不做嵌入，因此交叉编译不会因缺 `windres` 失败。

## 6. 二进制体积策略：CLI 路径不加载图形栈

`crates/vnab/Cargo.toml` 的依赖只有四项（crates/vnab/Cargo.toml:17-24）：

| 依赖 | 用途 | 是否把图形栈带进入口 |
|---|---|---|
| `vnab-core` | i18n、插件宿主、任务/日志、引擎 trait | 否（`vnab-core` 无 UI 依赖） |
| `vnab-cli` | 命令分发、终端渲染、交互菜单 | 否 |
| `vnab-media` | 通过 `link()` 注册解码器 provider | 否（本 crate 自述「无 GUI 依赖」，crates/vnab-media/src/lib.rs:2） |
| `libloading` | 动态加载 DLL | 否 |
| `windows-sys`（仅 Windows） | `GetConsoleProcessList` / `FreeConsole` / `AllocConsole` | 否 |

体积与启动时间来自拆分方式，而不是编译期裁剪：

- GPUI、Direct3D、图片/字体渲染全在 `crates/vnab-gui`，产物是 `crate-type = ["cdylib", "rlib"]` 的 `vnab_gui.dll`（crates/vnab-gui/Cargo.toml:10-12），只在 `gui` 分支被 `libloading` 拉起来（crates/vnab/src/main.rs:59）。
- 引擎插件是 `plugin/` 下各自的 cdylib（如 `vnab-params` 的 `crate-type = ["cdylib"]`，engines/params/Cargo.toml:10-11），入口不静态链接任何引擎。
- FFmpeg 相关解码不在 exe 里：`vnab-media` 通过 `lib/vnab_media.dll` 动态调用（crates/vnab-media/src/lib.rs:1-2），该 DLL 由 `crates/vnab-plugins/build.rs` 复制到 `lib/`（crates/vnab-plugins/build.rs:87-94）。
- 因此「仅 CLI 路径不加载图形栈」是运行时事实：`vnab pak list -g …` 这条命令执行期间，进程里没有 `vnab_gui.dll`，也没有 GPUI 的线程与设备。

## 7. 与其他 crate 的边界

| 边界 | 事实 | 证据 |
|---|---|---|
| 入口 → CLI | 只通过 `vnab_cli::main(&args) -> i32` 一个函数，`args` 不含程序名 | crates/vnab/src/main.rs:104 |
| CLI → 引擎 | 通过 `vnab_core::engine::{by_id, identify, engines}`，引擎实例是 `&'static dyn Engine` | crates/vnab-cli/src/lib.rs:253、258 |
| 入口 → GUI | 只有 `vnab_gui_run` 一个符号，参数数组 + 长度数组 + `double_clicked` | crates/vnab/src/main.rs:53、62 |
| 入口 → 插件 | `vnab_core::plugin::load()`，插件目录固定为 `<exe>/plugin` | crates/vnab-core/src/plugin/host.rs:96-100 |
| 入口 → media | `vnab_media::link()`；实际解码实现由 `inventory` 注册进 `vnab_core::media` | crates/vnab-media/src/lib.rs:44-47 |

`vnab` 不 `use vnab_kit`：这个 crate 只给引擎插件用（crates/vnab-kit/src/lib.rs:1），入口与 CLI 都不依赖它，改动工具箱不会牵动 `vnab.exe` 的重编。
