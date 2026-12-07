# BGI / Ethornell 引擎插件（`bgi`）

`vnab-bgi` 是 vnab 里体量最大的引擎插件：ARC 封包、DSC/BSE/SDC 压缩封装、CBG v1/v2/MT 图像、`BF_Movie` 动画、`bw` 音频、v1 编译脚本与 `._bp` 紧凑脚本、◇◆ 双行翻译、`.gdb`/`.sud`/BSI/ANMDEF 数据表、图库查看器与移植导出都在这里。以下按格式族逐层拆解，结论只来自源码。

> 代码位置：`engines/bgi/src/lib.rs`、`engines/bgi/src/engine.rs`
# 插件定位、注册与识别

插件以「静态链接 + inventory 注册」进入宿主，`BgiEngine` 是零尺寸结构体，状态全在 `Game`（`BgiGame` / `BgiData`）里；识别走「PE 特征串优先、目录结构兜底」两级证据。

> 代码位置：`engines/bgi/src/engine.rs:14-137`
## 1.1 模块划分

| 模块 | 职责 |
| --- | --- |
| `arc.rs` | ARC1 / ARC2 / `HUNEXGGEFA10` 解析、探测、无损与增量回封、从零打包 |
| `codec.rs` | BGI PRNG、MSB/LSB 位流、加权霍夫曼、DSC / BSE / SDC 三层封装 |
| `images.rs` / `bm.rs` | CBG v1 / v2 / `CompressedBG_MT`、原始位图、BMP、PNG；`BF_Movie` 帧序列 |
| `audio.rs` | `bw  ` / `hw  ` 容器、Ogg Vorbis / PCM16 解包与回封、WAV `smpl` 循环块 |
| `script/*` / `msg.rs` / `ir.rs` | v1 与 `._bp` 反汇编汇编、指令表、双 VM 分析、◇◆ 翻译、无损 IR |
| `data.rs` | GDB / BSI / ANMDEF / ScenarioDB / StringsDB / BWEF / SUD 的 TOML 双向转换 |
| `browse/*` / `viewer.rs` | `Game` 实现、原生虚拟路径树、图库三层货架与差分合成 |
| `port.rs` / `cmd/*` | `vnab-port` v2 导出；命令树与中英帮助对照表 |
## 1.2 注册与入口

| 步骤 | 代码 |
| --- | --- |
| 声明引擎 | `pub struct BgiEngine;`（`engine.rs:15-16`） |
| 注册 | `register_engine!(BgiEngine);`（`engine.rs:18`） |
| 宏展开 | `inventory::submit!(Plugin(&e))` + `#[unsafe(no_mangle)] pub unsafe extern "C" fn vnab_plugin(...)` + 测试用 `PLUGIN`（`crates/vnab-core/src/engine.rs:390-409`） |
| 枚举 | `engines()` 合并 inventory 与已加载插件并按 `id` 排序（`crates/vnab-core/src/engine.rs:412-418`） |
| 插件自检 | 合成 4×4 CBG v1 + ARC2 封包跑 `plugin::verify::verify`，验证跨 ABI 往返（`lib.rs:36-57`） |
## 1.3 `Engine` 实现要点

| 方法 | 实现 | 位置 |
| --- | --- | --- |
| `id` / `name` | `"bgi"` / `"BGI / Ethornell"` | `engine.rs:33-39` |
| `description` | `tr!` 双语单行简介 | `engine.rs:41-47` |
| `pe_evidence` | `Self::matches_pe(pe)` | `engine.rs:49-51` |
| `layout_evidence` | 扫根目录 + `Archive`/`archive`/`data`/`Data`，取首个通过 `arc::probe_file` 的 `.arc` | `engine.rs:53-84` |
| `subdirs` | `&["archive", "data", "userdata"]` | `engine.rs:86-88` |
| `open` / `open_task` | `BgiGame::open` / `open_task` | `engine.rs:90-96` |
| `support` / `run` / `help` / `menu` | 见 §1.5；`cmd::run` / `TOOL.help()` / `cmd::menu()` | `engine.rs:98-136` |
| `supersedes` | 未覆盖 → 默认 `None` | `crates/vnab-core/src/engine.rs:84-87` |
## 1.4 识别证据

| 证据 | 判据 | 位置 |
| --- | --- | --- |
| PE 必需串 | `b"CompressedBG___"` | `engine.rs:21` |
| PE 确认串（任一） | `b"DSC FORMAT 1.00"`、`b"Buriko General Interpreter"`、`b"Ethornell"` | `engine.rs:22` |
| PE 判定式 | `pe.has(PE_REQUIRED) && PE_CONFIRM.iter().any(\|m\| pe.has(m))` | `engine.rs:27-29` |
| 目录判据 | 读前 16 字节判魔数，再核对 `16 + count × record_size ≤ 文件长度` | `engine.rs:61-83`、`arc.rs:91-111` |
| 反例保护 | 非 BGI 的 `.arc`（如 `LINK000…`）不匹配；写入合法 ARC2 后立即命中 | `engine.rs:155-172` |
| `subdirs` | 选中这三个子目录时向上归一化到父目录识别 | `engine.rs:86-88` |
| `supersedes` | 无（不声明取代任何旧引擎） | — |

`layout_evidence` 每个候选目录命中第一个 `.arc` 就跳出两层循环，返回的是「证据样例」而非清单（`engine.rs:68-82`）。
## 1.5 `Support` 支持表（原文）

| 类型 | 格式 |
| --- | --- |
| 封包 | `.arc`、`head("PackFile    ")`、`head("BURIKO ARC20")`、`head("HUNEXGGEFA10")`、`head("DSC FORMAT 1.00")`、`head("BSE 1.0")`、`head("SDC FORMAT 1.00")` |
| 音频 | `head("bw  ")`、`.ogg`、`.wav` |
| 图片 | `head("CompressedBG___")`、`head("CompressedBG_MT")`、`head("BF_Movie")`、`.png`、`.bmp` |
| 脚本 | `head("BurikoCompiledScriptVer1.00")`、`._bp`、`._bs`、`.gdb`、`head("BURIKO GDB 3.00")`、`.sud`、`._bsi`、`head("ANMDEF")`、`head("bwef    ")` |
| 视频 | `.mp4`、`.mpg`、`.wmv`、`.avi`、`<ffmpeg>` |

该表由 `support_section()` 渲染并比对 `docs/support.md`（`crates/vnab-core/src/engine.rs:426-437`、`engine.rs:143-152`）。两处小差异：`images.rs:6` 注释提到 TGA 透传，`Support` 未列 `.tga`；`._bsi` 只在脚本行，数据表另由 `data::detect` 按扩展名判定（`data.rs:99-101`）。
# ARC 封包（ARC1 / ARC2 / Hunex）

封包是「12 字节魔数 + u32 成员数 + 定长条目表 + 连续数据区」三段结构，三种版本只差魔数与条目尺寸；偏移相对「索引结束位置」。

> 代码位置：`engines/bgi/src/arc.rs:18-88`、`arc.rs:377-412`、`arc.rs:201-266`
## 2.1 版本参数

| 版本 | 魔数（12 B） | `record_size` | `name_size` | `label` | `short_label` |
| --- | --- | --- | --- | --- | --- |
| `Arc1` | `PackFile    ` | 32 | 16 | `PackFile (ARC1)` | `ARC1` |
| `Arc2` | `BURIKO ARC20` | 128 | 96 | `BURIKO ARC20` | `ARC2` |
| `HunexArc2` | `HUNEXGGEFA10` | 128 | 96 | `HUNEXGGEFA10` | `Hunex` |

`parse_magic` 按 ARC2 → ARC1 → Hunex 顺序比较前 12 字节（`arc.rs:75-87`）。
## 2.2 头部与条目字段表

| 偏移 | 大小 | 字段 | 说明 |
| --- | --- | --- | --- |
| `0x00` | 12 | magic | 三种魔数之一 |
| `0x0C` | 4 | count | `u32` 小端，成员数 |

条目（第 `i` 条位于 `16 + i × record_size`）：

| 记录内偏移 | ARC1 | ARC2 / Hunex | 字段 | 说明 |
| --- | --- | --- | --- | --- |
| `0x00` | 16 | 96 | name | CP932 字节，首个 `0x00` 截断，`raw_name` 整字段保留 |
| `16` / `96` | 4 | 4 | offset | 相对 `base = 16 + count × record_size` |
| `20` / `100` | 4 | 4 | size | 成员字节数 |
| `24` / `104` | 8 | 24 | reserved | 未解析，回封时原样复制 |

