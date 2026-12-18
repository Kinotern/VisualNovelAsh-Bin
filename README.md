# VisualNovelAsh-Bin（vnab）

面向视觉小说（Visual Novel）的资源浏览器、立绘查看器、无损解包回封与本地化工具套件。

`vnab` 以 **无损解析 → 可编辑文本导出 → 逐字节一致回编 → 可视化浏览与鉴赏** 为核心设计目标，采用独立 GUI 与 CLI 入口 + 按需动态加载的桌面界面与媒体运行库 + C ABI 引擎插件体系，在保持原游戏目录严格只读的前提下，完成跨引擎的资源检视、脚本与文本提取回注、修图回封、静态脱壳与跨引擎移植导出。

---

## 支持引擎

全部引擎均以独立 DLL 插件（`plugin/vnab_<id>.dll`）形式交付，完整格式清单可通过 `vnab-cli support` 生成。

| 引擎 | 插件 | 典型封包 / 图像 / 脚本格式 |
| --- | --- | --- |
| **BGI / Ethornell** | `vnab_bgi.dll` | `.arc`（ARC1/ARC2/Hunex）、DSC/BSE/SDC；CBG v1/v2、`CompressedBG_MT`、`BF_Movie`；BW 音频；v1 编译脚本、`._bp`、`.gdb`、`._bsi` |
| **BISHOP** | `vnab_bishop.dll` | `.bsa` / `.mod`（BSArc v1–v3，含 `.link` 别名）；`.bsg`（`BSS-Graphics` / `BSS-Composition`）；`bsxx.dat`（BSXScript 3.3）、`cg.dat`、`scene.dat`、`save/no*` |
| **CatSystem2** | `vnab_cs.dll` | `.int`（KIF）、独立 EVB 配置；`.hg3` / `.hg2` / `.anm` / `.psz`；`.cst`（CatScene）、`.kcs`、`.fes`、`.qdb`、`.kx2`、`.dat`、`.lpb` 口型数据、CHTABLE3 结构阅读 |
| **Artemis** | `vnab_artemis.dll` | `pf6/pf8` PFS 与数字后缀分卷浏览、PNG/JPEG、OGG、OGV 流式播放、AST/Lua/IET/TBL 原文、ASB 命令阅读、IPT 差分与切片合成、PSB E-mote 动作图库（含 BC7） |
| **BKEngine / Season of 12 Colors** | `vnab_bke.dll` | `.bkarc` v2.1 哈希封包；静态名称恢复、PNG/JPEG/BMP、MP3/Ogg/WAVE、字体、UTF-16/UTF-8 文本；按语言分开的 CG 鉴赏与素材图库；`.bkbin` 正文、对白、宏与类型参数阅读；完整表情差分、脚本定义组合与素材分类 |
| **Ren’Py / FreshWomen Season 2、DDLC** | `vnab_renpy.dll` | RPA 2/3、RPY 原文、RPYC 静态 AST 阅读（含 Python 2）、静态 Composite 表情合成、CHR 魔数与 Base64 预览、PNG/JPEG/WebP/AVIF、Opus/Vorbis、WebM 流式播放；剧情引用与全部图像素材图库 |
| **EAGLS** | `vnab_eagls.dll` | `.idx` / `.pak`；`.gr` / `.bmp`；`.dat` 脚本与存档状态块；脚本联动配乐视频 |
| **KiriKiri 2 / Z** | `vnab_krkr.dll` | `.xp3`（含 Hxv4、编译型 Cxdec FS / PureStation、NEKOPARA 过滤器与 hnfn/eliF/neko 名字还原）；`.tlg`（含 TLGmux 分块立绘与 TLGqoi 单图）/ `.pimg` / `.pbd` / `.dref` / `.ktx` / `.l2d`；`.ks` / `.tjs` / `.scn` / `.psb` / `.stand` / `.sinfo` |
| **Atelier Kaguya params** | `vnab_params.dll` | `.arc`（LINK）；`.ap` / `.ap0` / `.ap2` / `.ap3` / `.anm` / `.plt`；`.scr`（Ver5–5.3）、`message.dat`、`params.dat` |
| **YU-RIS** | `vnab_yuris.dll` | `.ypf`；`.ycg`；`.ybn`（支持源码路径层级还原与 `YS_BIN/#148` 密钥派生）；`.ymv` |
| **GX4 / NeXAS** | `vnab_gx4.dll` | `.pac`（含 QuickLZ 与 Update 覆盖）；UnityFS 贴图、FSB5 Vorbis 语音、VideoClip；SPM 图集 |
| **NekoConne / Unity** | `vnab_nekocon.dll` | 原名资源清单与按需 XOR；UnityFS v8 主包/AssetBundle 对象浏览；DX10 BC7 DDS、Texture2D、SpriteAtlas 裁切、TextAsset 预览 |
| **NVLUnity / Tiny Snow、Epiphyllum in Love、Dream Ending** | vnab_nvlunity.dll | .nvldata 头修复与异或；UnityFS v6 双层浏览；Texture2D/Sprite、TextAsset、FSB5 AudioClip 与外层 MP4；Sprite 立绘/CG/其他图库 |
| **DDLC Plus / Unity** | `vnab_ddlcplus.dll` | Windows `.cy` XOR、UnityFS、跨文件 SpriteAtlas、Blocks 脚本声明、角色组合与剧情 CG、原始素材与 PNG 提取 |
| **Cat’sKiss / Unity** | `vnab_catskiss.dll` | UnityFS LZMA/LZ4、assets/level、Texture2D/Sprite、AudioClip、TextAsset 与原始图库 |
| **Amuse Craft / Softpal** | `vnab_softpal.dll` | `PAC ` 封包；GE-PGD 图片与 PGD3 差分；MIX/ANI/文本及索引 DAT 查看编辑和 PAC 回封；OGG、BMP、TGA、MPG、CSV |

