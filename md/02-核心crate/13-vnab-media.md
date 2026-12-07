# vnab-media

`vnab-media` 是宿主的媒体后端：自己写的音频解码（WAV / OGG / AIFF / AU）、全格式二进制元数据检视、频谱与声音播放（`cpal`）、字体解析（sfnt / TTC / WOFF / WOFF2），以及通过 `lib/vnab_media.dll` 动态调用的 FFmpeg 影片与多格式音频解码。它**不依赖 GUI**，注册方式是把实现塞进 `vnab_core::media` 的唯一 `Provider` 槽位。

> 代码位置：`crates/vnab-media/src/lib.rs`、`crates/vnab-media/src/dll.rs`、`crates/vnab-media/src/audio.rs`、`crates/vnab-media/src/transcode.rs`

## 1. `lib.rs`：`Provider` 注册与 `link()`

### 1.1 唯一实现

`Decoders` 是空结构体，只实现 `vnab_core::media::Provider` 的五个方法（`crates/vnab-media/src/lib.rs:17-42`）：

| trait 方法 | 这里转到 | 出处 |
| --- | --- | --- |
| `decode_audio` | `audio::decode_any` | `lib.rs:20-22` |
| `decode_audio_inspect` | `audio::decode_any_with_inspect`，报告为空时返回 `None` | `lib.rs:24-27` |
| `probe_video` | `video::open_source` + `Decoder::open_playback(48_000, 2)`，只取 `info` | `lib.rs:30-33` |
| `video_frame` | `video::decode_first_frame` | `lib.rs:35-37` |
| `inspect_media` | `inspect::inspect_bytes` | `lib.rs:39-41` |

`probe_video` 里有个刻意的取舍：音轨解不了也算「有声音」，因为 `has_audio` 看的是容器（`lib.rs:29`）。

### 1.2 注册机制：`inventory::submit!`

```rust
vnab_core::inventory::submit! { vnab_core::media::Linked(&Decoders) }
```

（`crates/vnab-media/src/lib.rs:44`）

对端是 `vnab-core` 侧的三行：`Linked(pub &'static dyn Provider)`（`crates/vnab-core/src/media.rs:245`）、`inventory::collect!(Linked)`（`:247`）、以及 `provider()` 里的 `inventory::iter::<Linked>.into_iter().next()`（`:256-259`）。`submit!` 展开成一个带 `#[used]` 的静态项 + 平台段注册，链接器把它们拼成一张指针表；运行时不用任何初始化代码，`provider()` 遍历这张表就能拿到唯一实现。

取不到静态注册时还有一条后路：`PROVIDER: OnceLock<Box<dyn Provider>>`，由 `set_provider` 填（`vnab-core/src/media.rs:249-254`）。注释写明是「插件进程中由宿主桥接提供」（`:251`）。

### 1.3 为什么要 `link()`

```rust
/// 在仅通过 [`vnab_core::media`] 间接调用本 crate 的二进制中强制保留其注册符号。
pub fn link() {}
```

（`crates/vnab-media/src/lib.rs:46-47`）

原因很具体：`vnab_media` 的符号只通过 trait 对象被间接调用，`vnab.exe` / GUI 的代码里没有任何一处直接引用 `vnab_media::Decoders` 或它的任何 `pub fn`。而 `inventory::submit!` 生成的静态项是**该 crate 自己**的符号——如果这个 rlib 因为「没有被引用的符号」而被链接器整个丢掉，静态注册项就一起没了，`inventory::iter` 拿到空迭代器，`provider()` 直接返回「没有媒体解码器的错误」。

`link()` 的存在就是为了制造一个**从宿主到 `vnab_media` 的强引用**，让链接器必须把这个 crate 拉进来。两个调用点都在「进程启动、加载插件之前」：

| 调用点 | 上下文 | 出处 |
| --- | --- | --- |
| `vnab_media::link();` | CLI 路径：`i18n::init()` 之后、`plugin::load()` 之前 | `crates/vnab/src/main.rs:102` |
| `vnab_media::link();` | GUI 路径：同样在 `plugin::load()` 之前 | `crates/vnab-gui/src/lib.rs:268` |

顺序不能反：`plugin::load()` 之后引擎插件就会开始调 `vnab_core::media::decode_audio` 之类，那时 `provider()` 已经被 `OnceLock` 缓存过结果。