解析即完成越界校验：`abs = base + rel`，要求 `abs + size ≤ 文件长度`（`arc.rs:403-409`）；`probe_file` 用同一判据（`arc.rs:108-110`）。
## 2.3 Hunex 变体差异

| 项 | ARC2 | Hunex |
| --- | --- | --- |
| 魔数 | `BURIKO ARC20` | `HUNEXGGEFA10` |
| 记录尺寸 / 文件名字段 | 128 / 96 | 相同（`arc.rs:41-54` 两分支合并） |
| 偏移语义、保留字节 | 同上 | 同上（`arc.rs:377-412` 无版本分支） |
| 盘上区分 | 无 | 仅魔数不同，`label()` 区分显示（`arc.rs:57-63`） |
## 2.4 文件名、索引与加密

| 主题 | 事实 | 位置 |
| --- | --- | --- |
| 写名字 | `encoding::encode(name, Cp932)`；CP932 失败且非 ARC1 时回退原始 UTF-8 字节；超 `name_size` 报错 | `arc.rs:366-375` |
| 读名字 | 先试 UTF-8，再按 `SHIFT_JIS`（CP932） | `arc.rs:396-402` |
| 名字归一 | `\` → `/` 且转小写（`norm_member_key`）；`find` 首次查询惰性建 `HashMap` | `arc.rs:268-270`、`arc.rs:174-183` |
| 索引 | 无哈希、无校验、无压缩，定长条目线性表 | `arc.rs:377-412` |
| 加密 / 混淆 | 封包层无。`arc.rs` 不出现 PRNG 或加解密；只可能在成员内部套 DSC/BSE/SDC（见 §3） | `arc.rs:1-16` |
| 重名成员 | 允许；`by_member` 后挂载覆盖前挂载，`occurrences` 记覆盖链 | `game.rs:344-360` |
## 2.5 读取路径
`Archive::open` 只读 `File` + `memmap2::Mmap` 后解析索引（`arc.rs:135-143`）；`raw_slice` / `head` 直接切 mmap 不解封装（`arc.rs:146-160`）；`find` 归一名后 O(1) 查表（`arc.rs:174-183`）；`read_unwrapped` 走 `codec::unwrap_layer` 返回 `(字节, Wrapper)`（`arc.rs:168-170`）；`probe_file` 只读 16 字节加索引边界，用于识别（`arc.rs:91-111`）。
## 2.6 回封逐字节一致策略

| 步 | 细节 | 位置 |
| --- | --- | --- |
| 1 | 以原封包为基底：只替换 / 删除 / 追加指定成员，其余 `raw_slice` 流式复制 | `arc.rs:251-263` |
| 2 | 条目记录优先复制 `raw_name` 与 `reserved`，只重写 offset/size | `arc.rs:225-232` |
| 3 | 相对偏移按输出顺序累加，要求 `≤ u32::MAX` | `arc.rs:224-238` |
| 4 | `atomic_write` 原子落盘 | `arc.rs:191-198` |
| 5 | `repack_incremental`：`out` 存在且底包指纹一致则累积改写，否则重置基线 | `arc.rs:273-332` |
| 6 | 重命名前显式 `drop(base)` 释放 mmap（Windows 句柄）；`pack_new` 从零打包同样原子落盘 | `arc.rs:326-328`、`arc.rs:335-364` |

边界：未改动成员的**内容**逐字节保留，索引除 `count` 与重算后的 `offset/size` 外沿用原字节；但原封包若在成员间有对齐填充或非连续布局，回封不会复现（`arc.rs:201-266` 无填充复制逻辑）。测试只断言成员字节与增量语义（`arc.rs:418-483`），不断言整文件哈希。
# 压缩与图像编解码

`codec.rs` 提供三种外层封装与两套加权霍夫曼，`images.rs` 在其上实现四种 BGI 位图格式；封装可层叠，最多展开 8 层。

> 代码位置：`engines/bgi/src/codec.rs`、`engines/bgi/src/images.rs`

## 3.1 共用原语

| 原语 | 内容 | 位置 |
| --- | --- | --- |
| `Generator` / `crypt_bytes` | 32 位 LCG（`next_u15()` 返回高 16 位掩 `0x7FFF`，`next_byte()` 取低 8 位）与逐字节模 256 加解密 | `codec.rs:78-111` |
| `read_uleb32` / `write_uleb32` | 最多 5 字节 ULEB128 | `codec.rs:113-138` |
| `MsbBitReader/Writer`、`LsbBitReader/Writer` | MSB 优先（DSC、CBG v1/v2、BM）、LSB 优先（`CompressedBG_MT`） | `codec.rs:140-328` |
| `WeightedHuffman` | `V1` 两次都从 0 扫最小权重，`V2` 第 `which` 次从 `which+1` 扫，`sum >= total` 收根；`decode_msb`/`decode_lsb` 先查 8 位前缀表再逐位下钻 | `codec.rs:356-463` |
| `Wrapper` | 记录封装链（`Dsc([u8;32])` / `Bse([u8;16])` / `Sdc{seed,trailing}`）与 `_unwrap.toml` 清单 | `codec.rs:493-654` |
## 3.2 DSC（`DSC FORMAT 1.00\0`）

| 偏移 | 大小 | 字段 | 说明 |
| --- | --- | --- | --- |
| `0x00` | 16 | magic | `DSC FORMAT 1.00\0` |
| `0x10` | 4 | seed | 码长表异或用的 PRNG 初值 |
| `0x14` | 4 | output_size | 解压后字节数（上限 512 MiB） |
| `0x18` | 4 | tokens | 符号流个数 |
| `0x1C` | 4 | reserved | 不读不写，随 `WrapperLayer::Dsc` 保留 |
| `0x20` | 512 | 码长表 | 512 个符号的码长，已与 PRNG 字节异或 |
| `0x220` | — | 位流 | MSB 优先 |

解压流程（`decode_dsc_stream`，`codec.rs:1194-1304`）：① 校验魔数与长度、读三个头部字段（`1195-1203`）；② 512 项码长逐字节减 PRNG 得 `depth`，`depth == 0` 视为未用，`> 32` 报错（`1204-1214`）；③ `tokens == 0 && output_size == 0` 视为空流（`1215-1217`）；④ 按 `(depth, sym)` 升序生成**规范码**，进位式递增并补 `DscNode::Branch`，末端写 `Leaf`，节点数组固定 1152（`1219-1252`）；⑤ 建 256 项 MSB 前缀表（`1253-1267`）；⑥ 主循环：`sym < 256` 输出字面量，否则 `dist = read_bits(12) + 2`、`count = (sym & 255) + 2`，从 `out[len-dist]` 复制（`1268-1297`）；⑦ 校验 `out.len() == output_size`（`1298-1303`）。

因此回溯窗口 **2..4098**、单次长度 **2..257**（`codec.rs:1289-1291`）。编码方向有个必须知道的事实：`encode_dsc` 只写 256 个 8 位定长字面码（`depths[..256].fill(8)`），payload 原样接在 544 字节头后（`codec.rs:1327-1333`）——**编码器不做 LZ 匹配**，保「可解、无损、头可控」，不保压缩率。
## 3.3 BSE（`BSE 1.0` / `BSE 1.01`）

| 偏移 | 大小 | 字段 | 说明 |
| --- | --- | --- | --- |
| `0x00` | 8 | magic | `BSE 1.` 前缀 |
| `0x08` | 2 | version | `0x100` / `0x101`，其它报「不支持的 BSE 版本」 |
| `0x0A` | 2 | — | 不读，随头原样保留 |
| `0x0C` | 4 | key | 变换密钥 |
| `0x10` | 64 | 受保护头 | `bse_transform` 加 / 解扰 |
| `0x50` | — | 明文载荷 | 直接跟随 |

`bse_transform`（`codec.rs:1337-1371`）每轮取 `dst = next_key() & 63`（线性探测避重）、`rot = next_key() & 7`、方向位 `next_key() & 1`、密钥字节 `next_key() as u8`：编码先旋转再加，解码先减再反旋转，`done[64]` 保证每位置只处理一次。递推为 `val = ((signed·a as u32 as i32) >> shift) + signed·b + c ^ xor`，`key = val.rotate_right(16)`（`codec.rs:1343-1350`）：

| 版本 | `a` | `shift` | `b` | `c` | `xor` |
| --- | --- | --- | --- | --- | --- |
| `0x100` | 257 | 8 | 97 | 23 | `0xA6CD9B75` |
| `0x101` | 127 | 7 | 83 | 53 | `0xB97A7E5C` |

回封要求载荷 ≥ 64 字节（`codec.rs:1390`）。
## 3.4 SDC（`SDC FORMAT 1.00\0`）

| 偏移 | 大小 | 字段 | 说明 |
| --- | --- | --- | --- |
| `0x00` | 16 | magic | `SDC FORMAT 1.00\0` |
| `0x10` | 4 | seed | 加解密 PRNG 初值 |
| `0x14` | 4 | packed_size | 加密流长度 |
| `0x18` | 4 | output_size | 解压后长度 |
| `0x1C` | 2 | sum | 加密流字节和（`u16` 回绕） |
| `0x1E` | 2 | xor | 加密流字节异或 |
| `0x20` | `packed_size` | 加密流 | 先减 `next_u15() as u8` 再解 LZ |
| 之后 | 余下 | trailing | 原样保留 |

校验对象是**加密后**的字节（`codec.rs:1431-1439`），随后整体减法解密再解 LZ77（`codec.rs:1440-1465`）：

| 控制字节 | 条件 | 长度 | 距离 |
| --- | --- | --- | --- |
| `ctl < 0x80` | 字面量 | `ctl + 1`（1..128） | — |
| `ctl & 0x80` | 回溯 | `((ctl >> 3) & 0x0F) + 2`（2..17） | `((ctl & 7) << 8) + low + 2`（2..2057） |

`encode_sdc` 用 4096 项双字节哈希链贪心匹配：窗口 4096、搜索截断 `pos - 2049`、最长匹配 17、字面段上限 128（`codec.rs:1477-1543`），最后加法加密并写 sum/xor（`codec.rs:1546-1558`）。

| 项 | DSC 1.00 | BSE 1.0 / 1.01 | SDC 1.00 |
| --- | --- | --- | --- |
| 最小长度 | 544 | 80 | 32 |
| 头大小 | 32 + 512 码长表 | 16（+64 受保护头） | 32 |
| 加密 | 否（仅码长表异或） | 是（64 字节置换） | 是（整流加密） |
| 校验 | 无 | 无 | sum + xor |
| 压缩率 | 高 | 1:1 | 高 |
| 实现 | `codec.rs:1194-1335` | `codec.rs:1337-1401` | `codec.rs:1403-1559` |
## 3.5 CBG v1 / v2（`CompressedBG___\0`）

| 偏移 | 大小 | 字段 |
| --- | --- | --- |
| `0x00` | 16 | magic `CompressedBG___\0` |
| `0x10` | 2 | width（`u16`） |
| `0x12` | 2 | height（`u16`） |
| `0x14` | 2 | bpp（8 / 16 / 24 / 32；编码写 4 字节但高 2 字节为 0） |
| `0x16` | 4 | 未解析（非零告警，`images.rs:297-305`） |
| `0x1A` | 2 | 原点标志（1 = 有 `(ox, oy)`） |
| `0x1C` / `0x1E` | 2 / 2 | ox / oy |
| `0x20` | 4 | 中间 RLE 长度（霍夫曼解出的字节数） |
| `0x24` | 4 | 表加密种子 |
| `0x28` | 4 | 元数据表长度（加密后） |
| `0x2C` / `0x2D` | 1 / 1 | 表校验 sum / xor |
| `0x2E` | 2 | 版本（1 = v1，2 = v2） |
| `0x30` | `enc_len` | 加密元数据表，其后是位流 |

v1 解码（`images.rs:743-759`）：`verify_cbg_table` 用 `crypt_bytes(seed, false)` 解表并核对 sum/xor（`images.rs:715-733`）→ 256 个 ULEB 权重建 `WeightOrder::V1` 树 → MSB 解出 `intermediate` 字节 → `decode_zero_rle`（字面段与零段交替，段长 ULEB128，`images.rs:583-601`）→ `undo_avg_predictor`（左上均值预测逆运算，`images.rs:546-561`）→ BGR 转 RGBA。

v2 共用 48 字节头，元数据表前 128 字节是量化表（前 64 亮度、后 64 色度），其余为 8×8 AAN DCT 帧数据：

| 层次 | 结构 | 位置 |
| --- | --- | --- |
| DC / AC 权重 | 16 项与 176 项 ULEB128（`符号 = 类别 << 4 \| 零游程`） | `images.rs:1085-1088` |
| 行偏移表 | `rows + (bpp==32)` 个 `u32`，32bpp 时末项指向 Alpha 流 | `images.rs:1089-1108` |
| 行条 | 列掩码 + ULEB 系数个数 + DC 位流（字节对齐）+ AC 位流（字节对齐） | `images.rs:1114-1152` |
| 系数 | 每块 64 个 `i16`，按 `ZIGZAG` 重排；`code == 15` 为 16 个零，`code == 0` 结束块 | `images.rs:25-28`、`images.rs:1135-1151` |
| 反变换 | `aan_1d` → `idct_block`，输出 `((int >> 3) + 128)` clamp 0..255 | `images.rs:954-988` |
| 色彩 | 单分量为灰度，三分量为 YCbCr（1.402 / -0.34414 / 0.71414 / 1.772） | `images.rs:1158-1178` |

Alpha 两条支路（`images.rs:990-1074`）：模式 1 是「位标志 + 二维 LZ 回溯」，token 低 6 位为 `x`（>31 减 64）、次 3 位为 `y`（非 0 减 8）、高位段为长度减 3，距离 `-(x + y·stride)`；模式 2 是「霍夫曼（`WeightOrder::V2`）+ 8×8 块掩码」，每块 64 字节逐行拷贝。编码侧保留模板量化表，`encode_v2_frame` 支持块级差分与 alpha 模式 1（`images.rs:1257-1301`、`images.rs:1349-1549`）。
## 3.6 `CompressedBG_MT\0`（多线程条带）

| 偏移 | 大小 | 字段 |
| --- | --- | --- |
| `0x00` | 16 | magic `CompressedBG_MT\0` |
| `0x10` | 4 | width（`u32`） |
| `0x14` | 4 | height（`u32`） |
| `0x18` | 4 | strip_h（条带行数） |
| `0x1C` | 4 | bpp（8 / 24 / 32） |
| `0x20` | 16 | 未解析 / 保留（`images.rs:360-369`） |
| `0x30` | `strips × 4` | 每条带起始偏移（末条带结束取文件长度） |

每个条带是一段独立流：`u32 rle_len` + 256 个 ULEB128 权重 + **LSB** 位流。解码用 `rayon` 并行（`images.rs:846-865`），每条带 `decode_lsb` → `decode_zero_rle` → 条带内 `undo_avg_predictor`，最后拼接转 RGBA；编码默认条带 60 行，模板存在时沿用（`images.rs:874-882`）。
## 3.7 原始位图与位深矩阵
16 字节头：`0x00`/`0x02` 是 `u16` 宽高、`0x04` 是 bpp（8/24/32）、`0x06` 是 flag（`0` 线性像素、`1` 分通道蛇形差分）、`0x08` 未解析、`0x0A` 原点标志、`0x0C`/`0x0E` 为 ox/oy；判定要求 `full_size == 16 + w × h × (bpp/8)`（`images.rs:183-202`），`flag = 1` 时按通道逐行交替正反向累加（`images.rs:630-659`，编码见 `images.rs:683-708`）。

| 格式 | 位深 | 可写回 | alpha |
| --- | --- | --- | --- |
| CBG v1 | 8 / 16 / 24 / 32 | 是 | 32bpp 的 A 随 BGR 一起预测 |
| CBG v2 | 8 / 24 / 32（16 显式拒绝） | 是 | 独立 Alpha 流，模式 1 |
| CBG_MT | 8 / 24 / 32 | 是 | A 作为第 4 通道参与条带预测 |
| RawBgi | 8 / 24 / 32 | 是 | 同上 |
| BMP / PNG | BMP 8/16/24/32；PNG 仅导出 | BMP 可写回 | PNG 输出 8 位 RGBA |
## 3.8 `BF_Movie`（BM 动画）

| 偏移 | 大小 | 字段 | 说明 |
| --- | --- | --- | --- |
| `0x00` | 8 | magic | `BF_Movie` |
| `0x08` | 8 | — | 未解析（非零告警，`bm.rs:159-169`） |
| `0x10` | 4 | version | 重建时沿用模板 |
| `0x14` / `0x18` | 4 / 4 | width / height | |
| `0x1C` | 4 | bpp | 24 / 32，其它拒绝 |
| `0x20` | 4 | surface_format | 仅检视展示 |
| `0x24` | 4 | fps | `0` 时回退 30 |
| `0x28` | 4 | declared_frames | 与偏移表不一致会告警 |
| `0x2C` | 20 | — | 未解析 |
| `0x40` | 128 | quant | 与 CBG v2 相同的量化表 |
| `0xC0` | `n × 4` | 帧偏移 | `n = (first_off - 192) / 4` |

每帧载荷即一份 CBG v2 帧数据，第 0 帧全量、后续帧只含变化块，解码共用一个 RGBA 画布（`bm.rs:91-112`）。导出为 `frames.toml` + `frame_000.png…`（`bm.rs:15-26`、`bm.rs:175-189`），回建时沿用模板量化表与封装链（`bm.rs:263-306`）。
# 音频：`bw  ` / `hw  ` 容器

BW 是「64+ 字节头 + 原始载荷」容器：载荷要么是完整 Ogg Vorbis 流，要么是 16 位小端 PCM。插件不重编码音频，只拆装容器并生成 WAV `smpl` 循环块。

> 代码位置：`engines/bgi/src/audio.rs`

| 偏移 | 大小 | 字段 | 说明 |
| --- | --- | --- | --- |
| `0x00` | 4 | payload_offset | 载荷起点，`≥ 64` 且 `≤ 文件长度` |
| `0x04` | 4 | magic | `bw  ` 或 `hw  `（位于偏移 4，不在 0） |
| `0x08` | 4 | payload_size | 为 0 或超剩余字节时按剩余长度修正 |
| `0x0C` | 4 | frames | 声明采样帧数 |
| `0x10` / `0x14` | 4 / 4 | sample_rate / channels | |
| `0x18` / `0x1C` | 4 / 4 | loop flag / loop_start | 非 0 视为启用循环 |
| `0x20` | 16 | — | 保留（非零告警） |
| `0x30` | 4 | codec | `1` = PCM16，`3` = Ogg Vorbis，其它拒绝 |
| `0x34` | 12 | — | 保留（非零告警） |
| `0x40` | — | payload | Ogg 页或 PCM |
## 4.1 解码与回封路径

| 入口 | 行为 | 位置 |
| --- | --- | --- |
| `is_bw` | `len ≥ 64` 且 `data[4..8]` 是 `bw  `/`hw  ` | `audio.rs:23-25` |
| `parse_header` | 解析 `BwHeader`，载荷长度保守修正 | `audio.rs:28-44` |
| `peek_standard_ext` | 仅凭前 68 字节判 `ogg` / `wav`：`OggS` 且非 Theora → ogg；`RIFF…WAVE` → wav；BW 则看 `codec` 或载荷首 4 字节 | `audio.rs:48-69` |
| `unwrap_to_standard` | Ogg 原样透传；PCM 转 WAV；`codec == 3` 要求载荷以 `OggS` 开头 | `audio.rs:72-100` |
| `wrap_pcm16_wav_with_loop` | 44 字节 RIFF 头 + 可选 `smpl` 块 | `audio.rs:110-148` |
| `encode_matching_original` | 按原格式回封（`wrap_ogg_bw` / `wrap_pcm_bw`）再套回原封装链 | `audio.rs:359-390` |
| `inspect_bw` | 引擎头 + 未解析字节两段报告，循环区间加时间轴标记 | `audio.rs:152-235` |

`smpl` 块写 60 字节：`period = 1e9 / rate`、`unity_note = 60`、`loop_count = 1`、`loop_start`、`loop_end = end - 1`；PCM 奇数长度补 1 字节对齐并计入 `RIFF` 长度（`audio.rs:114-124`）。
## 4.2 `Audio` 结构如何交给宿主

| 步 | 内容 | 位置 |
| --- | --- | --- |
| 1 | 若存在工作稿 `audio\new\<封包>\<成员>[.ogg/.wav]` 优先使用 | `browse/mod.rs:1562-1573`、`browse/mod.rs:608-617` |
| 2 | BW 走 `unwrap_to_standard` 得到标准 Ogg/WAV，保留 `BwHeader` 供属性行与检视 | `browse/mod.rs:1574-1588` |
| 3 | `vnab_core::media::decode_audio_inspect` 解码为 `Audio { rate, channels: Vec<Vec<f32>>, loop_range }` | `crates/vnab-core/src/browse.rs:350-369` |
| 4 | 头声明循环且 `loop_start < 总帧数` 时写 `loop_range` 并进属性行 | `browse/mod.rs:1591-1598` |
| 5 | 交付 `Body::Audio(Arc::new(decoded))`，`inspect` 合并 BW 头报告与通用解码报告 | `browse/mod.rs:1609-1620` |

宿主拿到的是**已解码 f32 采样**；容器字节只出现在 `Content::bytes`（导出原件用）。
# 脚本体系（v1 / `._bp`）

两条流水线：`BurikoCompiledScriptVer1.00`（游戏逻辑与文本，可完整反汇编 / 汇编）与 `._bp` 紧凑系统脚本（引擎引导，可反汇编 / 汇编但不参与翻译回注）；二者共享同一张算术比较语义表。

> 代码位置：`engines/bgi/src/script/{v1.rs,bp.rs,opcodes.rs,vm.rs}`、`engines/bgi/src/ir.rs`
## 5.1 v1 文件布局与操作数类型

| 区间 | 内容 | 说明 |
| --- | --- | --- |
| `0x00..0x1C` | magic | `BurikoCompiledScriptVer1.00\0`（28 字节） |
| `0x1C..0x20` | `extent` | 头区长，`code_base = 28 + extent` |
| `0x20` 起 | import 表 | `u32 count` + `count` 个 NUL 结尾 C 字符串 |
| 紧随其后 | 可选 export 表 | `u32 count` + `count × (cstr name, u32 offset)`，尾部须全 0 |
| `code_base..` | 代码段 | `u32 opcode + 立即数` |
| 代码段后 | 字符串池 | NUL 结尾，偏移相对 `code_base` |

export 表用「名字可见 ASCII + 偏移单调不减 + 剩余全 0」三条校验防误判（`script/v1.rs:174-225`）。

| `V1Args` | 字节 | 适用操作码 | 语义 |
| --- | --- | --- | --- |
| `None` | 0 | 绝大多数系统调用 | 参数由 `push_*` 压栈 |
| `I32` / `U32` | 4 | `0x000 0x002 0x004..0x00F 0x012..0x017 0x03F` / `0x019` | 有符号整数 / 条件跳转目标 |
| `Offset` / `String` | 4 | `0x001` / `0x003` | 代码偏移 / 字符串池偏移 |
| `Triple` / `Line` | 12 / 8 | `0x07B` / `0x07F` | `(u32,i32,i32)` / `(str_off, line_no)` |
| `F07e` | 4 | `0x07E` | 代码偏移或函数名偏移，按脚本整体判定 |

来源 `script/opcodes.rs:10-55`。
## 5.2 主要操作码

参数列即 `v1_spec` 的立即数类型；`None` 表示无立即数。名称取自 `opcodes.rs:59-254`。

| 数值 | 名称 | 参数 | 语义 |
| --- | --- | --- | --- |
| `0x000` | `push_dword` | `I32` | 压入 32 位整数 |
| `0x001` | `push_offset` | `Offset` | 压入代码偏移并登记为标签 |
| `0x002` | `push_base_offset` | `I32` | 压入局部基址相对偏移 |
| `0x003` | `push_string` | `String` | 压入字符串池偏移（翻译回注的定位锚点） |
| `0x008` / `0x009` / `0x00A` | `load` / `move` / `move_arg` | `None` | 取指针、带检查写入、不检查写入 |
| `0x010` / `0x011` | `load_base` / `store_base` | `None` | 读写栈指针 |
| `0x018` / `0x019` | `jmp` / `jc` | `None` / `U32` | 无条件跳转（目标来自 `push_offset`）；条件跳转直接携带目标 |
| `0x01A` / `0x01B` | `call` / `ret` | `None` | 调用 / 返回 |
| `0x020..0x02B` | `add sub mul div mod and or xor not shl shr sar` | `None` | 算术与位运算 |
| `0x030..0x035`、`0x038..0x03A` | `eq neq leq geq lt gt`、`bool_and bool_or bool_zero` | `None` | 比较与布尔 |
| `0x03F` / `0x07F` | `nargs` / `line` | `I32` / `Line` | 声明实参个数；源码文件 + 行号 |
| `0x080..0x099`、`0x0E0..0x0E7` | `f_CopyMemory` … `f_GetStringsPartially`、`f_StoreValueToLocalWork` … `f_GetGlobalFlag` | `None` | 内存块 / 字符串处理与局部、全局工作变量 |
| `0x0F0..0x0F4` | `f_CallScript` `f_CallScenario` `f_JumpScript` `f_TerminateExecutionOfScript` | `None` | 脚本调用与终止 |
| `0x0FB` / `0x0FE` | `f_NotifyOfFunctionName` / `f_NotifyOfLineCount` | `None` | 扩展指令实名来源；行数通知（翻译提取时排除） |
| `0x107..0x10B` | `f_IsDefaultName` `f_SetSubstitutionName` `f_SetDefaultName` `f_CallInputNameWindow` `f_SetName` | `None` | 主角名替换与新名输入 |
| `0x118` / `0x11E` / `0x13F` | `f_SetSceneName` / `f_SetCaption` / `f_SetDefaultCaption` | `None` | 场景名与标题（标题提取来源） |
| `0x140..0x145` | `f_PrintMessage` `f_ClearMessage` `f_StartNewLine` `f_RegisterTextToHistory` `f_DontRegisterTextToHistory` `f_SetTextSpeed` | `None` | 消息显示（对话提取核心） |
| `0x160..0x166`、`0x168..0x17F`、`0x460` | `f_Select` … `f_SelectIcon` … `f_SelectLine` | `None` | 选项 / 图标 / RTC / 地图（`is_v1_select` 集合，`opcodes.rs:300-304`） |
| `0x180..0x188`、`0x190..0x1AC` | `f_PlayBGM` … `f_PlayVoice` … `f_WaitToFinishVoicePlaying` | `None` | BGM、流式 SE、SE、语音 |
| `0x1BF` / `0x220` | `f_PlayMovie` / `f_PreloadBitmap` | `None` | 播放 `BF_Movie`；预载位图 |
| `0x240..0x245`、`0x280..0x289` | `f_DrawBG*`、`f_FadeBG*`、`f_DrawScene*`、`f_ChangeScene`、`f_FadeScene*` | `None` | 背景与场景图 |
| `0x2C0..0x2C8` | `f_DrawBustshot` … `f_FadeBustshot` | `None` | 立绘（旧版单层立绘来源） |
| `0x2D0..0x306`、`0x380..0x3F0` | `f_DrawFace` `f_FadeFace` `f_DrawSprite` `f_DrawSpriteEx` `f_FadeSprite`、`f_DrawFilm` `f_FadeFilm` `f_Blackout` `f_Whiteout` `f_ShakeScreen` | `None` | 表情 / 精灵与演出效果 |
| `0x400..0x404`、`0x421..0x425` | `f_SetNumberOfThumbnailOfCG` … `f_SetInformationOfMusic`、`f_SetCharacterInformationOfBustshot` … `f_SetFaceInformationOfBustshot` | `None` | 官方鉴赏表登记（图库 CG 页）与立绘角色 / 姿态 / 服装 / 尺寸 / 表情元信息 |

未命名操作码按区间生成占位名：`0x000..0x100` → `f_xxx`、`0x100..0x140` → `sys_::f_xxx`、`0x140..0x160` → `msg_::f_xxx`、`0x160..0x180` → `slct::f_xxx`、`0x180..0x200` → `snd_::f_xxx`、`0x200..0x400` → `grp_::f_xxx`、其余 `usr_::f_xxx`（`opcodes.rs:258-272`），并可经 `parse_v1_name` 反解回数值（`opcodes.rs:278-298`）。
## 5.3 两处启发式判定

| 歧义 | 判据 | 位置 |
| --- | --- | --- |
| `0x016` 是否带 1 个立即数 | `f016_has_arg` 比较「无参 / 有参」两条解码路径的合法链长（≤ 20 条，带 memo），取更长者 | `script/v1.rs:234-266` |
| `0x07E` 是代码偏移还是函数名偏移 | `looks_like_f07e_string`：目标落在 `pos+8..len` 内且字符串为字母开头的标识符 | `script/v1.rs:268-280` |

代码段边界 `find_code_limit` 同时受「已知字符串偏移下界」与最后一条 `0x0F4` 约束，避免把字符串池当指令（`script/v1.rs:283-316`）。
## 5.4 反汇编 / 汇编 / 零漂移回注

| 能力 | 入口 | 要点 |
| --- | --- | --- |
| 反汇编 | `v1::disassemble` | 输出 `#v1`、`#encoding`、`#header-hex`、`;! import`、`#export "名字" L00000`、`L0000a:` 与 `\tf_xxx(args);` |
| 汇编 | `v1::assemble` | 两遍式：先算标签与 `code_pos`，再写代码与字符串池（`intern` 去重），export 偏移按标签重定位（`script/v1.rs:742-784`） |
| 零漂移回注 | `v1::patch_strings` | 不改代码段任何字节：校验目标处确为 `0x0003 push_string`，新串追加到文件尾并改写该指令的池偏移（`script/v1.rs:795-830`） |
| 逐字节还原 | `assemble(disassemble(x)) == x` | 测试断言（`script/v1.rs:836-862`）；不可逆字节用 `\xHH` 转义保证无损（`script/v1.rs:58-85`） |

