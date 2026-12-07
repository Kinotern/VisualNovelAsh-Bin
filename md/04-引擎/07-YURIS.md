# YU-RIS（yuris）

`vnab-yuris` 是 YU-RIS 引擎插件：识别（含加壳发行版的 overlay 检测）、解析 `YPF` 封包并按版本还原索引布局、用“产品名 CRC32”派生脚本密钥、反汇编 `YSTB` 字节码与 7 张数据表、导出 ◇◆ 翻译文本、解码 `YCG` 图片、还原 8 类虚拟路径与 `update*.ypf` 覆盖、读写 `YSSD` 存档与 `yscfg.dat` / `yssfs.dat`，并按框架（ERIS）自己的定义整理立绘 / CG 图库、导出 `vnab-port` v2 移植数据包。

> 代码位置：`engines/yuris/src/`（相对仓库根；31 个 `.rs` 文件）

## 1. 插件定位、注册与识别

### 1.1 元信息与注册

| 项 | 值 | 出处 |
| --- | --- | --- |
| crate / 产物 | `vnab-yuris`，`crate-type = ["cdylib"]` | `engines/yuris/Cargo.toml:1-11` |
| `id()` / `name()` | `yuris` / `YU-RIS` | `engines/yuris/src/engine.rs:29-35` |
| `description()` | YU-RIS 引擎（YPF 封包 / 脚本与数据表 / 翻译文本 / 图片 / 虚拟路径 / 存档 / 立绘与 CG） | `engines/yuris/src/engine.rs:37-43` |
| 注册 | `register_engine!(YurisEngine)` | `engines/yuris/src/engine.rs:19` |
| 依赖要点 | `flate2`（zlib）、`snap`（Snappy）、`image`（PNG/JPG/BMP/GIF/WebP）、`memmap2`、`serde` + `toml`（数据表文本） | `engines/yuris/Cargo.toml:13-24` |
| 设置项 | 无按引擎设置（`settings()` 返回空表，编码走全局设置） | `engines/yuris/src/browse/mod.rs:32-34` |

### 1.2 识别证据

| 依据 | 实现 | 判据 |
| --- | --- | --- |
| `pe_evidence` | `engines/yuris/src/engine.rs:45-47` | exe **本体或各段之后附加的本体**（加壳发行版）里同时能查到 `ysbin\yst%05d.ybn` 与 `ysbin\yst_list.ybn`：前者是脚本文件名格式、后者是脚本清单名（`PE_MARKERS`，`:21-23`）；`pe.has(m)‖pe.overlay_has(m)`，两者都试 |
| `layout_evidence` | `engines/yuris/src/engine.rs:49-60` | 根目录有 `yscfg.dat`（`CONFIG = config::FILES[0]`，`:26`、`engines/yuris/src/config.rs:117`）**且**能列出至少一个 `.ypf`，返回 `yscfg.dat 和封包 <名>（YPF）` |
| `subdirs` | `engines/yuris/src/engine.rs:62-64` | `["pac"]`（exe 里写死：根目录和这个子目录才找封包，`engines/yuris/src/game.rs:37`） |
| exe 里的其他信息 | `engines/yuris/src/exe.rs:267-340` | 产品名（脚本密钥素材）、`YS_BIN/#148` 授权密钥资源、双字节字符表；按文件元数据缓存 |

封包发现顺序严格照引擎：根目录 + 下一层 `pac`，`update1.ypf`…`update9.ypf` 按序号最后装（越大越后装、越优先）；`pac/pac/*.ypf` 与 `other/*.ypf` 不算（`engines/yuris/src/game.rs:62-95`，测试 `:1142-1155`）。

### 1.3 Support 表（原样）

`engines/yuris/src/engine.rs:74-82`：

| 类别 | 支持项 |
| --- | --- |
| archive | `.ypf` |
| audio | `.ogg`、`.wav` |
| image | `.ycg`、`.png`、`.jpg`、`.bmp`、`.gif`、`.webp` |
| script | `.ybn` |
| video | `.ymv`、`<ffmpeg>` |

### 1.4 模块划分