```mermaid
flowchart LR
  M["vnab.exe / vnab-gui"] -->|"link()<br/>main.rs:102 / gui/lib.rs:268"| VM["vnab_media crate"]
  VM -->|"submit! { Linked(&Decoders) }<br/>lib.rs:44"| INV["inventory 段"]
  INV --> P["vnab_core::media::provider()<br/>media.rs:256"]
  P -->|"decode_audio / probe_video /<br/>video_frame / inspect_media"| VM
  VM --> A["audio.rs 自研解码"]
  VM --> I["inspect.rs 元数据检视"]
  VM --> D["dll.rs → lib/vnab_media.dll"]
```

## 2. `dll.rs`：Media ABI 3 客户端

### 2.1 加载

`MEDIA_ABI = 3`（`crates/vnab-media/src/dll.rs:15`）。库路径由当前可执行文件推出来：`<exe 目录>/lib/vnab_media{平台后缀}`（`dll.rs:92-113`）；测试布局下还会往上一层 `lib/` 与 exe 同级找一遍（`:97-111`）。加载走 `libloading::Library::new` → 取符号 `vnab_media_api` → 调用它拿到 `*const MediaApi`（`:121-137`），全程只做一次，缓存在 `OnceLock<Result<LoadedMedia, String>>`（`:90`、`:152-157`）。

### 2.2 ABI 校验

拿到表之后先比两件事：`api.abi == MEDIA_ABI` 且 `api.size as usize == size_of::<MediaApi>()`（`dll.rs:138-148`）。`size` 由 DLL 侧在编译期写成 `size_of::<MediaApi>()`（`crates/vnab-media-dll/src/lib.rs:107`），所以「字段增删但忘了升 ABI」这类错误会在加载时立刻暴露，而不是在调第 12 个函数指针时野跳。

### 2.3 客户端侧的结构

`MediaApi` 在 `vnab-media` 这边是 `repr(C)` 的镜像定义（`dll.rs:27-79`），与 DLL 侧逐字段对齐（`vnab-media-dll/src/lib.rs:52-104`）。`LoadedMedia` 手动 `unsafe impl Send + Sync`，理由写在注释里：`MediaApi` 只持有只读静态函数指针，且库在进程生命周期内不卸载（`dll.rs:86-88`）。

### 2.4 两个 JSON 折返

DLL 不返回 Rust 结构，返回「字节 + 长度」的 JSON，客户端 `serde_json` 解析后再统一 `free_buf`：

| 通道 | DLL 产出 | 客户端解析成 | 出处 |
| --- | --- | --- | --- |
| `probe_meta` | 完整容器 / 流 / 章节 / 标签 JSON | `vnab_core::media::VideoProbe` | `dll.rs:160-179` |
| `decode_audio_mem` | f32 交错 PCM + 音频元数据 JSON | `AudioMetaJson`（container / codec / profile / sample_fmt / layout / bitrate / tags） | `dll.rs:181-197`、`:200-288` |

两个通道都有「指针非空但结果失败」的清理分支（`dll.rs:166-172`、`:219-225`、`:226-234`），`free_buf` 一律只调一次。

`decode_audio_ffmpeg` 最后把交错 PCM 拆成每声道一列 `Vec<f32>`（`dll.rs:238-247`），并把元数据拼成两个 `MetaSection`：`audio_header`（封装格式、编码器、Profile、采样率、声道、采样格式、码率、总帧数）与 `tags`（`dll.rs:253-287`）。

## 3. `audio.rs`：音频模型与重采样

### 3.1 数据模型

音频模型不在这个 crate 里定义，而是复用 `vnab_core::browse::Audio`（`crates/vnab-media/src/audio.rs:17` 的 `pub use`）：`rate: u32`，`channels: Vec<Vec<f32>>`（每声道一列，范围 -1..1），`loop_range: Option<(u64, u64)>`（`crates/vnab-core/src/browse.rs:350-357`）。`frames()` 取第一声道长度、`seconds()` 是 `frames / rate`（`:359-369`）。

### 3.2 解码分派

`decode_any_with_inspect` 按魔数分流，不猜格式（`audio.rs:88-103`）：

