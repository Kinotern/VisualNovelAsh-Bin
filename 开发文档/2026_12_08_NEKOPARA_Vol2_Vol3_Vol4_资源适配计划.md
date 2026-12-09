# NEKOPARA Vol. 2、3、4 资源适配计划

## 目标与顺序

按 Vol. 2 → Vol. 3 → Vol. 4 逐卷处理。每卷完成后分别验证封包列表、成员读取、主要资源预览和失败信息，再开始下一卷。游戏目录只读；诊断与导出文件写入工作目录。遵照当前约定，不代用户编译或打包。

## 已确认的基线

| 游戏 | 实际格式与样本 | 当前症状 | 关键证据 |
| --- | --- | --- | --- |
| Vol. 2 | 9 个 XP3，7,909 个成员 | 索引可列出，但成员名是 32 位十六进制；全部封包的 Adler-32 探针不匹配 | 当前 `info --all` 均显示加密未知；强制 `nekopara1` 同样失败。GARbro 有 `NekoWorksCrypt` 的 31 字节循环密钥算法，但将其零默认密钥对应的 `rolling:0:31` 强制套用后，9 个封包仍全部校验失败。当前 GARbro 方案库未检出 `nekopara_vol2.exe` 映射，实际过滤器与密钥待逆向确认。 |
| Vol. 3 | 32 个 CatSystem2 `KIF\0` / `.int`，约 3.13 GB | 已有 `engines/cs` 读取路径，但打开游戏卡在 `startup.xml` 的 `<int48>` 范围校验 | 使用现有 `vnab_cs.dll` 做只读识别：正确识别 CatSystem2，读取加密 `config.int` 后报“引擎只读 int 的前 48 个”。现有代码已从 EXE 的 `V_CODE2` / `KEY_CODE` 静态提取密钥，因此先修配置表范围，再核对实际封包解密。 |
| Vol. 4 | 5 个 XP3，10,935 个成员 | XP3 可读取；PSB 未进入脚本导出/预览 | `data.xp3` 的 `emote/e-moteショコラパジャマa.psb` 可完整抽取。内容以 `04 22 4D 18`（LZ4 帧）开头，首个压缩块的字面量是 `PSB\0`、版本 4、标志 0。当前 `psb::is_psb` 与 `unwrap_shell` 只识别 PSB/mdf/PSZ/mzs。 |

### 参考实现位置

- GARbro：`ArcFormats/KiriKiri/CryptAlgorithms.cs` 的 `NekoWorksCrypt`、`ArcFormats/KiriKiri/ArcXP3.cs`；Vol. 2 首先验证真实方案，再选用或扩展算法。
- GARbro：`ArcFormats/CatSystem/ArcINT.cs`；加密 KIF 的口令经过 CP932 与 CRC 变换成主密钥，索引使用 Mersenne Twister、Blowfish，成员按 8 字节块解密。`FormatCatalog` 依据 EXE 文件名查游戏名，再从方案库取密钥；这不等同于 GARbro 自动从 EXE 逆出密钥。
- 本程序：`engines/krkr/src/keys/mod.rs`、`xp3.rs`、`game.rs`、`psb.rs`、`browse/content.rs`。GARbro 的 `Formats.dat` 是 zlib 包裹的 .NET BinaryFormatter 数据；只作为静态核对材料，不执行其中的反序列化数据。

## 阶段 1：Vol. 2 XP3 过滤器与文件名

- [x] 抽查 9 个封包的索引和内容：`neko` 块保存 Adler 与真实 UTF-16 文件名；文件名的 32 位十六进制值是 UTF-16LE 路径的 MD5。大多数封包中 `neko` 与受保护 `File` 条目同序；`data.xp3` 另有未保护条目。
- [x] 确认读取算法：从第 2 字节起沿用 Vol. 1 的 Adler 折叠异或密钥；首字节用同一 Adler 的 A 分量减去其余明文字节之和反推。9 个封包共 156 个探针全部通过完整 Adler-32 校验。首字节的原生生成公式仍待逆向，当前方案只用于读取。
- [x] 接入 `neko` 文件名恢复及 XP3 自动选择；以 Adler 全成员核验，回封时明确拒绝这种尚未掌握加密公式的方案。安装游戏条件测试已写，待用户编译执行。
- [ ] 检查音频、图片、脚本、E-mote PSB 的实际可预览性。已用 `--psb-key 742877301` 验证三种 E-mote PSB 可解析，并补入自动密钥选择；GUI 预览仍待用户新构建验证。
- [ ] 验收：9 个封包均确定过滤器；抽样成员校验通过；主要资源能打开，仍未知的文件名/资源有明确报告。