| 模块 | 文件 | 职责 |
| --- | --- | --- |
| `ypf` | `ypf.rs` | 封包头 / 索引 / 名称换位 / 校验 / 修复块 / 回封与新建 |
| `script` | `script.rs` | `YSTB` 四段容器与密钥派生 |
| `asm` / `expr` / `flow` | `asm.rs` / `expr.rs` / `flow.rs` | 反汇编 ↔ 汇编、表达式、字符串流向分类 |
| `tables` | `tables.rs` | `YSCM`/`YSER`/`YSTD`/`YSTL`/`YSLB`/`YSVR`/`YSCF` 与 TOML |
| `eris` / `assets` | `eris.rs` / `assets.rs` | 框架定义（目录 / 立绘 / CG / 音乐）与虚拟路径 |
| `images` / `movies` / `save` / `config` | 同名文件 | YCG、YMV、YSSD、`yscfg.dat`/`yssfs.dat` |
| `msg` / `ir` / `port` | 同名文件 | 译文、IR、移植包 |
| `browse` / `cmd` / `viewer` | `browse/`、`cmd/`、`viewer.rs` | 浏览后端、命令行、图库 |

模块清单见 `engines/yuris/src/lib.rs`。

## 2. 封包格式：YPF

### 2.1 头部与索引

```text
0x00  4 B  'YPF\0'
0x04  u32  版本
0x08  u32  项数
0x0C  u32  索引末（含这 32 字节头）
0x10  16 B 保留（原样写回）
0x20  项 × 项数
之后   数据区（成员存的字节，可跟一个修复块）
```

（`engines/yuris/src/ypf.rs:1-17`；解析 `Index::parse`，`:230-269`；写回 `Index::build`，`:271-299`）

| 项字段 | 类型 | 含义 | 出处 |
| --- | --- | --- | --- |
| 名字哈希 | `u32` | 按布局是 MurmurHash2 或 CRC32，解析时**逐个核对**，不符即报错 | `engines/yuris/src/ypf.rs:241-265`、`:105-120` |
| 名字长度 | `u8` | 存的是 `!长度` 再过一个换位表（`Swaps::swap`，自反） | `engines/yuris/src/ypf.rs:43-79,238` |
| 名字 | `[u8; 长度]` | 每个字节异或布局里的 `key`；目录分隔用 `\` | `engines/yuris/src/ypf.rs:239,307-309` |
| 类型 | `u8` | 按扩展名编（`kind_of`：`bmp`=1、`png`=2、`jpg`=3、`gif`=4、`wav`=5、`ogg`=6、`psd`=7、`ycg`=8、`psb`=9、`webp`=10、其余 0） | `engines/yuris/src/ypf.rs:1028-1042` |
| 压缩标志 | `u8` | 只能 0/1；为 0 时 `size == stored` 必须成立 | `engines/yuris/src/ypf.rs:255-258` |
| 原长 / 存长 | `u32` ×2 | 解压后长度 / 存下来的长度 | 同上 |
| 位置 | `u32` 或 `u64` | 由布局的 `wide` 决定；必须 ≥ 索引末且不越界 | `engines/yuris/src/ypf.rs:243-262` |
| 数据校验 | `u32` | 按布局是 MurmurHash2 或 Adler-32 | `engines/yuris/src/ypf.rs:112-120` |

### 2.2 索引布局按版本查表

引擎把索引布局编译进 exe，因此必须按版本号查（`Layout::of`，`engines/yuris/src/ypf.rs:130-151`），没有核实过的版本直接报错：

| 版本 | 名字换位表 | 位置宽度 | 名字哈希 / 数据校验 | 名字异或值 |
| --- | --- | --- | --- | --- |
| `0x1C7`、`0x1CE` | `Middle`（455–494 版） | `u32` | CRC32 / Adler-32 | `0xFF` |
| `0x1E2`、`0x1EE` | `Middle` | `u64` | MurmurHash2 / MurmurHash2 | `0xFF` |
| `0x1F4` | `Late`（554–555 版） | `u64` | MurmurHash2 / MurmurHash2 | `0xFF ^ 0x36` |

另有两处硬约束：版本 `< 0xEA` 引擎自己也不认（`MIN_VERSION`，`engines/yuris/src/ypf.rs:37`）；`0x1E2` 与 `0x1EE` 完全一样、`0x1C7` 与 `0x1CE` 完全一样（`:131-133`）。

### 2.3 压缩与修复块

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 压缩算法 | `Codec::Zlib` 或裸 Snappy 块，**整个游戏一种**（引擎编译选定）；看 `0x1F4` 之前的版本可直接按 zlib 猜，之后必须靠解压验证 | `engines/yuris/src/ypf.rs:152-167,192-203` |
| 修复块 | 紧跟在成员数据后：`u32 块长(=1024)` + `u32 块数` + 每块 `u16`（CRC32 低 16 位）+ 1024 字节的异或奇偶块 | `engines/yuris/src/ypf.rs:39,312-330` |
| 修复块识别 | 按“块长、块数、总长”判断数据后面是否真有修复块 | `engines/yuris/src/ypf.rs:333-…` |
| 校验 | 读取时可用 `verify` 复核数据校验；坏块可用修复块恢复，恢复不了就拒绝 | `engines/yuris/src/ypf.rs:777-789` |

### 2.4 读取与回封：逐字节一致

| 环节 | 实现 | 要点 |
| --- | --- | --- |
| 打开 | `Archive::open`（`engines/yuris/src/ypf.rs:664-687`） | `mmap` + 索引缓存（`engine/yuris/index`） |
| 读成员 | `stored` / `read_checked` / `read`（`:705-744`） | 先给原始存盘字节，再按 `Codec` 解压并核对原长 |
| 回封 | `stage_repack` / `repack`（`:820-875`） | 未改动的成员（连同修复块与成员之间的空隙）原样搬；全都没改时写出逐字节相同（模块说明 `:17`） |
| 增删 | `stage_mutate` / `mutate`（`:876-1027`） | 增删成员后重算偏移与索引 |
| 新建 | `create_with`（`:1050-1082`） | 逐成员编码名字、按需压缩、按需追加修复块 |
| 原子性 | `StagedRepack::commit` / `Drop`（`:625-660`） | 先写临时文件，提交时原子替换，放弃时清理 |

```mermaid
graph TD
    A["YPF 头：版本 / 项数 / 索引末"] --> B["Layout::of(版本)"]
    B --> C["换位表还原名字长度<br/>名字逐字节 ^ key"]
    C --> D["按布局选哈希算法<br/>逐个核对名字哈希"]
    D --> E["成员：packed ? 解压 : 原样"]
    E --> F["修复块：块长 / 块数 / 每块 CRC16 / 奇偶块"]
    E --> G["回封：未改动成员原样搬<br/>0 改动 = 逐字节相同"]