| 开头 | 走向 | 出处 |
| --- | --- | --- |
| `RIFF` + `WAVE` | `decode_wav_with_inspect` | `audio.rs:89-90` |
| `OggS` | `decode_ogg_with_inspect` | `audio.rs:91-92` |
| `FORM` + `AIFF`/`AIFC` | `decode_aiff_with_inspect` | `audio.rs:93-94` |
| `.snd` | `decode_au_with_inspect` | `audio.rs:95-96` |
| 其它 | 交给 `dll::decode_audio_ffmpeg`，失败时把开头几个字节打进错误里 | `audio.rs:97-102` |

自己写的那几种都带完整检视：WAV 按 RIFF 块（`audio.rs:467` 起）、OGG 按页结构 + 第一个包签名（`:1035` 起），`smpl` 块解析成 `SamplerLoop`（`:834`），Vorbis / Opus 的 comment 里的 `LOOPSTART`/`LOOPLENGTH` 换算成 `loop_range`（`:995-1034`）。OGG 唯一被放过的是结尾：最后一页截断或没有 EOS 时解到最后一个完整页为止，并在格式说明里写明（`audio.rs:4`）。

### 3.3 播放与重采样

播放走 `cpal`：`Player::new` 打开默认输出设备、读默认输出配置，然后按输出设备的 `SampleFormat` 建流——只支持 `F32` 与 `I16`，其它报错（`audio.rs:1437-1468`）。**重采样不是「预先把整份重采样一遍」，而是在输出回调里做线性插值**：

```rust
let step = f64::from(src.rate) / out_rate;   // audio.rs:1450
```

`fill` 每帧把 `p`（源采样位置，`f64`）按 `step` 往前推，取 `i = p as usize` 与 `j = i+1`（或循环边界），用 `k = (p - i)` 做线性插值（`audio.rs:1525-1587`）。所以 44.1 kHz 的源在 48 kHz 设备上就是 `step ≈ 0.919`，4 帧输出对应 3.67 帧输入。

| 细节 | 行为 | 出处 |
| --- | --- | --- |
| 声道映射 | 单声道源复制到所有输出声道；多声道按序对应；超出源声道数填静音 | `audio.rs:1506-1521` |
| 循环 | 优先在 `Audio::loop_range` 的 `[a, b)` 内回绕，否则回到 0；不循环则停下并置 `ended` | `audio.rs:1546-1583` |
| 跳转 | 写入 `seek_req`（`f64` 位模式，NaN 表示无请求），回调里消费，避免被旧位置覆盖 | `audio.rs:1416-1417`、`:1526-1529` |
| 位置读出 | 有未生效的跳转请求时读请求值 | `audio.rs:1490-1494` |

### 3.4 可视化

| 函数 | 产出 | 出处 |
| --- | --- | --- |
| `waveform_peaks(a, width)` | 每声道每列的 `(min, max)` 包络 | `audio.rs:23-50` |
| `levels(a, at)` | `at` 附近 50 ms 窗口的 `(RMS, peak)`，单位 dBFS，静音钳到 -120 | `audio.rs:62-78` |
| `spectrogram(audio, width, scale)` | RGBA8 频谱图，`rustfft` 计划缓存 + `INFERNO` 调色板 | `audio.rs:1320-1393`、`:1293`、`:1300-1318` |

## 4. `transcode.rs`：转码矩阵

### 4.1 Rust 侧声明的能力

| 枚举 | 取值 | 说明 | 出处 |
| --- | --- | --- | --- |
| `AudioFormat` | `Wav` / `Flac` / `Mp3` / `M4a` / `Ogg` | 32 位浮点 WAV（保留 `smpl` 循环）、24 位 FLAC、MF 的 MP3、AAC-LC 的 M4A、Opus 的 OGG | `crates/vnab-media/src/transcode.rs:22-33`、`:61-71` |
| `VideoFormat` | `Mp4` / `Mkv` | 都是 H.264 + AAC | `transcode.rs:88-93`、`:115-119` |
| `VideoAudioChoice` | `Container(Option<usize>)` / `External { audio, looping }` / `Silent` | 内置音轨（`None` 自动选）/ 外挂已解码音频 / 显式无声 | `transcode.rs:133-140` |