`patch_strings` 三条硬约束：目标必须是 `push_string`、编码结果不得含 NUL、同一新串复用同一偏移（`script/v1.rs:809-828`），因此长译文也不会移动任何代码地址或跳转目标。
## 5.5 `._bp` 紧凑脚本

| 项 | 内容 | 位置 |
| --- | --- | --- |
| 识别 | `len ≥ 16`、`data[0..4] == 10 00 00 00`、`data[8..16]` 全 0 | `script/bp.rs:42-44` |
| 头 | `0x00 u32 code_base`（恒 0x10）、`0x04 u32 length`、`0x08..0x10` 全 0 | `bp.rs:106-114`、`bp.rs:691-694` |
| 代码边界 | 从 PC=0 做 CFG 可达遍历；相对目标同时决定字符串区起点与标签集；跳进操作数内部即报错 | `bp.rs:116-245` |
| 立即数 | `BpEnc`（`U8 I8 U16 I16 U32 I32 I64 Signed Tagged`），`Tagged` 用 2 位标签 SLEB64 | `opcodes.rs:377-389`、`bp.rs:46-103` |
| 变长指令 | `0x03 pushx`、`0x0B store_bytes`、`0x15 jc`、`0xE2/0xE3` 单独处理 | `bp.rs:132-188` |
| 双字节扩展 | 前缀 `0x7F 0x80 0x81 0x90 0x91 0x92 0xA0 0xB0 0xC0 0xD0 0xE0 0xFF`，组合为 `(hi << 8) \| lo` | `opcodes.rs:504`、`bp.rs:189-193` |
| 反汇编 / 汇编 | `#bp` + `#encoding` + `#trailing-hex`；无名指令写 `op_XX` / `ext_HH_LL`；汇编保持原 code 布局并回填 i16 相对偏移 | `bp.rs:250-290`、`bp.rs:402-699` |
| 屏幕分辨率 | 匹配 `pushx(1, cx, cy)` + `grp1_current_surface_size_set (0x9006)`，输出 `(cx*2, cy*2)` | `bp.rs:701-719` |
## 5.6 `._bp` / `.gdb` / `._bsi` 的角色