```

## 3. 图片：`YCG` 与标准位图

### 3.1 `YCG` 结构

```text
'YCG\0'  u32 宽  u32 高  u32 位深(=32)  u32 方法  …  @32 原长1  @36 存长1  …  @48 原长2  @52 存长2  @56 数据
方法：0 原样、1 zlib、2 Snappy、3 WebP。像素 BGRA，上下两段分开存（两个线程各解一段）。
```

（`engines/yuris/src/images.rs:1-11`；头部解析 `ycg_head`，`:138-146`）

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 尺寸上限 | 宽、高都 ≤ `0x2000`（引擎 `0x4251A0` 的硬限） | `engines/yuris/src/images.rs:141-144` |
| 位深 | 只支持 32 | `engines/yuris/src/images.rs:145` |
| 分段 | 两段的原长之和必须等于 `宽×高×4` | `engines/yuris/src/images.rs:230-240` |
| 通道序 | 方法 0–2 解出来是 BGRA，逐像素交换 R/B；方法 3（WebP）本来就是 RGBA，不交换 | `engines/yuris/src/images.rs:243-246` |
| 方法 1 | zlib 解码后长度必须等于该段原长 | `engines/yuris/src/images.rs:102-137` |
| 方法 2 | 裸 Snappy，先核对解压长度再解 | 同上 |
| 方法 3 | 每段是一张无损 WebP | 同上 |

### 3.2 解码与编码入口

| 用途 | 函数 | 出处 |
| --- | --- | --- |
| 按签名认格式 | `images::detect` | `engines/yuris/src/images.rs:62-79` |
| 只取尺寸 | `images::size` | `:81-88` |
| 统一解码 | `images::decode` → `decode_ycg` | `:90-100`、`:226-250` |
| 编成 YCG（保持原头的压缩方法、更新两段长度） | `encode_ycg` | `:266-330` |
| 编成 PNG | `to_png` | `:331-343` |
| 按原格式写回（含 8 位 BMP 调色板路径） | `encode_like` / `encode_bmp8` | `:403-…`、`:351-…` |
| 结构化检视报告 | `images::inspect` | `:163-224` |

YU-RIS 的 `YCG` 是**单帧**格式；差分是图库层的概念：CG 鉴赏的一格里有多张图（框架 `es.CGMODE.*` 定义），打开时按格展示（见 §6.3）。

## 4. 脚本与文本

### 4.1 `YSTB` 容器与密钥派生

```text
0x00  4 B  'YSTB'
0x04  u32  版本
0x08  u32  指令数
0x0C  4×u32 四段长度（指令 / 参数 / 数据 / 行号）
0x1C  u32  保留
指令：u8 命令  u8 参数个数  u16 标志          （每条 4 字节）
参数：u16 形参序号  u8 值类型  u8 赋值运算  u32 长度  u32 偏移（在数据段里）  （每条 12 字节）
行号：每条指令一个 u32
```

（`engines/yuris/src/script.rs:1-10`；四段范围校验 `sections`，`:74-91`）

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 加密 | 四段**各自从头**用 4 字节密钥循环异或；加密与解密是同一操作 | `engines/yuris/src/script.rs:93-101` |
| 密钥 | `crc32(产品名)` 的 4 字节**大端** | `engines/yuris/src/script.rs:308-311` |
| 产品名从哪来 | exe 里编译进去的产品名字符串（指针后的那个字符串；加壳版从 overlay 里的本体找） | `engines/yuris/src/exe.rs:1-3,61-80` |
| 候选优先级 | `--product` > exe 里的产品名 > `YS_BIN/#148` 授权密钥 > 从脚本明文反推 | `engines/yuris/src/script.rs:224-301` |
| 明文反推 | 编译器从头排数据，第一个参数的偏移字段总是 0，密文即密钥本身（参数段每 12 字节一个，偏移正好落在密钥周期上） | `engines/yuris/src/script.rs:204-222` |
| 校验 | 密钥对不对不看“解出来像不像”，而是看全部脚本：命令都在 `ysc.ybn` 里、参数个数匹配、有数据的参数都落在数据段内 | `engines/yuris/src/script.rs:176-202` |

