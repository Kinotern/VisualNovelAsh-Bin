# vnab-plugins：DLL 构建编排 crate

`vnab-plugins` 是 workspace 里唯一「没有代码、只有构建脚本」的 crate：`src/lib.rs` 只有一行注释（「空壳占位 crate：由 `build.rs` 统一构建主体运行库与全部引擎插件 DLL」，crates/vnab-plugins/src/lib.rs:1），`Cargo.toml` 没有任何依赖，只声明 `build = "build.rs"`（crates/vnab-plugins/Cargo.toml:1-11）。它的 `build.rs`（117 行）在构建期二次调用 Cargo，把 `lib/vnab_media.dll`、`lib/vnab_gui.dll` 与全部 `plugin/vnab_*.dll` 放到 `vnab.exe` 旁边。

> 代码位置：`crates/vnab-plugins/build.rs`

## 1. 为什么需要这个 crate

两个客观限制决定了它的存在：

1. **Cargo 只会把 cdylib 输出到 profile 目录**（与 `vnab.exe` 同级），而运行时要求是分层的：GUI 与媒体库在 `lib/`、引擎插件在 `plugin/`（crates/vnab-plugins/build.rs:1-6）。入口按固定路径找它们——`lib/vnab_gui.dll`（crates/vnab/src/main.rs:45-50）、`lib/vnab_media.dll`（crates/vnab-media/src/dll.rs:93-96）、`plugin/vnab_*.dll`（crates/vnab-core/src/plugin/host.rs:104-108）。
2. **不能让入口 crate 去背这些依赖**。如果 `vnab` 直接依赖 `vnab-gui`，改一行 GUI 代码就要重编轻量入口；而引擎插件多达 7 个，每个都是 cdylib。把它们放到独立的构建包里，`vnab.exe` 的编译单元与它们解耦（build.rs:6 的注释：「避免改动引擎或 UI DLL 时重编轻量入口 `vnab.exe`」）。

workspace 的 `default-members` 印证了这个设计：`cargo build` 默认只编 `crates/vnab` 与 `crates/vnab-plugins`（Cargo.toml:4），后者的构建脚本再去编 DLL。

| crate | `crate-type` | 产物 | 输出位置 |
|---|---|---|---|
| `vnab-gui` | `["cdylib", "rlib"]`（crates/vnab-gui/Cargo.toml:10-12） | `vnab_gui.dll` | `lib/` |
| `vnab-media-dll`（lib 名 `vnab_media`） | `["cdylib"]`（crates/vnab-media-dll/Cargo.toml:11-13） | `vnab_media.dll` | `lib/` |
| `vnab-<engine>`（7 个） | `["cdylib"]`（如 engines/params/Cargo.toml:10-11） | `vnab_<engine>.dll` | `plugin/` |
| `vnab` | bin | `vnab.exe` | profile 目录（`<target>/<profile>/`） |

## 2. 执行流程

```mermaid
flowchart TD
    A[build.rs main] --> B{clippy 或 VNAB_SKIP_PLUGINS?}
    B -- 是 --> Z[直接返回 Ok]
    B -- 否 --> C[从 OUT_DIR 推出 profile_dir / target / profile 名]
    C --> D[枚举 engines/*/Cargo.toml → 包名 vnab-&lt;dir&gt;]
    D --> E[二次调用 Cargo: --target-dir target/plugin-build -p vnab-media-dll -p vnab-gui -p 各引擎]
    E --> F{成功?}
    F -- 否 --> Y[返回错误并附内层 stderr]
    F -- 是 --> G[建 lib/ 与 plugin/，清理遗留 *.old]
    G --> H[lib/ ← vnab_media.dll, vnab_gui.dll]
    G --> I[plugin/ ← 每个引擎的 vnab_&lt;engine&gt;.dll]
    H --> J[逐字节比较，不同才 replace]
    I --> J
    J --> K[replace: 被占用则改名 .dll.&lt;millis&gt;.old 再复制]
```

