# vnab-media-dll 与 vnab-studio

`vnab-media-dll` 是整套分发目录里**唯一**装着 FFmpeg 的组件：它把一份纯 LGPL 裁剪的 FFmpeg 静态链进 `lib/vnab_media.dll`，对外只暴露一张 C 函数表。`vnab-studio` 则是宿主的「类 Adobe 工作区」组件库（通道/直方图、元数据检视、标尺与参考线、停靠栏、色板、状态栏），它不认识任何具体引擎，由 `vnab-gui` 的各个预览器组装。

> 代码位置：`crates/vnab-media-dll/build.rs`、`crates/vnab-media-dll/src/lib.rs`、`crates/vnab-media-dll/src/shim.c`、`crates/vnab-studio/src/channels.rs`

## 第一部分：`lib/vnab_media.dll`

## 1. `build.rs`：`cc` + 静态库

`build.rs` 一共 25 行，做四件事（`crates/vnab-media-dll/build.rs:6-24`）：

| 步 | 做什么 | 出处 |
| --- | --- | --- |
| 1 | 从 `CARGO_MANIFEST_DIR` 往上两级找 `third_party/ffmpeg`，`shim.c` 取 `src/shim.c`；两者都 `rerun-if-changed` | `build.rs:8-16` |
| 2 | `cc::Build::new().file(&shim).include(ff/include).flag_if_supported("/utf-8").warnings(false).compile("vnab_video")` | `build.rs:17` |
| 3 | `rustc-link-search=native=<ff>/lib`，然后 `rustc-link-lib=static=` 依次为 `avformat`、`avcodec`、`swscale`、`swresample`、`avutil` | `build.rs:18-21` |
| 4 | 系统库 `bcrypt`、`ole32`、`user32`、`mfuuid`、`strmiids` | `build.rs:22-24` |

产物名由 `Cargo.toml` 决定：`[lib] name = "vnab_media"`、`crate-type = ["cdylib"]`（`crates/vnab-media-dll/Cargo.toml:11-13`），所以输出就是 `vnab_media.dll`；`build = "build.rs"` 显式指定构建脚本（`:9`）。

要点：`shim.c` 是编成 C 静态库再链的（`compile("vnab_video")`），所以 **FFmpeg 只经过 `shim.c` 这一个翻译单元进入 Rust**——`lib.rs` 里没有任何 `#[link]` 到 FFmpeg 头文件的绑定，它对 FFmpeg 的全部认识就是 `extern "C"` 的 15 个 `vm_*` 函数（`crates/vnab-media-dll/src/lib.rs:20-49`）。系统库那一组对应 FFmpeg 的硬件解码 / MF 编码路径与 COM 依赖（`mfuuid`、`strmiids`、`bcrypt`、`ole32`、`user32`），和 `build.sh` 里开的 `--enable-mediafoundation --enable-d3d11va` 是一对（`third_party/ffmpeg/build.sh:31`）。

## 2. `shim.c` 的角色

`shim.c` 是 FFmpeg 的 C 封装层，文件头三句话把职责写完了（`crates/vnab-media-dll/src/shim.c:1-7`）：统一承载视频解码、全容器/全流/章节/字典探测、以及 FFmpeg 的内存音频解码；数据由调用方的 read / seek 回调提供，所以可以边解密封包成员边解码，不必整份读进内存；视频帧转 RGBA，音频重采样成调用方指定的采样率与声道数的 f32 交错样本。

两种用法在文件头就分开了（`shim.c:6-7`）：**严格**（解出来存文件、核对）——坏包、有缺损的帧、解不了的音轨都是错误；**播放**——坏包跳过并计数（`vm_bad`），音轨解不了时只放画面并留下原因（`vm_audio_error`）。