KAGEX E-mote 支持按 `.mstand` 的单套服装加载跨文件模型，并以 `.face/.pose/.motion` 数值预设切换表情和姿势。CG 鉴赏脚本提供角色素材与单选动作；缺少依赖或尚未核实完整布局时保留诊断，不将互斥差分全部叠加。

支持 KAGEX 编号追加鉴赏表与立绘定义，补丁替换模型按有效存储读取。PureStation 支持按鉴赏脚本合成背景、人物及相机布局，单独切换演员动作；查看[完整 CG 场景记录](开发文档/2026_12_15_PureStation_完整CG场景与补丁覆盖.md)与[补丁资源检查记录](开发文档/2026_12_15_PureStation_补丁资源覆盖与图库复查.md)。

具备明确本地绘图入口的未关联模型可显示“部件预览”，原始结构仍可阅读；纯时间线控制文件不当作图片合成。

Ren’Py 游戏选择含 `game` 和 `renpy` 的游戏目录；附加游戏单独打开其目录。RPY 保留原文，RPYC 提供静态阅读；复杂 Python / ATL 显示结构，不执行游戏逻辑。图库保留未确定用途的素材，AVIF 使用 Rust 软件解码。DDLC 的“CG → 剧情组合”按脚本组合背景、底图和表情，“其他 → CG 原始素材”保留原始切片；场景背景位于“其他 → 背景”，也可从背景列表选择。CG 组合展示原始画幅，不播放镜头动画。

DDLC Plus 由独立的 `ddlcplus` 插件识别，Cat’sKiss 由 `catskiss` 插件识别，NVLUnity 插件仅负责 Tiny Snow 等 NVL 游戏。公共浏览实现位于 `crates/vnab-unity-browser`，专用解密和组合规则分别位于各自的 `engines` 目录。详见[适配器分离记录](开发文档/2026_12_16_Unity适配器分离.md)。

DDLC Plus 使用 Unity 2019.4 资源链路，支持 Windows `.cy`（XOR 0x28）浏览、跨文件 SpriteAtlas、纹理/Sprite 图库、PNG 提取与音频/文本载荷；与原版 Ren’Py DDLC 分开适配。详见[开发日志](开发文档/2026_12_16_DDLC_Plus_Unity资源适配.md)。

Cat’sKiss 貓研社可直接打开游戏根目录：支持 UnityFS LZMA/LZ4 资源束、普通 assets 与 levelN、纹理和 Sprite 图库及 PNG 提取、AudioClip PCM16/Vorbis 和 TextAsset。详见[适配与验证记录](开发文档/2026_12_16_CatsKiss_Unity资源适配.md)。

上述 NVLUnity 游戏用“打开文件夹”选择游戏根目录；.nvldata 按 UnityFS 节点、类型和对象展开，Dream Ending 的 patch.nvldata 也进入图库。大纹理流按需读取；实际音频编码能否播放取决于媒体解码器。普通 .assets、.resS、.resource 与 StreamingAssets 视频也可浏览。详情见 [适配报告](开发文档/2026_12_12_Tiny_Snow_NVLUnity_适配开发报告.md)。

