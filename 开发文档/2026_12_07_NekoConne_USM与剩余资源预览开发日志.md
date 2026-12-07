# NekoConne USM 与剩余资源可查看性开发日志

日期：2026-12-07 建档，2026-12-08 实现与验证。目标：让 NekoConne 的 `Movie/*.usm` 在 VNAB 内可查看画面，并对清单内其他资源逐类检查，不把“能列出文件名”误写成“能查看内容”。使用 `E:\SteamLibrary\steamapps\common\NekoConne` 实盘只读验证，参考 `E:\解包\nekocon\md\研究报告` 与本仓库现有媒体解码/浏览接口。

## 现状与实现思路

- 已有 NekoConne 插件可浏览明文 USM，但 `load` 将它标为 `Binary resource`，界面无法播放。研究脚本指出 USM 为 CRI `CRID`，`@SFV` 视频包里是 IVF/VP9 数据，`@SFA` 是音频；简易帧拼接在多帧包上可能截断，不能仅以“写出一个 IVF”当作完整播放支持。
- File 资源主要是 DDS、ACB、AWB、USM；AssetBundle 对象还包含 Texture2D、Sprite、TextAsset、MonoBehaviour 等。先按当前 catalog 统计扩展名和头，再逐类用实际成员通过 `Game::load` 检查可播放/可解码/只显示结构/原始字节。特别核对此前报告中的 Git LFS 指针异常。
- 复用 VNAB 现有媒体与 CRI/USM 代码（若有），优先实现完整播放路径。若视频流只能部分可靠解复用，界面须明确状态并至少提供可信的头/时长/分辨率/包结构和可操作的原件/分轨导出；不能把截断片段伪装为完整影片。
- 针对音频 ACB/AWB 判断现有 CRI 解码器、密钥与编码能力；可支持的内容接预览，不支持的给具体原因及资源属性。对 Unity 对象按类别统计，不要求把 MonoBehaviour、材质等所有类型变成图像。

## Task

- [x] 先建立本日志与任务边界。
- [x] 统计当前清单资源类别，复现 USM 与其他类别的实际预览结果。
- [x] 实现 USM 首帧与显式标注的实验性 VP9 片段预览；保留原始 USM 导出。
- [x] 补齐 AWB 分轨 HCA 播放、ACB cue sheet 文本预览、Git LFS 缺失诊断。
- [x] 实盘回归、更新支持表与文档、构建本机插件；不提交 `dist/` 或 `Release/`。
- [ ] 完整 USM 视频与内嵌音轨解码：目前缺少 NekoConne 使用的非标准 VP9 帧切分、CRI HCA 包处理逻辑，不能宣称完整播放。

## 实盘资源清单与可查看性

对两个当前 catalog 的**全部 33,789 个逻辑名**逐一核对磁盘存在性与文件头：零缺失路径、零意外格式。普通资源 32,598：DDS 11,861（均为 `DDS`）、ACB 10,476（10,475 个 `@UTF`）、AWB 10,183（10,180 个 `AFS2`）、USM 78（均为 `CRID`）。AssetBundle 1,191（1,189 个 `.ab`、2 个无扩展名），文件头均为 `UnityFS`。另有 **4 个 Git LFS 指针**占据 1 个 ACB 和 3 个 AWB 的位置，缺少真实媒体数据；不是解码器故障。

| 类型 | 当前查看能力 | 验证范围与限制 |
| --- | --- | --- |
| DDS | 直接解码 BC7 图像 | 11,861 个文件头正确；实盘图像像素与参考 PNG 完全一致 |
| ACB | 展示 `@UTF` cue sheet 的可读字符串与表基本信息，原件可导出 | 10,475 个真实头；尚未实现 cue 对 AWB 音轨的精确名称映射 |
| AWB | 展开 HCA 音轨、播放与导出单轨；保留父项完整 AWB 导出 | 跨 Bgm/Voice/Se 抽取超过 100 个档案解析；BGM 样本解码为约 60 秒音频，并通过 VNAB WAV 解码器验收；播放依赖 FFmpeg 9 |
| USM | 父项显示真实视频首帧、分辨率、声明帧数、CRI 包统计；子项播放**实验性** VP9 片段 | 78 个文件头正确；`Movie/110101.usm` 的首帧与片段实测；后段可能花屏、缺帧，音轨未接入 |
| AssetBundle | 浏览节点、类别与对象；Texture2D/Sprite 图像、TextAsset 文本、其他对象结构值 | 1,191 个文件头正确；实盘 character_list_bg 与主包各类对象测试通过。某些跨文件引用 Sprite 仍可能只显示诊断 |
| Git LFS 指针 | 明确提示源媒体缺失，原指针可导出，AWB 子项为空 | 已逐一验证 4 个指针 |

## USM 解码边界与实现

`Movie/110101.usm` 的 IVF 头声明 1920×1080、623 帧。CRI 包计数：`@SFV` 628、`@SFA` 983、`@SBT` 27。直接交给外部 FFmpeg 9 的 USM 解封装器只产出约 0.93 秒；将每个视频包首条 IVF 记录提取后得到 529 条记录，转成 MP4 可寻址约 17.63 秒，但靠后画面出现明显损坏。因此 UI 用词固定为“实验性片段，非完整影片”，并在父项显示首帧与完整原件导出。不能据此推断 USM 已完整支持。

USM 音频 `@SFA` 包包含 `@UTF` 元信息和 `c8 c3 c1 00 02 00` 头，后续包按研究脚本直接拼接会出现 HCA 解码错误。当前不把这条不可靠音轨列成可播放内容。完整播放后续需要查明游戏 CRI 解码器的 VP9 包切分及 HCA 帧组装，而不是只调整 FFmpeg 参数。

FFmpeg 9 路径查找顺序：环境变量 `VNAB_FFMPEG`、`PATH` 中的 `ffmpeg.exe`、本机 `D:\Program\ffmpeg-9.0.2-essentials_build\bin\ffmpeg.exe`。未找到时仍可浏览 CRI 元数据、导出原件，预览栏给出明确原因。生成的临时 MP4 在系统临时目录，原游戏文件不修改。内置 `vnab_media.dll` 的 FFmpeg 构建未包含 USM/HCA/IVF，因此当前用外部 FFmpeg 做这些预览转换。

## 验证记录

- `cargo test -p vnab-nekocon --lib`（设置 `NEKOCONNE_GAME` 指向实盘）：20/20 通过，涵盖 DDS、Sprite、Texture2D、TextAsset、ACB、AWB、USM、LFS 指针及跨目录 AWB 变体。
- `cargo clippy -p vnab-nekocon --lib -- -D warnings`：通过。
- `cargo build -p vnab-nekocon --release`：通过；插件已复制到本机 `Release/plugin/vnab_nekocon.dll`，`Release/vnab.exe plugins` 能识别 NekoConne。
- 完整资源头/路径审计脚本放在本轮工作目录 `audit_nekocon.py`，审计不读取或修改游戏内容。