`ffmpeg_tag()` 就是传给 DLL 的容器名字符串（`transcode.rs:51-59`、`:108-113`），DLL 侧再用 `audio_muxer_name` 把它映射成 muxer（`crates/vnab-media-dll/src/shim.c:1019`）。

### 4.2 源 → 目标矩阵（用 FFmpeg 配置清单佐证）

`third_party/ffmpeg/build.sh` 里只开了这些组件，其余全部 `--disable-everything`（`third_party/ffmpeg/build.sh:29`）。因此「能解码什么」和「能编什么」都是这张清单的子集。

| 源 | demuxer | decoder | 目标 | muxer | encoder |
| --- | --- | --- | --- | --- | --- |
| MPEG-1/2 Program Stream、MPEG 视频 | `mpegps` `mpegvideo` | `mpeg1video` `mpeg2video` | MP4 / MKV | `mp4` `ipod` / `matroska` | `h264_mf` `mpeg4`(+`aac` `aac_mf`) |
| AVI | `avi` | `mpeg4` `msmpeg4v1/v2/v3` `wmv1/2/3` `vc1` | MP4 / MKV | 同上 | 同上 |
| ASF / WMV | `asf` | `wmv1/2/3` `vc1` + `wmav1/v2` `mp3` | MP4 / MKV | 同上 | 同上 |
| Matroska | `matroska` | `h264` `hevc` `vp8` `vp9` `theora` `av1` | MP4 / MKV | 同上 | 同上 |
| MP4 / MOV | `mov` | 同上 + `aac` | MP4 / MKV | 同上 | 同上 |
| FLV | `flv` | `h264`（`DEC` 清单里没有 VP6，VP6 编码的 FLV 开不了） | MP4 / MKV | 同上 | 同上 |
| OGG（视频） | `ogg` | `theora`（可解，但 `ENC` 清单里没有 Theora，所以只能转成 H.264 / MPEG-4） | MP4 / MKV | 同上 | 同上 |
| 音频：WAV / MP3 / FLAC / AAC / AC3 | `wav` `mp3` `flac` `aac` `ac3` | `pcm_*` `mp3` `flac` `aac` `ac3` `eac3` `adpcm_*` | WAV / FLAC / MP3 / M4A / OGG | `wav` `flac` `mp3` `ipod` `ogg` | `pcm_s16le` `pcm_f32le` `flac` `mp3_mf` `aac` `aac_mf` `opus` `vorbis` |

清单原文：demuxer `build.sh:18`、muxer `:19`、decoder `:20-21`、encoder `:22`、parser `:23`、bsf `:24`。`--enable-swscale --enable-swresample --enable-d3d11va --enable-mediafoundation`（`:31`）解释了为什么编码器里有一半是 `_mf` 后缀（Windows MediaFoundation 硬件路径），以及为什么像素格式与采样率转换在这一层做。

> 上表「源」一列是根据已启用的 demuxer / decoder 组合出的**可能**组合，具体某个文件能不能开，取决于它内部的编码是否落在 `DEC` 清单里（`build.sh:20-21`）——清单里没有的编码（例如 VP6、RealVideo）开不了。

### 4.3 两条编码路径

| 函数 | 特殊处理 | 出处 |
| --- | --- | --- |
| `encode_audio_to_path` | `Wav` 不走 DLL，直接本地 `audio::encode_wav_f32`（保留 `smpl`）；其余走 `api.encode_audio` | `transcode.rs:288-294`、`:306-321` |
| `transcode_video_to_path` | 先探是不是裸 MPEG ES，是就扫帧率当 `fps_hint`；`MovieSource::WithAudio` 在调用方没指定音轨时自动混入配乐 | `transcode.rs:349-371` |

音轨选择被编码成两个魔数传进 DLL：`-1` = 自动选最佳、`-2` = 不要音轨（`transcode.rs:373-384`，与 `shim.c` 的 `audio_stream` 参数约定一致）。

落盘一律 `vnab_core::fsx::write_atomic_with`：失败或取消时临时文件自动清掉，并遵守游戏目录只读守卫（`transcode.rs:5`、`:301`、`:389`）。进度与取消都靠 `progress_cb`：`task.is_cancelled()` 返回 1 让 C 侧立即中止（`transcode.rs:240-264`）。

## 5. `inspect.rs`：元数据检视字段表

