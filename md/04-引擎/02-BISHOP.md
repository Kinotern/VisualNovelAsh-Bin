# BISHOP（bishop）

`vnab-bishop` 是 BISHOP（BSX / BSXScript 3.3）引擎插件：识别主程序与游戏布局、解析并**无损回封** `BSArc` v1/v2/v3 封包（`.bsa` / `.mod`）、解码 `BSS-Graphics` 与 `BSS-Composition` 图像（含图层面板）、线性反汇编 `bsxx.dat` 字节码并按“字节码段 MD5 不变”的约束回注译文、还原引擎原生的 8 槽 9 前缀 VFS 四段覆盖链路、解析 `cg.dat` / `scene.dat` / `bsxx.ini` / `bsxx.cfg` / 存档，最后导出 `vnab-port` v2 移植数据包。所有格式结论都标在原引擎 exe 的函数地址（RVA）上，运行期不加载游戏。

> 代码位置：`engines/bishop/src/`（相对仓库根；14 个 `.rs` 文件）

## 1. 插件定位、注册与识别

### 1.1 元信息与注册

| 项 | 值 | 出处 |
| --- | --- | --- |
| crate / 产物 | `vnab-bishop`，`crate-type = ["cdylib"]` | `engines/bishop/Cargo.toml:1-11` |
| `id()` / `name()` | `bishop` / `BISHOP` | `engines/bishop/src/engine.rs:33-39` |
| `description()` | BISHOP 引擎（BSArc 封包 / BSG 与分层图像 / BSXScript 3.3 脚本与译文 / CG 鉴赏 / 存档） | `engines/bishop/src/engine.rs:41-47` |
| 注册 | `register_engine!(BishopEngine)` | `engines/bishop/src/engine.rs:17` |
| 依赖要点 | `memmap2`（封包零拷贝）、`image` / `png`（标准图与 PNG 出入）、`rayon`（成员并行）、`serde` + `toml`（数据表与 `ext/` 元数据） | `engines/bishop/Cargo.toml:13-24` |
| 设置项 | 无按引擎设置；编码约定写在命令行说明里 | `engines/bishop/src/cmd/mod.rs:34-54` |

编码约定不是“猜出来的”，而是各格式写死的：`BSXScript 3.3` / `bsxx.ini` / `cg.dat` 原生 UTF-16LE，`BSArc` 名称与 `bsxx.cfg` 用 CP932，`scene.dat` 与 `define.bsa` 成员用 UTF-8（`engines/bishop/src/cmd/mod.rs:45-52`、`engines/bishop/src/data.rs:1-9`）。

### 1.2 识别证据

| 依据 | 实现 | 判据 |
| --- | --- | --- |
| `pe_evidence` | `engines/bishop/src/engine.rs:27-29,49-51` | `.rdata` 里**必须**有 `BSArc`，**并且**命中 `BSS-Graphics` / `BSS-Composition` / `BSXScript 3.3` 三者之一（`PE_REQUIRED` / `PE_CONFIRM`，`:20,22`）；不硬编码任何 exe 文件名 |
| `layout_evidence`（第一优先） | `engines/bishop/src/engine.rs:54-65` | 根目录 `bsxx.dat` 的前 16 字节能被 `bsx::probe_head` 认出（明文或整文件 `XOR 0xFF`），命中即返回 `BISHOP 脚本 bsxx.dat（XOR 0xFF 混淆）` |
| `layout_evidence`（回退） | `engines/bishop/src/engine.rs:67-84` | 扫描根目录（按名字排序）里的 `.bsa` / `.mod`，用 `bsa::probe_file` 只看 16 字节头，命中即返回 `BISHOP 封包 <名>（BSArc v3）` |
| `subdirs` | `engines/bishop/src/engine.rs:88-90` | `["bgm", "bgs", "movie", "graphics", "voice", "se", "define", "save", "cache"]` |
| 主程序定位 | `engines/bishop/src/game.rs:341-352` | 根目录 `.exe` 里第一个 `BishopEngine::matches_pe` 成立的，用来取文件名与架构（`PeInfo::arch_label`） |

`probe_head` 对前 8 字节做与引擎 `sub_4723A0` 相同的比较：`head[0..5]` 不分大小写等于 `BSArc`、`head[5] == 0`，`head[8..10]` 是版本、`head[10..12]` 是原始条目数（`engines/bishop/src/bsa.rs:119-131`）。两条目录判据都有反例测试：坏魔数的 `fake.bsa` 不算、混淆过的 `bsxx.dat` 算（`engines/bishop/src/engine.rs:139-163`）。

### 1.3 Support 表（原样）

`engines/bishop/src/engine.rs:100-108`：