## 3. 关键推导：`OUT_DIR` → profile 目录

```rust
let out = PathBuf::from(var("OUT_DIR")?);                                  // <target>/<profile>/build/<pkg>/out
let profile_dir = out.ancestors().nth(3).ok_or("unexpected OUT_DIR")?.to_path_buf();
let target = profile_dir.parent().ok_or("unexpected OUT_DIR")?.to_path_buf();
let dir_name = profile_dir.file_name()...;
let profile = if dir_name == "debug" { "dev" } else { &dir_name };
```

（crates/vnab-plugins/build.rs:22-28）

| 变量 | 由 `OUT_DIR` 推出 | 例（调试构建） |
|---|---|---|
| `out` | `CARGO_MANIFEST_DIR/../..` = 仓库根 | — |
| `profile_dir` | `ancestors().nth(3)`：`out` → `<pkg>` → `build` → `<profile>` | `target/debug` |
| `target` | `profile_dir.parent()` | `target` |
| `dir_name` | `profile_dir.file_name()` | `debug` |
| `profile` | `debug` 映射成 Cargo 的 `dev`，其余原样（`release`） | `dev` |

`OUT_DIR` 的格式是 Cargo 的固定约定（`<target>/<profile>/build/<package>/out`，build.rs:23 的注释），所以这里用 `ancestors()` 而不是字符串拼接，避免自定义 `CARGO_TARGET_DIR` 或 workspace 嵌套时算错。取不到第 3 层或没有父目录都直接返回 `"unexpected OUT_DIR"`，不做兜底猜测。

## 4. 二次调用 Cargo

```rust
let build_dir = target.join("plugin-build");
let mut cargo = Command::new(var("CARGO")?);
cargo.arg("build").args(["--locked", "--profile", profile]).arg("--manifest-path").arg(root.join("Cargo.toml"));
cargo.arg("--target-dir").arg(&build_dir);
cargo.args(["-p", "vnab-media-dll", "-p", "vnab-gui"]);
for n in &engine_pkgs { cargo.args(["-p", n]); }
```

（crates/vnab-plugins/build.rs:54-61）

| 参数 | 值 | 原因 |
|---|---|---|
| 程序 | `var("CARGO")` | 必须用外层 Cargo 自己（含 rustup 代理与工具链环境），不能硬编码 `cargo` |
| 子命令 | `build` | 只编译，不测试、不安装 |
| `--locked` | 固定 | 内层构建不得改动 `Cargo.lock` |
| `--profile` | 外层 profile 名（`dev`/`release`） | 保证 DLL 与 exe 同一优化档位 |
| `--manifest-path` | `<root>/Cargo.toml`（`CARGO_MANIFEST_DIR/../..`） | 从构建脚本的工作目录（crate 目录）回到 workspace 根 |
| `--target-dir` | `<target>/plugin-build` | 见下 |
| `-p` | `vnab-media-dll`、`vnab-gui` + 每个引擎 | 只编需要的 cdylib，不编 `vnab` 与 `vnab-studio` 等 |

### 独立 `target/plugin-build` 的原因

写在文件头注释里：「使用独立目标目录 `target/plugin-build`，避免与外层构建抢占 `target` 锁」（crates/vnab-plugins/build.rs:4-5）。构建脚本在外层 Cargo 持有 `target` 锁的期间运行，如果内层再对同一个 `target` 调用 Cargo，会因锁冲突阻塞或直接失败。换一个目录就绕开了这把锁；副作用是首次构建会重编一遍依赖（不同 target-dir 不共享缓存），因此「未改动的 crate 不会重编」只在同一 `plugin-build` 目录内成立（build.rs:6）。

### 环境变量清理

```rust
for k in ["CARGO_ENCODED_RUSTFLAGS", "RUSTC_WORKSPACE_WRAPPER", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
    cargo.env_remove(k);
}
```

