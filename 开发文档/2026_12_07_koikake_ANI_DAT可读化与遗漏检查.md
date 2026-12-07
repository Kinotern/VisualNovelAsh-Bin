# koikake ANI / DAT 可读化与遗漏检查

> 建立：2026-12-07（北京时间）  
> 状态：实现与实盘验证完成

## 用户反馈

现有 ANI 预览只是带偏移的十六进制文本，人无法直接理解指令、参数和时间；DAT 仍被归类为不可编辑数据。需要检查 Softpal PAC 中是否还有同类遗漏。

## 工作计划

- [x] 扫描全部 26 个 PAC 的扩展名与 DAT/ANI 样本，识别结构与异常分支。
- [x] 用 radare2 对照 Game.exe / PAL.dll 的读取函数，明确 ANI 操作码、参数长度和 DAT 类型。
- [x] 设计人能读的指令/字段表示，并确保已有样本可无损往返；不明字段有清楚标注。
- [x] 接入预览、编辑和回封，检查其他同类成员是否遗漏。
- [x] 运行实盘往返、编辑集成测试、Clippy 和发布构建，更新说明与发布包。

## 原则

游戏原始 PAC 保持只读。对尚未证明含义的数值保留原始值；不能把十六进制转储冒充语义反编译。对不同 DAT 类型分别识别，避免用单一格式误读。

## 全封包遗漏扫描

26 个 PAC 共 20,505 个成员：`.ogg` 16,014、`.pgd` 4,083、`.ani` 258、`.mix` 86、`.bmp` 20、`.dat` 15、`.csv` 11、`.tga` 10、`.mpg` 4、`.src` 2、`.ini` 1、`.txt` 1。此前 `.src` 被当成普通文本，这是遗漏：两份 `SCRIPT.SRC` 实际以 `Sv20` 开头，是编译脚本。现改为显示准确的二进制脚本说明与 POINT 位置数，不再显示乱码；它的指令、跳转和文本引用尚未完整逆向，暂不提供文本回编。`DEFAULT_FONT.DAT` 是二进制字体资源，也不应伪装为文本表。

## ANI：从十六进制变为指令

`Game.exe.unpacked.exe` 的 `0x004467C0` 为动画解释器，`0x00447150` 为 0～22 号指令跳转表。`0x00402E30` 消耗复杂效果的 36 字节参数；此前将 0x15/0x16 当成无参数是不完整的。对 258 个 ANI 按实盘解释器确认的宽度从文件开头扫描，**全部能够到达 `FF` 结束指令**，没有落入未知操作码或越界。`FF` 之后的原始附加数据、最后 4 字节入口偏移保持原样显示；2 个 ANI 的入口偏移分别为 33、59，其余为 0。

| 操作码 | 参数字节 | 预览名 | 已确认用途或界限 |
| --- | ---: | --- | --- |
| `00` | 16 | `MOVE_3D` | 三轴位置变化和持续时间；回调 `0x00403490` 更新对象坐标字段 |
| `01` | 4 | `DELAY` | 延时 |
| `02` | 8 | `TWEEN_FLOAT` | 浮点属性渐变；目标属性依对象而定 |
| `03` | 8 | `TWEEN_16BIT` | 16 位属性渐变；目标属性依对象而定 |
| `04` | 16 | `TWEEN_3D_MODE` | 三轴渐变的另一模式，具体模式待确认 |
| `07` | 12 | `ADD_POSITION` | 立即累加三轴位置 |
| `08` | 8 | `RANDOM_DELAY` | 在最小/最大值之间随机等待 |
| `0A` | 4 | `JUMP_TABLE` | 用参数索引脚本地址表 |
| `0B` | 8 | `CHILD_ANIMATION` | 创建子动画状态 |
| `0C` | 8 | `SET_RECT_POS` | 调 `PalSpriteRectSetPos` |
| `0D` | 16 | `SET_RECT` | 调 `PalSpriteSetRect` |
| `0E`,`0F`,`12` | 16 | `TWEEN_MODE_*` | 不同模式；数值参数语义未全部确定 |
| `11` | 20 | `TARGET_TWEEN` | 相对目标的渐变；部分参数未定 |
| `13` | 0 | `STOP` | 设停止状态 |
| `14` | 12 | `CURVE_EFFECT` | 曲线运算；效果名称待确认 |
| `15`,`16` | 36 | `COMPLEX_EFFECT*` | 9 个 32 位参数；由 `0x00402E30` 读取 |
| `FC`,`FD`,`FE`,`FF` | 0,0,4,0 | `NOP`,`STATE`,`WAIT`,`END` | 控制状态、计时与结束 |

用户贴出的字节对应 `ANI_BK_SCROLL003U.ANI`。现在预览的核心部分如下；`duration_ms` 可直接改为十进制数，保存时按原操作码及参数宽度编回：

