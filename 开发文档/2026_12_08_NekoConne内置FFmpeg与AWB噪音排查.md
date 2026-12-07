# NekoConne 内置 FFmpeg 与 AWB 噪音排查

日期：2026-12-08。问题：上一轮插件调用 `D:\Program\ffmpeg-9.0.2-essentials_build\bin\ffmpeg.exe`，发布到别人的电脑会失效；AWB 解码虽能产出约 60 秒 WAV，但听感为电流噪音。必须以实盘声音内容验证，不再把“成功解码成 PCM”当作正确音频。

## 实现思路

1. 查清当前 `third_party/ffmpeg` 静态库版本、构建入口、配置与分发方式；把所需 demuxer/decoder 纳入程序自带媒体库，取消 NekoConne 插件的绝对路径依赖。若升级 FFmpeg 版本，记录来源、许可证、构建配置和可复现命令。
2. 检查 AWB 的 AFS2 表、HCA 文件头、子密钥和分轨边界；抽取 BGM、SE、Voice 多组样本，测量频谱/能量并听验。对照游戏 `GameAssembly.dll`、CRI 原生插件及 IL2CPP 元数据，追踪 ACF/ACB/AWB 加载、密钥设置、解码调用链。
3. 在确认根因后修正解析与播放，加入可辨别“正常声轨与噪音”的回归样本检查。更新支持表、开发日志和本机插件，再提交源码；`dist/`、`Release/` 不上传。

## Task

- [x] 先建立本日志和复现计划。
- [x] 重现噪音并定位 AWB 切分、HCA 密钥或解码器的问题。
- [x] 逆向游戏中的 CRI 音频加载链，记录关键字符串、函数和调用关系。
- [x] 将 FFmpeg 所需组件随程序分发，不依赖本机专用路径。
- [x] 用 BGM、SE、Voice 实盘音轨与 USM 预览回归。
- [x] 构建、更新文档、提交推送（只提交源码与允许的第三方构建产物）。

## 逆向记录与根因

- 游戏为 Unity 6000 IL2CPP。音频文件位于 `resources` 哈希缓存，逻辑路径由两份 catalog 映射。CRI 原生库是 `NekoConne_Data/Plugins/x86_64/cri_ware_unity.dll`；配置文件 `StreamingAssets/Sound/Soleil.acf` 是 `@UTF`，其 `ProjectKey` 不是此次 HCA 的解密值。
- `data.unity3d` 的 `resources.assets` 内 MonoBehaviour（PathID `13422`）序列化了十进制字符串 `1624839752127897451` 和 `StreamingAssets`。IL2CPP `dump.cs` 中 `CriWareInitializer` 有 `useDecrypter`（偏移 `0x60`）、`DecrypterConfig`（偏移 `0x68`）；`CriWareDecrypter.Config.key` 在 `0x10`，`enableAtomDecryption`/`enableManaDecryption` 在 `0x18`/`0x19`。这与该对象中的字符串及 CRI 初始化路径相符。
- 关键调用链：`CriWareInitializer.Awake`（VA `0x1823C4090`）→ 初始化实现（VA `0x1823C4DE0`）→ `CriWareDecrypter.Initialize`（RVA `0x23C25C0`，VA `0x1823C25C0`）→ 本地 CRI 导出 `CRIWAREC84058D0`。`SoundHelper.Initialize` 位于 RVA `0x19D5F20`，负责游戏音频体系启动。在 `GameAssembly.unpack.dll` 的 `0x1823C25C0` 用 radare2 查看，该函数先调用 `0x1859B3840` 解析十进制 key 字符串，再与 `0x00D47EB533AEF7E5` 异或后传给 CRI 原生层。FFmpeg HCA demuxer **使用序列化的原始 key**，若把 CRI 层的异或结果传给 FFmpeg，仍是噪音。
- AWB 头是 `AFS2`；`0x0E..0x0F` 是小端 16 位 subkey。HCA 的 `ciph` 块值 `0x0038`，即 type 56 加密。此前切分长度正常，错误在调用系统 `ffmpeg.exe` 时没有传 key/subkey；解码成功只是把密文当普通压缩帧处理。
- 样本比对（FFmpeg 输出 float PCM，前 10 秒）：`bgm_advTop.awb` subkey `28899`，未解密 RMS `0.932`/峰值 `9.463`，正确解密 RMS `0.098`/峰值 `0.687`；`voice_adv_10101_achievement.awb` subkey `10617`，`0.917/9.405` → `0.109/0.674`；`me_battle.awb` subkey `17500`，`1.095/8.656` → `0.089/0.735`。三类文件均有相同规律。

## 实现

- 从 FFmpeg 9.1 官方源码构建 MSVC x64 静态库，按 `third_party/ffmpeg/build.sh` 选择纯 LGPL 组件；加入 HCA、USM、IVF demuxer 与 HCA decoder。源码 SHA-256：`1a4d394ae63d190a526cd052eb4415c156b5c5e2df37efab41a7de0b8fde2433`。许可证与来源见 `THIRD_PARTY_NOTICES.md`。
- 媒体 ABI 升为 4，新增带 `hca_lowkey`、`hca_highkey`、`hca_subkey` 的内存解码入口。NekoConne 插件从 AWB 读取 subkey，把原始 key 和 HCA 字节交给宿主 `vnab_media.dll`。插件不再调用本机绝对路径上的 `ffmpeg.exe`；USM 首帧和 IVF 片段也交给内置库。

## 验证

- `cargo check -p vnab-media-dll -p vnab-media -p vnab-nekocon` 通过；release 构建 `vnab-media-dll`、`vnab-nekocon`、`vnab` 通过。`cargo fmt --check` 对这些包通过。
- `NEKOCONNE_GAME=E:\SteamLibrary\steamapps\common\NekoConne cargo test -p vnab-nekocon --lib`：20/20 通过。CRI 测试通过实际 `vnab_media.dll` 解码 BGM、Voice、SE，检查时长及 PCM 的 RMS/峰值；通过 `Game::load` 验证 AWB 子项为音频；USM 父项首帧为图像、IVF 子项为视频。实验性片段的后段仍可能缺帧，界面继续明确提示。
- 本机 `Release/vnab.exe`、`Release/lib/vnab_media.dll`、`Release/plugin/vnab_nekocon.dll` 已更新；`vnab.exe plugins` 能加载 NekoConne 等全部 10 个插件。`Release/` 与 `dist/` 属本机分发文件，不纳入 Git 提交。