`inspect_bytes(name, bytes)` 按魔数分派（`crates/vnab-media/src/inspect.rs:50-91`），每个格式产一个 `InspectReport`（警告列表 + 若干 `MetaSection`）。各格式产的节如下：

| 格式 | 魔数 / 判定 | 产出的节（`MetaSection` id） | 出处 |
| --- | --- | --- | --- |
| PNG / APNG | `\x89PNG\r\n\x1A\n` | `image_header`(IHDR)、`chunks`、`tags`、`xmp`、`animation` | `inspect.rs:51-52`、`:100-104` |
| JPEG | `FF D8 FF` | `image_header`、`tags`(JFIF/EXIF/ICC/COM)、`xmp`、`chunks`(标记段) | `inspect.rs:53-54`、`:469-472` |
| GIF | `GIF87a` / `GIF89a` | `image_header`、`animation` | `inspect.rs:55-56`、`:720-721` |
| WebP | `RIFF`+`WEBP` | `image_header`、`chunks`、`tags`、`xmp` | `inspect.rs:57-58`、`:849-852` |
| WAV | `RIFF`+`WAVE` | 转 `audio::inspect_wav` | `inspect.rs:59-60`、`audio.rs:467` |
| OGG（非视频） | `OggS` 且非 Ogg 视频 | 转 `audio::inspect_ogg` | `inspect.rs:61-62`、`audio.rs:1035` |
| BMP | `BM` 且 ≥ 26 字节 | `image_header` | `inspect.rs:63-64`、`:945` |
| PSD | `8BPS` | `image_header`、`chunks`(图像资源)、`layers_meta`、`xmp` | `inspect.rs:65-66`、`:1124-1127` |
| ICO / CUR | `vnab_core::pe_icon::detect_icon` | `image_header` | `inspect.rs:67-68`、`:1087` |
| TIFF / BigTIFF | `II*\0` / `MM\0*` / `II+\0` / `MM\0+` | `image_header` | `inspect.rs:69-70`、`:1375` |
| DDS | `DDS ` 且 ≥ 128 字节 | `image_header` | `inspect.rs:71-72`、`:1401` |
| QOI | `qoif` | `image_header` | `inspect.rs:73-74`、`:1434` |
| OpenEXR | `76 2F 31 01` | `image_header` | `inspect.rs:75-76`、`:1451` |
| Radiance HDR | `#?RADIANCE` / `#?RGBE` | `image_header` | `inspect.rs:77-78`、`:1466` |
| farbfeld | `farbfeld` | `image_header` | `inspect.rs:79-80`、`:1489` |
| KTX1 / KTX2 | `\xABKTX 11\xBB` / `\xABKTX 20\xBB` | `image_header` | `inspect.rs:81-82`、`:1504` |
| PNM | `P1`–`P7` + 空白 | `image_header` | `inspect.rs:83-84`、`:1540` |
| TGA | 尾部 `TRUEVISION-XFILE.` 或 `.tga` 扩展名且 ≥ 18 字节 | `image_header` | `inspect.rs:85-87`、`:1032` |

几个横向能力：

- EXIF 是逐 tag 解析进 `tags`，并顺手补 `rep.dpi`（`inspect.rs:636-714`）。
- PNG 的 `iTXt`/`tEXt`/`zTXt` 都进 `push_png_text_chunk`，压缩文本用带上限的 zlib 解（`inspect.rs:405-438`、`:41-49`）。
- ICC profile 会解成十六进制块（`inspect.rs:439-463`）。
- **字体不在这个分派表里**：字体走 `font::inspect_face`（见第 8 节）。

## 6. `xmp.rs`

零依赖的 RDF/XML 解析器，目标是把 XMP 包拆成可读字段，而不是把原始 XML 丢给界面（`crates/vnab-media/src/xmp.rs:1-5`）。