```text
0000: FC NOP # 空操作
0001: 13 STOP # 设置停止状态
0002: FD STATE # 切换动画状态
0003: 00 MOVE_3D x=0 y=-600 z=0 duration_ms=30000 # 三轴位移渐变
0014: FE WAIT duration_ms=30000 # 等待指定毫秒
0019: FF END # 指令流结束
001A: RAW_TAIL 00 00 00 00 00 00 00 00
```

偏移、操作码、参数数量、入口和文件总长度均在回编时验证。未确认含义的参数只命名为 `value0` 等，不猜成具体视觉效果。新表示既能读懂已确认的命令，也能逐字节往返全部 ANI。

## DAT：五种实际类型

GARbro-Mod 的 `ArcFormats/Softpal/ArcPAC.cs` 在首字节为 `$` 的非图片/音频成员上，从偏移 16 开始按 32 位字变换：每字首字节按递增位数左旋，再与 `0x084DF873 ^ 0xFF987DEE = 0xF7D5859D` 异或。回编做逆变换。此规则对 11 个 `$` 开头的 DAT 成员逐字节往返成立。游戏主程序里 `0x00445F60` 引用 `Point.dat`、`Mem.dat`、`File.dat`、`graphic.dat`；`0x0044D4D0` 打开 `Script.src`、`Text.dat`、`File.dat`；`0x0044C4A0` 引用 `archive.dat`。PAL.dll 的 `PalFileCreate` 为文件打开接口，具体表的使用逻辑在 Game.exe 中。

| 类型 | 数量 | 结构与新预览 | 编辑 |
| --- | ---: | --- | --- |
| `ARCHIVE.DAT`、`ARCHIVE_CN.DAT`、`ARCHIVE_TC.DAT` | 3 | `|` 分隔的 PAC 加载名单，每行一个名称 | 是 |
| `FILE.DAT` | 2 | 16 字节头 + 每条 64 字节 UTF-16LE 文件名；data 14,638 条，update 18,744 条；表头版本字节不同，原样保留 | 是 |
| `TEXT.DAT`、`TEXT2.DAT` | 3 | 12 字节魔数 + 4 字节条目数；逐条 32 位 ID + 零结尾 UTF-16LE 文本；分别 47,221、61,978、61,978 条 | 是 |
| `GRAPHIC.DAT`、`MEM.DAT`、`POINT.DAT` | 6 | 16 字节类型头 + 连续 32 位值；按 ID 显示十六进制值 | 是，修改值需自行核对引用 |
| `DEFAULT_FONT.DAT` | 1 | 字体字形与索引的二进制资源；显示类型和大小 | 否，尚无字形编码器 |

TEXT/FILE 以 `编号<TAB>JSON 字符串` 显示，例如 `00003\t"キャラ番号は２９迄"`。JSON 引号保留换行、引号和反斜线，便于安全编辑。TEXT 条目数不变，允许文字变长；PAC 回封会更新偏移。FILE 每条保持 64 字节、最多 32 个 UTF-16 码元。数值表以 `编号<TAB>0xXXXXXXXX` 表示，保留数量。`POINT.DAT` 的非哨兵值都是 `SCRIPT.SRC` 内的 4 字节对齐偏移：data 中 17 个 `0xFFFFFFFF` 哨兵，其余在范围内；update 中全部在范围内。

## 验证与输出

- 86 个 MIX、258 个 ANI、15 个 DAT 均有识别路径；14 个可编辑 DAT 的文本→原格式往返与原件逐字节一致，字体资源只读。
- 临时游戏副本中先后编辑 MIX、ANI、FILE.DAT、TEXT.DAT，输出 PAC 同时包含四处修改，原 PAC 逐字节不变。
- GUI 加载测试覆盖全部 DAT 的文字预览/编辑状态以及二进制 `SCRIPT.SRC` 的非乱码说明。
- `cargo test -p vnab-softpal --lib`、实盘测试、`cargo clippy -p vnab-softpal --all-targets -- -D warnings` 与 Release 构建通过。发布包附最新插件。
- 发布包为 `VisualNovelAsh-Bin-koikake-ANI-DAT.zip`（51,187,247 字节）；包内 `plugin/vnab_softpal.dll` 与本次 Release 构建的 SHA-256 均为 `FE5FF5409D8B00AB1CF18F4F91ADAC94D4AFE3E5620A81A198F27A08F39F392A`。

## 当前剩余边界

`SCRIPT.SRC` 是独立的 `Sv20` 编译剧情脚本，和 ANI、DAT 不同。它的 2 个文件仍只能查看类型信息并导出原件；要做到有意义的剧情脚本编辑，需继续还原虚拟机指令、跳转和与 TEXT/FILE/POINT 表的引用关系。`DEFAULT_FONT.DAT` 需还原字形编码后才能图形编辑。这两类目前明确标为不可编辑，避免生成无法运行的文件。
