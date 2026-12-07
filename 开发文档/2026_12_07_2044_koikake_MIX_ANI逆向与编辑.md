# koikake MIX / ANI 逆向与编辑开发日志

> 后续修订：ANI 已改为逐指令、十进制参数预览；DAT 已按类型解码。本文保留初次逆向过程，最新实现与遗漏检查见 `2026_12_07_koikake_ANI_DAT可读化与遗漏检查.md`。

> 建立：2026-12-07 20:44（北京时间）  
> 状态：实现与实盘验证已完成  
> 目标程序：`E:\SteamLibrary\steamapps\common\koikake\Game.exe.unpacked.exe`、`dll\*.dll`（只读）  
> 分析工具：`D:\Program\radare2-6.1.8-w64`

## 目标

查明 `data.pac` / `update.pac` 内 `.MIX`、`.ANI` 等数据的实际读取和解析方式，形成可复核的字符串、函数地址、交叉引用与调用链记录。按已确认的格式提供可查看、可编辑的文本表示，并把修改结果保存到工作目录，验证解析与回编往返。

## 计划

- [x] 统计 MIX / ANI 样本的数量、头部、内部字符串、大小和版本差异。
- [x] 用 radare2 从 EXE 与游戏 DLL 的格式字符串、扩展名、文件读取入口定位解析函数，记录地址与调用链。
- [x] 将逆向结论与实盘字节对照，设计可编辑表示及严格边界校验。
- [x] 实现预览、编辑、导出/回编，并补充往返及异常样本测试。
- [x] 运行 koikake 实盘验证、Clippy 与发布构建，更新说明和发布包。

## 原则

程序只读取游戏原件；编辑结果写入工作目录。未确定的字段保留原始字节，不凭猜测改写。

## 样本与格式

| 文件 | 实盘数量 | 长度 | 已确认的结构 |
| --- | ---: | --- | --- |
| `data.pac/*.MIX` | 43 | 128×39、192×2、256×2 字节 | 2、3、4 个 0x40 字节记录；每条是低字节 ASCII、高字节 0，后续零填充 |
| `update.pac/*.MIX` | 43 | 同上 | 与 `data.pac` 对应名称及字节一致 |
| `data.pac/*.ANI` | 258 | 24～355 字节 | 操作码与参数组成的二进制动画程序；末尾 4 字节为入口偏移 |

`VOMIX_A_01A.MIX` 的两个记录分别为 `vo98_005` 和 `vo98_006`。`Game.exe` 的读取循环以 0x40 字节为一条，最多读取 8 条；每条被转换为单字节语音名，再交给声音加载函数。因而编辑器以一行一个名称显示 MIX，限制记录数不变、每行至多 31 个可打印 ASCII 字符，并补齐零字节。`MIX` 是语音混合列表，不能按剧情台词脚本解释。

`ANI_BK_SCALE_DOWN.ANI` 原始字节：

```text
FC 13 FD 02 EC FF FF FF 20 4E 00 00 FE 20 4E 00 00 FF 00 00 00 00 00 00 00 00
```

末 4 字节 `00 00 00 00` 是入口偏移。258 个 ANI 中 256 个入口为 0，另两个为 33 和 59。232 个以 `FC 13` 开始，另外 26 个有其他起始指令，因此 `FC 13` **不是通用文件魔数**。`0x00`～`0x16` 由跳转表分派；`0xFC`、`0xFD`、`0xFE` 是控制指令，`0xFF` 走失败/结束路径。`0xFE` 后的 4 字节被传入计时逻辑。ANI 的其他操作数包含位置、缩放、时间及图形状态，但尚未逐条完成语义标注。编辑器提供带偏移的十六进制文本，保持每一个原始字节，校验长度、行偏移、入口偏移及结束字节。此模式可以查看和修改现有参数，尚未提供按语义新增指令的编译器。

## radare2 定位依据

地址为 PE 装载虚拟地址。主程序为 32 位 `Game.exe.unpacked.exe`（映像基址 0x400000），PAL.dll 为 32 位（基址 0x10000000）。主程序内 PDB 路径指向 `C:\hikarifield\lbn\koikake_image\source\program\Release\Game.pdb`；PAL.dll 指向同一源码树的 `PAL\Release\PAL.pdb`。这是编译残留路径，未取得 PDB 文件，不能据此断言源代码可用。

复核命令：

```powershell
& 'D:\Program\radare2-6.1.8-w64\bin\rabin2.exe' -zz 'E:\SteamLibrary\steamapps\common\koikake\Game.exe.unpacked.exe'
& 'D:\Program\radare2-6.1.8-w64\bin\radare2.exe' -q -e bin.cache=true -c 'e scr.color=false; aaa; axt @ 0x004a31e8; axt @ 0x004a3894; s 0x00442bd0; pdf; s 0x004475b0; pdf; q' 'E:\SteamLibrary\steamapps\common\koikake\Game.exe.unpacked.exe'
```

### 关键字符串与交叉引用

| VA | 字符串 | 引用位置 | 用途 |
| --- | --- | --- | --- |
| `0x004A31D0` | `voice file read : %s` | `0x00442150`、`0x00442DA4` | 语音加载日志 |
| `0x004A31E8` | `%s.mix` | `0x004420E9`、`0x00442C64` | 构建 MIX 文件名 |
| `0x004A31F0` | `mix %s` | `0x00442C97` | MIX 文件日志 |
| `0x004A31F8` | `mix %d %d %d %d %d` | `0x00442D34` | MIX 记录调试日志 |
| `0x004A320C` | `mix %d %s` | `0x00442D63` | 记录号与声音名日志 |
| `0x004A3894` | `%s.ani` | `0x00447666` | 构建 ANI 文件名 |
| `0x004A38D0` | `Read Error [%s]` | `0x0044775B` | ANI 整文件读取失败 |