Season of 12 Colors 用“打开文件夹”选择游戏目录，展开 `.bkarc` 浏览资源。当前样本四个封包的 963 个唯一名称全部恢复；其他样本的未匹配项仍按哈希和内容类型显示。图库在引擎设置中选择简体、繁体或英文资源，支持 CG 鉴赏、30 个完整立绘表情和 14 个章节组合。BKC 可阅读对白、宏和类型参数，暂不执行或回编脚本，详情见 [开发报告](开发文档/2026_12_13_BKEngine_bkc正文与立绘分类补全.md)。

NekoConne 用“打开文件夹”选择游戏根目录；左侧显示原名 `普通资源`、`AssetBundles` 和 `data.unity3d`。Unity 主包按“序列化节点 → 类型 → PathID 对象”浏览，点击 DDS、Texture2D、Sprite 或 TextAsset 预览。当前适配的 Unity 版本及未覆盖的对象类型见 [开发日志](开发文档/2026_12_07_NekoConne_Unity查看器开发日志.md)。

---

## 核心特性

- **Miller 分栏资源浏览器（GPUI）**：仿 macOS Finder 多栏浏览，支持路径地址栏跳转与目录补全、双正则全局搜索（内容正则 + 对象路径正则）、中英双语实时切换与浅色/深色主题。
- **引擎原生虚拟路径（VFS）**：按各引擎运行时的真实挂载与覆盖顺序合并单作资源，自动追踪 `update` / `update · 同原版` 覆盖链、标注未引用项与 Hxv4 哈希名，并结合静态反汇编挂载 `.exe` 硬编码引用文件。
- **图片目录缩略图网格**：含图片的分栏可一键在「列表 ↔ 缩略图网格」间切换，后台 LIFO 工作池并发解码全引擎图像格式并配以有界 LRU 纹理缓存，零阻塞浏览。
- **代码级文本阅读、差异比对与多行编辑**：
  - 支持三层语法分类着色（`vnab` 工具注释 `#!`/`//!`/`;!`、游戏原生注释 `#`/`//`/`;`、脚本头指令 `#encoding` 等）与内联控制符高亮（`%...;`、`#hex;`、`{\xHH}`、`[tag]`）。
  - 工具注释行在编辑模式中自动只读保护，且不计入差异块、变更行统计与全局搜索。
  - 内置 `update` 红绿差异视图（支持按块折叠）、严格 RFC 8259 JSON 格式化与缩进辅助线、类 VS Code 虚拟化多行编辑器（`CodeEditor`，完整支持 Windows 中日文 IME）。
- **分层图与类 Adobe 检视工作区**：仿 Photoshop 样式的图层面板（眼睛显隐、Alt 独显、逐层像素检视、搜索筛选与所见即所得导出），搭配 Studio 右侧停靠检视面板（RGBA 通道、像素标尺、参考线与全格式元数据检视）。
- **Live2D Cubism 无损编辑与实时骨架分析**：支持 `moc3`（v1–v4，大小端）与全部 Cubism JSON 导出为可编辑 TOML 并逐字节一致回编；GUI 提供骨骼、弯曲笼、网格线框、命中区叠加、参数滑块、双向信息流与表情/动作驱动。
- **独立立绘查看器**：按游戏数据自动划分为 **立绘 / CG / 其他** 三个独立页签，支持多维筛选芯片、分层差分合成、动画原速回放与批量导出。
- **全格式字体检视与音视频转码**：零安装 DirectWrite 内存加载 OpenType / TrueType / TTC / WOFF / WOFF2（含缺字红框与 Unicode 区块覆盖）；内置纯 LGPL FFmpeg 运行库（`lib/vnab_media.dll`）提供流式播放与 WAV / FLAC / MP3 / M4A / OGG / MP4 / MKV 转码导出。
- **静态 PE 检测与无执行脱壳**：纯静态分析 PE 头、节表熵值、导入导出表与保护特征，支持 **MPRESS、SdWrap（SoftDenchi）、Enigma Virtual Box、Enigma Protector（x86/x64）与 SteamStub 3.1** 的静态脱壳，绝不运行目标程序且绝不覆盖原文件。
- **无损 `workplace/` 工作流与 `vnab-port` v2**：严格隔离原稿（`txt`）与工作稿（`wk`），提供标准化修图流水线与引擎中立的移植数据包导出。

