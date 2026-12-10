# NekoConne 指定 AWB 的 HCA 音质修复

日期：2026-12-10。状态：代码与静态检查完成，待用户编译和听验。

## 问题与实盘证据

目标是虚拟路径 `普通资源/Sound/Bgm/bgm_adv_academy002_slowTempo.awb`。实际文件在 `resources/kfOi` 的哈希目录中，大小 4,606,262 字节。AFS2 单轨从 0x20 开始，HCA 版本 3.0、48 kHz 双声道、type 56 加密，AWB 子密钥为 14306。现有 `awb_entries` 对此单轨返回正确 HCA 起点；问题不在该样本的切片。

游戏 `cri_ware_unity.dll` 的 `CRIWAREC84058D0` 导出在 VA `0x180008e05` 将回调给出的密钥与 `0x00d47eb533aef7e5` 异或，再交给 CRI 原生层。序列化密钥是 `1624839752127897451`；FFmpeg 需要这个原始值及 AWB 子密钥。当前 `GameAssembly.dll` 对上一轮记录的托管 RVA 呈零填充，不能用它独立核验托管调用链，因此不把旧托管地址当作本轮新增证据。

在此样本前 15 秒，带密钥和子密钥的 FFmpeg 输出 RMS 约 0.2495、峰值约 1.6332；不带子密钥时高频能量约占 66.8%，呈明显密文噪声。现有 `Release/lib/vnab_media.dll` 与独立 FFmpeg 的解码 PCM 逐样本一致，排除 Rust 声道拆分引入的差异。用相同十进制密钥、同一 AWB 的 vgmstream r2168（clHCA）输出 RMS 约 0.2506、峰值约 1.0000，波形与 FFmpeg 明显不同。错误密钥 `1` 在 vgmstream 中产生明显不同的输出；正确密钥与其自动匹配结果一致。现有基于 RMS/峰值的 smoke 测试不足以证明音质正确。

## 实现方案

1. 固定 vgmstream r2168 的 `clhca.c`、`clhca.h`、`clhca_data.h` 与 `COPYING` 到 `third_party/clhca`；记录来源和许可证。不调用本机外部解码程序。
2. 在 `vnab-media-dll` 中编译 clHCA。仅带密钥或子密钥的 HCA 内存输入走 clHCA；其他音频和视频继续走现有 FFmpeg 逻辑，不改对外媒体 ABI。
3. 按 clHCA 报告的头长、块大小、块数、编码延迟、有效采样数逐块解码，校验乘法和缓冲区边界，输出双声道交错 f32。错误密钥或损坏块应返回错误，不能伪装成可播放的噪声。
4. 回归使用实际 slowTempo AWB 和现有 BGM、SE、Voice 样本。重点比较采样率、声道、有效时长、首段 PCM 内容指纹；保留现有通用媒体路径测试。用户编译后再进行听验。

## Task

- [x] 复现目标 AWB 并确认物理路径、头、子密钥和分轨位置。
- [x] 用 radare2 复核 CRI 原生密钥转换，并对照 FFmpeg 与独立 clHCA 输出。
- [x] 先写本开发文档，明确边界与验证方式。
- [x] 引入固定版本 clHCA 与许可证、第三方声明。
- [x] 接入带密钥 HCA 的解码路径，检查头、块边界、样本数和前八块密钥合理性。
- [x] 添加 slowTempo 的有效采样数和首六帧双声道 PCM 回归；核对源文件 SHA-256 和 git diff --check。
- [ ] 用户自行编译并听验该曲及其他 BGM、SE、Voice。

## 实施记录

- 将固定版本 clHCA 放入 third_party/clhca，并在 THIRD_PARTY_NOTICES.md 记录来源和许可证。其源码与许可文件 SHA-256 已对照 README.md。
- vnab-media-dll 的 build.rs 现在把 clhca.c 与 hca.c 一起编入现有媒体 DLL。对外 API/ABI 未变；有游戏密钥的 HCA 才经 clHCA 解码。
- HCA 分支按 AWB 子密钥计算 64 位最终密钥，解密前检查前八块，之后逐块解码；根据 encoderDelay 和 encoderPadding 输出有效采样。非 HCA 音频继续走 FFmpeg。
- 在 smoke.rs 增加 slowTempo 回归：48 kHz、双声道、6,912,003 帧，并比对 vgmstream r2168 导出的首六帧 PCM。这个测试需设置 NEKOCONNE_GAME 指向游戏目录，编译后才可执行。
- 本轮只做了源码、哈希、git diff --check 等静态检查，没有编译或打包。音质最终仍需用户编译后播放目标曲目，并试听其余 BGM、SE、Voice。

参考：[vgmstream r2168 的 clHCA 源码](https://github.com/vgmstream/vgmstream/tree/r2168/src/coding/libs)、[许可证](https://github.com/vgmstream/vgmstream/blob/r2168/COPYING)、[FFmpeg HCA demuxer 参数](https://ffmpeg.org/doxygen/trunk/hca_8c_source.html)。
