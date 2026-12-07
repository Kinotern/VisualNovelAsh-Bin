# 界面与媒体 ABI

除了插件 ABI 13，还有两条跨 DLL 边界：**界面 ABI 1**（`vnab.exe` ↔ `lib/vnab_gui.dll`）和**媒体 ABI 3**（所有调用方 ↔ `lib/vnab_media.dll`）。前者极简（一个入口函数），后者是一张 17 个函数指针的表。这一章说清两条边界各自传什么、谁负责哪部分能力，以及核心库怎样做到"不知道 `vnab-media` 存在却能用它"。

> 代码位置：`crates/vnab/src/main.rs`、`crates/vnab-gui/src/lib.rs`、`crates/vnab-media/src/dll.rs`、`crates/vnab-media-dll/src/lib.rs`、`crates/vnab-core/src/media.rs`

## 1. 界面 ABI 1：一个函数，五个参数

| 项 | 值 |
| --- | --- |
| 库文件 | `lib/vnab_gui.dll`（`crate-type = ["cdylib", "rlib"]`） |
| 导出符号 | `vnab_gui_run` |
| 版本常量 | `GUI_ABI: u32 = 1`，`crates/vnab/src/main.rs:12` 与 `crates/vnab-gui/src/lib.rs` 各一份 |
| 签名 | `unsafe extern "C" fn(abi: u32, argc: usize, argv: *const *const u8, lens: *const usize, double_clicked: u8) -> i32` |
| 返回值 | 进程退出码 |

设计要点：

- **字符串用 `(ptr, len)` 成对传**（`main.rs:53`），不假设 NUL 结尾、不假设编码。宿主侧构造 `Vec<*const u8>` 与 `Vec<usize>` 两个平行数组（`main.rs:67`），并保证它们在 FFI 调用期间存活。
- **`double_clicked` 明确传入**，而不是让 GUI 自己重新猜。宿主的判定更准（它已经检查过控制台进程列表，见 `main.rs:19`），GUI 拿到 `1` 就知道该在出错时挂控制台并等回车。
- **不传回调表**。GUI 需要的所有能力都在自己进程内：它直接链接 `vnab-core`、`vnab-media`、`vnab-model`、`vnab-cli`、`vnab-studio`（见 `crates/vnab-gui/Cargo.toml`）。这也意味着 GUI 是一份"重量级 DLL"，必须按需加载。
- **加载后不卸载**（`std::mem::forget`，`main.rs:66`）。原因写在注释里：Windows 上 GPUI/Direct3D 的线程局部析构若发生在 `FreeLibrary` 之后会崩。

`--viewer` 与 `-w` 参数由 GUI 自己解析（`crates/vnab-gui/src/lib.rs` 的 `parse_gui_args`），解析错误**不静默**——收集到 `GuiArgs::errors`，启动后在控制台输出。这是有意的选择：错误的命令行参数如果被吞掉，用户会以为"功能没反应"。

## 2. 媒体 ABI 3：一张只读函数表

`lib/vnab_media.dll` 是唯一静态链接 FFmpeg 的模块（`crates/vnab-media-dll/build.rs` 用 `cc` 编 `shim.c`，再 `-l static=avformat/avcodec/swscale/swresample/avutil`）。它只导出**一个**函数：

```rust
// crates/vnab-media-dll/src/lib.rs 末尾
#[unsafe(no_mangle)]
pub extern "C" fn vnab_media_api() -> *const MediaApi { &API }
```

`MediaApi`（`crates/vnab-media/src/dll.rs` 与 `crates/vnab-media-dll/src/lib.rs` 各写一份，布局必须一致）：

| 偏移序 | 字段 | 作用 |
| --- | --- | --- |
| 0 | `size` | 结构体字节大小，加载端强校验（`dll.rs:138`） |
| 1 | `abi` | 当前 3（`dll.rs:15`、`vnab-media-dll/src/lib.rs` 的 `MEDIA_ABI`） |
| 2 | `open` | 用自定义 read/seek 回调打开媒体流（支持直接从封包内存读） |
| 3 | `info` | 宽/高/帧率/时长/有无音轨 |
| 4 | `probe_meta` | 完整元数据 JSON（容器、全部流、章节、标签） |
| 5 | `free_buf` | 释放 DLL 返回的缓冲区 |
| 6 | `decode_audio_mem` | 从内存字节解码成 `f32` PCM + 元数据 |
| 7 | `audio_error` | 流上的音频错误文本 |
| 8 | `bad` | 坏包计数 |
| 9 | `next` | 解码下一帧，返回 PTS |
| 10 | `video_rgba` | 当前帧 RGBA 指针 |
| 11 | `audio` | 当前音频缓冲 `f32` 指针 |
| 12 | `seek` | 按秒定位 |
| 13 | `seek_bytes` | 按字节定位 |
| 14 | `close` | 关闭流 |
| 15 | `encode_audio` | 编码 WAV/FLAC/MP3/M4A/OGG（写回调 + 进度/取消回调） |
| 16 | `transcode_video` | 视频转码（读回调 + 外部 PCM 混入 + 写回调 + 进度/取消） |

