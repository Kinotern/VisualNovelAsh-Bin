# 代码规范与 lints

这个项目把"风格"写成了可执行的断言：编译器 lint、clippy 配置、两个源码扫描型测试（架构守卫与术语文案守卫）。它们不是建议，`cargo test` 不通过就合不进去。本页把规则逐条列清，并说明为什么这么定。

> 代码位置：`Cargo.toml:65-72`、`clippy.toml`、`rustfmt.toml`、`crates/vnab-core/tests/{architecture.rs,wording.rs}`

## 1. 编译器与 clippy

| 规则 | 位置 | 影响 |
| --- | --- | --- |
| `missing_debug_implementations = "allow"` | `Cargo.toml:66` | 不强求 `Debug` |
| `clippy::all = "warn"` | `Cargo.toml:69` | 常规 lint |
| `clippy::unwrap_used = "deny"` | `Cargo.toml:70` | 生产代码禁用 `unwrap()` |
| `clippy::expect_used = "deny"` | `Cargo.toml:71` | 生产代码禁用 `expect()` |
| `clippy::panic = "deny"` | `Cargo.toml:72` | 生产代码禁用 `panic!` |

`clippy.toml` 给测试开口子：

```toml
allow-unwrap-in-tests = true
allow-expect-in-tests = true
allow-panic-in-tests = true
```

于是生产代码里的统一写法是：

```rust
// 锁中毒不当作致命错误
map.lock().unwrap_or_else(PoisonError::into_inner)
// 上下文链
foo().with_context(|| trf!("无法读取 {}", path.display()))?
// 早退
anyhow::ensure!(x == y, "{}", tr!("...", "..."));
```

这也是为什么代码里到处是 `unwrap_or_else(PoisonError::into_inner)`：不是偷懒，而是 `unwrap_used` 被 deny 之后的唯一简洁写法。

## 2. 格式化

`rustfmt.toml`：

| 设置 | 值 | 效果 |
| --- | --- | --- |
| `max_width` | 160 | 单行可以很长 |
| `use_small_heuristics` | `"Max"` | 结构体字面量/调用尽量单行 |
| `fn_params_layout` | `"Compressed"` | 参数列表紧凑 |

结果就是本项目标志性的"超长单行 + 密集参数"。改代码后记得 `cargo fmt`，否则 diff 会很大。

## 3. 架构守卫（`tests/architecture.rs`）

327 行，靠读源码文本做静态检查。六条断言：

| 测试 | 断言什么 |
| --- | --- |
| `host_knows_no_engine` | 宿主代码（8 个 crate：`vnab`、`vnab-core`、`vnab-cli`、`vnab-gui`、`vnab-studio`、`vnab-media`、`vnab-media-dll`、`vnab-model`）里**不能出现引擎私有字面量**（`.xp3`、`.ypf`、`.bsa`、`.bsg`、`.hg2`、`.hg3`、`.kcs`、`.cst`、`.fes`、`.pimg`、`.dpak`、`.anm`、`.scr`、`.ybn`、`.tjs2`、`.tjs` 等 23 项） |
| `dependencies_point_one_way` | 引擎只能依赖 `vnab-core`/`vnab-kit`/`vnab-model`/`vnab-media` 这 4 个 |
| `every_engine_is_complete` | 每个 `engines/*` 必须在根 `members` 里；必须含 `register_engine!`、`plugin::verify::`、`vnab_kit::cli::check(`、`fn export_port(`；**不得**自己写 `help_template(`/`clap::error::`/`render_help(` |
| `workplace_paths_come_from_one_place` | 工作目录路径只能经 `vnab_core::workplace` 取，不许硬编码旧目录名 |
| `cache_scopes_belong_to_their_owner` | 缓存域只能由属主写（宿主/引擎各管自己的） |
| `engines_do_not_copy_each_other` | 引擎之间不许大段复制（忽略空白后 ≥400 字符相同即失败） |

对开发者的实际约束：

1. **宿主里写不出引擎的名字或扩展名**。想加"根据扩展名选引擎"这类逻辑，必须加在插件里。这一条是"宿主不认识任何引擎"的机械保证。
2. **新引擎必须补齐四件套**：注册宏、插件接口逐项核对（`plugin::verify::`）、命令行检查（`vnab_kit::cli::check(`）、移植导出（`export_port`）。少一个测试就红。
3. **引擎之间不要复制粘贴**。七个引擎必然有相似代码，所以公共部分被抽到 `vnab-kit`；如果两个引擎里有 400 字符以上雷同，说明该抽走了。
4. **工作目录布局只有一处定义**（`workplace.rs` 的 `Dir` 常量与 `Text::txt/wk`）。

另外：若仓库存在 `docs/` 目录，`every_engine_is_complete` 还会要求 `docs/engines/<id>.md` 存在（每个引擎一份文档）。这也是"引擎文档"的原始约定位置。

## 4. 术语文案守卫（`tests/wording.rs`）

184 行，扫描源码里的字符串字面量（跳过注释与字符字面量），检查两类问题：

### 4.1 口语化词禁用表

`BANNED` 是一张"禁用词 → 该用的说法"的表，共 43 条。规则的精神是：**面向用户的文案必须是书面、精确、可翻译的中文**。