`script.rs` 的密钥校验失败信息会明确要求 `--product`（`engines/yuris/src/script.rs:255-300`），`game.rs` 里还实现了“GUI 设置或命令行动态覆盖产品名、无需重开游戏”（`engines/yuris/src/game.rs:373-410`）。

### 4.2 可编辑文本（反汇编）

```text
.version 555
.encoding cp932

LABEL es.SND                        ; 这里是 ysl.ybn 里的标签
    3  GOSUB #:s="es.SND", PINT:i=21, PSTR2:s="voice001"
    4  WORD| 「こんにちは」
    4  RETURNCODE codes=[1 0]
    9  IF cond:i=@1000 == 5, else=L12, end=L15
```

（`engines/yuris/src/asm.rs:1-20`）

| 约定 | 说明 | 出处 |
| --- | --- | --- |
| 行首数字 | 源文件行号（来自脚本的行号段） | `engines/yuris/src/asm.rs:14-15` |
| 指令名 / 形参名 | 来自 `ysc.ybn`；没有名字的命令写 `op42`，没有名字的形参写 `#0`、`#1` | 同上 |
| 值类型 | `i` 整数、`f` 浮点、`s` 字符串、`r` 字符串引用、`t` 未写类型 | 同上 |
| 台词 | `WORD| 文本`，文本一直到行尾 | 同上 |
| 跳转 | `IF`/`ELSE`/`IFBLEND`/`LOOP` 的目标写成 `L数字`，标号在目标指令前单独一行 | `engines/yuris/src/asm.rs:16-18,36` |
| 编回核对 | 反汇编时就编回来核对，编不回原样的直接报错 | `engines/yuris/src/asm.rs:19-20` |

### 4.3 数据表

