# NEKOPARA Extra 与 Vol. 3 资源预览排查

## 目标

修复 NEKOPARA Extra 的 XP3/PSB 读取与预览；逐项确认 Vol. 3 的 `.lv`、`.cst`、`.cstl` 和用户所说音频格式的实际结构、预览路径与可解码性。遵照当前约定，不代用户编译或打包。

## 已核对的安装数据

- Extra：7 个 XP3、约 4,850 个成员。当前用户构建的 KiriKiri DLL 识别 `data.xp3`、`bgm.xp3`、`koneko.xp3` 为 `NEKOPARA Vol. 2 XOR`；`bgimage.xp3`、`emote.xp3`、`emotedx.xp3`、`steam.xp3` 报 Adler-32 不匹配/过滤器未知。先验证受保护标志、明文成员和具体 PSB 样本，不能把 XP3 失败归因于 PSB 密钥。
- Vol. 3：当前封包索引统计 `.lv` 4,648、`.cst` 65、`.cstl` 26、`.ogg` 5,022、`.wmv` 2；安装目录与索引都未见 `.wme`。用户更正为“wme 格式的视频的音轨”，应重点核查实际两个 `.wmv` 的 ASF/WMA 音轨及播放器路径。
- 已从 `scene.int`、`pcm_a.int` 抽样：`01.cst` 以 `CatScene` 开头，已有剧本反汇编；`01.cstl` 以 `CSTL` 开头，尚未被识别；`a_01_001.lv` 是与同名 `.ogg` 配对的 952 字节二进制，不是音频流本身。
- Extra：`emote`、`emotedx`、`bgimage`、`steam` 索引均有 `neko` 名字块和受保护成员，不能仅凭名字块判断使用现有 Vol. 2 XOR；抽样未通过现有过滤器校验。

## 任务

- [x] Extra：确认四包失败由哈希化的版权提示成员误入过滤器抽查造成；修正恢复真名后的识别，并加安装样本回归检查。
- [x] Extra：抽样核验 PSB 成员的 Vol. 2 XOR 与 Adler-32；解出 LZ4 外壳后是未加密头的 PSB v4，沿用现有 LZ4/PSB 路径。
- [x] Vol. 3 `.lv`：确认与同名 `.ogg` 配对，约 60 个 f32 采样/秒，加入口型曲线数值预览。
- [x] Vol. 3 `.cst`、`.cstl`：CST 已有脚本解析；加入 CSTL 完整解析及可编辑 TOML 导出/导入，保留消息索引、语言顺序和原始保留字段。
- [x] 视频音轨：确认实际成员为 `nekopara3op.wmv` 与 `nekopara3ed.wmv`，均是 ASF/WMA2；用当前 `Release/lib/vnab_media.dll` 对解包样本读取画面及非零音频样本，当前解码器未复现失败，不做无证据的算法改动。
- [x] 加入解析与安装样本回归用例；`rustfmt --check`、`git diff --check`、`cargo metadata --locked --offline --no-deps` 静态检查。
- [ ] 用户构建后在 GUI 中复测 Extra PSB、CSTL 与 WMV 音轨；若 WMV 仍提示音轨无法解码，记录具体影片名、错误文字和音频输出设备。

## 开发日志