| 环节 | 行为 | 出处 |
| --- | --- | --- |
| 认出 XMP | 去掉空白与 BOM 后以 `<?xpacket` / `<x:xmpmeta` / `<rdf:RDF` 开头 | `xmp.rs:13-16` |
| 解析 | 自写 `parse_xml`，深度上限 64、节点上限 4096 | `xmp.rs:543`、`:8-9` |
| 结构化 | `Description` → 标量；`Container` → 数组；`Struct` → 结构体；容器里再套容器会递归 | `xmp.rs:67-101`、`:102-253`、`:254-274` |
| 字段名 | 常见 35 个 qname 映射成中文/英文标签（`xmp:CreatorTool`、`photoshop:ColorMode`、`xmpMM:DocumentID`、`tiff:XResolution` …） | `xmp.rs:362-400` |
| 值格式化 | `photoshop:ColorMode` 之类的枚举翻成名字、ISO 时间格式化 | `xmp.rs:402-460` |
| 副作用 | 报告里还没有 DPI 时，用 `tiff:XResolution/YResolution` + `ResolutionUnit` 补上（`3` 是厘米，要乘 2.54） | `xmp.rs:32-42`、`:486-494` |
| 返回值 | 是否至少解析出一条有效字段（决定要不要把空节塞进报告） | `xmp.rs:25`、`:43` |

调用方是 PNG / JPEG / WebP / PSD 四条检视分支（`inspect.rs:103`、`:471`、`:852`、`:1127`）。

## 7. `psd.rs`

轻量 PSD / PSB 合成图解码器，只解尾部的 Image Data 段，用来做独立文件预览（`crates/vnab-media/src/psd.rs:1-4`）。

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 版本 | `1` = PSD，`2` = PSB，其它报错 | `psd.rs:49-51` |
| 尺寸上限 | PSD 30000、PSB 300000，像素总数上限 128 M | `psd.rs:9-11`、`:59-66` |
| 通道数 | 1–56 | `psd.rs:64` |
| 位深 | 只支持 8 / 16 | `psd.rs:65` |
| 色彩模式 | 8 位与 16 位的灰度、RGB/RGBA、CMYK | `psd.rs:3` |
| 压缩 | Raw 与 PackBits RLE | `psd.rs:3`、`:23-44` |
| 段长度 | Layer & Mask Info 在 PSD 是 4 字节、在 PSB 是 8 字节 | `psd.rs:75-80` |

`decode_packbits` 处理三种头字节：`n >= 0` 是字面段（`n+1` 字节）、`n != -128` 是重复段（`-n+1` 次）、`-128` 是空操作（`psd.rs:29-40`）。

## 8. `font/*`

### 8.1 分工

| 文件 | 负责 | 关键点 | 出处 |
| --- | --- | --- | --- |
| `mod.rs` | 容器识别、表解析、`Face` 上的查询、检视报告 | 用 `ttf_parser` 0.25，但对可选表更严：目录里有的表它读不了就报错 | `crates/vnab-media/src/font/mod.rs:1-8`、`:284-322` |
| `sfnt.rs` | 表目录、TTC 集合头、把若干表写成一个 sfnt | 越界一律报错，不截断不补零 | `font/sfnt.rs:1-2`、`:162`、`:208`、`:228` |
| `woff.rs` | WOFF 1.0（每表单独 zlib）解成 sfnt | 长度、校验和严格核对 | `font/woff.rs:1`、`:29-…` |
| `woff2.rs` | WOFF 2.0（整体 Brotli，glyf/loca/hmtx 可能变换过）重建 sfnt / TTC | 规范 5.1 的 63 个已知表标签 | `font/woff2.rs:1-3`、`:12`、`:86` |
| `blocks.rs` | Unicode 区块表（Unicode 15.1） | 表外的码位算「其他区块」 | `font/blocks.rs:1-5` |
| `tests.rs` | 覆盖缺字、区块、各处边界 | — | `font/tests.rs:463-470` |

### 8.2 容器识别

`sniff` 完全按内容头认，不看扩展名（`font/mod.rs:40-59`）：`00 01 00 00` / `true` / `OTTO` 是 sfnt（还要核对表目录放得下）、`ttcf` 是集合（major 1|2、minor 0、个数 > 0）、`wOFF` 要 ≥ 44 字节且头里的长度等于文件长度、`wOF2` 要 ≥ 48 字节且同理。解压侧有三条硬上限防解压炸弹：单表 128 MiB、总计 256 MiB、预分配 1 MiB 封顶（`font/mod.rs:22-27`）。

### 8.3 cmap 与字形