| 类别 | 支持项 |
| --- | --- |
| archive | `.bsa`、`.mod`、`head("BSArc\0\0\0")` |
| audio | `.ogg`、`head("OggS")` |
| image | `.bsg`、`head("BSS-Graphics\0\0\0\0")`、`head("BSS-Composition\0")`、`.bmp`、`.png` |
| script | `bsxx.dat`、`head("BSXScript 3.3")`、`.cfg`、`.ini`、`cg.dat`、`scene.dat`、`.db`、`.layout` |
| video | `.mpg`、`<ffmpeg>` |

### 1.4 模块划分

| 模块 | 文件 | 职责 |
| --- | --- | --- |
| `bsa` | `bsa.rs` | `BSArc` v1/v2/v3 解析、目录栈展开、无损回封、索引缓存 |
| `bsg` | `bsg.rs` | `BSS-Graphics` 头与三种压缩、`BSS-Composition` 图层合成、重编码 |
| `bsx` | `bsx.rs` | `bsxx.dat` 头 / 7 张表 / 字节码反汇编 / MD5 |
| `data` | `data.rs` | `bsxx.ini`、`bsxx.cfg`、`cg.dat`、`scene.dat`、存档、纯 Rust MD5 |
| `game` | `game.rs` | 8 槽 9 前缀 VFS 四段链路、全局元数据 |
| `msg` | `msg.rs` | ◇◆ 双行译文导出 / 回注 |
| `browse` | `browse/mod.rs` | `Game` 实现、预览、工具菜单 |
| `viewer` / `port` / `cmd` | `viewer.rs` / `port.rs` / `cmd/` | 图库、移植包、命令行 |

## 2. 封包格式：`BSArc` v1 / v2 / v3

### 2.1 固定头（16 字节）

| 偏移 | 类型 | 含义 | 出处 |
| --- | --- | --- | --- |
| `0x00..0x08` | `char[8]` | `"BSArc\0\0\0"` | `engines/bishop/src/bsa.rs:24` |
| `0x08..0x0A` | `u16` | 版本 `1..=3`，其他一律报错 | `engines/bishop/src/bsa.rs:39-46` |
| `0x0A..0x0C` | `u16` | 原始索引条目数（含 `>dir` / `<` 标记） | `engines/bishop/src/bsa.rs:129` |
| `0x0C..0x10` | `u32` | 索引区起点，必须 `>= 16` 且 `<= 文件长度` | `engines/bishop/src/bsa.rs:159-164` |

数据区自 `0x10` 起紧凑排列，**无压缩、无加密**（`engines/bishop/src/bsa.rs:5`）；压缩只出现在成员自己的内容里（如 `BSS-Graphics` 的像素压缩）。

### 2.2 三个版本的索引差异

| 版本 | 索引行 | 目录标记 | 名称 | 出处 |
| --- | --- | --- | --- | --- |
| v1 | 40 B：`char name[32]` + `u32 offset` + `u32 size` | 禁止 | 定长 32 字节、CP932、NUL 结尾 | `engines/bishop/src/bsa.rs:209-222,255-256` |
| v2 | 同上 40 B | 支持 `>dir` 压栈 / `<` 弹栈 | 同上；逻辑路径由目录栈拼出 | `engines/bishop/src/bsa.rs:250-281` |
| v3 | 12 B：`u32 name_off` + `u32 offset` + `u32 size` | 支持 | 索引后紧跟 CP932 NUL 结尾名称池，`name_off` 是池内偏移 | `engines/bishop/src/bsa.rs:223-245` |

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 目录栈 | `>名字` 压栈、`<` 弹栈；弹出下溢、栈未闭合都报错；v1 出现标记报错 | `engines/bishop/src/bsa.rs:255-279` |
| 成员区间 | `offset + size <= 文件长度`，否则报错 | `engines/bishop/src/bsa.rs:267-275` |
| 条目数 | `u16`，上限 65 535 | `engines/bishop/src/bsa.rs:456-457` |
| v1/v2 名字 | CP932 ≤ 31 字节（第 32 字节要留给 NUL） | `engines/bishop/src/bsa.rs:446-453,493` |
| 索引缓存 | 严格归属 `engine/bishop/index`，并用 `write_bytes_for` 绑定源封包路径 | `engines/bishop/src/bsa.rs:26-27,287-340` |

### 2.3 VFS 键名与 `.link` 别名

封包成员的引擎逻辑键 = 文件名**自第一个 `.` 起截断**（`archive_member_key`，`engines/bishop/src/bsa.rs:133-140`，引擎 `sub_45F1E0`）；散目录里的文件则按**最后一个 `.`** 截断（`loose_member_key`，`engines/bishop/src/game.rs:552-558`，引擎 `sub_45F460`）。这条不对称很关键：`bu01f0011a.link` 的键是 `bu01f0011a`，而散文件 `bu01f0011a.png` 的键也是 `bu01f0011a`。

`.link` 别名文件（`is_link_file`，`engines/bishop/src/bsa.rs:142-146`）的内容是 CP932 的目标键名（去两端空白），**不在注册时立即解析**，而是等该槽三个阶段全部挂完再统一迭代，这样别名自动指向最终胜出的那一份（见 §5）。