| 文件 | 实际角色 | 依据 |
| --- | --- | --- |
| `._bp` | 紧凑系统 VM 脚本：`ipl._bp` 注册原生命名空间与分辨率，`anmmngrm/_s._bp` 提供动画与槽位规则，`scrdrv._bp` 初始化 v1 分派表 | `browse/vfs.rs:3-14`、`script/vm.rs:1-5` |
| `.gdb` / `BGI.gdb` | `SDC` 包裹的 `BURIKO GDB 3.00` 全局存档，做 TOML 双向转换 | `data.rs:1-2`、`data.rs:88-92` |
| `._bsi` / `.bsi` | UTF-8 分块键值字符串表，需扩展名 + 结构试解确认 | `data.rs:99-101`、`data.rs:415-470` |
| `.sud` | `SYSTEMTIME` + 文本头 + 脚本校验表 + BGR24 缩略图 + `SDC` 包裹的 `DCFS` 快照；**只解析导出，不支持重建** | `data.rs:7`、`data.rs:1121-1123` |
| `bwef    ` | 语音口型包络帧序列，常以 `%s+` 命名 | `data.rs:6`、`data.rs:810-843` |
## 5.7 `vm.rs` 的静态分析

| 产物 | 来源 | 位置 |
| --- | --- | --- |
| `VmProfile { v1_scripts, bp_scripts, v1_imports, v1_registered_total, v1_table_len, v1_ext_ops, bp_ext_ops, failed_* }` | `analyze(&BgiData)` | `script/vm.rs:48-63`、`vm.rs:298` |
| `v1_ext_ops` | 统计 `0x400..0x5FF` 调用次数，并用 `f_NotifyOfFunctionName (0x0FB)` 前 1..3 条指令里的 `push_string` 还原实名 | `vm.rs:121-162` |
| `bp_ext_ops` | 解析 `ext_ff_f0(slot, archive, script)`，得到 `0xFF00 \| slot` 绑定的脚本名 | `vm.rs:164-200` |
| `v1_table_len` / 分派基址 | 从含 `"未定義の命令コード"` 的 `scrdrv._bp` 定位 v1 分派表 | `vm.rs:213-220`、`vm.rs:396-400` |
| 缓存 | TOML 写入 `engine/bgi/index`（`VNAB_BGI_VM0003`），键由封包文件与成员数组成 | `vm.rs:21-22`、`vm.rs:87-109` |