`cmap` 逐子表读，格式 0/2/4/6/8/10/12/13/14 都认，但**格式 8 直接报错**（`ttf_parser` 不读它）（`font/mod.rs:765-789`）。格式 12/13 另外按原始字节重读一遍分组表，逐组校验 `start <= end <= 0x10FFFF`，并检查「映射到的字形号 < 字形总数」，越界报错时会把具体码位和字形号打出来（`font/mod.rs:789-829`）。最后把所有 Unicode 子表的区间合并、展平成 `chars`（`font/mod.rs:900-916`）。

`Face::has` 是 `chars` 上的二分查找（`font/mod.rs:919-924`）。

### 8.4 缺字检测

```rust
pub fn missing(&self, text: &str) -> Vec<char>
```

（`font/mod.rs:926-936`）：遍历 `text`，跳过控制字符（换行、制表之类），不在 `chars` 里且尚未出现过的字符依次收集。去重、按出现次序。测试断言 `face.missing("吾辈是猫，\n吾辈") == vec!['辈','是','，']`、`face.missing("A吾猫あ").is_empty()`（`font/tests.rs:463-470`）。

界面侧就是拿它给示例文本与自定义文本做缺字标记：`crates/vnab-gui/src/preview/font.rs:773-774`。

### 8.5 Unicode 区块

`BLOCKS: &[(u32, u32, &str, &str)]` 是 `(起, 止, 中文名, 英文名)` 四元组，覆盖基本多文种平面全部，加上补充平面里和字体覆盖相关的部分（`font/blocks.rs:1-5`）。`coverage` 按区块统计字形覆盖，表外的码位归「其他区块」（`font/mod.rs:19`）。

### 8.6 DirectWrite 的内存加载在哪一侧

**不在 `vnab-media` 这一侧。** `vnab-media` 只做两件事：把 WOFF/WOFF2 解成 sfnt（`font/mod.rs:85-92` 的 `sfnt_bytes`），以及为显示生成一个「只带自己家族名、去掉 DSIG」的独立字体（`Face::display_font`，`font/mod.rs:960-969`，底层是 `sfnt::write`，`font/sfnt.rs:228`）。

真正把字节塞给 DirectWrite 的是 GPUI 的 Windows 文本系统：`DirectWriteComponent` 持有 `IDWriteInMemoryFontFileLoader` 与 `IDWriteFontSetBuilder1`（`third_party/gpui/src/platform/windows/direct_write.rs:36-40`），窗口平台初始化时建 `DirectWriteTextSystem`（`:104`）。宿主侧的桥接在 `vnab-gui`：`register(...)` 把准备好的字体交给 `cx`（`crates/vnab-gui/src/preview/font.rs:258`），`set_face` 时再 `register`（`:346`）。

```mermaid
flowchart LR
  B["字体字节"] --> S["font::sniff<br/>font/mod.rs:42"]
  S -->|sfnt / ttcf| RD["font::read<br/>font/mod.rs:253"]
  S -->|wOFF| W1["woff::decode<br/>woff.rs:29"]
  S -->|wOF2| W2["woff2::decode<br/>woff2.rs:86"]
  W1 --> RD
  W2 --> RD
  RD --> F["FontFile { faces, collection, hash }"]
  F --> C["cmap → chars<br/>font/mod.rs:765"]
  C --> H["Face::has / missing<br/>font/mod.rs:922 / :928"]
  C --> CV["coverage + BLOCKS<br/>blocks.rs:5"]
  F --> DF["Face::display_font<br/>font/mod.rs:963"]
  DF --> REG["vnab-gui register<br/>preview/font.rs:258"]
  REG --> DW["GPUI DirectWrite<br/>IDWriteInMemoryFontFileLoader<br/>direct_write.rs:39"]
```

## 9. `video/{mod,es}.rs`：流式解码与裸 ES

### 9.1 流式解码

`Stream` trait 只是 `Read + Seek + Send` 的别名（`crates/vnab-media/src/video/mod.rs:26-27`），任何满足的字节源（包内成员、`range` 读取器）都能直接喂给解码器；`Range` 自己实现了 `Read`/`Seek`（`mod.rs:817-849`）。`Decoder` 把回调与数据源绑在一起：`src: Box<Source>` 保证地址稳定（`mod.rs:111-120`），`read_cb` 遇 `Interrupted` 重试、其它 IO 错误记进 `Source.error` 并返回 -1（`mod.rs:37-53`），`seek_cb` 自己实现 `AVSEEK_SIZE`（`0x10000`，`mod.rs:29`、`:60-64`）。