## 阶段 2：Vol. 3 CatSystem2 加密 INT

- [x] 确认现有 `engines/cs` 已具备 KIF 索引、Mersenne Twister、Blowfish、CP932 名字和从 EXE 静态提取 `V_CODE2` / `KEY_CODE` 的路径；无需新建引擎。
- [x] 将 `startup.xml` 的 INT 类别上限扩到 64，接受 Vol. 3 的 `int48`；保留越界错误并增加回归用例。
- [x] 修正 Softpal EXE 证据误报：Vol. 3 EXE 不含 `.pgd`、`.pac`、`RESOURCE.dll`，而 koikake 的 `Game.exe` 三者齐全；保留 CatSystem2 识别路径。
- [x] 将 `startup.xml` 指向的 `image.lst` 识别为文本封包清单，按 `image\\bgimage` 等目录分别挂载四个 KIF 封包；合并视图和 `image:...` 输入都使用映射，避免将清单自身交给 INT 解析器。
- [ ] 用户编译后用现有密钥路径核对 32 个封包实际解密情况；若出现下一处兼容问题，继续定位并修复。
- [ ] 如果解密仍失败，静态追踪 `NEKOPARAvol3.exe` / `cs2confx.dll` 的密钥资源和调用链，以实际条目校验确认差异；保留显式密钥输入路径。
- [ ] 按成员格式接入 HG2/HG3、音频、脚本及其他资源的预览；不认识的格式仍应可看元数据、原始字节并导出。
- [ ] 验收：不同 `.int` 的条目数、名字、偏移与 GARbro 对齐；小、中、大成员解密后格式和长度正确；选定图片、音频、脚本能预览。

## 2026-12-08 用户构建后的回归排查

- [x] Vol. 3 打开目录时报 `CatSystem2, Amuse Craft / Softpal` 证据冲突。Softpal 的 `AMUSE` 来自 Steam 的 `STEAMUSERSTATS_INTERFACE_VERSION`，`pgd` 也能随机命中 EXE 字节；收紧为 `.pgd`、`.pac`、`RESOURCE.dll` 三个实际引擎引用。
- [x] 用户明确 PSB 错误发生在 Vol. 2，而非 Vol. 4。原先误查 Vol. 4；现用 Vol. 2 `emote.xp3/アズキ/e-mote3.0アズキ制服a.psb` 复现，无密钥报错，指定 `742877301` 后解析成功；`emotewin.xp3` 和 `emotewin_low.xp3` 的同角色样本也通过。原因是游戏自动密钥只覆盖 `NekoparaVol1` 过滤方案，遗漏 `NekoparaVol2`。
- [ ] 修复 Vol. 2 自动 PSB 密钥后，让用户重新构建并检查 GUI 预览；Vol. 3 引擎识别仍需新 DLL 实测。

## 阶段 3：Vol. 4 LZ4 包裹的 PSB

- [x] 统计两份相关 XP3 的全部 PSB 外壳：`data.xp3` 37 个均为 LZ4 帧；`vol4.xp3` 201 个中 134 个为 LZ4 帧、67 个为原始 PSB。抽取样本的 LZ4 首块字面量为 PSB v4、标志 0。其余 LZ4 样本的完整帧校验及解密标志仍待运行验证。
- [x] 给 PSB 识别和解壳加标准 LZ4 帧支持，设置 512 MiB 解压上限；复用现有 PSB 解析、预览及编辑通道，写回时重建 LZ4 外壳。增加容器往返用例。
- [ ] 验证原版和 `emotedx` 模型的静态预览、图层、动作与导出；如解壳后才出现 PSB 密钥问题，单独按标志位和游戏 EXE 查证。
- [ ] 验收：全部相关 PSB 能被识别；至少原版和 Windows 图集模型各取样预览成功；文本导出/写回的外壳和内容往返一致。

## 跨卷检查与交付

- [ ] 为每个已确认的格式与算法增加小型回归样本；安装游戏的条件测试只读取本地文件，不把游戏资源或密钥原文上传仓库。
- [ ] 更新支持表、错误说明和各卷开发日志。保持 `dist`、`Release` 不入库。
- [ ] 静态检查格式与差异；由用户自行编译、运行与反馈。未经过用户运行验证的功能不得标成已完成。

## 开发日志