分析结果用于概览徽章、`scr vm` 命令与 `analysis()`（`cmd/mod.rs:340-362`、`cmd/mod.rs:411-420`）。
## 5.8 脚本 → IR → port 通路

```mermaid
flowchart LR
  A[v1 字节] --> B[v1::parse]
  B --> C[V1Script]
  C --> D[msg::extract ◇◆ 条目]
  C --> E[ir::from_v1]
  C --> F[port::build_v1_scene]
  D --> G[v1::patch_strings]
  E --> H[writer.ir]
  F --> I[PortWriter: scene/lines/strings]
  J[._bp 字节] --> K[bp::parse] --> L[ir::from_bp] --> H
```

| 环节 | 结构 | 位置 |
| --- | --- | --- |
| v1 → IR | `format: "script/bgi/compiled"`、`format_version: 100`、`sections: [header, program]`；参数带 `Span`，字符串附 `string_offset` | `ir.rs:15-52` |
| `._bp` → IR | `format: "script/bgi/compact"`，`sections` 为 `header / program / trailing` | `ir.rs:56-96` |
| 语义映射 | `ir_compiled` / `ir_compact` / `ir_arithmetic` 映射到 `Operation` + `Qualifier` | `opcodes.rs:306-359`、`opcodes.rs:548-573` |
| 落盘 | 仅当 `PortOptions::ir` 为真时写 IR | `port.rs:290-293`、`port.rs:299-306` |
| 场景事件 | `0x140` → `line`，`0x143` / `0x160` → `title`，`0x018/0x019/0x01B` → `label/return/end` | `port.rs:379-440` |
# 虚拟文件系统（`browse/vfs.rs`）

