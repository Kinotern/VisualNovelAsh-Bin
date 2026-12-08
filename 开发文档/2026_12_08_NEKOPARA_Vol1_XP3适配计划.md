# NEKOPARA Vol. 1 XP3 适配计划

日期：2026-12-08。目标：游戏 `data.xp3` 等封包当前在查看器中只显示 32 位哈希名，成员无法按真实类型预览。先核验用户的《NekoparaVol.1的封包静态提取.txt》，再结合 GARbro 与 radare2 的静态分析接入现有 KiriKiri XP3 查看器。

## 实现思路

1. 对照 9 个实盘 XP3 的索引结构，确认 `eliF` 的 Adler-32 到 UTF-16 路径映射；只在映射完整且无冲突时改显示名，不影响一般 XP3 和 Hxv4。
2. 复核用户文档提出的 `fold4(adlr) ^ 0x1A`、零值回退 `0x23`、无首字节特判。用索引 `adlr` 对不同封包中的明文与密文成员做验证。用 radare2 核对游戏可执行文件中的 XP3 格式处理证据，区分已证实与尚未从代码定位的过滤器实现。
3. 将该过滤器纳入现有 `Scheme`、流式读取器、候选选择与缓存。只在 NEKOPARA Vol. 1 实盘校验通过时自动使用，保留一般游戏的识别逻辑；已明文但带加密标志的成员按 Adler-32 处理。
4. 在游戏目录上验证封包显示真实路径、常见图片/音频/脚本预览与 Adler-32；更新本机 `Release`，并按现有约定提交源码及中文开发日志，不上传 `dist` / `Release`。

## Task

- [x] 写下研究与实现计划。
- [x] 核验 `eliF` 名字表、过滤器与可执行文件证据。
- [x] 实现 NEKOPARA Vol. 1 的索引改名和内容解密。
- [x] 实盘回归 9 个 XP3 的读取、预览与错误处理。
- [x] 更新本机发布程序、开发日志并提交推送。

## 已核对的静态证据

- 旧版 `vnab krkr info` 在本机游戏目录读到 9 个 XP3、8051 个可列出的成员，但全部显示“加密未知”。`data.xp3` 的索引第一块是 `flag=0x80` 的空链块，下一块是 zlib 压缩的 319388 字节索引。
- `eliF` 的首条载荷为 `19 B7 94 60 | 0D 00 | "AppConfig.tjs"(UTF-16LE) | 00 00`。因此长度字段是不含末尾 NUL 的 UTF-16 字符数，末尾有额外的 2 字节零终止符。现有 XP3 读取器原先把整个 `eliF` 当未知块保存，没有恢复真名。
- `data.xp3` 有 1207 个 `File` 块（其中一条版权提示、一条 `startup.tjs`），1205 个 `eliF` 块。按 `adlr → 名字` 建字典只能恢复 1090 个，因为不同内容可能有相同 Adler-32。实盘顺序为 `File(startup)`、`eliF(AppConfig.tjs)`、`File(AppConfig.tjs 的哈希名)`、`eliF`、`File`……，所以改用相邻块配对且校验 Adler-32，唯一校验值映射仅作回退。
- `radare2 6.1.8` 对 `nekopara_vol1.crack.exe` 的静态反汇编：`0x00435D6B` 起依次读取 `XP3\r`、`\n \n\x1a`、`\x8bg`、`\x01` 构造 11 字节魔数；`0x00435D9E` 使用长度 `0x0B` 读取并比较。原版 `nekopara_vol1.exe` 另有 `.bind` 节（VA `0x008DE000`，大小 `0x20000`）；目前未从其中定位过滤器指令，算法仍以索引 `adlr` 的实盘校验为依据。
- 对照 GARbro `ArcFormats/KiriKiri/CryptAlgorithms.cs` 中 `SmileCrypt`：它的首字节处理与用户文档所推导的本作单字节 XOR 不一致。两者不能直接共用参数。

## 实装与回归

- XP3 索引解析时用相邻 `eliF`/`File` 配对，且核对两边 Adler-32；碰撞时不再覆盖其他名字。仅对 32 位十六进制原始成员名采用映射，并拒绝绝对路径、`..` 等不安全路径。索引缓存版本已更新。
- 新增 `NekoparaVol1` 过滤器：`key = fold4(adlr) ^ 0x1A`，零值回退 `0x23`，首字节不另处理。仅在 `eliF` 存在且多条实盘探针的 Adler-32 验证通过时自动选中；已明文的例外成员由原始 Adler-32 识别，完整读取和小文件流式预览均保留原文。
- 本机 9 个 XP3、8051 个可浏览成员的过滤器选择通过；`data.xp3` 恢复 1205 个哈希名，另有已命名的 `startup.tjs`；其余 8 个封包的哈希名全部恢复。对不大于 64 MiB 的成员逐项读取并核对 Adler-32，逐项比较前 256 字节的流式预览与完整明文；5 项 XP3 定向测试通过，包括相同 Adler-32 对应不同 `eliF` 路径的合成用例。
- 额外从 `data.xp3` 实际解码 PNG，验证 `voice.xp3` 的 OGG 类型识别和 `emotewin.xp3` 的 PSB 类型识别。显式 `--filter plain` 不会被自动选出的 NEKOPARA 方案覆盖。`keys::tests::simple_schemes_are_seekable` 检查零值回退和分段过滤结果一致。
- `data.xp3` 中还有两个分别约 379 MiB、480 MiB 的 WMV；它们超出逐文件完整校验的 64 MiB 上限，单独验证按需解密的 4 KiB 文件头可被媒体探测识别为视频，避免预览时为探测格式读入整部影片。
- 已更新本机 `Release/plugin/vnab_krkr.dll`，与 `target/release/vnab_krkr.dll` 的 SHA-256 相同。实际运行 `Release/vnab.exe krkr -g <游戏目录> info`：9 个封包均显示 `NEKOPARA Vol. 1 XOR`，8051 个成员可见，旧版的 9 条“加密未知”警告消失。`pak list data` 显示 `AppConfig.tjs`、`bgimage/ドラッグストア_夕方.png` 等真名，而非截图里的 32 位哈希。
- 只读查看/提取不改游戏 `.sig`。用户文档指出重封包会破坏签名；本次适配的验证范围是查看器读取与预览，未宣称重封后的游戏包可直接替换安装目录。