- 2026-12-08：Vol. 3 再次报错：`image.lst` 被当作 KIF/INT 解析。实测该文件是 112 字节 CRLF 文本，四行分别把 `image\\bgimage`、`image\\evimage`、`image\\fgimage`、`image\\system` 映射到根目录的 `image_bg.int`、`image_ev.int`、`image_fg.int`、`image_sys.int`。`startup.xml` 的 `int00` 把 `image.lst` 填进 `<int>`；`Merged::build_with` 无条件按 INT 打开它是错误源。任务：解析清单并校验引用的 INT，合并时按映射目录挂载四个封包，保持散文件与补丁优先级；补充实际游戏和合成清单回归检查。用户自行编译。
- 2026-12-08：已接入 `.lst` 映射解析及 KIF 文件头校验，合并视图按子目录挂载四包，虚拟路径定位与名称反查复用清单，附合成清单回归用例。只读核对实际 `image.lst` 的四个目标均存在且头为 `KIF\\0`；`rustfmt --check` 与 `git diff --check` 通过。依用户要求未编译，运行时 GUI 验证待用户新构建。

- 2026-12-08：读取三个安装目录与现有代码，调用现有 `vnab` 二进制做只读概览。Vol. 2 的 9 个 XP3 均为 Adler 不匹配，Vol. 1 算法与 GARbro 零默认密钥的 `NekoWorksCrypt` 变体均无效；Vol. 3 是带 `__key__.dat` 的加密 KIF；Vol. 4 的 XP3 可读，抽取 PSB 的 LZ4 帧中出现 PSB v4、标志 0。核对 GARbro 源码后拆分为三条独立适配路径。此轮仅完成调查与规划，未修改解析器、编译或打包。
- 2026-12-08：Vol. 2 的 `neko` 块恢复真实文件名。对 9 个封包抽取探针做只读模拟解密，共 156 个成员均通过 Adler-32；据此实现首字节反推和余字节异或，增加自动识别、名字恢复与条件样本测试。当前尚未实际编译运行，且逐成员首次读取需要扫描完整原始内容以恢复首字节。
- 2026-12-08：审计发现现有 CatSystem2 插件已经实现 GARbro 对应的加密 INT 机制。复制现成发布二进制及 `vnab_cs.dll` 到临时诊断目录（未编译）后，Vol. 3 被正确识别；当前首先被 `startup.xml` 的 `<int48>` 拒绝，已将阶段 2 改为修复此兼容点并验证后续解密。
- 2026-12-08：把 CatSystem2 的 INT 类别范围扩至 64 并增加 `int48` 用例。为 Vol. 4 PSB 增加 LZ4 帧识别、限量解压与重建，使用本机已缓存的 `lz4_flex 0.11.6`，同步更新 Cargo.lock。未编译，安装游戏的实际预览仍待用户构建确认。
- 2026-12-08：只读扫描 Vol. 4 XP3 索引和成员首部，确认 238 个 PSB 中 171 个带 LZ4 外壳、67 个为原始 PSB；因此新外壳识别必须与旧版原始路径并存。
- 2026-12-08：补查 Vol. 2 `data.xp3`：`startup.tjs` 虽标记受保护，但其原始字节已通过 Adler-32，必须保持明文；同时它没有 `neko` 块。文件名顺序恢复只针对 32 位十六进制名，跳过该明文启动脚本。
- 2026-12-08：静态扫描 `NEKOPARAvol3.exe` 的资源名称，找到 UTF-16LE 的 `KEY_CODE` 和 `V_CODE2`，与现有 `engines/cs/src/int/key.rs` 的密钥提取路径一致；仍需构建后验证启动表和全部 INT 的读取。
- 2026-12-08：用户构建报告 `xp3.rs` 的 E0774：`#[derive(Debug, Clone)]` 误置于辅助函数前。已移至 `EntryFilter` 枚举前；等待用户重新构建确认。
- 2026-12-08：用户反馈 Vol. 2 PSB 报键名表错误。使用用户构建的 DLL 与实际游戏文件复现；XP3 成员可正常抽取，PSB v2 正文需密钥 `742877301`。显式密钥对 `emote`、`emotewin`、`emotewin_low` 的三个样本均成功；定位到 `game.rs` 的自动 PSB 密钥判断遗漏 Vol. 2。另查出 Vol. 3 的 Softpal 误报来自 Steam 字符串和随机字节，已收紧 EXE 特征。Vol. 4 的 238 个 PSB 经当前 DLL 文本导出全部通过，此项与本次报错无关。