### 2.4 读取与回封：逐字节一致

| 环节 | 实现 | 要点 |
| --- | --- | --- |
| 打开 | `Archive::open`（`engines/bishop/src/bsa.rs:150-183`） | `mmap` 只读；索引走磁盘缓存；展开后的 `Entry` 记 `path` / `file_name` / `raw_index` / `offset` / `size` |
| 读成员 | `raw_slice` / `read_raw`（`:193-203`） | 零拷贝切片，越界报错 |
| 回封 | `repack`（`engines/bishop/src/bsa.rs:357-387`） | 未改未删的成员沿用**原始 `raw_entries` 顺序、原始 CP932 名称与原始字节**，`>` / `<` 标记原样保留；0 改动时输出逐字节相同（测试 `:551-552`） |
| 新建 | `pack`（`engines/bishop/src/bsa.rs:347-350`） | 由扁平文件列表构造目录树，再从零写头、数据、索引 |
| 写入 | `write_archive_stream`（`:455-519`） | 先算全部偏移并校验 ≤ `u32`，再原子写：头 → 数据 → 索引（v3 先 12 B 表再名称池） |

## 3. 图像：`BSS-Graphics` 与 `BSS-Composition`

### 3.1 `BSS-Graphics`（64 字节头 + 像素）

| 偏移 | 类型 | 字段 | 说明 | 出处 |
| --- | --- | --- | --- | --- |
| `0x00..0x0D` | `char[13]` | 魔数 | `"BSS-Graphics\0"` | `engines/bishop/src/bsg.rs:62` |
| `0x10` | `u8` | `ver_flag` | 版本标志 | `:64` |
| `0x11` | `u8` | `sub_ver` | 次版本 | `:65` |
| `0x12..0x16` | `u32` | `unpacked_size` | 解压后字节数（= 像素数 × 通道数，逐图校验） | `:66,293-298` |
| `0x16..0x18` | `u16` | `width` | 宽 | `:67` |
| `0x18..0x1A` | `u16` | `height` | 高 | `:68` |
| `0x1A..0x1E` | `u32` | `align_tag` | 对齐标记 | `:69` |
| `0x20..0x22` | `i16` | `pos_x` | 画布 X 偏移 | `:71` |
| `0x22..0x24` | `i16` | `pos_y` | 画布 Y 偏移 | `:72` |
| `0x24..0x2A` | 3×`i16` | `rect_left/top/right` | 显示矩形 | `:73-75` |
| `0x2A..0x2C` | `i16` | `frame_height` | 帧高（纵向帧） | `:76` |
| `0x2D` | `u8` | `frame_count` | 纵向帧数 | `:78` |
| `0x30` | `u8` | `color_mode` | `0` = 32bpp BGRA、`1` = 24bpp BGR（补 `A=0xFF`）、`2` = 8bpp 索引/灰度 | `:80` |
| `0x31` | `u8` | `comp_mode` | `0` = Raw、`1` = 通道分离 PackBits RLE、`2` = 通道分离一阶差分 + 逃逸 LZ77 | `:82` |
| `0x32..0x36` | `u32` | `data_offset` | 像素数据起点 | `:83` |
| `0x36..0x3A` | `u32` | `data_size` | 像素数据长度 | `:84` |
| `0x3A..0x3E` | `u32` | `palette_offset` | 1024 B BGRA 调色板偏移（0 = 无） | `:85,305-308` |
| `0x3E` | `u8` | `transparency` | 引擎加载时 `opacity = 255 − transparency` | `:86,92-94` |
| `0x3F` | `u8` | `blend_mode` | `0` = 不透明覆盖、`2` = 标准 Alpha 混合 | `:88` |

像素按 Windows DIB **Bottom-Up**（底行在前）存放，转 `Frame` 时垂直翻转并统一成 RGBA8（`engines/bishop/src/bsg.rs:8-9`）。

### 3.2 `BSS-Composition`（32 字节头 + 顺序拼接的子图）

| 偏移 | 类型 | 字段 | 出处 |
| --- | --- | --- | --- |
| `0x00..0x10` | `char[16]` | `"BSS-Composition\0"` | `engines/bishop/src/bsg.rs:24,215` |
| `0x10` | `u8` | `reserved_10` | `:217` |
| `0x11` | `u8` | `layer_count` | `:218` |
| `0x12..0x16` | `u32` | `reserved_12` | `:219` |
| `0x16..0x18` | `i16` | `canvas_width` | `:220` |
| `0x18..0x1A` | `i16` | `canvas_height` | `:221` |
| `0x1A..0x20` | `[u8;6]` | `reserved_1a` | `:222` |

子图从 `+0x20` 起一个接一个，每个的跨度由 `block_span()` 算出（`data_offset + data_size` 与 `palette_offset + 1024` 取大，`engines/bishop/src/bsg.rs:96-106,263-278`）。