（crates/vnab-plugins/build.rs:63-65）

这些变量由外层 Cargo 注入，直接透传会让内层 Cargo 也套用外层的 target 目录或 wrapper（例如外层是 `sccache`/`clippy`，内层就会把 DLL 编到别处或干脆不产出）。移除后由内层自行解析成默认行为。构建失败时把内层 `stderr` 一起带出来：

```rust
if !done.status.success() {
    return Err(format!("building the DLLs failed\n{}", String::from_utf8_lossy(&done.stderr)).into());
}
```

（crates/vnab-plugins/build.rs:66-69）——否则用户只会看到一句「build script failed」，看不到真正的编译错误。

## 5. 跳过条件：`VNAB_SKIP_PLUGINS` 与 clippy

```rust
println!("cargo:rerun-if-env-changed=VNAB_SKIP_PLUGINS");
let checking = std::env::var_os("RUSTC_WORKSPACE_WRAPPER").is_some_and(|w| w.to_string_lossy().contains("clippy"));
if checking || std::env::var_os("VNAB_SKIP_PLUGINS").is_some_and(|v| !v.is_empty()) {
    return Ok(());
}
```

（crates/vnab-plugins/build.rs:15-21）

| 触发条件 | 判据 | 为什么要跳过 |
|---|---|---|
| `cargo clippy` | `RUSTC_WORKSPACE_WRAPPER` 含 `clippy` | clippy 也会执行构建脚本；此时不需要产出 DLL，而内层 `cargo build` 会让 clippy 变成一次完整编译，白等一遍（build.rs:17） |
| `VNAB_SKIP_PLUGINS` 非空 | `var_os(..).is_some_and(\|v\| !v.is_empty())` | 给「只想编 exe、不需要插件」的场景（CI 分阶段、快速类型检查）一个开关。判定是「非空」，所以 `VNAB_SKIP_PLUGINS=0` 也算跳过 |

`rerun-if-env-changed=VNAB_SKIP_PLUGINS` 的作用是：这个变量的值变化会让构建脚本重跑，否则上一次跳过后再想编 DLL 需要动文件才能触发。

## 6. 枚举 `engines/*/Cargo.toml` 得到包名

```rust
let mut engine_pkgs = Vec::new();
for e in std::fs::read_dir(root.join("engines"))? {
    let e = e?;
    if e.path().join("Cargo.toml").is_file() {
        engine_pkgs.push(format!("vnab-{}", e.file_name().to_string_lossy()));
    }
}
engine_pkgs.sort();
```

（crates/vnab-plugins/build.rs:45-52）

- 判据是「子目录里存在 `Cargo.toml`」，不是「目录名以 `vnab-` 开头」；包名由目录名拼成 `vnab-<dir>`。当前 7 个引擎目录 `bgi`、`bishop`、`cs`、`eagls`、`krkr`、`params`、`yuris` 的 `[package] name` 分别是 `vnab-bgi`…`vnab-yuris`（各 `engines/*/Cargo.toml:2`），与推导规则一致。
- `sort()` 保证 `-p` 顺序稳定 → 内层编译计划稳定 → 增量缓存命中率高，也便于对照日志。
- 新增引擎只要建目录 + `Cargo.toml`，无需改这个脚本；反过来，目录里有 `Cargo.toml` 但包名不是 `vnab-<dir>` 就会让内层 Cargo 报「package ID specification did not match」。

## 7. 产物复制规则

```rust
let dll_name = |stem: &str| format!("{}{}{}", std::env::consts::DLL_PREFIX, stem, std::env::consts::DLL_SUFFIX);
for stem in ["vnab_media", "vnab_gui"] { /* → lib_dir */ }
for pkg in &engine_pkgs { let stem = pkg.replace('-', "_"); /* → plugin_dir */ }
```

（crates/vnab-plugins/build.rs:84-105）