`ysbin` 里脚本之外还有 7 张表，都按前 4 字节认（`engines/yuris/src/tables.rs:172-185`）：

| 魔数 | 表 | 内容 |
| --- | --- | --- |
| `YSCM` | 命令定义 | 命令名 + 形参（`kind` 取值方式 / `rule` 检查种类）+ 37 条系统错误信息 + 256 字节键表 |
| `YSER` | 错误信息 | `u32 编号` + 字符串 |
| `YSTD` | 脚本统计 | 变量数 / 文本数 |
| `YSTL` | 脚本清单 | 脚本文件项（`list_flags` 决定是否多一个字段） |
| `YSLB` | 标签 | 标签名 + 脚本号 + 指令号 + 跳转上下文 + 256 桶索引 |
| `YSVR` | 变量 | 变量定义（`storage` 决定是否多一个存储类） |
| `YSCF` | 设置 | 引擎选项 |

文本形式是 TOML，导出时就核对“读回后逐字节相同”，对不上的不给文本（`engines/yuris/src/tables.rs:1-10`、`to_text` `:474`、`compile` `:571`）。

### 4.4 翻译文本（◇◆ 双行）

第一段写明格式与读取编码，缺了或格式号不对就报错（`engines/yuris/src/msg.rs:22-23,152`）。真实样例来自模块说明与导出实现（`engines/yuris/src/msg.rs:3-12,480-481`）：

```text
//! format = 2, encoding = cp932
//! \n 换行  \c 等点击  \p 翻页 …
◇00000000◇name◇ユリナ
◆00000000◇name◇尤莉娜
◇00000001◇msg◇「おはよう\nございます」
◆00000001◆msg◆译文
//! GOSUB ES.SEL.SET
◇00000002◇str◇はい
◆00000002◆str◆译文
```

| 种类 | 脚本里的写法 | 取哪一段 | 出处 |
| --- | --- | --- | --- |
| `msg` | 连着的 `WORD`（正文）与 `_`（插进正文的式子） | 整句；控制符写成 `\n` `\c` `\p` `\t` `\xHH`，其他式子写成 `{1}` `{2}…`（开头注释说明各是什么），可移动、增减 | `engines/yuris/src/msg.rs:15-17`、`engines/yuris/src/chars.rs:1-20` |
| `name` | 正文开头的说话人（框架里定义的名字 + 标记） | 名字（标记不动） | `engines/yuris/src/msg.rs:18` |
| `str` | 其余指令参数里给人看的字符串（`Class::Text`） | 引号里的 | `engines/yuris/src/msg.rs:19` |
| `raw` | 看不出用途的字符串（`Class::Unknown`） | 引号里的；改了才写，没改的保持原字节 | `engines/yuris/src/msg.rs:20` |

“给人看的 / 文件名 / 看不出”由跨全部脚本的数据流决定，不看字符串长相（`engines/yuris/src/flow.rs:1-20`）：流到显示类形参（`_`、`DIALOG` 的 `STR`、`CAPTION`、`MENU`/`TRAY` 的 `NAME`…）的算 `Text`；流到 `FILE` 类、标签、`ID` 类的算 `Keep`，换编码时字节不变。控制符表是引擎内置的 256 项字符表（`$T(n)`，编号随版本，`engines/yuris/src/chars.rs:1-10`）。

### 4.5 脚本 → IR → port

`ir::to_ir` 把脚本转成 `vnab_core::ir` 的通用指令（`engines/yuris/src/ir.rs`），port 侧再按框架定义接成场景（`engines/yuris/src/port.rs:1-10`）：

| 步骤 | 依据 | 出处 |
| --- | --- | --- |
| 起始标签 | 引擎从 `SYSTEM_START` 开始执行（555/554/494/482/455/462 各版 exe 都只有这一处该字符串） | `engines/yuris/src/port.rs:30-33` |
| 框架目录 | `es.SND`（通道范围→目录）、`es.SP.CG.SET`/`es.SP.ST.SET`/`es.SP.ECG.SET`（种类→目录）、`es.CGMODE.CG.SET` | `engines/yuris/src/eris.rs:1-14` |
| 人名 / 目录 / 鉴赏 | 全部来自框架自己的脚本定义，不认任何具体游戏的文件名 | 同上 |
| 表达不了的命令 | 写 `native`；效果已由核心事件表达的也留 `native` 并标 `core = true` | `engines/yuris/src/port.rs:1-6` |
| 无依据的不写 | 图在哪一层、放几遍不知道的声音、变量存在哪 → 进 `unresolved` | 同上，`:552,876-903` |