### 3.3 解码与合成入口

| 用途 | 函数 | 出处 |
| --- | --- | --- |
| 只解头（探测） | `bsg::probe` | `engines/bishop/src/bsg.rs:256-283` |
| 统一解码（单层 / 多层） | `bsg::decode` | `:346-355` |
| 单层像素 | `bsg::decode_bsg` | `:357` |
| 组合图层 | `bsg::decode_composition` | `:578` |
| RLE 通道 | `decode_rle_channel` | `:483` |
| 差分 + LZ77 通道 | `decode_lz_channel` | `:520` |
| 图层混合到画布 | `blit_rgba`（按 `opacity` 与 `blend_mode`） | `:719` |
| 重编码（保持原格式族） | `reencode_matching_original` | `:946-967` |

重编码策略：原图 `comp_mode == 0` 用 `encode_bsg_mode0`（Raw），其余用 `encode_bsg_mode1`（PackBits RLE）；原图是组合图时，若新图与原单层尺寸一致就保留原 `(pos_x,pos_y)`，否则按 `(0,0)` 打包成单层组合图（`engines/bishop/src/bsg.rs:946-967,839-905`）。也就是说，**原图是 Delta+LZ77 时重编码会换成 RLE**；只有完全没改动的成员才会原样搬进新封包。

## 4. 脚本与文本

### 4.1 `bsxx.dat` 容器（`BSXScript 3.3`）

```text
0x00        16 B 魔数 "BSXScript 3.3\0\0\0"（或整文件 XOR 0xFF 的取反形态）
0x00..0xA8  168 B 头 = 42 × u32
0xA8        系统变量绑定表：hdr[10] 项 × 8 B（sys_id u16 / scope u16 / var_idx u32）
code_off    字节码段 [code_off, code_off + code_size)
之后        7 张表的索引 + 池（UTF-16LE，NUL 结尾），表描述符在 hdr[14 + t*4]
```

（`engines/bishop/src/bsx.rs:1-14,21-26,187-267`）

| 头字段 | 含义 | 出处 |
| --- | --- | --- |
| `hdr[4]` / `hdr[5]` | 参数栈容量 / 临时寄存器容量 | `engines/bishop/src/bsx.rs:200-201` |
| `hdr[6]`…`hdr[9]` | 选项标志数 / 公有 / 私有 / 扩展变量数 | `:202-205` |
| `hdr[10]` | 系统变量绑定条数 | `:206` |
| `hdr[11]` / `hdr[12]` | 字节码起点 / 长度 | `:207-208` |
| `hdr[13]` | 正文标志数 | `:209` |

| 表号 | 内容 | 读取函数 |
| --- | --- | --- |
| Table 0 | 标签（名字 + 字节码偏移 + 脚本号…） | `read_label_table`（`:718`） |
| Table 1 | 资源名池 | `read_str_table`（`:736`） |
| Table 2 / 3 / 4 | 公有 / 私有 / 扩展变量名 | 同上 |
| Table 5 | 说话人 | 同上 |
| Table 6 | 正文与选项 | 同上 |

整文件混淆的处理很直接：`probe_head` 认出取反魔数就整份 `!b` 再解析，回封时按原状态再取反回来（`engines/bishop/src/bsx.rs:28-40,189-193`）。

### 4.2 指令集（`0x00..=0x41`）

`opcode_name`（`engines/bishop/src/bsx.rs:755-825`）给全部**已知**操作码起了助记符；反汇编器按操作码分类决定长度与载荷（`:291-430`）：

| 操作码 | 助记符 | 长度 / 载荷 |
| --- | --- | --- |
| `0x00` `0x01` `0x02` `0x0A` `0x0B` `0x1E..=0x32` `0x35` `0x37` `0x39` `0x3F` `0x40` `0x41` | `RESET` `EXIT_FORCE` `EXIT_ASK` `RET` `SP_RESET` `TEXT`/`SPRITE_LOAD`…`SE_LOOP` `WAIT` `STAGE_SWITCH` `LAYER_LOAD` `ATTACH` `STAGE_EXEC` `YIELD` | 1 字节，无载荷 |
| `0x03..=0x09` `0x34` `0x38` | `JMP_LABEL` `JMP` `JNZ` `JZ` `HOOK_OFF` `HOOK_ON` `CALL` `CHOICE_SHOW` `LABEL_ENTER` | `u32`（标签号或 PC） |
| `0x36` | `REPLAY_UNLOCK` | `i32` |
| `0x0C..=0x19` `0x3A..=0x3C` | `CMP_*` `MOV` `BIT_OR/AND/XOR` `ADD` `SUB` `MUL` `DIV` `MOD` `SHL` `SHR` | 18 字节：`u32 dst_tmp` + 两个操作数（`u16 kind` + `u32 value`） |
| `0x1A..=0x1C` `0x3D` | `NEG` `INC` `DEC` `BIT_NOT` | 12 字节：`u32 dst_tmp` + 一个操作数 |
| `0x1D` | `TEXT` | mode 0 旁白 6 B；mode 1 对话 10 B；mode 2 对话 + 语音表；mode 3 对话 + 语音表 + 扩展值 |
| `0x33` | `CHOICE_ADD` | 13 字节：`text_id` / `target_label` / `flag` |
| `0x3E` | `MULTI_AUDIO` | `u32 count` + `count` 个资源号 |