| 结构 / 函数 | 作用 | 出处 |
| --- | --- | --- |
| `MediaStream` | 一个打开的文件：`AVFormatContext` + 视频/音频解码器 + `SwsContext` + `SwrContext` + `AVPacket`/`AVFrame` + RGBA 缓冲 + PCM 环形缓冲 + `bad` 计数 + `wait_key`/`settle_v`/`settle_a` | `shim.c:35-68` |
| `vm_open` | 建 `AVIOContext`（挂调用方回调）、`avformat_open_input`、选流、开解码器；`strict` 决定错误处理 | `shim.c:252` |
| `vm_info` | 宽、高、fps、时长、有没有音轨 | `shim.c:313` |
| `vm_probe_meta` | 全容器/全流/章节/字典探测 → JSON（`JsonBuf` 动态拼装，`jb_*` 系列） | `shim.c:327`、`:70-138` |
| `vm_decode_audio_mem` | 内存音频解码（内存 AVIO：`mem_read`/`mem_seek`），输出 f32 交错 PCM + 元数据 JSON | `shim.c:506`、`:486-505` |
| `vm_next` | 解下一帧：视频走 `take_video`，音频走 `take_audio`（FIFO 重采样） | `shim.c:823`、`:708`、`:754` |
| `vm_video_rgba` / `vm_audio` | 取最近一帧的 RGBA / PCM 指针 | `shim.c:874`、`:880` |
| `vm_seek` / `vm_seek_bytes` | 按时间跳（跳后 `wait_key` + `settle_*` 容忍参考链断裂）/ 按字节跳 | `shim.c:906`、`:896`、`:885` |
| `vm_close` / `vm_free_buf` | 释放全部上下文 / 释放跨边界缓冲 | `shim.c:915`、`:474` |
| `vm_encode_audio` | 内存 PCM → 编码 → 调用方 write/seek 回调；`AudioPipe` 负责重采样与 FIFO | `shim.c:1269`、`:1134-1268` |
| `vm_transcode_video` | 读回调 → 容器 → 视频+音频编码 → 写回调；支持外挂 PCM 混流 | `shim.c:1442`、`:1370-1441` |
| 编码器选择 | `audio_muxer_name`、`open_audio_encoder_for`、`pick_aac_rate`/`pick_mp3_rate`/`pick_nearest_rate` | `shim.c:1019`、`:1029`、`:994-1018` |
| 出错文本 | `set_err(err, len, what, code)` 写 NUL 结尾字符串 | `shim.c:195` |

一个诚实的边界：`shim.c` 一共 1756 行，它**不实现**任何编解码算法，只做「FFmpeg API 的编排 + 格式转换 + 错误翻译」。所有算法都在 `third_party/ffmpeg/lib` 的静态库里。

## 3. 纯 LGPL 裁剪清单

`third_party/ffmpeg/build.sh` 是配置清单，一行一个类别（`third_party/ffmpeg/build.sh:17-24`）。整体开关是 `--disable-everything`、`--disable-network`、`--disable-avdevice`、`--disable-avfilter`、`--disable-programs`（`:28-30`），只把下面这些打开：

| 类别 | 变量 | 清单 | 出处 |
| --- | --- | --- | --- |
| demuxer | `DEMUX` | `mpegps` `mpegvideo` `ogg` `asf` `avi` `mov` `matroska` `mp3` `wav` `flv` `flac` `aac` `ac3` | `build.sh:18` |
| muxer | `MUX` | `mp4` `ipod` `matroska` `ogg` `flac` `wav` `mp3` | `build.sh:19` |
| decoder（视频） | `DEC` | `mpeg1video` `mpeg2video` `mpeg4` `msmpeg4v1` `msmpeg4v2` `msmpeg4v3` `wmv1` `wmv2` `wmv3` `vc1` `h264` `hevc` `vp8` `vp9` `theora` `av1` | `build.sh:20` |
| decoder（音频） | `DEC` | `mp1` `mp1float` `mp2` `mp2float` `mp3` `mp3float` `aac` `vorbis` `opus` `flac` `wmav1` `wmav2` `ac3` `eac3` `pcm_s16le` `pcm_s16be` `pcm_s24le` `pcm_s32le` `pcm_f32le` `pcm_u8` `adpcm_ms` `adpcm_ima_wav` | `build.sh:21` |
| encoder | `ENC` | `h264_mf` `hevc_mf` `mpeg4` `aac` `aac_mf` `mp3_mf` `flac` `opus` `vorbis` `pcm_s16le` `pcm_f32le` | `build.sh:22` |
| parser | `PARSE` | `mpegvideo` `mpegaudio` `mpeg4video` `h264` `hevc` `vc1` `vp8` `vp9` `aac` `ac3` `vorbis` `opus` `flac` `av1` | `build.sh:23` |
| bsf | `BSF` | `null` `h264_mp4toannexb` `aac_adtstoasc` `extract_extradata` | `build.sh:24` |
| 库 | — | `--enable-swscale --enable-swresample --enable-d3d11va --enable-mediafoundation` | `build.sh:31` |

为了「纯 LGPL、零 GPL 依赖」，脚本把 `COPYING.LGPLv2.1` 与 `LICENSE.md` 一起拷进仓库（`build.sh:43`），并把输出固定在 `third_party/ffmpeg/include` 与 `lib`，平时编译 vnab 不需要再跑它（`:7`、`:39-42`）。