| 构建产物（`plugin-build/<profile>/`） | 输出目录（`<profile>/`） | 最终路径 | 谁加载 |
|---|---|---|---|
| `vnab_media.dll` | `lib/` | `lib/vnab_media.dll` | `vnab_media::dll`（crates/vnab-media/src/dll.rs:93-121） |
| `vnab_gui.dll` | `lib/` | `lib/vnab_gui.dll` | `vnab.exe` 的 `launch_gui`（crates/vnab/src/main.rs:45-70） |
| `vnab_bgi.dll` | `plugin/` | `plugin/vnab_bgi.dll` | `plugin::load`（crates/vnab-core/src/plugin/host.rs:104-108） |
| `vnab_bishop.dll` | `plugin/` | `plugin/vnab_bishop.dll` | 同上 |
| `vnab_cs.dll` | `plugin/` | `plugin/vnab_cs.dll` | 同上 |
| `vnab_eagls.dll` | `plugin/` | `plugin/vnab_eagls.dll` | 同上 |
| `vnab_krkr.dll` | `plugin/` | `plugin/vnab_krkr.dll` | 同上 |
| `vnab_params.dll` | `plugin/` | `plugin/vnab_params.dll` | 同上 |
| `vnab_yuris.dll` | `plugin/` | `plugin/vnab_yuris.dll` | 同上 |

「库名」与「文件名」的关系：`crate-type = ["cdylib"]` 的 `[package] name = "vnab-params"` 产出 `vnab_params.dll`（连字符变下划线），这正是 `stem = pkg.replace('-', "_")` 的理由（build.rs:98）。`plugin` 目录里**严格不含**主体运行库（build.rs:96 的注释），因为宿主只扫描 `vnab_*.dll`，若把 `vnab_gui.dll` 或 `vnab_media.dll` 放进去，它们会被当成插件尝试加载并记入 `problems()`。

复制前先逐字节比较，相同则跳过：

```rust
if std::fs::read(&src)? != std::fs::read(&dst).unwrap_or_default() { replace(&src, &dst)?; }
```

（crates/vnab-plugins/build.rs:91-93、102-104）`unwrap_or_default()` 让「目标不存在」自然落入「不同」分支。这样即使构建脚本每次重跑，也不会去碰正在被运行中程序映射的 DLL——省掉了大量无意义的占用冲突。

## 8. 被占用的 DLL：改名 `.old`

```rust
fn replace(src: &Path, dst: &Path) -> Result<()> {
    if dst.is_file() && std::fs::remove_file(dst).is_err() {
        let n = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis();
        std::fs::rename(dst, dst.with_extension(format!("dll.{n}.old")))?;
    }
    std::fs::copy(src, dst)?;
    Ok(())
}
```

（crates/vnab-plugins/build.rs:109-117）

Windows 上正在运行的进程会锁住已映射的 DLL：既不能删、也不能覆盖，但**可以改名**。因此流程是「先试删；删不掉就带毫秒时间戳改名成 `<名字>.dll.<millis>.old`；然后从新产物复制」。带时间戳而不是固定 `.old`，是为了连续多次失败时每次都能腾出一个名字不同的空位（否则第二次改名会覆盖失败）。

清理发生在每次成功构建之后、复制之前：

```rust
for dir in [&lib_dir, &plugin_dir] {
    for e in std::fs::read_dir(dir)?.flatten() {
        if e.path().extension().is_some_and(|x| x == "old") { let _ = std::fs::remove_file(e.path()); }
    }
}
```

（crates/vnab-plugins/build.rs:75-82）扩展名比较是 `"old"`（`dll.1699999999999.old` 的最后一段），删除失败忽略——文件可能仍被上一个进程占用，留到下次再说。

## 9. `rerun-if-changed` 的粒度设计

构建脚本声明了三类重跑条件：