操作数的 `kind` 决定显示方式：`0x100` 立即数、`0x101` 十六进制、`0x102` 公有变量、`0x103` 私有变量、`0x104` 栈槽 `[sp+n]`、`0x105` 临时寄存器 `tN`、`0x106` 扩展变量（`engines/bishop/src/bsx.rs:526-537`）。私有字形两段：`U+E000..=U+E004`（`bsxx.ttf` 自带符号，如 ♥）与 `U+E040..=U+E0FF`（合成浊点假名，按 `(ch + 0x5000) & 0xFFFF` 还原，`engines/bishop/src/bsx.rs:159-185`）。

### 4.3 反汇编文本

`format_disasm` 输出带 `#!` 头的文本（`scr export` 写 `scr\txt\bsxx.txt`）：

```text
#! BSXScript 3.3 disassembly
#! code_size=… code_md5=… obfuscated=false insts=… labels=… speakers=… messages=…
L00_001:
  000000  LABEL_ENTER label[0]  #! L00_001
  000005  TEXT 1, t1  #! 「おはよう」
  00000F  RET
```

（格式取自 `engines/bishop/src/bsx.rs:473-524`；`#!` 后是标签名、资源名、变量名之类的注释）

回写时只重建 Table 5 / Table 6，字节码段零改动，因此 `code_md5`（`md5_hex(bytecode)`，`:285-289`）100% 保持——这是原版存档 `save/no%03d` 与 `save/common.dat` 只校验“字节码段 MD5”的前提（`engines/bishop/src/bsx.rs:7-9`、`engines/bishop/src/data.rs:634-660`）。

### 4.4 译文文本（◇◆ 双行）

编号映射是刻意可逆的：Table 5 说话人 `i` → 编号 `i + 1`、种类 `spk`；Table 6 正文 `j` → 编号 `speakers.len() + 1 + j`，种类按字节码归类为 `msg`（旁白，`0x1D mode=0`）/ `dlg`（对话，`0x1D mode=1..=3`）/ `sel`（选项，`0x33`）（`engines/bishop/src/msg.rs:1-11`、`engines/bishop/src/bsx.rs:137-157`）。真实样例（列表与 `//!` 注释来自 `engines/bishop/src/msg.rs:22-104`）：

```text
//! BISHOP BSXScript 3.3 (bsxx.dat)
//! code_md5=… speakers=… messages=…
//! ◇ 原文  ◆ 译文（请只修改 ◆ 行；保留 \A \B \n \b \m \s \r 与 U+E000..E004 符号）

//! === [Speakers / Table 5] ===
◇000001◇spk◇芳乃
◆000001◆spk◇芳乃

//! === [L00_001] ===
◇000002◇dlg◇「おはよう」
◆000002◆dlg◆「早上好」
◇000003◇msg◇（窓の外は雨）
◆000003◆msg◆（窗外在下雨）
```

导出按字节码**执行顺序**输出，并在尾段补齐任何未被字节码直接引用的 Table 6 条目，保证 100% 覆盖；`//!` 场景标签、说话人、语音与私有符号提示都是注释，回注时同时兼容旧式 `//` 注释（`engines/bishop/src/msg.rs:1-15`）。导入只改 Table 5/6，字节码不动（同文件头）。

### 4.5 脚本 → 预览 / port

预览侧把 `bsxx.dat` 直接反汇编成文本主体（带表格与大纲树，`engines/bishop/src/browse/mod.rs:573-580`）。移植侧没有 IR 层，而是按 `extract_message_refs()` 的执行序把字节码重建成“场景 / 台词 / 选项”（`engines/bishop/src/port.rs:251-303`）：

| port 概念 | 来源 | 出处 |
| --- | --- | --- |
| 场景 | `0x38 LABEL_ENTER` 切换的当前标签；空标签记为 `main` | `engines/bishop/src/port.rs:254-267` |
| 台词 | `0x1D` 的 `msg_id` → `strings.lines["m:<id>"]`，说话人 `spk_<NNN>` | `:269-284` |
| 选项 | `0x33` 的 `text_id` / `target_label` → `choice` 事件与 `goto` | `:286-301` |
| 变量 | Table 2/3/4 → `pub_<i>` / `priv_<i>` / `ext_<i>`（scope `system` / `game`） | `:240-249` |
| 语音 | `0x1D mode≥2` 的资源号，只绑定已导出的 voice 资源，避免悬空引用 | `:278-279` |