几处从清单能直接读出的能力边界：

- **能解的容器**只有 13 种（`DEMUX`），没有 `.rm/.rmvb`、`.ts`（`mpegts` 未开）、`.webm` 单独条目（走 `matroska` 也行，但 muxer 里没有 `webm`）。
- **能写的容器**只有 7 种（`MUX`），对应 `transcode.rs` 里的 `Mp4`/`Mkv`/`Wav`/`Flac`/`Mp3`/`M4a`（`ipod`）/`Ogg`。
- **视频编码器只有 3 个**：`h264_mf`、`hevc_mf`（MediaFoundation 硬件）与 `mpeg4`（软件）。所以 `transcode.rs` 的「H.264 + AAC」（`crates/vnab-media/src/transcode.rs:115-119`）实际走的是 `h264_mf`，机器上 MF 不可用时只剩 `mpeg4`。
- **bsf 只有 4 个**，其中 `h264_mp4toannexb` 与 `aac_adtstoasc` 正是 MP4 ↔ 裸流之间换封装必须的两个。

## 4. ABI 3 的导出表

`MEDIA_ABI = 3`，注释写明「导出表变动时递增」（`crates/vnab-media-dll/src/lib.rs:17-18`）。导出表 `MediaApi` 一共 **17 个字段**：两个元数据字段 + 15 个函数指针（`lib.rs:52-104`）。

| # | 字段 | 类型 / 签名要点 | 对应 `vm_*` | 出处 |
| --- | --- | --- | --- | --- |
| 1 | `size` | `u32`，`size_of::<MediaApi>()` | — | `lib.rs:54`、`:107` |
| 2 | `abi` | `u32`，`MEDIA_ABI` | — | `lib.rs:55`、`:108` |
| 3 | `open` | `(user, ReadFn, SeekFn, out_rate, out_channels, audio_stream, strict, err, err_len) -> *mut MediaStream` | `vm_open` | `lib.rs:56` |
| 4 | `info` | `(stream, *w, *h, *fps, *duration, *has_audio)` | `vm_info` | `lib.rs:57` |
| 5 | `probe_meta` | `(stream, **json, *len) -> c_int` | `vm_probe_meta` | `lib.rs:58` |
| 6 | `free_buf` | `(ptr)` | `vm_free_buf` | `lib.rs:59` |
| 7 | `decode_audio_mem` | `(data, len, *rate, *channels, **pcm, *frames, **meta_json, *meta_len, err, err_len) -> c_int` | `vm_decode_audio_mem` | `lib.rs:60-61` |
| 8 | `audio_error` | `(stream) -> *const c_char` | `vm_audio_error` | `lib.rs:62` |
| 9 | `bad` | `(stream) -> i64` | `vm_bad` | `lib.rs:63` |
| 10 | `next` | `(stream, *pts) -> c_int` | `vm_next` | `lib.rs:64` |
| 11 | `video_rgba` | `(stream, *w, *h) -> *const u8` | `vm_video_rgba` | `lib.rs:65` |
| 12 | `audio` | `(stream, *frames) -> *const f32` | `vm_audio` | `lib.rs:66` |
| 13 | `seek` | `(stream, seconds: f64) -> c_int` | `vm_seek` | `lib.rs:67` |
| 14 | `seek_bytes` | `(stream, pos: i64) -> c_int` | `vm_seek_bytes` | `lib.rs:68` |
| 15 | `close` | `(stream)` | `vm_close` | `lib.rs:69` |
| 16 | `encode_audio` | `(pcm, frames, rate, channels, format, out_user, WriteFn, SeekFn, prog_user, ProgressFn?, err, err_len) -> c_int` | `vm_encode_audio` | `lib.rs:70-83` |
| 17 | `transcode_video` | `(in_user, ReadFn, SeekFn, audio_stream, fps_hint, ext_pcm, ext_frames, ext_rate, ext_channels, ext_loop, format, out_user, WriteFn, SeekFn, prog_user, ProgressFn?, err, err_len) -> c_int` | `vm_transcode_video` | `lib.rs:84-103` |

表本身是个 `static API: MediaApi` 常量（`lib.rs:106-124`），入口函数只有一个：

```rust
#[unsafe(no_mangle)]
pub extern "C" fn vnab_media_api() -> *const MediaApi { &API }
```

（`crates/vnab-media-dll/src/lib.rs:127-130`）