## 5. 虚拟路径与覆盖机制

把全部封包（含 `update*.ypf`）和散文件看成一棵树，按引擎规则找资源（`engines/yuris/src/assets.rs:1-10`）：

| 规则 | 说明 | 出处 |
| --- | --- | --- |
| 规范化 | 小写、`\`、折叠 `.` 与 `..`；开头 `:` 表示从根算；跑出根返回 `None` | `engines/yuris/src/assets.rs:44-63` |
| 覆盖 | 同名时后装的 `update1..9.ypf` 里的那份是先前那份的 update（引擎用它）；其他封包之间重名是错误 104150 | `engines/yuris/src/assets.rs:3-6`、`engines/yuris/src/ypf.rs:1-17` |
| 散文件 vs 封包 | 由 `yscfg.ybn` 决定（没有它引擎启动不了，错误 104060） | `engines/yuris/src/assets.rs:6`、`engines/yuris/src/tables.rs`（`YSCF` 解析） |
| 省略扩展名 | 按 `yscfg.ybn` 里的次序试（图 / 声音各一套） | `engines/yuris/src/assets.rs:7`、`engines/yuris/src/tables.rs`（`IMAGE_EXTS` / `SOUND_EXTS`） |
| 版本差异 | 455/462 恒定先查散文件；482/494 读入 9 个选项但不读 `options[6..7]`；554/555 按 `options[6..7]` 决定 | `engines/yuris/src/version.rs:1-14` |

顶栏“虚拟路径”开着时，游戏根节点直接是合并后的树，进入其下的磁盘子目录（如 `pac/` 里还有非封包的散文件）时隐藏已合并的封包避免重复（`engines/yuris/src/browse/mod.rs:131-144`）。

## 6. 资源视图与预览映射

### 6.1 `children`

| 位置 | 返回 | 出处 |
| --- | --- | --- |
| `Loc::Path(root)` 且虚拟路径开 | `tree::vfs_items(game, "")` | `engines/yuris/src/browse/mod.rs:134` |
| `Loc::Path(目录)` | `list_dir`（虚拟路径开时隐藏已合并封包） | `:135` |
| `Loc::Path(封包)` | `tree::archive_items`：按封包内目录树展开 | `:136` |
| `Loc::Engine(YurisLoc::Dir)` | 封包内某一层 | `:139` |
| `Loc::Engine(YurisLoc::Vfs)` | 虚拟路径某一层 | `:140` |

### 6.2 `load` 与 `Body` 变体

`load` 直接交给 `content::load`（`engines/yuris/src/browse/mod.rs:151-153`），种类按内容认（`Kind`，`engines/yuris/src/ops.rs:20-36`）：

| 内容 | `Body` | 备注 | 出处 |
| --- | --- | --- | --- |
| `YCG` / PNG / JPG / BMP / GIF / WebP | `Body::Image` | YCG 单帧 | `engines/yuris/src/browse/content.rs:265` |
| `YMV`（多帧） | `Body::Animation { frames, anim }` | 带独立播放程序的动画 | `engines/yuris/src/browse/content.rs:302` |
| OGG / WAV | `Body::Audio` | 宿主解码 | `:275,280` |
| `YSTB` 脚本 / 数据表 | `Body::Text`（带 `Table` 与结构树） | 反汇编 + 场景/标签大纲 | `:340,433,448` |
| 存档 / 设置文本 | `Body::Text` | `save.toml`、`yscfg.dat` 文本 | `:498,505` |
| 其他 | 十六进制 `Body::Text` | 只读开头 | `:196,350` |

预览的“存储方式”一行会同时报**封包级压缩**（`Codec`）与**内容级压缩**（如 YCG 的 zlib/Snappy/WebP），两者用 `+` 连接（`engines/yuris/src/browse/content.rs:35-52`）。

### 6.3 立绘 / CG 划分与差分

| 书架 | 来源 | 分组规则 | 出处 |
| --- | --- | --- | --- |
| CG 鉴赏 | 框架的 `es.CGMODE.*` 定义 | 一格一项，里面是该格的各张差分；找不到的也列出来，打开时报错 | `engines/yuris/src/viewer.rs:1-6` |
| 立绘 / 事件 CG / 背景 | 框架目录表 `ES.FOLDER.DEFINE` 里那几个目录（`STAND` / `EV` / `BG`） | 一级是子目录、二级是最里层目录，变体是里面的图 | 同上 |
| 其他图 | 剩余图片 | 按所在目录；没有目录表的游戏全部按目录列 | `engines/yuris/src/viewer.rs:6` |

合成辅助用 `vnab_kit::frame` 的 `over_background` / `trimmed`（`engines/yuris/src/viewer.rs:27`）。图库只供浏览：`--render` 才会把图写到 `gallery\{sprite,cg,other}\`（`engines/yuris/src/cmd/mod.rs:1615`）。

### 6.4 存档列举与设置文件

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 存档格式 | `YSSD`，版本固定 480，1024 个槽位索引（0 = 没有）；块种类 0 变量 / 1 图片 / 2 一组变量；编号 1024 是内存存档（500 个内嵌 YSSD） | `engines/yuris/src/save.rs:1-20` |
| 存档位置 | `yssfs.dat` 的第 21 个 `u32`；没有该文件就是 `<游戏目录>\save`；放在别处要用 exe 里的公司名/游戏名拼路径，读不出来就要在命令后面写明 | `engines/yuris/src/cmd/sav.rs:20-45` |
| 压缩 | 存档里不写算法：zlib 自带 Adler-32，解得开且长度对就是 zlib，否则按 Snappy | `engines/yuris/src/save.rs:14-18,47-56` |
| 导出 | `save.toml`（只写非 0 / 非空串的变量）、`<编号>.png`、`mem\<槽>\` | `engines/yuris/src/save.rs:19-20` |
| 设置文件 | `yscfg.dat` / `yssfs.dat` 都是 32 个 `u32`、固定 128 字节；文本形式是 TOML，读回逐字节相同 | `engines/yuris/src/config.rs:1-15,117` |

## 7. 命令行

`vnab yuris [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`，全局选项 `--product`（产品名；默认从 exe 读，读不到或对不上才要写，`engines/yuris/src/cmd/mod.rs:87-91`）。分派入口 `engines/yuris/src/cmd/mod.rs:209-235`：

| 命令 | 子命令 | 作用 | 代码位置 |
| --- | --- | --- | --- |
| `info` | — | 版本、密钥、虚拟路径规则、各封包 | `cmd/mod.rs:701` |
| `pak` | `list` | 列成员 | `cmd/mod.rs:856` |
| `pak` | `extract` | 解包（`--skip-audio`、`--only`、`--under`） | `cmd/mod.rs:987` |
| `pak` | `pack` | 回封到 `archive\out\`（连同 `.ypf.toml` 记录） | `cmd/mod.rs:1040` |
| `scr` | `export` | 脚本、数据表导出文本（`--raw` 不写资源出处注释） | `cmd/mod.rs:1122` |
| `scr` | `import` | `scr\wk`、`data\wk` 写回并回封 | `cmd/mod.rs:1402` |
| `msg` | `export` / `import` | ◇◆ 译文导出 / 回注 | `engines/yuris/src/cmd/msg.rs` |
| `save` | `export` / `import` | 存档解成变量、图片、内存存档 / 压回 | `engines/yuris/src/cmd/sav.rs:15-31` |
| `cfg` | `export` / `import` | `yscfg.dat` / `yssfs.dat` 导出文本 / 写回 | `engines/yuris/src/cmd/cfg.rs` |
| `pic` | `export` | 图片导出 PNG | `cmd/mod.rs:1451` |
| `pic` | `convert` | `pic\fix_finish` 的 PNG 按原格式转回 | `cmd/mod.rs:1527` |
| `pic` | `import` | 用 `pic\new` 替换并回封 | `cmd/mod.rs:1556` |
| `pic` | `gallery` | 图库清单（`--render` 写到 `gallery\`） | `cmd/mod.rs:1615` |
| `pic` | `viewer` | 立绘查看器 GUI（`--orig` 只看原图） | `engines/yuris/src/browse/mod.rs:257` 之前的 `viewer` 分支 |

`port.rs` 输出（`engines/yuris/src/port.rs:775-921`）：

| 位置 | 内容 |
| --- | --- |
| `manifest.toml` | 画面尺寸（来自 `yscfg`）、标题、`engine_version` = 版本号、入口场景（默认 `SYSTEM_START`）、`source_lang` |
| 资源 | 按虚拟路径导出一份（有 update 的只导 update）；图片 PNG、声音/影片原样 |
| `gallery` | `cg_groups`（框架 `es.CGMODE` 的格）、`replays`（框架的场景标签）、`music`（音乐别名 → 资源） |
| `lines` / `characters` / `variables` | 台词、人物（名字按语言）、变量（scope 记为 `unknown`，因为脚本里看不出来） |
| `unresolved` | 鉴赏与音乐里找不到的定义项（带出处，如 `gallery:cg/3`） |
| `ext/yuris/engine.toml` | `script_key`（十六进制）、`version`、`encoding`、`folders`、`voice_folders`、`sprite_folders`、`image_extensions`、`sound_extensions` |
| `ext/yuris/scripts.toml` | 每个脚本的场景 ↔ 源文件路径 |
| `ext/yuris/commands.toml` / `labels.toml` / `variables.toml` / `exe.toml` | 命令表（含形参 `kind`/`rule`）、标签（名字 + 原字节十六进制）、变量、exe 产品名等 |

## 8. 已知限制与未实现项

| 限制 | 表现 | 出处 |
| --- | --- | --- |
| 未核实版本 | `Layout::of` 只认 `0x1C7` / `0x1CE` / `0x1E2` / `0x1EE` / `0x1F4`，其他版本直接报错 | `engines/yuris/src/ypf.rs:130-151` |
| 过老版本 | `< 0xEA` 引擎本身也不认 | `engines/yuris/src/ypf.rs:37,236-237` |
| 索引必须精确读完 | 多出或少读一个字节都报错，不自洽修补 | `engines/yuris/src/ypf.rs:266-268` |
| 4 GB 上限 | 窄版本的位置字段是 `u32`，封包超 4 GB 无法写回 | `engines/yuris/src/ypf.rs:282-289` |
| 压缩算法不由封包标注 | 老版本可按 zlib 猜，`0x1F4` 之后必须靠解压验证，猜不出时显示“未知” | `engines/yuris/src/ypf.rs:192-203` |
| 脚本密钥候选歧义 | exe 里有多个产品名 / 授权密钥都能解开时报错，要求 `--product` | `engines/yuris/src/script.rs:286-293` |
| 脚本被改过 | 无法从明文反推密钥时报错（“脚本被改过：用 --product 写明产品名”） | `engines/yuris/src/script.rs:211-222` |
| 编不回的文本 | 反汇编时就核对编回逐字节，编不回的文件只能当二进制处理 | `engines/yuris/src/asm.rs:19-20`、`engines/yuris/src/tables.rs:1-10` |
| 存档压缩算法推断 | 按 zlib→Snappy 的顺序试，两者都解不开时报错 | `engines/yuris/src/save.rs:47-56` |
| 存档位置 | `yssfs.dat` 指向自定义目录时，要用 exe 里的公司名/游戏名拼路径，读不出来就必须在命令里写明 | `engines/yuris/src/cmd/sav.rs:20-45` |
| 字符表必须匹配版本 | 版本变量编号对不上时报错，不硬猜 | `engines/yuris/src/chars.rs:28-40` |
| 移植包的不确定项 | 图在哪一层、放几遍不知道的声音、变量存在哪 → 只进 `unresolved`，不写 | `engines/yuris/src/port.rs:1-6,552` |
| 立绘合成 | 不做“身体 + 表情”推断：立绘按框架目录分组，变体就是目录里的图 | `engines/yuris/src/viewer.rs:1-6` |
| 虚拟路径重名 | 非 update 封包之间重名是引擎错误 104150；工具侧只做唯一匹配，歧义进 `unresolved` | `engines/yuris/src/assets.rs:3-6` |