## 5. 虚拟路径与覆盖机制：8 槽 9 前缀的 VFS 四段链路

这是本插件最“还原引擎”的部分（`engines/bishop/src/game.rs:1-10`，对应 exe 的 `sub_4737F0` / `sub_45ED80` / `sub_45F1E0` / `sub_45F460` / `sub_45F740` / `sub_45F950` / `sub_4736F0`）。

### 5.1 槽位与前缀

| 槽 | 目录名 | 扫描前缀 | 出处 |
| --- | --- | --- | --- |
| 0 | `graphics` | `graphics` | `engines/bishop/src/game.rs:50-73` |
| 1 | `movie` | `movie` | 同上 |
| 2 | `bgm` | `bgm` | 同上 |
| 3 | `bgs` | `bgs` | 同上 |
| 4 | `voice` | `voice` | 同上 |
| 5 | `se` | `se` | 同上 |
| 6 | `define` | **`anm` + `define`**（共用槽） | 同上 |
| 7 | `embed` | `embed` | 同上 |

“8 槽 9 前缀”就来自槽 6 的两个前缀（`engines/bishop/src/game.rs:60-73`）。

### 5.2 四段链路

对每个槽、每个前缀，按固定三段注册，最后统一解析别名（`engines/bishop/src/game.rs:277-336`）：

| 段 | 内容 | 行为 |
| --- | --- | --- |
| Pass 0 | `%s*.bsa` | 基线层，先注册 |
| Pass 1 | `%s*.mod` | 补丁层，无条件覆盖 Pass 0 |
| Pass 2 | `%s*` 散目录（递归） | 最高优先级，无条件覆盖前两层 |
| 延迟段 | `.link` 别名 | 三段全部完成后多轮迭代解析，指向**最终生效**目标 |

覆盖优先级固定为 `散目录 > *.mod > *.bsa`（`engines/bishop/src/game.rs:8`）。每次注册都走 `register_entry`（`:599-621`）：把旧的 `active` 压进 `shadowed`（即 `override_chain`），并立即比较“当前来源与最初基线来源”的字节是否相同，写进 `update_same_as_base`——这一位决定预览是否要画红绿差异。

`.link` 的迭代解析（`resolve_deferred_links`，`engines/bishop/src/game.rs:623-656`）最多 16 轮以支持链式别名并防环；解析出来的条目把目标条目的 `active` / `shadowed` / `size` / `media` 全盘复制，另记 `link_target` 与 `link_origin`。测试用例覆盖了“`pic02.link` 自动指向被 `.mod` 覆盖后的 `pic01`”（`engines/bishop/src/game.rs:786-789`）。

```mermaid
graph TD
    S["槽 graphics / 前缀 graphics"] --> P0["Pass 0：graphics*.bsa"]
    P0 --> P1["Pass 1：graphics*.mod"]
    P1 --> P2["Pass 2：graphics* 散目录（递归）"]
    P2 --> D[".link 别名：延迟 16 轮迭代"]
    D --> M["slot_map：逻辑键 → VfsEntry"]
    M --> A["active（生效来源）"]
    M --> C["shadowed（覆盖链，按挂载先后）"]
    M --> B["update_same_as_base（是否与基线同内容）"]
```

### 5.3 键名规则与查询

| 规则 | 实现 | 出处 |
| --- | --- | --- |
| 逻辑键大小写**敏感**（引擎原生） | `BTreeMap<String, VfsEntry>` 直接 `get` | `engines/bishop/src/game.rs:460-462` |
| 封包成员键：首个 `.` 起截断 | `archive_member_key` | `engines/bishop/src/bsa.rs:133-140` |
| 散文件键：末个 `.` 起截断 | `loose_member_key` | `engines/bishop/src/game.rs:552-558` |
| 索引按文件名排序 | 保证挂载顺序确定，不受 `read_dir` 影响 | `engines/bishop/src/game.rs:252-254` |
| 已合并集合 | `merged_archives` / `merged_loose_dirs`，供虚拟路径模式去重隐藏 | `engines/bishop/src/game.rs:202-204,294,312` |

## 6. 资源视图与预览映射

### 6.1 `children`

| 位置 | 返回 | 出处 |
| --- | --- | --- |
| `Loc::Path(目录)` | `list_disk_dir`；虚拟路径开时隐藏已合并的 `.bsa` / `.mod` 与散目录 | `engines/bishop/src/browse/mod.rs:830-834` |
| `Loc::Path(封包文件)` | 按封包内原始 `>dir` 目录树展开（`list_archive_dir`） | `:835-842` |
| `Loc::Engine(BsaDirLoc)` | 原始封包树的某一层 | `:848-849` |
| `Loc::Engine(VfsDirLoc)` | 8 槽虚拟目录的某一层（`list_vfs_dir`） | `:850-851` |

### 6.2 `load` 与 `Body` 变体