- 2026-12-08：建立任务文档。只读概览 Extra 的 7 个 XP3 和 Vol. 3 的索引扩展名。
- 2026-12-08：根据用户更正改查 `.wme` 视频音轨；真实索引只有 `.wmv`。抽出 Vol. 3 的 CST/CSTL/LV/OGG，证实 CSTL 缺分派，LV 与 OGG 配对；Extra 四包并非已有 Vol. 2 过滤器可以安全读取。
- 2026-12-08：复核 Extra 后修正上一条暂时判断：四包里受保护成员使用现有 Vol. 2 XOR，Adler-32 校验通过；失败只因版权提示成员的原始文件名为哈希，恢复真名后未被排除。抽样解出 `emote.xp3` 的 LZ4 及 PSB v4（flags=0）。
- 2026-12-08：XP3 索引缓存版本由 `VXP30002` 升至 `VXP30003`，避免旧缓存继续保存“过滤器未知”结论；无需用户手动清缓存。
- 2026-12-08：依据 [CatSystem2 CSTL 格式说明](https://github.com/trigger-segfault/TriggersTools.CatSystem2/wiki/CSTL-Scene-Languages)实现 FF 整数、UTF-8 字符串和多语言消息表；用安装数据独立解析 `scene.int` 中 21 个 CSTL 文件全部到末尾。`pcm_a.int` 中 152 个 LV 都是有效浮点且有同名 OGG，抽样时长对应约 60 Hz。
- 2026-12-08：从 `movie.int` 解出两个 WMV，均查到 WMA2（44.1 kHz，双声道）。现有媒体 DLL 两片均探测到音轨并输出非零采样；此结果只验证解码，不代表用户设备上的 GUI 播放已经复现/解决。
- 2026-12-08：旧 `Release/vnab.exe` 导出 CST 仍报 `image.lst` 被当作 INT；当前工作区已有上一轮针对该问题的源代码修正，但遵照约定本轮不编译，旧程序不能用于验证该修正。

## 后续实测反馈与修复任务

用户截图显示 Extra `data.xp3` 根目录仍有 32 位十六进制哈希文件名；Vol. 3 `fes.int/select.fes` 预览报游戏文字编码无法通过剧本说话人名与 `startup.xml <voice>` 核对；WMV 播放卡顿。先按以下顺序取得样本证据，再修改相应路径：

- [x] 统计 Extra `data.xp3` 的 `neko` 块、`File` 块及哈希文件名对应关系，按实际块顺序恢复重名和 Adler-32 碰撞的成员，避免靠猜测命名。
- [x] 解包 Vol. 3 `fes.int`，对 `select.fes` 等样本分别检查 FES 原文与编码探测；修正不该依赖剧本说话人名单的编码判定。
- [x] 对 Vol. 3 WMV 播放作逐段解码/队列与时钟分析，找出卡顿的具体路径并修正；验证两片影片的音轨与画面推进。
- [x] 做静态格式与差异检查；遵照约定不编译、打包。

### 调查记录

- Extra `data.xp3` 索引里 1913 个 `neko` 名字块对应 1913 个哈希化 `File`，按原顺序逐个 Adler-32 完全一致。其中版权提示成员未设置 PROTECTED 标志；现有整表配对只统计受保护的哈希成员，导致名字块 1913 对成员 1912，整体配对被跳过。51 个 Adler-32 冲突成员因此仍显示哈希。应按哈希名配对，不按保护标志筛选。
- 补查 Extra 全部 7 个 XP3：每包 `neko` 名字块数量均与哈希成员数量相等，逐项 Adler-32 顺序完全一致；此配对规则可覆盖整个游戏。
- `select.fes` 解压后在 cp932、GBK 下都能严格解码；cp932 得到「システムボイスID」，GBK 得到乱码。Vol. 3 `startup.xml` 没有 `<voice>` 条目，通用游戏编码核对无法决定。`config.fes` 等有些文件则是 UTF-8；FES 应先按各文件严格解码，歧义时按该格式的原版 cp932 处理，同时保留设置里显式编码优先。
- 两个解包 WMV 经现有 FFmpeg DLL 连续解码 12 秒画面仅耗约 1 秒，单次解码最长约 6 ms，卡顿不在纯解码吞吐。ASF 文件顺序中画面 PTS 可领先最近音轨 PTS 约 1.5–2.7 秒，现有播放器只以队列内音频时长决定停止预读，画面队列最多 48 帧（约 1.6 秒）；音频临时断供时画面时钟停住，音轨恢复且时间戳重叠时又可能倒退。计划按音频末端时间与播放时钟判断预读、按画面像素预算扩大短时缓冲，并让时钟在音频断供与重叠处单调推进。

### 实施与验证记录

- XP3：`neko` 名字块按全部哈希化成员的索引顺序与 Adler-32 核对后配对，不受 PROTECTED 标志影响；索引缓存版本升至 `VXP30004`，新构建首次打开会重建旧名字缓存。加入 Extra 七包安装样本用例，要求所有哈希名均恢复。
- FES：自动读取按单文件严格识别非 ASCII UTF-8、再试 CP932；其他编码仍交给通用探测，设置中的显式编码优先。FES 有签名时直接识别种类，避免命令行导出因 Vol. 3 的两份 CG 鉴赏表而失败。旧版 CLI 对解出的 `select.fes` 显式指定 CP932，成功导出可读的 `.fes` 文本并通过已有排版回编检查；这验证了样本的外壳与排版，未验证改动后的二进制。
- WMV：画面预读由音频队列末端时间与播放时钟共同决定；短时音频断供用墙上时间维持画面，重叠音频时间戳不再拉回时钟。画面队列上限按单帧像素在 384 MiB / 112 帧内计算。加入重叠音频时间戳回归用例。两个原版 WMV 的旧媒体 DLL 连续解码和时间戳采样已核验；GUI 的改善待用户构建后确认。
- 本轮未编译、未打包。`rustfmt --check`（四个相关 Rust 文件）、`git diff --check`、`cargo metadata --locked --offline --no-deps` 均通过。下一步由用户在新构建中复测 Extra `data.xp3` 文件名、Vol. 3 `select.fes` 与 OP/ED 两片 WMV 的音画连续性。