虚拟路径树把「一堆 `data0????.arc`」还原成 `ipl._bp` 定义的原生命名空间，纯内存构建、零磁盘读盘：只消费 `BgiData` 的封包索引，成员媒体类型在展开叶目录时才惰性探测。

> 代码位置：`engines/bgi/src/browse/vfs.rs:1-116`
## 6.1 命名空间映射

| 封包名模式 | 虚拟顶层目录 | 依据 |
| --- | --- | --- |
| `data01???.arc` | `Script` | `ipl._bp` 的 `DCArchiveComplex` 规则（`vfs.rs:5-11`） |
| `data02???.arc` | `Graphic`（额外套 CG 鉴赏计划） | 同上、`vfs.rs:169` |
| `data03???.arc` | `Sound` | 同上 |
| `data04???.arc` | `Voice`，配对的 `%s+` 口型文件拆到 `lipsync` 子目录 | 同上、`vfs.rs:103-112`、`vfs.rs:238-258` |
| `data05???.arc` | `Stream` | 同上 |
| `data06???.arc` | `Definition` | 同上 |
| 其它（`system` / `sysprg` / `sysgrp` / `bgm` / `update01` …） | 同名具名目录 | `vfs.rs:145-150`、`vfs.rs:214-222` |

`classify_archive_stem` 要求文件名干恰 9 字符：`data0` + 6 位数字，第 6 位定命名空间，后 3 位给出 `minor` 与 `band`；兼容 `Archive__data01540` / `Archive/data01540` 这类重名键（`vfs.rs:79-101`）。
## 6.2 构建算法与阈值

| 步 | 动作 | 位置 |
| --- | --- | --- |
| 1 | 按**基准封包**归拢生效成员：`by_member` 的 `(active_ai, active_mi)` 放进 `occurrences` 最早出现的封包槽位 | `vfs.rs:117-124` |
| 2 | 每个基准封包分类为 `Native { ns, band, minor, stem }` 或 `Named(stem)` | `vfs.rs:136-151` |
| 3 | 单包或成员总数 ≤ 30 直接平铺；子包 > 16 时按百位段聚合 `data0<ns><band>xx` 中间层；否则一层子目录 | `vfs.rs:173-208`、`vfs.rs:24-26` |
| 4 | `Graphic` 套用 CG 鉴赏 `Plan`，把 CG 放到对应页 / 槽 | `vfs.rs:169`、`browse/mod.rs:199-220` |
| 5 | 成员名自带 `/` 或 `\` 时按真实路径分段建目录 | `vfs.rs:289-326` |
| 6 | 成员数超 `groups::LEVEL_MAX` 时交给 `groups::tree` 分层；叶标题用 `pack_label` 附公共前缀（如 `data01540 (nana_b)`） | `vfs.rs:271-276`、`vfs.rs:334-340` |
| 7 | 返回 `VirtualRootTree { entries, top_groups }`，`entries` 为全局扁平 `(ai, mi)` 表 | `vfs.rs:70-75`、`vfs.rs:224` |

`pack_hint` 规则：过滤 `+` 结尾口型文件；≥70% 名字以纯数字序段开头时跳过首段；最多两段；长度须在 2..20 且不等于封包名（`vfs.rs:344-409`）。测试覆盖 `nana_b` / `yuki_com` / `tu` / 混杂名放弃 / 单文件封包（`vfs.rs:431-454`）。
## 6.3 覆盖（update）规则

| 规则 | 实现 |
| --- | --- |
| 覆盖判定 | `discover_archives` 排序后（`game.rs:500`）依次插入 `by_member`，同名后者覆盖前者（`game.rs:344-360`） |
| 覆盖链 | `occurrences` 只存长度 ≥ 2 的链，顺序即「原版 → … → 生效」（`game.rs:313-315`、`game.rs:420-427`） |
| 虚拟树归位 | 被覆盖成员保留在原版封包的虚拟位置，但指向生效 `(ai, mi)`，不产生空补丁目录（`vfs.rs:117-124`） |
| 徽章 | `Origin::update(detail, same)`，`same` 由 `update_same_as_base` 三级判定（原始字节 → 解封后大小与前 64 字节 → 全量解封比对），结果按 `(ai, mi)` 缓存（`browse/mod.rs:276-288`、`browse/mod.rs:222-274`） |
| 文本 diff | 脚本 / 数据表 / 纯文本的 update 成员与最早原版做行级 diff（`browse/mod.rs:582-602`） |
## 6.4 未引用项标注与 exe 硬编码引用

| 层 | 行为 | 位置 |
| --- | --- | --- |
| 文件树 `Tag.refs` | 本插件**从不设置** `Refs::Used/Unused` | `cmd/mod.rs:1013`、`browse/mod.rs:2305` |
| 图库「其他」页 | 未被 CG 表与立绘调用引用的图像按封包归组；被判定为合成底图封包且存在多层合成时，组名写作 `{arc}（未引用底图）` | `viewer.rs:464-491` |
| 纯表情零件封包 | `overlay_hits > 0 && body_hits == 0 && overlay_hits*2 >= img_count` 的封包整体跳过 | `viewer.rs:397-424`、`viewer.rs:468-472` |
| 虚拟树 | 未引用不影响列目录，根目录的 exe / dll / ini / 存档目录照常显示 | `browse/mod.rs:528-568` |

exe 硬编码引用：`vfs.rs` 不读 PE、不维护任何可执行文件内的文件名表，唯一输入是封包索引与 `cg_plan`；与 exe 相关的只有 `inspect_meta` 记录第一个命中 `matches_pe` 的 `.exe` 名字与架构（`game.rs:543-559`）。「游戏 exe 硬编码资源清单」这一能力在源码中**不存在（未确认是否由其他 crate 提供）**。
# 资源视图与预览

`children` / `load` 把虚拟分组、真实目录、`.arc` 文件统一成 `Item` 与 `Content`，`body` 只用宿主既有的 `Body` 变体，不为 BGI 扩 ABI。

> 代码位置：`engines/bgi/src/browse/mod.rs:684-843`、`browse/mod.rs:1506-1839`
## 7.1 `children`

| 位置 | 返回 | 位置 |
| --- | --- | --- |
| 根目录且开启虚拟路径 | 虚拟树顶层组 + 存档文件 + 未合并的目录 / 散文件 | `browse/mod.rs:499-576` |
| 真实目录 | `ItemKind::Dir` / `Archive`（`count` = 成员数）/ `File` | `browse/mod.rs:432-456` |
| `.arc` 文件 | 成员多时走分组树，否则平铺 | `browse/mod.rs:474-487` |
| 虚拟 / 封包内分组 | 条目 + update 徽章 | `browse/mod.rs:290-349` |
## 7.2 `load` → `Content` / `Body` 映射

| `MemberKind` | `Body` 变体 | 附带信息 | 位置 |
| --- | --- | --- | --- |
| `Image(kind)` | `Body::Image(vec![frame])` | 尺寸 / bpp / 原点进 `info`，`inspect` 来自 `images::inspect_unwrapped` | `browse/mod.rs:1516-1537` |
| `BmMovie` | `Body::Image(frames)` | 预览上限 120 帧，`delay_ms = 1000/fps` | `browse/mod.rs:1538-1561` |
| `Audio` | `Body::Audio(Arc<Audio>)` | 声道 / 采样率 / 循环区间（见 §4.2） | `browse/mod.rs:1562-1621` |
| `Video` | `Body::Video(MovieSource)` | 无封装时用 `Range{path,offset,len}` 直读 | `browse/mod.rs:1622-1632` |
| `Script(kind)` | `Body::text(lines, Some(table))` | 反汇编 + `TableKind::Script` 三栏表；`Edit.kind` 前缀 `v1:` / `bp:`（散文件加 `_file`） | `browse/mod.rs:1633-1674` |
| `Data(kind)` | `Body::text(lines, Some(table))` | TOML + `TableKind::Kv`；BWEF 给口型帧网格，SUD 给保存时间 / 调用栈 / 缩略图字节数 | `browse/mod.rs:1675-1792` |
| `Binary` + 文本扩展名 | `Body::text(lines, table?)` | `.ini/.toml/.cfg` 用 `Kv` 表（注释符 `#` / `;`） | `browse/mod.rs:1793-1830` |
| `Binary` 其它 | `Body::Info(vec![...])` | 只报原始与解封后大小 | `browse/mod.rs:1831-1837` |