| 类别 | 声明 | 代码位置 |
|---|---|---|
| 脚本自身 | `build.rs` | build.rs:14 |
| 环境变量 | `VNAB_SKIP_PLUGINS` | build.rs:15 |
| 源码树（粗粒度） | `engines`、`crates/vnab-core`、`crates/vnab-kit`、`crates/vnab-model`、`crates/vnab-media`、`crates/vnab-media-dll`、`crates/vnab-cli`、`crates/vnab-studio`、`crates/vnab-gui`、`Cargo.toml`、`Cargo.lock` | build.rs:30-44 |
| 单个产物（细粒度） | 每个目标 DLL 的完整路径 `lib/vnab_*.dll`、`plugin/vnab_*.dll` | build.rs:90、101 |

设计取舍：

- 用**目录**而不是逐文件列表：Cargo 对目录的 `rerun-if-changed` 会监视整棵树，新增/删除/修改任一文件都会触发。这样新增一个源文件不必改构建脚本；代价是任何一个 crate 改动都会让脚本重跑一次（但重跑很快——内层 Cargo 自身做增量，未改动的 crate 不重编，见 build.rs:6）。
- 列上 `Cargo.toml` 与 `Cargo.lock`：依赖版本或 feature 变化会改变 DLL 内容，脚本必须重跑。
- 列上**每个目标产物路径**：手工删掉 `plugin/vnab_params.dll` 或把某个 DLL 换成旧版本，都能让脚本重跑并补齐。这一条是把「产物本身」也纳入输入，否则构建脚本不会因为输出被删而重跑（Cargo 只跟踪声明的输入）。
- 没有列 `crates/vnab`（入口 crate）：它的改动不需要重跑 DLL 构建，这正是拆分的目的——改入口不牵动 8 个 DLL，改 DLL 也不牵动入口（build.rs:6）。

## 10. 与其他 crate 的边界

| 关系 | 事实 | 证据 |
|---|---|---|
| 依赖 | `vnab-plugins` 没有任何 `[dependencies]`，只有 `build = "build.rs"` | crates/vnab-plugins/Cargo.toml:1-11 |
| 代码 | `src/lib.rs` 只有一行文档注释 | crates/vnab-plugins/src/lib.rs:1 |
| 触发方式 | `cargo build`（`default-members` 含它）或 `cargo build -p vnab-plugins` | Cargo.toml:4 |
| 产物消费者 | `vnab.exe`（`lib/vnab_gui.dll`）、`vnab-media`（`lib/vnab_media.dll`）、`vnab-core::plugin`（`plugin/vnab_*.dll`） | crates/vnab/src/main.rs:45-50；crates/vnab-media/src/dll.rs:93-96；crates/vnab-core/src/plugin/host.rs:96-108 |
| 失败语义 | 内层 Cargo 失败或复制失败都让构建脚本返回 `Err`，整个 `cargo build` 失败 | build.rs:66-69、71-105 |

## 11. 操作要点

| 场景 | 做法 | 依据 |
|---|---|---|
| 只想编 exe，不要 DLL | `VNAB_SKIP_PLUGINS=1 cargo build -p vnab` | build.rs:19-21 |
| 跑 clippy | 无需额外设置，脚本自动跳过内层构建 | build.rs:17-21 |
| 手工删了某个 DLL 想补回来 | 直接 `cargo build -p vnab-plugins`；产物路径在 `rerun-if-changed` 里 | build.rs:90、101 |
| 程序正在运行、DLL 被占用 | 构建会自动改名为 `.dll.<millis>.old` 并复制新文件；下次构建清理旧副本 | build.rs:75-82、109-117 |
| 新增一个引擎 | 在 `engines/<名称>/` 建 crate，`[package] name = "vnab-<名称>"`、`crate-type = ["cdylib"]`，然后 `cargo build -p vnab-plugins` | build.rs:45-52、98 |
| 构建变慢 | 首次构建因独立 `plugin-build` 目录需要重编依赖，属预期；后续增量 | build.rs:4-6、54-57 |