客户端侧的对应检查见 `crates/vnab-media/src/dll.rs:138-148`：`abi` 必须等于 3，`size` 必须等于客户端 `size_of::<MediaApi>()`。这两条一起把「导出一个少了一个字段的旧 DLL」挡在加载阶段。

## 第二部分：`vnab-studio`

`vnab-studio` 的定位写在 `lib.rs` 第一行：类 Adobe 的统一媒体检视工作区组件，宿主侧独立 crate，不认识任何具体引擎（`crates/vnab-studio/src/lib.rs:1`）。全部对外符号在 `lib.rs:13-18` 重新导出。

## 5. `theme`：色板由宿主填

`StudioTheme` 是 25 个颜色 + 2 个字体族名的扁平结构（`crates/vnab-studio/src/theme.rs:5-60`）：`surface`、`panel`、`panel_alt`、`border`、`text`/`muted`/`subtle`、`accent`/`accent_text`/`on_accent`、`warn`/`danger`/`success`、`control`/`control_hover`/`hover`、`canvas_bg`、`ruler_bg`/`ruler_tick`/`ruler_text`、`loop_fill`、`guide_placeholder`/`guide_hitbox`/`guide_origin`/`guide_line`、`ui_font`、`mono_font`。

设计取向是「不硬编码样式」（`theme.rs:1`）：完整的 `StudioTheme` 由 GUI 用当前深/浅主题填（`crates/vnab-gui/src/theme.rs:267-273` 的 `studio()`）。`StudioPalette` 只保留 studio 独有的标尺/时间轴/辅助线九项，并给了 `DARK` / `LIGHT` 两组常量（`theme.rs:64-105`）。`StudioTheme::with_alpha` 把 24 位 RGB 与 8 位 alpha 拼成 GPUI 的 `0xRRGGBBAA`（`theme.rs:110-112`）——全仓库的「半透明色」都经它。

## 6. `channels`：RGBA 通道与直方图

| 项 | 内容 | 出处 |
| --- | --- | --- |
| `ChannelView` | `Rgba` / `Red` / `Green` / `Blue` / `Alpha`，带标签、短名、色块 | `crates/vnab-studio/src/channels.rs:13-57` |
| `ChannelStats` | `bins_r/g/b/luma/a`（各 64 档）+ `pixels`、`mean_rgb`、`mean_luma`、`min_alpha`、`max_alpha`、`opaque_pixels`、`transparent_pixels`、`has_alpha` | `channels.rs:61-75` |
| `ChannelStats::from_frame` | 单次 O(N) 遍历算出全部统计 | `channels.rs:100-…` |
| `apply_channel_filter` | 按 `ChannelView` 把帧隔离成单通道（返回新 `Frame`） | `channels.rs:165` |
| `render_channels_panel` | 通道面板（含色块与激活态） | `channels.rs:199` |
| `render_histogram` | 64 档直方图，按激活通道高亮 | `channels.rs:315` |
| `render_palette_grid` | 索引调色板网格 | `channels.rs:383` |

`from_frame` 的入口先做防御：通道数不在 1–4、宽高为 0、`pixels.len()` 与 `w*h*ch` 不符，都返回默认（全零）统计而不是 panic（`channels.rs:101-111`）。`has_alpha` 只看通道数是否 2 或 4（`:101`）。

## 7. `inspector`：元数据树

输入是 `vnab_core::inspect::InspectReport`（`crates/vnab-studio/src/inspector.rs:11`），输出是「警告横幅 + 可点击时间轴标记 + 可折叠分区 + 搜索过滤 + 详情悬停」。（`inspector.rs:1-2`）

| 项 | 作用 | 出处 |
| --- | --- | --- |
| `ExtraNote { label, value, detail }` | 文件级的附加属性行，合并进报告显示 | `inspector.rs:19-25` |
| `row_matches(row, section_title, query)` | 搜索过滤：key / value / detail / 分区标题任一命中（不区分大小写） | `inspector.rs:29-37` |
| `format_marker_time(secs)` | 秒数格式化成 `m:ss.mmm` | `inspector.rs:41-46` |
| `render_markers_list(markers, theme, on_jump)` | 时间轴标记列表；`Loop`/`Cue`/`Chapter`/`Label` 四类各有颜色与标签 | `inspector.rs:50-…`、`:53-58` |
| `render_inspect_report(...)` | 报告主体（分区 + 折叠 + 搜索） | `inspector.rs:201` |
| `MarkerJumpFn` | 点标记时跳到 `start_sec` 的回调 | `inspector.rs:17` |