文本类都可能带 `Edit`（工作稿 + 回编标识）与 `diff`（update 行级差异）；`Content::bytes` 一律是未解封的原始字节。
## 7.3 图库：货架、差分与合成

| 顺序 | 内容 | 条目键 | 位置 |
| --- | --- | --- | --- |
| 1 | 官方 CG 鉴赏（`f_SetInformationOfThumbnailOfCG` 的 `(page, slot, members)`）→ `鉴赏第 N 页` | `cg/{page}/{slot}` | `viewer.rs:316-346` |
| 2 | 角色 → 服装 → 尺寸的多层合成（来自 `_DrawBS` 与 ANMDEF/ANMSET） | `sprite/{seq}` | `viewer.rs:348-395` |
| 3 | 单层立绘（旧版 `f_DrawBustshot` 等） | `sprite_single/{prefix}` | `viewer.rs:426-462` |
| 4 | 其余未被引用的图像 → 「其他」 | `other/{cat}/{sub}` | `viewer.rs:464-507` |

| 概念 | 实现 |
| --- | --- |
| 尺寸差分 | `facets()` 仅在同一服装有多种尺寸时给出 `("size", "尺寸", [(值, 标签)])`，`variants_with` 按选中尺寸过滤（`viewer.rs:705-733`） |
| 差分标签 | `build_variant_label` 把动画集名、槽位覆写、图层槽拼成可读标签（`viewer.rs:1618-1649`） |
| 合成画布 | `plan_geometry` 取所有图层 `(offset + size)` 的最大外接矩形（`viewer.rs:594-645`、`viewer.rs:761-813`） |
| 单层 / 分层 | `layer_image` 把某层 blit 到整幅画布（含 opacity）；`BgiLayerSource` 实现宿主 `LayerSource`，可隐藏层后重合成（`viewer.rs:743-759`、`viewer.rs:672-694`） |
| 帧缓存 / 切片 | `FrameLru` 最多 64 项 / 128 MiB（键 `(ai, mi)`）；`slice_strip_frame` 按 `direction`（0 横排、1 竖排）与 `frame_count` 切精灵表帧（`viewer.rs:166-219`、`viewer.rs:1650-1674`） |
| 磁盘缓存 | 扫描结果二进制缓存在 `engine/bgi/gallery`（`VNAB_BGI_GAL004`）（`viewer.rs:42-43`、`viewer.rs:1796-1890`） |
## 7.4 导出路径与缩略图

| 输出 | 路径 | 位置 |
| --- | --- | --- |
| 合成立绘 | `gallery\sprite\<分组>\<条目>[\<尺寸>]\<方案>.png` | `viewer.rs:885-895` |
| CG / 其他静图 | `gallery\cg` 或 `gallery\other` 下的 `<分组>\<条目>\<成员>.png` | `viewer.rs:896-904` |
| 多帧图 | `<…>\<成员>\frame_00N.png` | `viewer.rs:905-912` |
| 命令行渲染 | `pic gallery --render` 遍历三页导出到 `workplace::gallery(shelf)` | `cmd/mod.rs:1694-1709`、`crates/vnab-core/src/workplace.rs:118-126` |
| BM 帧序列 | `<成员>\frames.toml` + `frame_000.png…` | `bm.rs:175-189` |

「缩略图」在此插件里有两层含义，都不是引擎生成的缩略图文件：**鉴赏槽位名**来自 `f_SetInformationOfThumbnailOfCG` 之前最近的 `push_string`（`game.rs:643-650`），用作 `GalleryItem` 标签（`viewer.rs:338`）与虚拟树 CG 分组标题（`browse/mod.rs:208-215`）；**界面缩略图**由 GUI 对 `Frame` / 导出 PNG 生成，插件不落地缓存目录。SUD 存档内的 BGR24 缩略图只统计字节数、不解码（`data.rs:950`、`browse/mod.rs:1776`）。
# 命令行

命令行由 `clap` 定义，形态为 `vnab bgi [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`；`-h` 文本全部走中英对照表并由 `vnab_kit::cli::check` 校验。

> 代码位置：`engines/bgi/src/cmd/mod.rs`、`engines/bgi/src/cmd/help.rs`
## 8.1 完整命令树