`load` 分三条路：磁盘文件、封包成员（`BsaMemberLoc`）、VFS 条目（`VfsFileLoc`，附生效来源 / 覆盖链 / `.link` 目标 / 与基线的差异字节）（`engines/bishop/src/browse/mod.rs:864-918`）。`load_bytes_content`（`:432`）按内容分派：

| 内容 | `Body` | 备注 |
| --- | --- | --- |
| `.mpg` / `.mpeg` / `.wmv` / `.avi` / `.mp4` | `Body::Video` | 交给 FFmpeg 播放器，`bytes` 不占内存（`:437-449`） |
| `BSS-Graphics` | `Body::Image` | 附色彩格式、压缩算法、画布偏移、混合/不透明度（`:451-485`） |
| `BSS-Composition` | `Body::Layered` | 图层面板：显隐重新合成、单层像素经 `LayerSource` 回引擎（`:486-507`） |
| `.link` | `Body::Text` + `merged` | 目标键名一行，另附目标图的拼合预览（`:519-…`） |
| `bsxx.dat` | `Body::Text` + `Table` + 大纲树 | 反汇编 + 场景大纲 |
| `bsxx.cfg` / `bsxx.ini` / `cg.dat` / `scene.dat` / `.db` / `.layout` | `Body::Text` + `Table` | 键值表 / Grid 表 |
| `save/no*` / `common.dat` | `Body::Info` + 缩略图帧 | 显示字节码 MD5 是否匹配 |
| 其他 | 十六进制 `Body::Text` | 无签名约定的 |

### 6.3 图库：CG / 立绘 / 背景

| 书架 | 来源 | 规则 | 出处 |
| --- | --- | --- | --- |
| CG | 引擎原生 `cg.dat`（`CCGGallery` v1/v2） | 按角色分页、按分组展开全部多层差分；透明剥离 `*`（初始解锁标记）与 `:s` 后缀，再在 `graphics` 槽按最终胜出者解析 | `engines/bishop/src/viewer.rs:1-6` |
| 立绘 | VFS `graphics` 槽里的 `BSS-Composition` 多层组合图 | 按内容魔数识别，不按封包名或前缀猜；排除已归入 CG / 背景的键 | `engines/bishop/src/viewer.rs:4-6` |
| 背景 | `bsxx.cfg` 的 `[main window] bg signature` 声明的前缀 | 只列该前缀的图 | `engines/bishop/src/viewer.rs:7` |

索引元数据缓存在 `engine/bishop/gallery` 并绑定游戏根目录（`engines/bishop/src/viewer.rs:21-22`）。

### 6.4 存档列举

| 文件 | 结构 | 出处 |
| --- | --- | --- |
| `save/no000`…`no999`、`save/no-01` | 头部 32 字节 ASCII 十六进制 MD5（字节码段）→ 缩略图 + 元数据块（`thumb_w × thumb_h × 4 + 592`）→ VM 快照 | `engines/bishop/src/data.rs:634-660`、`engines/bishop/src/game.rs:720-727` |
| `save/common.dat` | 同样 32 字节 MD5 头 + 其余载荷（全局数据的负载原样） | `engines/bishop/src/data.rs:840-858` |

缩略图是标准 Windows DIB（Bottom-Up BGRA），解析时转成 Top-Down RGBA；尺寸由 `bsxx.cfg` 的 `[main window] width/height` 与 `thumbnail ratio` 推出（默认 128×96，`engines/bishop/src/data.rs:300-310,657-730`）。导出 TOML 时会写 `#! bytecode_md5_match = true/false`，直接告诉使用者这份存档是否还能被当前脚本认可（`:744-760`）。回写只替换元数据与缩略图，**尾部 VM 快照保持不变**（`:759-780`）。

## 7. 命令行

`vnab bishop [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`（`engines/bishop/src/cmd/mod.rs:1,207-238`）：