---

## 架构与分发目录

`vnab` 将命令行入口、桌面图形界面、音视频解码栈与引擎插件解耦：双击无控制台窗口的 `vnab.exe` 按需加载 `lib/vnab_gui.dll`；命令行任务使用 `vnab-cli.exe`，保留终端输出与交互菜单；所有引擎插件统一通过 C ABI 与宿主通信。

```mermaid
flowchart LR
    EXE["vnab.exe\n无控制台 GUI 启动器"]
    CLI["vnab-cli.exe\n命令行与交互菜单"]
    GUI["lib/vnab_gui.dll\nGPUI 桌面浏览器与立绘查看器 (GUI ABI 1)"]
    MEDIA["lib/vnab_media.dll\n纯 LGPL FFmpeg 解码与转码 (Media ABI 4)"]
    PLUGINS["plugin/vnab_*.dll\n9 个独立引擎插件 (Plugin C ABI 13)"]
    CACHE["cache/\nhost/ 与 engine/ 本地可移植缓存池"]

    EXE -->|"双击 / vnab gui 按需加载"| GUI
    CLI -->|"菜单启动"| EXE
    CLI -->|"音视频解码 / 转码"| MEDIA
    GUI -->|"流式媒体与转码"| MEDIA
    CLI -->|"C ABI 13"| PLUGINS
    GUI -->|"C ABI 13"| PLUGINS
    CLI -.->|"Scope::host"| CACHE
    GUI -.->|"Scope::host"| CACHE
    PLUGINS -.->|"Scope::engine"| CACHE
```

发布与运行时目录结构如下：

```text
<vnab 目录>/
├─ vnab.exe                  # 无控制台窗口的 GUI 启动器
├─ vnab-cli.exe              # 命令行与交互菜单入口
├─ lib/
│  ├─ vnab_gui.dll           # GPUI 桌面浏览器与立绘查看器运行库
│  └─ vnab_media.dll         # 内置纯 LGPL FFmpeg 音视频解码与转码运行库
├─ plugin/
│  ├─ vnab_bgi.dll           # BGI / Ethornell 插件
│  ├─ vnab_bishop.dll        # BISHOP (BSX) 插件
│  ├─ vnab_cs.dll            # CatSystem2 插件
│  ├─ vnab_eagls.dll         # EAGLS 插件
│  ├─ vnab_gx4.dll           # GX4 / NeXAS 插件
│  ├─ vnab_krkr.dll          # KiriKiri 2/Z 插件
│  ├─ vnab_params.dll        # Atelier Kaguya params 插件
│  ├─ vnab_softpal.dll       # Amuse Craft / Softpal 插件
│  └─ vnab_yuris.dll         # YU-RIS 插件
├─ cache/                    # 本地可移植缓存池（自动按 host/ 与 engine/<id>/ 分域）
└─ logs/                     # 每次运行的 UTF-8 诊断日志（首次启动时自动创建）
```

> 引擎插件加载器仅识别 `plugin/vnab_*.dll`，因此可以将 `vnab` 放置在游戏目录旁使用而不会误加载游戏自身的 DLL。

GUI 和命令行启动后会在可执行文件同目录的 `logs/` 下各生成一份 `vnab-时间-进程号.txt`。日志记录控制台消息与任务阶段耗时，单次最多写入约 16 MiB；旧日志保留，需自行清理。

---

## 构建与快速开始

### 环境要求

- **Rust**：`1.99.0`（已由 `rust-toolchain.toml` 自动锁定，Edition 2024）
- **工具链**：Windows MSVC 构建工具与 **Windows SDK**（Release 构建会通过 SDK 内的 `fxc.exe` 预编译 GPUI 着色器，构建脚本会自动搜索本机所有已安装 SDK 路径）
- **FFmpeg**：已随 `third_party/ffmpeg` 静态编入 `lib/vnab_media.dll`，运行时无需额外安装外部 FFmpeg DLL

### 编译

```powershell
# 发布构建：生成 vnab.exe、vnab-cli.exe、lib/*.dll 与 plugin/vnab_*.dll
cargo build --release

# 日常开发构建：关闭 LTO、启用增量编译，构建速度更快
cargo build --profile fast
```