| 类别 | 禁用 | 改用 |
| --- | --- | --- |
| 匹配语义 | 对上 / 对得上 / 对不上 / 哈希对 | 匹配 / 一致 / 不匹配 / 哈希校验一致 |
| 能力否定 | 读不了 / 读不出 / 读不懂 / 写不了 / 打不开 / 放不了 / 看不懂 / 认不出 / 建不了 / 改不了 / 解不了 / 解不出 / 拼不出 / 算不出 / 分不出 / 转不了 / 查不了 / 判不了 / 加载不了 / 取不到 / 读不到 | 无法读取 / 无法解析 / 无法写入 / 无法打开 / 无法播放 / 无法识别 / 无法创建 / 无法修改 / 无法解码 / 无法合成 / 无法求值 / 无法区分 / 无法转换 / 无法查询 / 无法判断 / 无法加载 / 无法获取 |
| 含糊指代 | 东西 | 内容 / 项目 |
| 覆盖语义 | 被顶掉 / 盖过 | update |
| 存储语义 | 原样存放 / 写着 / 放着 | 未压缩 / 标明 / 存放 |
| 交互文案 | 点一下 | 单击 |
| 其他 | 没法 / 跑不通 / 写坏了 / 坏了 / 装不下 / 不认识 / 没地方 / 没加载 / 给了两次 / 后面缺 | 无法 / 执行失败 / 格式无效 / 已损坏 / 无法装入 / 未知 / 无可用位置 / 未加载 / 重复指定 / 缺少参数值 |

### 4.2 英文复数风格

禁止 `byte(s)`、`file(s)` 这类 `(s)` 写法，改用 `vnab_core::log::{items, noun, verb}` 做单复数与量词处理。这样中英文案都能正确表达数量。

### 4.3 配套的 i18n 机制

| 机制 | 用法 |
| --- | --- |
| `tr!(中文, English)` | 二选一取字符串（`crates/vnab-core/src/lib.rs:5`） |
| `trf!(中文字面量, English 字面量, args…)` | 带格式化的版本（`lib.rs:12`） |

所有面向用户的字符串都必须走这两个宏，两侧（中/英）都要写。`i18n::zh()` 决定取哪一侧；插件边界上由 `Call::zh` 字段传递语言，因为插件进程内没有宿主的 i18n 状态。

## 5. 注释与文档规范

| 约定 | 说明 |
| --- | --- |
| 每个大模块顶部 `//!` 写"为什么" | 往往比代码本身更有价值，例如 `plugin/abi.rs:1`、`plugin/guest.rs:1`、`unpack/enigma/*` |
| 危险操作前写 `// SAFETY:` | 本项目 `unsafe` 使用规范：紧邻块说明前提（几乎所有 FFI 处都有） |
| 面向用户的注释写中文，代码标识符英文 | 与 `tr!` 的两侧一致 |
| 不写"此处省略"式注释 | 注释解释约束与历史，不复述代码 |

`SAFETY` 注释是硬要求（团队惯例）：凡是 `unsafe`，上面必有一行说明为什么安全。搜索 `// SAFETY:` 能看到全部 FFI 边界的前提条件。

## 6. 提 PR 前的自检

```powershell
cargo fmt --check
cargo clippy --workspace --all-targets          # 会跳过插件 DLL 构建
$env:VNAB_SKIP_PLUGINS = "1"
cargo test --workspace --profile fast           # 含架构与术语文案守卫
cargo build --profile fast                      # 完整构建（含七个插件）
```

| 常见失败 | 原因 | 处理 |
| --- | --- | --- |
| `host_knows_no_engine` | 在宿主里写了 `.xp3` 之类的字面量 | 把逻辑挪进插件；或改用插件回调 |
| `every_engine_is_complete` | 新引擎缺 `plugin::verify::` 等四件套 | 补齐（见 `07-开发指南/01-新增引擎插件.md`） |
| `engines_do_not_copy_each_other` | 复制粘贴了另一个引擎的实现 | 抽到 `vnab-kit` |
| `no_colloquial_words_in_strings` | 文案用了禁用词 | 按 `BANNED` 表替换 |
| `workplace_paths_come_from_one_place` | 硬编码了工作目录名 | 用 `vnab_core::workplace` 的常量 |
| clippy `unwrap_used` | 生产代码 `unwrap()` | 改 `unwrap_or_else` / `with_context` |
| `cargo fmt --check` 变红 | 手工换行 | 直接 `cargo fmt` |

## 7. 命名与小结构约定（经验总结）

| 场景 | 写法 |
| --- | --- |
| 引擎内按格式分文件 | `arc.rs`、`xp3.rs`、`ypf.rs`，一名一格式 |
| 子格式拆目录 | `kcs/{mod,asm,disasm,expr,syntax,natives}.rs` |
| 测试放哪 | 模块内 `#[cfg(test)] mod tests`；跨文件测试放 `test/` |
| 引擎公共骨架 | 一律用 `vnab-kit`（`cli::check`、`bytes`、`pic`、`psd`） |
| 错误 | `anyhow::Result` + `with_context`/`trf!`，不自定义错误枚举（插件里极少例外） |
| 句柄 | 跨 ABI 的对象一律 `u64` 句柄 + 插件侧 `Mutex<HashMap>` |
| 版本号 | 三处：`abi::ABI`(13)、`MEDIA_ABI`(3)、`GUI_ABI`(1)，改一处必同步另一处 |