| 命令 | 子命令 | 作用 | 关键位置 |
| --- | --- | --- | --- |
| `info` | — | 概览：架构、分辨率、标题、封包表、VM 摘要 | `mod.rs:59`、`mod.rs:501` |
| `pak` | `list` | 列成员（类型 / 压缩标签 / update 来源） | `mod.rs:86`、`mod.rs:720` |
| `pak` | `extract` / `pack` | 原样解到 `archive\unpack\`（`--unwrap` 剥封装并写 `_unwrap.toml`）；回封差异替换，`--sync` 可增删成员 | `mod.rs:91-107`、`mod.rs:775`/`852` |
| `pak` | `build` | 从目录从零打包（`--version 1/2`） | `mod.rs:110`、`mod.rs:990` |
| `scr` | `export` / `import` / `vm` | 反汇编到 `scr\txt\`；`scr\wk\` 回编回封；双 VM 与扩展操作码注册表 | `mod.rs:126-149`、`mod.rs:1020`/`1067`/`617` |
| `msg` | `export` / `import` | ◇◆ 导出到 `msg\txt\`；`msg\wk\` 零漂移回注并回封 | `mod.rs:155-175`、`mod.rs:1143`/`1205` |
| `pic` | `export` / `convert` / `import` | 导出 PNG 并建 `fix_pre/fix_do/fix_finish/new`；PNG 转回原格式；回封 `pic\new` | `mod.rs:181-199`、`mod.rs:1295`/`1373`/`1454` |
| `pic` | `gallery` / `viewer` | 列图库分组（`--render` 导出）；打开图形查看器（`--orig` 忽略汉化图） | `mod.rs:202-212`、`mod.rs:1667`、`mod.rs:286` |
| `audio` | `export` / `import` | 导出标准 OGG/WAV 到 `audio\raw\`；`audio\new\` 回封 | `mod.rs:217-229`、`mod.rs:1523`/`1588` |
| `save` | `export` / `import` | `BGI.gdb` → `save\txt\*.toml`；`save\wk\` 压回 `save\out\` | `mod.rs:234-251`、`mod.rs:1717`/`1750` |
| `data` | `export` / `import` | BSI/ANMDEF/ScenarioDB/StringsDB/BWEF/SUD → `data\txt\` TOML；回编回封 | `mod.rs:256-274`、`mod.rs:1797`/`1837` |

`pak build` 与 `pic viewer` 不经过 `BgiData`，避免只为打包或看图就读全量索引（`mod.rs:286-290`）。交互菜单按 6 组呈现并带「选择封包」等提问（`mod.rs:1944-2006`）。
## 8.2 `-h` 帮助文本要点

| 机制 | 说明 | 位置 |
| --- | --- | --- |
| 对照表 | `help::ENGLISH: &[(&str, &str)]` 存「中文 → 英文」，含值名（`编码`→`ENCODING`、`封包/成员`→`ARCHIVE/MEMBER`）与每条命令 / 参数描述 | `cmd/help.rs:3-135` |
| 校验 | 测试用 `vnab_kit::cli::check(&TOOL, menu)` 核对中文键都有英文对应 | `mod.rs:2012-2016` |
| 工具头 | `TOOL` 记 `id`、`parser`、`english` 与 `game` / `encodings` 两段长说明（编码支持全 `encoding_rs` + UTF-16，`auto` 默认 cp932） | `mod.rs:33-45` |
| 目录约定 | 输出全部落在 `<工作目录>`：`archive\{unpack,out}`、`scr`/`msg`/`data`/`save` 各自的 `txt` 与 `wk`、`pic\{png,fix_*,new}`、`audio\{raw,new}`、`gallery\{sprite,cg,other}` | `cmd/help.rs`、`crates/vnab-core/src/workplace.rs:71-126` |
## 8.3 `msg` 翻译文本格式

`export_text` 输出「两行文件头 + 每条 2 行 `◇`/`◆`」，编号 5 位、字段以 `◇`/`◆` 分隔、`kind` 取 `name` / `msg` / `sel` / `title`（`msg.rs:207-219`）：

```text
//! BGI test (3)
//! ◇ 原文  ◆ 译文（请只修改 ◆ 行；换行写作 \n，保留 <R注音>正文</R> 标记）
◇00001◇name◇桜雅
◆00001◆name◇桜雅

◇00002◇msg◇「こんにちは」
◆00002◆msg◇「こんにちは」

◇00003◇msg◇地の文テスト。
◆00003◆msg◇地の文テスト。
```

样例取自 `msg.rs:273-299` 的测试脚本（`push_string("桜雅")` + `f_PrintMessage()` + 旁白 + `f_TerminateExecutionOfScript()`）经 `export_text` 渲染的结果；测试把 `◆00002◆msg◆「こんにちは」` 改为 `「你好世界」` 后回注，断言仅 1 条改动（`msg.rs:297-302`）。

| 回注校验 | 失败行为 | 位置 |
| --- | --- | --- |
| 条数 == 脚本条目数 | 报「译文条数 N 与脚本原条数 M 不一致」 | `msg.rs:224-228` |
| 编号 == 序号、`kind` 一致 | 逐条报错 | `msg.rs:232-243` |
| `<R…>` 与 `</R>` 数量相等 | 报「数量不匹配」 | `msg.rs:246-257` |
| `◆` 行与原 `◇` 相同则跳过 | 不计入改动 | `msg.rs:258-260` |

文本提取是栈回溯：`0x140` 取栈上字符串，两条时按「栈顶是否为字符串」区分 `(speaker, text)` 与 `(text, speaker)` 两种历史顺序；`is_v1_select` 走 `sel`；`0x118/0x11E/0x13F` 走 `title`；`move(2)` 写入局部缓冲的选项串单独跟踪（`msg.rs:45-183`）。`line()`、`0x0FB`、`0x0FE` 与纯 ASCII 资源名不在提取范围（`msg.rs:8`、`msg.rs:96-100`）。
# 移植导出与已知限制

`port.rs` 输出 `vnab-port` v2 数据包：资源按 `id/path/kind/format` 描述，脚本另落场景事件、台词、角色与可选 IR；它依赖两项引擎证据——`ipl._bp` 分辨率与可推断语言，缺一即失败。

> 代码位置：`engines/bgi/src/port.rs:38-361`
## 9.1 导出内容与取舍

| 产物 | 内容 | 取舍 |
| --- | --- | --- |
| `manifest` / 语言 | 引擎版本 `Ethornell (x86/x64)`、标题、分辨率、主角名；`--lang` 优先，否则由脚本编码推断 | 缺分辨率或推不出语言都直接报错（`port.rs:42-54`） |
| 图片 | 单帧 CBG / 原始图 → PNG，`kind` 按官方 CG 表命中与否分 `cg` / 其他 | `port.rs:169-202`、`port.rs:66-73` |
| 动画 | `BF_Movie` → `anim`，逐帧 PNG + `AnimFrame{path, delay_ms}` | 无 `--resources` 时只读头部（`port.rs:119-168`） |
| 音频 / 视频 | BW/Ogg/WAV → `audio`；视频原样透传 | `port.rs:204-238` |
| 脚本 | v1 → `Scene{events}` + `lines` + `strings`；`._bp` 只导 IR | `._bp` 不产生场景事件（`port.rs:281-307`） |
| CG 表 / 元信息 | `page/slot/thumbnail/resources` 进 `gallery`；`ext/bgi/meta.toml` 记 exe 名、架构、各封包 `key/version/members` | 只收能在资源表中找到的成员（`port.rs:335-356`） |
| 数据表 / 存档 / `._bs` | **不导出**（`Media::Data` / `Binary` / `Text` / `Unknown` 直接跳过） | `port.rs:239` |
## 9.2 已知限制与未实现项

| 项 | 事实 | 位置 |
| --- | --- | --- |
| `todo!()` / `unimplemented!()` | 全插件 0 处 | — |
| DSC 压缩 | 只产出 8 位定长字面码流，体积会变大 | `codec.rs:1327-1333` |
| BSE / SDC 上限 | BSE 仅 `0x100`/`0x101`；SDC 输入 512 MiB、输出 4 GiB 上限 | `codec.rs:1337-1342`、`codec.rs:1476`、`codec.rs:1312` |
| CBG v2 | 不支持 16bpp；Alpha 仅模式 1 / 2 | `images.rs:1194`、`images.rs:1066` |
| 重编码位深 | 仅 8 / 24 / 32（v1 额外 16）；16bpp 统一提升到 32bpp 写回 | `images.rs:506`、`images.rs:541`、`images.rs:1605-1624` |
| BM 位深 | 仅 24 / 32 | `bm.rs:57`、`bm.rs:194` |
| BW / WAV | BW 仅 `codec 1`（PCM16）与 `codec 3`（Ogg Vorbis）；WAV 导入只收 16 位 PCM、声道 1/2、采样率 8k..192k | `audio.rs:97`、`audio.rs:287-288` |
| SUD 存档 | 只解析导出，不支持重建 | `data.rs:1121-1123` |
| `._bp` 汇编 | 未知操作码报错；相对跳转与字符串偏移须落在 i16 | `bp.rs:600`、`bp.rs:659-684` |
| v1 未知操作码 | 反汇编遇未知 opcode 即报错（`op < 0x600`） | `script/v1.rs:341-343`、`opcodes.rs:41-43` |
| 图库预览 | BM 预览截断 120 帧 | `browse/mod.rs:1539` |
| ARC 回封 | 不复现成员间填充，偏移整体重排 | `arc.rs:201-266` |
| 端口导出 | 需 `ipl._bp` 分辨率与可推断语言；`._bp` 不导场景事件 | `port.rs:42-54`、`port.rs:299-307` |