| 命令 | 子命令 | 作用 | 代码位置 |
| --- | --- | --- | --- |
| `info` | — | 主程序特征、标题、分辨率、脚本 MD5、VFS 槽与封包统计 | `cmd/mod.rs:496` |
| `pak` | `list` | 列成员 | `cmd/mod.rs:635` |
| `pak` | `extract` | 解包（保留原始目录树） | `cmd/mod.rs:662` |
| `pak` | `pack` | 回封（`--sync` 同步新增/删除） | `cmd/mod.rs:708` |
| `pak` | `build` | 从目录从零建包（`--version 1/2/3`，默认 3） | `cmd/mod.rs:812` |
| `scr` | `export` / `import` | 反汇编导出 / 校验回写（保持字节码 MD5） | `cmd/mod.rs:829,842` |
| `msg` | `export` / `import` | ◇◆ 译文导出 / MD5 不变回注 | `cmd/mod.rs:863,877` |
| `pic` | `export` | 导出 PNG 到 `pic\png\<封包>\` | `cmd/mod.rs:901` |
| `pic` | `convert` | `fix_finish` 的 PNG 按原 BSG 格式转回 `pic\new\` | `cmd/mod.rs:961` |
| `pic` | `import` | 用 `pic\new` 替换并回封 | `cmd/mod.rs:1013` |
| `pic` | `gallery` / `viewer` | 图库清单（`--export` 导出到 `gallery\{sprite,cg,other}\`）/ GUI 查看器 | `cmd/mod.rs:1067`、`:232` |
| `audio` | `export` | 导出标准 OGG 到 `audio\raw\<封包>\` | `cmd/mod.rs:1106` |
| `save` | `export` / `import` | 存档元数据 TOML（`--thumb` 导出 128×96 PNG）/ 回写 | `cmd/mod.rs:1162,1213` |
| `data` | `export` | `bsxx.ini` / `bsxx.cfg` / `cg.dat` / `scene.dat` → TOML | `cmd/mod.rs:1252` |

关键选项：`pak build` 必须给 `目录` 与 `输出路径`（`cmd/mod.rs:102-113`）；`pic convert --only 封包/成员` 支持大小写不敏感匹配（`:142-149`）；`save` 的 `--only` 按文件名过滤（`:184-197`）。

`port.rs` 输出（`engines/bishop/src/port.rs:1,100-380`）：

| 位置 | 内容 |
| --- | --- |
| `manifest.toml` | 标题（`bsxx.ini`）、分辨率（`bsxx.cfg`）、`engine_version` = `bsxx.dat` 魔数、`player_names` = 主角姓/名、入口场景 |
| 资源 | 8 槽逐键导出：图像一律转 PNG（记录 `offset` 或 `canvas`），`bgm` / `bgs` / `se` / `voice` → `.ogg`，`movie` → `.mpg`，`define` / `embed` → `.bin`；id 形如 `graphics/<键>`，重名自动加 `_1`、`_2` 后缀 |
| 场景 / `lines` / `strings` | 由字节码执行序重建（见 §4.5） |
| `gallery` | `cg.dat` 的页/组 → `cg_pNN_gNNN`，`scene.dat` → 回想条目 |
| `ext/bishop/meta.toml` | exe 名与架构、`mutex_name`、主角姓名、`bsxx_obfuscated`、`bsxx_code_md5`、字体与 EUDC 字体、每个封包的版本/成员数/被覆盖数、各 VFS 槽条目数 |

## 8. 已知限制与未实现项

| 限制 | 表现 | 出处 |
| --- | --- | --- |
| BSArc v1 无目录 | v1 遇到 `>dir` / `<` 直接报错；建包时含 `/` 的路径也拒绝 | `engines/bishop/src/bsa.rs:255-256,399-412` |
| v1/v2 名称上限 | CP932 ≤ 31 字节，超长报错（v3 无此限） | `engines/bishop/src/bsa.rs:446-453,493` |
| 条目数上限 | `u16` 上限 65 535，超出报错 | `engines/bishop/src/bsa.rs:456-457` |
| 未知版本 | 版本号不是 1/2/3 一律报错，不猜 | `engines/bishop/src/bsa.rs:39-46` |
| `.link` 链式上限 | 迭代最多 16 轮，超出后仍未解析的别名不进 VFS | `engines/bishop/src/game.rs:623-656` |
| BSG 重编码压缩族 | 只实现 Raw 与 PackBits RLE 两种编码；原图是 Delta+LZ77 时重编码会换成 RLE（解码端三种都支持） | `engines/bishop/src/bsg.rs:346-355,839-905,946-967` |
| 组合图重编码 | 只能产单层组合图：原组合图多层时会被压成一层 | `engines/bishop/src/bsg.rs:955-965` |
| 未知操作码 | 反汇编遇到 `0x00..=0x41` 以外的操作码或未知 `0x1D mode` 直接报错，不跳过 | `engines/bishop/src/bsx.rs:427-430,291-430` |
| 存档 VM 快照 | 只重建元数据与缩略图，尾部 VM 快照原样保留（不解释其内容） | `engines/bishop/src/data.rs:759-780` |
| 缩略图尺寸依赖配置 | 缺 `bsxx.cfg` 分辨率或 `thumbnail ratio` 时无法确定缩略图宽高，校验/回写报错 | `engines/bishop/src/data.rs:690-706,780` |
| `cg.dat` v1 | 没有 `thumb_id`，组缩略图只能取首变体合成 | `engines/bishop/src/data.rs:352-360` |
| 移植包前置条件 | 必须给 `--lang`（无编码→语言映射），且必须有 `bsxx.cfg` 分辨率 | `engines/bishop/src/port.rs:52-60` |
| 入口场景 | 必须能从字节码里找出至少一个 `LABEL_ENTER` 场景，否则报错 | `engines/bishop/src/port.rs:306-328` |
| 无 IR 保真层 | 移植包按字节码重建场景/台词，不提供 `ir/`（BISHOP 没有独立 IR 模块） | `engines/bishop/src/lib.rs:12-22` |