两种用法在文件头就分清了（`mod.rs:3-8`）：

| 模式 | 入口 | 坏包 | 音轨解不了 | 出处 |
| --- | --- | --- | --- | --- |
| 严格 | `Decoder::open` / `open_any` | 错误 | 错误 | `mod.rs:127-130` |
| 播放 | `Decoder::open_playback` | 跳过并计数（`bad()`） | 只放画面，留 `audio_error()` | `mod.rs:3-5` |

播放器的结构：一个后台线程 `decode_loop` 解码（`mod.rs:623`），画面帧进小队列、声音进环形缓冲；音频输出 `open_output` 按 `cpal` 输出设备建流（`mod.rs:753`），`pull` 按「播放到哪」推进媒体时钟（`mod.rs:777`）；没有声音或没有输出设备时按墙上时钟走（`mod.rs:7-8`）。首帧提取是独立入口 `decode_first_frame(source, max_px)`（`mod.rs:850`），`Provider::video_frame` 就转到这里。

### 9.2 裸 MPEG ES

`.m1v` / `.m2v` 这类文件开头就是序列头 `00 00 01 B3`，容器里没有时间戳也没有总时长。`es.rs` 的处理是**先扫一遍建索引**（`crates/vnab-media/src/video/es.rs:1-10`）：

| 步骤 | 做法 | 出处 |
| --- | --- | --- |
| 认 | 头 4 字节 = `00 00 01 B3` | `transcode.rs:352`、`es.rs:1` |
| 数帧 | 数图像起始码 `00 00 01 00` 得帧数 | `es.rs:4-5` |
| 帧率 | 取序列头里写的；MPEG-2 还要乘 `frame_rate_extension_n + 1`、除 `frame_rate_extension_d + 1` | `es.rs:5-8` |
| 时长 | 帧数 ÷ 帧率（不用 FFmpeg 按码率估的值） | `es.rs:5` |
| 跳转点 | 记每个序列头 / GOP 头的字节位置与它前面有几帧，跳转时按字节跳到目标时间之前最近的那个位置 | `es.rs:5-6`、`:28-33` |
| 场图 | `picture_structure` 为场（1、2）时两张场图合成一帧 | `es.rs:9` |
| 下拉 | 有 `repeat_first_field` 就报错（按帧号算不出时间） | `es.rs:9-10` |
| 缓存 | 索引可序列化（`VNABES01`），磁盘作用域 `media/es_index` + 64 条内存缓存 | `es.rs:20-25`、`:196-235` |

`EsIndex` 的字段就是这些成果：`fps`、`frames`、`points: Vec<(u64, u64)>`（字节位置, 之前的帧数）、`aspect_code`、`bitrate_raw`、`vbv_buffer`、`profile_level`、`chroma_format`、`progressive`、`first_gop_timecode`、`user_data_blocks`（`es.rs:27-50`）。

`Decoder` 里对应的是 `index: Option<(Arc<EsIndex>, u64)>`——索引加上「下一帧是第几帧」，时间按帧号算，不用 FFmpeg 估的值（`mod.rs:118-119`）。转码时也复用它：`EsIndex::applies(&head)` 认出裸 ES 后 `scan_seekable_cached` 拿 `fps` 当 `fps_hint` 传给 DLL（`transcode.rs:349-363`）。

## 10. 依赖与边界

| 能力 | 在本 crate 内 | 交给 DLL |
| --- | --- | --- |
| WAV / OGG / AIFF / AU | 自研 | — |
| MP3 / AAC / WMA / AC3 / FLAC / 压缩 WAV | — | `decode_audio_mem` |
| 影片探测、首帧、逐帧 | — | `open` / `info` / `probe_meta` / `next` / `video_rgba` / `audio` |
| 转码与封装 | — | `encode_audio` / `transcode_video` |
| PNG / JPEG / GIF / WebP / PSD / TIFF / DDS / QOI / EXR / HDR / farbfeld / KTX / PNM / TGA / BMP / ICO | 自研 | — |
| XMP | 自研 | — |
| 字体 | 自研（`ttf_parser` + `flate2` + `brotli-decompressor`） | — |
| 声音输出 | `cpal` | — |