设计要点：

- **零安装 FFmpeg**：整套分发里 FFmpeg 只存在一份，七个引擎插件与 GUI 都通过这张表用它。
- **回调式 I/O**：`open`/`transcode_video` 接受 `ReadFn`/`SeekFn`/`WriteFn`（`dll.rs` 顶部的类型定义），所以可以直接从封包成员内存里放视频，不需要先落盘。
- **取消贯穿**：`ProgressFn` 返回非 0 即中止转码（`vnab-media-dll/src/lib.rs` 的类型注释）。
- **谁分配谁释放**：DLL 返回的字符缓冲用 `free_buf` 释放，PCM 指针的生命周期绑定在 `MediaStream` 上。
- **加载是懒且一次性的**：`static DLL: OnceLock<Result<LoadedMedia, String>>`（`dll.rs:88`）；失败结果也被缓存，避免每次调用都去碰文件系统。
- **测试期路径兼容**：在 `cfg(test)` 下如果 `target/<profile>/deps` 里找不到 `lib/vnab_media.dll`，会向上一级找（`dll.rs:99`），让 cargo test 也能跑到真实解码。

## 3. 核心库怎样"不认识"媒体栈

这是本项目最优雅的一处解耦。`vnab-core` 需要 `decode_audio`/`probe_video`/`inspect_media` 这些能力，但它不能依赖 `vnab-media`（会破坏"core 无重依赖"的分层）。做法是**trait + inventory 注册**：

```rust
// crates/vnab-core/src/media.rs 一侧：定义 Provider trait 与注册槽
// crates/vnab-media/src/lib.rs:19 实现
impl vnab_core::media::Provider for Decoders { ... }
// crates/vnab-media/src/lib.rs:44 注册
vnab_core::inventory::submit! { vnab_core::media::Linked(&Decoders) }
// crates/vnab-media/src/lib.rs:47
pub fn link() {}
```

`link()` 是个空函数，唯一作用是**让链接器把注册符号保留下来**：如果没有任何地方引用 `vnab_media`，`inventory::submit!` 生成的那段数据会被优化掉。所以 `vnab.exe` 在 CLI 路径里显式调用 `vnab_media::link()`（`crates/vnab/src/main.rs:102`），GUI DLL 靠 `use` 关系天然保留。

| 角色 | 知道什么 | 不知道什么 |
| --- | --- | --- |
| `vnab-core` | `Provider` trait 的形状 | 谁实现它、FFmpeg 存在与否 |
| `vnab-media` | 具体解码实现、媒体 DLL 协议 | 界面、引擎 |
| 引擎插件 | 通过 `method::DECODE_AUDIO` 问宿主 | 直接调用 FFmpeg |

于是引擎插件不必链接 FFmpeg（它们的 `[dev-dependencies]` 里才有 `vnab-media`，仅测试用），宿主也只在需要时加载媒体 DLL。

## 4. 三条边界的对比

| 维度 | 插件 ABI 13 | 界面 ABI 1 | 媒体 ABI 3 |
| --- | --- | --- | --- |
| 方向 | 双向（宿主↔插件都有函数表） | 单向（宿主→GUI 一次调用） | 单向（调用方→DLL 表） |
| 传参 | MessagePack + blob + 句柄 | `(ptr,len)` 数组 | C 结构体 + 回调函数指针 |
| 版本校验 | `size` + `abi`，不符拒载 | `abi` 参数 | `size` + `abi`（`dll.rs:138`） |
| 失败语义 | `Fault` 错误链 + `ItemError` 列表 | 返回码 + 控制台 | 返回 `int` + `err` 缓冲 |
| 生命周期 | DLL 常驻（`mem::forget`） | DLL 常驻 | `OnceLock` 单例，进程内一份 |
| 是否可缺 | 可（无插件→无引擎） | 可（CLI 不需要） | 可（只是媒体功能不可用） |

三者都遵循同一条原则：**缺少某个 DLL 不会让程序整体不可用**。宿主对每个 DLL 的加载失败都只降级对应能力，并在 `vnab plugins` / 控制台里明确说出缺什么。

## 5. 改动这三条边界的检查表

| 边界 | 改动步骤 |
| --- | --- |
| 插件 ABI | 见 `01-架构/03-插件ABI-13.md` 第 10 节：改 `wire.rs` → `ABI += 1` → 两侧同步 → 全部替换 DLL |
| 界面 ABI | 改 `crates/vnab/src/main.rs` 与 `crates/vnab-gui/src/lib.rs` 的 `GUI_ABI` 与签名 → 保证旧 GUI 遇到新 `abi` 时报错而不是硬跑 |
| 媒体 ABI | 改 `MediaApi` 字段（**只能追加，且必须同步两份定义**） → `MEDIA_ABI += 1` → `shim.c` 与 Rust 侧同步 → 重新构建 `lib/vnab_media.dll` |

媒体表"只能追加"是因为 `size` 校验用的是 `size_of::<MediaApi>()`：一旦改了中间字段顺序，旧 DLL 会因大小不符被拒绝——这比静默错位安全，但仍要求两侧同时更新。