### 函数与调用链

| 模块与函数 VA | 已确认作用 | 直接证据 |
| --- | --- | --- |
| Game `0x004420B0` | 读取语音 MIX，主要用于调试/预读路径 | `wsprintfA("%s.mix")`、`PalFileCreate`、`ReadFile(..., 0x40)`，循环上限 8 |
| Game `0x00442BD0` | MIX 加载和多路声音播放 | `0x00442D0F` 每次 `ReadFile(..., 0x40)`；`0x00442D50` 逐两个字节取名称低字节；`0x00442D7F` 创建声音；`0x00442ECC` 调 `PalSoundPlay`；最多 8 路 |
| Game `0x004475B0` | 加载 ANI 并建立动画对象 | `wsprintfA("%s.ani")`、`PalFileCreate`；`0x0044771C` 按文件大小整块 `ReadFile`；`0x004477B9` 取末 4 字节作为入口；调用 `0x004467C0` |
| Game `0x004467C0` | ANI 字节码解释器 | `0x004467EF` 从当前偏移读操作码；`0x0044681A` 使用 `0x00447150` 跳转表分派 0～22；`0x0044704A` 分派 FD/FE 等；`0x00447083` 调计时接口 |
| PAL.dll `0x100A9530` (`PalFileCreate`) | 文件打开包装 | 直接调用 `0x100A92A0` (`PalFileCreateEx`) |
| PAL.dll `0x100A92A0` (`PalFileCreateEx`) | 根据文件名与挂载状态搜索、打开文件 | 大小写标准化、全路径与挂载路径分支；调用内部 `0x100A8FA0` |

`0x00442BD0` 的已发现调用点：`0x0042B947`、`0x0043C375`、`0x0043EEA2`、`0x004448F4`。`0x004475B0` 的调用点：`0x0040DF8E`、`0x004487CB`。`0x004467C0` 除加载路径外还被 `0x004471C5`、`0x0044726E`、`0x0044733D` 等动画更新路径调用。radare2 对部分调用者标成 `(nofunc)`，故这里保留调用点地址，不臆造函数名。

```text
MIX 调用者 → Game 00442BD0 → wsprintfA("%s.mix") → PAL PalFileCreate
                                        → ReadFile(0x40) × 最多 8 → 声音创建 → PAL PalSoundPlay/PalSoundPlayFade
ANI 调用者 → Game 004475B0 → wsprintfA("%s.ani") → PAL PalFileCreate
                                        → ReadFile(整文件) → 末尾入口偏移 → Game 004467C0 字节码解释器
PAL PalFileCreate → PAL PalFileCreateEx → 内部挂载/磁盘文件搜索
```

PAL.dll 导出了文件、内存、声音和计时接口；本次定位到的具体 MIX/ANI 解释器位于 Game.exe，不在 PAL.dll。`PAL_d.dll` 是同源 Debug 版本，但本次功能依据运行所用的 Release DLL 和解包主程序逆向。GARbro-Mod 的 `ArcFormats/Softpal/ArcPAC.cs`、`ImagePGD.cs` 可用于 PAC/PGD 对照，没有找到针对本作 MIX/ANI 的解析器。

## 查看、编辑和输出

双击 PAC 后点击 MIX 或 ANI 成员，会进入文本预览并出现编辑保存能力。MIX 按行编辑语音名；ANI 按偏移编辑十六进制字节。保存时先编回成员，再从原 PAC 或已有输出 PAC 构建新封包，保留未编辑成员以及原文件中的填充、空隙和末尾数据。输出：

```text
<游戏目录>\workplace\data\wk\<封包>\<MIX>.txt
<游戏目录>\workplace\scr\wk\<封包>\<ANI>.txt
<游戏目录>\workplace\archive\out\<封包>
```

原版 PAC 只读；可把 `archive\out` 的封包自行部署到测试副本。`.DAT` 和 PGD 仍不具备本功能的语义编辑与回编。

## 验证记录

- 实盘对 86 个 MIX、258 个 ANI 执行预览文本→编回字节往返，全部与原成员逐字节相同。
- 对 `data.pac`、`update.pac` 做不修改成员的回封，生成结果与原 PAC 逐字节相同，表明空隙/尾部数据得到保留。
- 在临时游戏副本中依次编辑 MIX 和 ANI，输出 PAC 包含两次修改，原 PAC 保持逐字节相同。
- `cargo test -p vnab-softpal --lib`、实盘 smoke、Clippy 和 Release 构建通过（构建记录见本次工作输出）。
- 已生成 `VisualNovelAsh-Bin-koikake-MIX-ANI.zip`；ZIP 内 `plugin/vnab_softpal.dll` 的 SHA-256 为 `7BFD2F99E6933483E7D6861F52C78753BA9AEF666E72681D0C444E44416D7213`，与 Release 编译产物一致。运行中的查看器占用了旧 `Release/plugin/vnab_softpal.dll`，因此直接替换该目录文件失败；ZIP 内已经包含新插件，关闭旧程序后可使用新包。

## 后续研究边界

目前 ANI 编辑的是字节码，不是高层动画源语言。要支持安全新增/删除指令，需要继续逐一还原 0～22 号操作码的参数长度、跳转目标与对象字段，并对 258 个 ANI 建立控制流校验。当前编辑器拒绝改变字节长度，避免入口及跳转偏移失效；对同长度参数的游戏内实际动画效果尚需运行时检查。