## 8. `ruler`：标尺与参考线

| 项 | 内容 | 出处 |
| --- | --- | --- |
| `RULER_SIZE = 20.0` | 水平标尺高 / 垂直标尺宽（逻辑 px） | `crates/vnab-studio/src/ruler.rs:13` |
| `tick_step(scale)` | 自适应刻度：从 `[5,10,25,50,100,250,500,1000,2500,5000]` 里挑第一个「屏幕间距 ≥ 56 px」的主刻度，次刻度按主刻度推 | `ruler.rs:17-29` |
| `RulerSpec` | `doc_origin`（文档 0 的屏幕偏移）、`scale`、`doc_len`、`cursor_doc` | `ruler.rs:33-42` |
| `specs_for_stage(...)` | 由舞台尺寸、图像尺寸、缩放、平移、悬停像素算出水平与垂直两个 `RulerSpec` | `ruler.rs:46-55` |
| `render_ruler_corner` / `render_h_ruler` / `render_v_ruler` | 左上角 `20×20` 交汇格、水平标尺、垂直标尺 | `ruler.rs:59`、`:81`、`:162` |
| `paint_canvas_guides(...)` | 引擎无关的辅助叠加层：原点准星、占位框、判定框、参考线（输入是 `vnab_core::inspect::CanvasGuide`） | `ruler.rs:245`、`:8` |
| `paint_guide_tag` | 辅助线旁边的文字标签（超宽省略） | `ruler.rs:320` |

对齐关系是这样算的：文档 0 的屏幕偏移 = `舞台中心 + 平移 - 缩放后尺寸/2`（`ruler.rs:47-50`），所以标尺和画布共用同一套 `scale`/`pan`，缩放翻页时不会错位。

## 9. `dock`：停靠布局

| 类型 / 函数 | 作用 | 出处 |
| --- | --- | --- |
| `DockTab { id, label, badge }` | 单个选项卡，`badge` 是紧凑计数徽章 | `crates/vnab-studio/src/dock.rs:12-29` |
| `DockGroup { id, tabs, active, collapsed }` | 一组选项卡（右侧停靠栏通常纵向堆 1–2 组） | `dock.rs:33-45` |
| `render_dock_group_header(...)` | 紧凑标题栏：选项卡条 + 可选尾部插槽 + 折叠箭头，高 28 px | `dock.rs:51-…` |
| `render_dock_shell(id, width, theme)` | 停靠栏外壳（含宽度与边框） | `dock.rs:186` |
| `render_dock_collapsed_rail(...)` | 折叠后的窄条（点一下展开） | `dock.rs:203` |
| `CollapseFn` | 折叠/展开回调类型 | `dock.rs:48` |

## 10. `status`：底部状态栏

`StatusChip { label, mono, accent, swatch }` 是状态栏的最小单位：`mono` 走等宽字体、`accent` 走高亮色、`swatch` 在文字前画一个 24 位 RGB 色块（像素吸管读数用）（`crates/vnab-studio/src/status.rs:9-39`）。`format_dpi` 把 `(x, y)` 格式化成 `72 ppi` 或 `72×96 ppi`，非有限值或非正数返回 `None`（`:44-50`）。`render_status_bar` 画高 22 px 的一条，项间用 1 px 竖线分隔（`:52-54`）。

## 11. 与 GUI 预览器的调用关系

`vnab-studio` 只提供「零件」，拼装全在 `vnab-gui/src/preview/` 里。共用的桥接在 `crates/vnab-gui/src/preview/studio.rs`：`StudioState`（`:18`）、`active_stats`（`:138`）、`sync_channel_texture`（`:151`）、`render_meta_panel`（`:243`，内部调 `vnab_studio::render_inspect_report`，`:253`）、`dock_resize_handle`（`:299`）、`dock_hide_button`（`:327`）、`dock_collapsed_rail`（`:350`）。