构建完成后，两个可执行文件位于 `target\release\`，运行库与引擎插件自动输出至同级 `lib\` 与 `plugin\` 目录。若仅需编译检查或运行核心单元测试而跳过 DLL 构建，可设置环境变量 `$env:VNAB_SKIP_PLUGINS = "1"`。

### 使用方式

**图形界面**

- 直接双击 `vnab.exe` 打开资源浏览器（若程序位于某游戏目录内，将自动从该游戏目录开始）。
- 顶栏点 `EN` / `中` 可立即切换中文与英文；也可在「设置 → 界面语言」选择。选择会保存，下次启动继续使用。命令行沿用此设置，也可用 `VNAB_LANG=zh` 或 `VNAB_LANG=en` 临时覆盖。
- 从命令行启动指定目录或立绘查看器：

```powershell
vnab gui "D:\Games\MyVisualNovel"
vnab gui --viewer "D:\Games\MyVisualNovel"
```

**命令行**

命令行请使用 `vnab-cli.exe`；原游戏目录始终只读，全部导出与回封产物默认写入工作目录 `<游戏目录>\workplace`（可通过 `-w <工作目录>` 重定向）：

```powershell
# 进入交互式菜单
vnab-cli

# 查看全部顶层命令或特定引擎命令帮助
vnab-cli -h
vnab-cli krkr -h

# 自动识别游戏所属引擎并运行引擎命令
vnab-cli identify "D:\Games\MyVisualNovel"
vnab-cli -g "D:\Games\MyVisualNovel" -w "E:\Work\MyVN" info
vnab-cli -g "D:\Games\MyVisualNovel" -w "E:\Work\MyVN" msg export

# 双正则全局搜索（内容关键词 + 目标路径过滤）
vnab-cli search -g "D:\Games\MyVisualNovel" "主人公" --target "\.(ks|scn)$"

# 静态 PE 信息检测与脱壳（默认输出 <原名>.crack.exe，绝不覆盖原文件）
vnab-cli pe "D:\Games\MyVisualNovel\game.exe"
vnab-cli unpack "D:\Games\MyVisualNovel\game.exe"

# 导出引擎中立的移植数据包（vnab-port v2）
vnab-cli port -g "D:\Games\MyVisualNovel" -o "E:\Work\port_out"

# 查看已加载的引擎插件或输出格式支持表
vnab-cli plugins
vnab-cli support
```

### GitHub Actions

公开仓库使用标准 `windows-2022` 运行器。向 `main` 推送代码或提交 PR 会自动检查全部工作区和测试目标，并运行核心、模型、HCA、PSB 单元测试；仅修改 Markdown 或开发文档时跳过。

完整构建在 GitHub 的 **Actions → Windows 手动完整构建 → Run workflow** 中启动，可选择分支。完成后在该次运行的 **Artifacts** 下载 Windows x64 压缩包，包含 GUI、命令行入口、全部插件及许可证，保留 **1 天**，不会自动发布 Release。

缓存只保留依赖下载，单条最多 512 MiB，不保存 `target`。手动构建每次最多上传一个 200 MiB 的压缩包，不含 PDB。缓存减少重复下载，完整编译仍需等待；历史缓存和多次运行的产物会累计占用存储。配置与验收范围见[开发日志](开发文档/2026_12_18_GitHub_Actions_Windows构建与存储控制.md)。

### 运行测试

```powershell
# 核心单元测试与架构 / 术语文案守卫测试（先构建媒体 DLL 以覆盖转码往返测试）
cargo build -p vnab-media-dll --profile fast
$env:VNAB_SKIP_PLUGINS = "1"
cargo test --workspace --profile fast
```

面向真实游戏目录的样本回归测试默认标记为 `#[ignore]`，以环境变量指定只读样本路径（输出自动写入临时目录）后即可按需执行：

```powershell
$env:VNAB_BGI_SAMPLES    = "D:\Samples\BGI"
$env:VNAB_BISHOP_SAMPLES = "D:\Samples\BISHOP"
$env:VNAB_CS_SAMPLES     = "D:\Samples\CatSystem2"
$env:VNAB_EAGLS_SAMPLES  = "D:\Samples\EAGLS"
$env:VNAB_KRKR_SAMPLES   = "D:\Samples\KiriKiri"
$env:VNAB_PARAMS_SAMPLES = "D:\Samples\Kaguya"
$env:VNAB_YURIS_SAMPLES  = "D:\Samples\Yuris"
cargo test --release -- --ignored
```

---

## 许可证

本项目基于 [MIT](LICENSE) 许可证开源。`third_party/` 目录及各上游依赖遵循各自许可证，详见 [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md)。