| 预览器 | 用到的 studio 组件 | 出处 |
| --- | --- | --- |
| 图片（`image.rs`） | `render_status_bar`、`paint_canvas_guides`、`specs_for_stage`、`render_ruler_corner`/`h`/`v`、`render_channels_panel`、`render_histogram`、`render_palette_grid`、`render_dock_group_header`、`render_dock_shell` | `crates/vnab-gui/src/preview/image.rs:233`、`:293`、`:478`、`:496-499`、`:986`、`:991`、`:999`、`:960`、`:1016`、`:1044` |
| 图层（`layers.rs`） | `DockTab`、`render_channels_panel`、`render_histogram`、`render_dock_group_header`、`render_dock_shell`、`render_dock_collapsed_rail` | `crates/vnab-gui/src/preview/layers.rs:2446-2447`、`:2652`、`:2665`、`:2697`、`:2702`、`:2744` |
| Live2D（`live2d.rs`） | `render_meta_panel`（→`render_inspect_report`）、`DockTab`、`render_dock_group_header`、`render_dock_shell`、`render_dock_collapsed_rail` | `crates/vnab-gui/src/preview/live2d.rs:143`、`:3236-3240`、`:3262`、`:3313`、`:3214` |
| 音频（`audio.rs`） | `render_dock_group_header`、`render_meta_panel`、`render_markers_list`、`render_dock_shell` | `crates/vnab-gui/src/preview/audio.rs:473`、`:500`、`:536`、`:542` |
| 视频（`video.rs`） | `render_markers_list`、`render_dock_group_header`、`render_meta_panel`、`render_dock_shell` | `crates/vnab-gui/src/preview/video.rs:815`、`:849`、`:877`、`:880` |
| 字体（`font.rs`） | `DockTab`、`render_dock_group_header`、`render_dock_shell` + `render_meta_panel` | `crates/vnab-gui/src/preview/font.rs:974`、`:979-981` |
| PE（`pe.rs`） | `DockTab`、`render_dock_group_header`、`render_dock_shell` + `render_meta_panel` | `crates/vnab-gui/src/preview/pe.rs:768`、`:773-775` |
| 通用查看器（`viewer/`） | `render_inspect_report`、`render_dock_collapsed_rail` | `crates/vnab-gui/src/viewer/mod.rs:2011`、`crates/vnab-gui/src/viewer/view.rs:1349` |

```mermaid
flowchart TB
  subgraph DATA["数据来源"]
    IR["vnab_core::inspect::InspectReport"]
    FR["vnab_core::browse::Frame"]
    GD["vnab_core::inspect::CanvasGuide"]
  end
  subgraph ST["vnab-studio"]
    INS["inspector::render_inspect_report<br/>inspector.rs:201"]
    MK["inspector::render_markers_list<br/>inspector.rs:50"]
    CH["channels::render_channels_panel<br/>channels.rs:199"]
    HI["channels::render_histogram<br/>channels.rs:315"]
    RU["ruler::render_h/v_ruler<br/>ruler.rs:81 / :162"]
    PG["ruler::paint_canvas_guides<br/>ruler.rs:245"]
    DK["dock::render_dock_group_header / shell<br/>dock.rs:51 / :186"]
    SB["status::render_status_bar<br/>status.rs:54"]
    TH["theme::StudioTheme<br/>theme.rs:5"]
  end
  subgraph GUI["vnab-gui/src/preview"]
    I["image.rs"]
    L["layers.rs"]
    L2["live2d.rs"]
    A["audio.rs"]
    V["video.rs"]
    F["font.rs"]
    P["pe.rs"]
  end
  IR --> INS
  IR --> MK
  FR --> CH
  FR --> HI
  GD --> PG
  I --> RU
  I --> PG
  I --> SB
  I --> CH
  I --> HI
  L --> CH
  A --> MK
  V --> MK
  GUI --> INS
  GUI --> DK
  TH --> GUI
```

## 12. 两个组件之间的边界

- `vnab-media-dll` 完全不知道 `vnab-media` 的存在：`lib.rs` 只声明 `extern "C"` 的 `vm_*`（`crates/vnab-media-dll/src/lib.rs:20-49`），从不 `use vnab_media`；`Cargo.toml` 里也没有 `[dependencies]` 段，只有 `cc` 一个 build-dependency（`crates/vnab-media-dll/Cargo.toml:15-16`）。它的 `[lib] name = "vnab_media"`、`crate-type = ["cdylib"]`（`:11-13`）正是 `lib/vnab_media.dll` 的来源，与客户端 crate `vnab-media` 同名但完全是两件事。
- `vnab-studio` 完全不知道引擎：它只吃 `vnab_core` 的两个通用类型（`InspectReport`、`CanvasGuide`）与 `Frame`（`crates/vnab-studio/src/lib.rs:1-18`）。
- 两者唯一的共同点是「都被宿主直接依赖」：`vnab-media-dll` 由 `vnab-media` 通过 `libloading` 在运行时找（`crates/vnab-media/src/dll.rs:92-113`），`vnab-studio` 由 `vnab-gui` 在编译期依赖并在 `preview/` 里拼装。
