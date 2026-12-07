# EAGLS（eagls）

`vnab-eagls` 是 EAGLS（TechArts / SQUEEZ / OLE-M 等分社共用的老引擎）引擎插件：识别游戏、从引擎 exe 里取出两个密钥与首字节表、解开 `NAME.idx` + `NAME.pak` 成对封包并无损回封、解密 `.dat` 脚本并把标签表按正文重新生成、导出/回注 ◇◆ 翻译文本、解码加密 + LZSS 的 `.gr` 图片、解开 `Save\*.sav` 的状态块与缩略图、从脚本算出立绘/CG 图库，最后导出 `vnab-port` v2 移植数据包。全部结论来自对 exe 的静态反汇编与真实封包的逐字节核对，运行期不依赖游戏程序。

> 代码位置：`engines/eagls/src/`（相对仓库根；40 个 `.rs` 文件，另有 `test/` 与插件等价性自测）

## 1. 插件定位、注册与识别

### 1.1 元信息与注册

| 项 | 值 | 出处 |
| --- | --- | --- |
| crate / 产物 | `vnab-eagls`，`crate-type = ["cdylib"]` | `engines/eagls/Cargo.toml:1-11` |
| `id()` / `name()` | `eagls` / `EAGLS` | `engines/eagls/src/engine.rs:46-52` |
| `description()` | EAGLS 引擎（PAK 封包 / 脚本 / 翻译文本 / GR 图片 / 存档 / 立绘） | `engines/eagls/src/engine.rs:54-60` |
| 注册 | `register_engine!(EaglsEngine)`（`inventory` 静态注册 + `vnab_plugin` DLL 入口） | `engines/eagls/src/engine.rs:19`、`crates/vnab-core/src/engine.rs` 的 `macro_rules! register_engine` |
| 依赖要点 | `memmap2`（`.pak` 只读映射）、`png`（RGBA8 出入）、`rayon`（并行脚本/图片）、`encoding_rs` | `engines/eagls/Cargo.toml:13-26` |
| 设置项 | 无（`settings()` 返回空表，编码等走命令行/全局设置） | `engines/eagls/src/engine.rs:111-113` |

`impl Engine` 只做四件事：识别（`pe_evidence` / `layout_evidence` / `subdirs`）、开关游戏（`open` → `EaglsGame::open`）、声明格式支持表、把 `run` / `help` / `menu` 转给 `crate::cmd`（`engines/eagls/src/engine.rs:45-114`）。

### 1.2 识别证据

| 依据 | 实现 | 判据 |
| --- | --- | --- |
| `pe_evidence` | `engines/eagls/src/engine.rs:62-64` | exe 里**同时**有 `EAGLS.INI` 与 `OverFlowStackSubRoutinePointer`（`PE_MARKERS`，`engines/eagls/src/exe.rs:26`）：前者是引擎写死的配置文件名，后者是解释器 `{` 嵌套超过 16 层时的报错串；不看 exe 文件名、不看游戏标题 |
| `layout_evidence` | `engines/eagls/src/engine.rs:66-75` | 目录（只看这一层）里有 `EAGLS.INI`（不分大小写）**且**目录本身或一层子目录里有“配对且形状合法”的 `.idx`：`paired_index`，`engines/eagls/src/engine.rs:36-43` |
| 索引合法性 | `engines/eagls/src/engine.rs:30-33` | 长度必须是 280004 / 400004 / 800004 之一（`Index::shape_of`，`engines/eagls/src/pak.rs:208-218`），并且能用索引密钥逐行解开（`Index::parse`，`engines/eagls/src/pak.rs:222-264`） |
| `subdirs` | `engines/eagls/src/engine.rs:77-79` | `["script", "cg", "wave", "movie"]` |
| 世代判定 | `engines/eagls/src/game.rs:272-280` | 短行 → `old`；长行 2 万行或说话人可带 `,数` → `g1`；长行 1 万行 → `g2/g3` |

`layout_evidence` 的返回串会写进宿主徽章的悬停卡片，例如 `EAGLS.INI 和封包 Script/SCPACK.idx（.idx + .pak）`（`engines/eagls/src/engine.rs:74`）。目录证据的两条判据都有反例测试：删掉 `EAGLS.INI` 不算、把索引截短 40 字节不算（`engines/eagls/src/engine.rs:141-155`）。

### 1.3 exe 里取出的东西

`Exe::read`（`engines/eagls/src/exe.rs:113-136`）从每个引擎 exe 里读五项，任一项读不到就报错而不是猜：

| 取的项 | 判据 | 出处 |
| --- | --- | --- |
| 双字节首字节上限 `lead_hi` | 字节序列 `3C 81 72 ?? 3C XX 76`（`cmp al,81h / jb / cmp al,XX / jbe`），`XX` 就是上限；出现 0 处或 ≥2 处都报错 | `engines/eagls/src/exe.rs:114-132` |
| 说话人可带 `,数` | exe 里有分隔符表 `6A 00 6A 2C 6A 3D 6A 0A 6A 0D`（`push 0 / ',' / '=' / LF / CR`），只有 g1 一代有 | `engines/eagls/src/exe.rs:133` |
| 两个密钥串 | 以 0 结尾的明文 `INDEX_KEY` 与 `DATA_KEY` | `engines/eagls/src/exe.rs:29-30,134` |
| 正文写法 | 排正文的函数按单字节查跳转表：`83 C0+r DE / 83 F8+r 3D` 为 old（原样段 `"…"`），`83 C0+r D8 / 83 F8+r 37` 为 new（原样段 `<…>`）；old 有两处、都是 old 才算 old | `engines/eagls/src/exe.rs:52-70` |
| 启动脚本 | 以 0 结尾的 `IniScriptPri.dat` | `engines/eagls/src/exe.rs:49,135` |

密钥取不到原样串时的兜底：把 exe 里的可打印字符串逐个当密钥试，用“全部封包索引都解得开”核对索引密钥、用“脚本封包第一个成员解得开且能转 IR”核对数据密钥，唯一才认（`engines/eagls/src/exe.rs:258-350`、`engines/eagls/src/game.rs:114-122`）。两个 exe 的说话人写法不一致时报错并要求移走不用的 exe（`engines/eagls/src/exe.rs:299-308`）。

### 1.4 Support 表（原样）

`engines/eagls/src/engine.rs:89-97`：

| 类别 | 支持项 |
| --- | --- |
| archive | `.idx`、`.pak` |
| audio | `.ogg`、`.wav` |
| image | `.gr`、`.bmp`、`.png` |
| script | `.dat` |
| video | `<ffmpeg>` |

## 2. 封包格式：`NAME.idx` + `NAME.pak`

一对文件：`NAME.idx` 是索引，`NAME.pak` 是成员数据首尾相接、**没有文件头**（`engines/eagls/src/pak.rs:1-26`）。位置由索引算，成员之间没有空隙，也没有压缩。

### 2.1 索引文件与头部字段

```text
NAME.idx = 加密的索引行 × 行数  +  u32 种子（明文，末 4 字节）
索引行（解密后）= 名字（CP932，NUL 结尾、0 填充） + 偏移 + 长度
```

| 偏移（长行 40 B） | 类型 | 含义 | 出处 |
| --- | --- | --- | --- |
| `0x00..0x18` | `[u8;24]` | 成员名（CP932，`0` 结尾，其余填 0；原字节原样保留） | `engines/eagls/src/pak.rs:239-260` |
| `0x18..0x20` | `u64` LE | 偏移字段 = 成员在 `.pak` 里的位置 + `BASE` | `engines/eagls/src/pak.rs:43,257,279` |
| `0x20..0x24` | `u32` LE | 长度（低 32 位） | `engines/eagls/src/pak.rs:254` |
| `0x24..0x28` | `u32` LE | 长度高 32 位，**必须为 0**（引擎只读低 32 位） | `engines/eagls/src/pak.rs:246-253` |

| 偏移（短行 28 B） | 类型 | 含义 |
| --- | --- | --- |
| `0x00..0x14` | `[u8;20]` | 成员名（CP932） |
| `0x14..0x18` | `u32` LE | 偏移字段（= 位置 + `BASE`） |
| `0x18..0x1C` | `u32` LE | 长度 |

`BASE = 0x174B`（`engines/eagls/src/pak.rs:43`）：第一个成员的偏移字段就是 `0x174B`，所以真实位置 = 字段 − `BASE`，解析时做减、写回时做加（`engines/eagls/src/pak.rs:257,279`）。

### 2.2 三种容量与“表尾”

引擎按 exe 里写死的长度读索引，因此只认三种形状（`SHAPES`，`engines/eagls/src/pak.rs:55`）：

| 形状 | 行长 | 行数 | 文件长度 | 见于 |
| --- | --- | --- | --- | --- |
| `Short` | 28 | 10 000 | 280 004 | 较老的版本（old） |
| `Long` | 40 | 10 000 | 400 004 | g2 / g3 |
| `Long` | 40 | 20 000 | 800 004 | g1 |

其他长度一律报错，不按自洽去猜（`engines/eagls/src/pak.rs:208-218`）。表在“长度低 32 位 = 0”的行结束（`engines/eagls/src/pak.rs:236-238`），由此得到两条硬限制：

- **不能有 0 字节成员**：它后面的成员引擎全都看不到，新建/回封时直接拒绝（`engines/eagls/src/pak.rs:325-333`）；
- **成员数上限 = 不超过 N 的最大素数 − 1**（N：1 万行 10000、2 万行 19000），即 9972 / 18978（`engines/eagls/src/pak.rs:364-378`，测试值见 `:712`）。

### 2.3 索引加密

| 项 | 值 | 出处 |
| --- | --- | --- |
| 发生器 | MSVC C 运行库 `rand()`：`seed = seed*214013 + 2531011`，取 `(seed>>16) & 0x7FFF` | `engines/eagls/src/crypt.rs:12-20` |
| 种子 | 索引文件末 4 字节（明文） | `engines/eagls/src/pak.rs:226` |
| 密钥 | `INDEX_KEY`（exe 里的明文字符串 `1qaz2wsx…^[]`） | `engines/eagls/src/exe.rs:29` |
| 运算 | 整个索引（不含末尾种子）逐字节 `b ^= key[rand() % key.len()]`，加密与解密同一个操作 | `engines/eagls/src/crypt.rs:58-65`、`engines/eagls/src/pak.rs:228,300` |

`CRand(1)` 的前三个输出是 41、18467、6334（`engines/eagls/src/crypt.rs:84-85`），是可核对的算法指纹。密钥错时不会“解出一堆乱码”，而是被结构校验拦下：名字没有结尾 0、偏移比 `BASE` 小、与前一个成员重叠、长度高 32 位非 0（`engines/eagls/src/pak.rs:230-259`）。

### 2.4 读取与回封：逐字节一致

| 环节 | 实现 | 要点 |
| --- | --- | --- |
| 打开 | `Archive::open`（`engines/eagls/src/pak.rs:425-437`） | `.pak` 只读 `mmap`（空文件退化为 `None`），索引走 `Index::open_cached`（`:402-420`，缓存池 `engine/eagls/index`） |
| 读成员 | `Archive::read`（`engines/eagls/src/pak.rs:450-456`） | 越界报错，不解密（加密在成员内容自己的层） |
| 改名/改数据 | `Index::with_members`（`engines/eagls/src/pak.rs:308-358`） | 沿用原行的 `raw_name` 原字节（0 之后的内容也照旧），偏移按新长度首尾相接重排，空行区随之增减 |
| 生成索引 | `Index::build`（`engines/eagls/src/pak.rs:267-303`） | 加密后再追加明文种子 |
| 回封 | `repack` / `repack_full`（`engines/eagls/src/pak.rs:460-510`） | `.idx` 与 `.pak` 各自先写 `*.vnab-part-*` 临时文件，全部落盘后原子替换，避免两者失步；拒绝覆盖正在读的封包 |
| 增量回封 | `repack_incremental`（`engines/eagls/src/pak.rs:515-622`） | 以“输出封包指纹与输入一致”为前提做基底累积，按成员名（不分大小写）替换/删除/新增，连续导入不互相覆盖 |
| 新建 | `create`（`engines/eagls/src/pak.rs:625-654`） | 必须给合法的（行长, 行数）与种子 |

逐字节一致的条件写在模块说明与测试里：容量、种子、空行、每行名字字段全部照原文件，不改时 `build(parse(x)) == x`（`engines/eagls/src/pak.rs:26,681,774`）。成员数据本无压缩，因此 `.pak` 只是按索引顺序把成员首尾相接再写一遍（`engines/eagls/src/pak.rs:494-505`）。

```mermaid
graph TD
    A["NAME.idx"] --> B["shape_of 长度<br/>280004 / 400004 / 800004"]
    B --> C["xor_crand(seed=末4字节, INDEX_KEY)"]
    C --> D["逐行解析<br/>名字 / 偏移−0x174B / 长度"]
    D --> E["Archive：mmap NAME.pak<br/>成员按需切片"]
    E --> F["with_members：重排偏移<br/>保留 raw_name"]
    F --> G["build：加密 + 追加种子"]
    G --> H["原子写 .idx 与 .pak"]
```

## 3. 图像：`.gr`

`.gr` 是“加密 + LZSS 压缩的 BMP”（`engines/eagls/src/gr.rs:1-18`）：

```text
文件 = LZSS 流（开头最多 0x174B 字节加密）  +  u8 种子
```

| 项 | 值 | 出处 |
| --- | --- | --- |
| 加密范围 | 流的前 `min(流长, 0x174B)` 字节 | `engines/eagls/src/gr.rs:27,41-48` |
| 发生器 | Lehmer（乘数 48271，Schrage 分解 q=44488 / r=3399，模 2³¹−1，输出取高 8 位），播种先异或 `123459876` | `engines/eagls/src/crypt.rs:22-39` |
| 种子 | 文件最后一个字节（`seed_of`） | `engines/eagls/src/gr.rs:35-37` |
| 密钥 | `DATA_KEY`（`EAGLS_SYSTEM`） | `engines/eagls/src/exe.rs:30` |
| LZSS | 4096 字节环形窗口，写指针从 `0xFEE` 起，窗口初值全 0；标志字节从低位起，1 = 原样一字节，0 = 两字节引用（低 12 位位置、高 4 位 + 3 为长度 3–18） | `engines/eagls/src/gr.rs:29-32,56-99` |
| 压缩器 | 照经典 `lzss.c`（二叉查找树找最长匹配），未改动的图重新压缩与原文件逐字节相同 | `engines/eagls/src/gr.rs:103-282` |

### 3.1 解出来的 BMP 怎么读

引擎不看 `bfOffBits` / `biClrUsed` / `biCompression`，按**固定布局**读（`engines/eagls/src/gr.rs:11-16`、`Header::read`，`:347-415`）：

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 信息头 | 从 `+14` 起 | `engines/eagls/src/gr.rs:349` |
| 调色板 | 固定在 `+0x36`，256 项，每项 `B G R 0` | `engines/eagls/src/gr.rs:424-427` |
| 像素起点 | 24 / 32 位 `+0x36`；8 / 16 位 `+0x436` | `engines/eagls/src/gr.rs:361-365` |
| 行步幅 | 8 位 = 宽；16 位 = 2×宽；32 位 = 4×宽；24 位老一代 = 3×宽，新一代 = 3×宽 + 宽%4 | `engines/eagls/src/gr.rs:361-396` |
| 高度 | 必须为正（自下而上存放） | `engines/eagls/src/gr.rs:350-357` |
| 位深 | 只接受 8 / 16 / 24 / 32 | `engines/eagls/src/gr.rs:397` |
| 16 位 | 第 1 字节是调色板下标、第 2 字节是透明度 | `engines/eagls/src/gr.rs:445-448` |

24 位且宽不是 4 的倍数时两代读法不同，而本工具还无法从 exe 判定是哪一代，因此两种步幅都算、只认唯一能和像素区长度对上的一种（文件正好到末尾或补齐到 4 字节整倍数），都对不上或都对上就报错（`engines/eagls/src/gr.rs:366-396`）。

### 3.2 解码入口

| 用途 | 函数 | 出处 |
| --- | --- | --- |
| 只读宽高 | `gr::size` | `engines/eagls/src/gr.rs:285-290` |
| GR → BMP 字节 | `gr::decode` | `engines/eagls/src/gr.rs:299-304` |
| BMP → RGBA8 | `gr::bmp_pixels` | `engines/eagls/src/gr.rs:430-455` |
| 任意格式（GR/BMP/PNG）→ 像素 | `images::format_pixels` | `engines/eagls/src/images.rs:111-120` |
| BMP → 像素（按原图位深与调色板写回，新颜色自动量化 256 色） | `gr::pixels_bmp` | `engines/eagls/src/gr.rs:604-717` |
| PNG 编解码 | `png::encode` / `png::decode` | `engines/eagls/src/png.rs:6-36` |
| 结构化检视报告 | `gr::inspect_bmp` | `engines/eagls/src/gr.rs:458-597` |

EAGLS 的图片格式**没有帧、没有差分图层**：立绘的“身体 + 表情”是游戏脚本用多条画图命令叠出来的，差分属于图库层的合成（见 §6.3），不是文件格式的一部分。

## 4. 脚本与文本

### 4.1 `.dat` 容器

```text
0x000  标签表：100 项 × { 名字[32]（0 结尾、0 填充）, u32 标签在正文里的位置 }
0xE10  正文（脚本源码，窄字节文本）
之后   1 字节结束符（和正文一起加密）
末尾   1 字节加密种子
```

（`engines/eagls/src/script.rs:3-8`；常量 `LABELS = 100`、`LABEL_ROW = 36`、`LABEL_NAME = 32`、`HEADER = 0xE10`，`:42-45`）

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 正文加密 | 每隔一个字节（第 0、2、4…）用 C 运行库发生器按 `DATA_KEY` 异或，种子 = 文件最后一个字节按**有符号**扩展 | `engines/eagls/src/script.rs:121-123`、`engines/eagls/src/crypt.rs:58-65` |
| 结束符 | 算在正文里一起加密，所以文件倒数第二个字节不一定是 0 | `engines/eagls/src/script.rs:10-12` |
| 标签 | 正文里引号外的 `$名字`（到行尾），标签表按出现顺序生成；上限 100 个、名字 ≤ 31 字节 | `engines/eagls/src/script.rs:13-14,64-103` |
| 标签表与正文不符 | 原表原样保留（导出多一行 `.labels`），此时正文不能改，改了引擎会跳错 | `engines/eagls/src/script.rs:32,145-154` |
| 正文长度上限 | exe 里 `ReadFile` 写死：早期 100000、后续 500000；超 500000 拒绝写回 | `engines/eagls/src/script.rs:335-338` |

### 4.2 导出文本（可编辑）

默认排版（`.layout 1`）：一行一条语句，块内缩进，行尾 ` \` 表示原脚本里下一条接在同一行（`engines/eagls/src/script.rs:186-195`、`engines/eagls/src/layout.rs:1-40`）。真实样例（来自 `engines/eagls/src/script.rs:445` 的断言）：

```text
;! vnab 脚本：T.idx/a.dat
;! $ 开头的行是标签（标签表写回时自动生成）；.encoding 是正文的编码，写回也按它
.encoding cp932
.layout 1
.seed 83
$start

set_string("_A", "$x")
text(1, "「あ」") \
name("優衣")
```

不排版（`--raw`）时一行对应原文一行，语句与逆波兰式都是引擎原样写法，例如 `52("_A","$x")`、`&1"「あ」"#優衣`（`engines/eagls/src/script.rs:447`）。

| 指示行 | 含义 | 出处 |
| --- | --- | --- |
| `.encoding` | 正文编码，写回也按它；必填，缺了拒绝 `import` | `engines/eagls/src/script.rs:309-311` |
| `.seed` | 加密种子（一个字节的十六进制），之后的全部行都是正文 | `engines/eagls/src/script.rs:286-292` |
| `.layout 1` | 正文按 `layout` 排过版 | `engines/eagls/src/script.rs:276-283,47` |
| `.labels` | 原脚本标签表（与正文不符时才有），写回照抄 | `engines/eagls/src/script.rs:197-199` |
| `.terminator` | 结束符不是 0 时才有 | `engines/eagls/src/script.rs:203-205` |

排版映射（`engines/eagls/src/layout.rs:41-56`）：`120,N(…){` → `if (…) {`、`122` → `else if`、`121` → `else`、`123` → `until`、`}N;` → `}`、`124()` → `break`、`125()` → `continue`、`&编号"正文"` → `text(编号, "正文")`、`#名字,图条=语音` → `name("名字", plate=…, voice=…)`、逆波兰式 ↔ 中缀。

### 4.3 指令表（节选）

命令号与业务名来自 `engines/eagls/src/vm.rs:44-142` 的命令表；语义按核实过的引擎命令表：

| 号 | 业务名 | 作用 | 号 | 业务名 | 作用 |
| --- | --- | --- | --- | --- | --- |
| 0 | `load_image` | 加载图片到平面 | 52 | `set_string` | 设置字符串变量 |
| 3 | `present_screen` | 刷新屏幕 | 54 | `substring_bytes` | 按字节取子串 |
| 12 | `render_scene` | 合成场景到平面 | 55 | `set_integer` | 设置整型变量 |
| 15 | `set_layer_state` | 设置层显示状态 | 58 | `compare_strings` | 字符串比较 |
| 17 | `set_child_layer` | 设置子层及源/目标矩形 | 59 | `format_string` | 格式化字符串 |
| 19 | `set_layer` | 设置显示层 | 61 | `open_movie` | 装载影片 |
| 20 | `set_background` | 设置背景 | 62 | `control_movie` | 控制影片播放 |
| 24 | `set_message_windows` | 名字窗/正文窗显示方式 | 71 | `set_choice_text` | 设置选项文字 |
| 30 | `wait_click` | 等待点击并记回溯点 | 72 | `show_choices` | 显示选项并等待 |
| 40 | `set_restore_point` | 设置回溯与存档点 | 80 | `create_script_thread` | 启动脚本线程 |
| 41 | `jump_script` | 跳转到脚本标签 | 100 | `play_sound` | 播放声音 |
| 42 | `call_script` | 调用脚本子程序 | 143 / 161 | `set_message_text` / `set_message_text_new` | 设置当前正文 |
| 43 | `return_script` | 从子程序返回 | 151 | `set_name_format` | 设置说话人名字格式 |
| 46 | `wait_ms` | 等待毫秒 | 171 | `write_global_save` | 写全局存档 |
| 47 | `set_scene_title` | 设置章节标题 | 199 | `append_audio_sequence` | 追加连续播放音频 |

块结构不用命令号：`120` / `121` / `122` / `123` 是 `if` / `else` / `else if` / `loop`（`BlockKind`，`engines/eagls/src/vm.rs:545-550`）；沙箱只真正执行赋值、字符串命令、跳转、调用与块逻辑，其余命令只记成事件（`engines/eagls/src/vm.rs:1-22`）。

### 4.4 翻译文本（◇◆ 双行）

一个脚本一个文本，三种条目（`engines/eagls/src/msg.rs:1-25`）：

| 种类 | 脚本里的写法 | 取哪一段 |
| --- | --- | --- |
| `msg` | `&编号"正文"`、`&编号'正文'` | 引号里面；句中码 `(e)` `(y=…)` 照抄 |
| `name` | `#名字…`、`!名字…`（到行尾） | 名字到 `=`；g1 一代也在 `,` 停（`engines/eagls/src/speaker.rs:53-70`） |
| `str` | 命令参数里的 `"字符串"` | 只列引擎拿来显示的：`47` 章节标题、`71` 选项两段、`143`/`161` 当前正文、`151` 名字格式；以及 `52`/`59` 赋给“显示用字符串变量”的字面值 |

显示参数的常量表是 `DISPLAY_ARGS = [(47,0),(71,1),(71,2),(143,0),(161,0),(151,1),(151,2)]`（`engines/eagls/src/msg.rs:61`）；变量沿 `52`/`54`/`59` 的赋值边反向传播（`Display::of`，`engines/eagls/src/msg.rs:128-171`）。真实样例（列表顺序来自 `engines/eagls/src/msg.rs:450` 的测试正文）：

```text
//! vnab 翻译文本：SCPACK.idx/sca01.dat
//! ◇ 行是原文，只改 ◆ 行；// 开头的是注释

◇00000000◇name◇絵夢
◆00000000◆name◆絵夢
◇00000001◇msg◇「あ(e)い」
◆00000001◆msg◆「あ(e)い」
◇00000005◇str◇助ける
◆00000005◆str◆助ける
```

回注只把 ◆ 行放回原来的字节区间，脚本其余部分一个字节不动（`import_text`，`engines/eagls/src/msg.rs:321-444`）。为避免“写进去引擎读不出来”，导入时逐条核对：

| 检查 | 规则 | 出处 |
| --- | --- | --- |
| 编号 / 种类 / 原文 | 必须与当前脚本一致，否则提示重新导出 | `engines/eagls/src/msg.rs:334-341` |
| 引号 | 译文不能含括它的那种引号 | `:378-381` |
| 名字 | 非空、不以 `:` 开头、不含 `=`，g1 还不含 `,` | `:382-393` |
| 花括号 | 半角 `{` `}` 个数必须与原文相同（引擎数括号不看引号） | `:394-404` |
| 变量展开 | 半角 `_名` `@名` `:名` 只能用原文里已有的 | `:405-415` |
| 句中代码 | 只认 `(e)` `(r)` `(h)` `(c=…)` `(s=…)` `(f=…)` `(y=…)` | `:294-318` |
| 原样段 | 半角 `<` 不能比原文多（新一代把 `<…>` 当原样段） | `:417-424` |

### 4.5 脚本 → IR → port

`Script::to_ir_with` 把正文按引擎顶层分派切成语句，一条语句一条 IR 指令（`engines/eagls/src/ir.rs:1-20`）：

| 开头 | 语句 | IR |
| --- | --- | --- |
| `$` | 标签（到行尾） | `record`，参数 `label` |
| `/` `;` | 注释 | `no_op`，参数 `text` |
| `~` | 回想注释文 | `append_text_history` |
| `#` `!` | 说话人行 | `configure_text`（variant `speaker`） |
| `&` | 正文 | `show_text`，参数 `text_id`、`text` |
| `:` `@` `_` | 赋值（逆波兰式） | `store` |
| `\` / `%` | 不等待 / 结束线程 | `engine_call` / `halt` |
| 其它 | 命令、块头 | 见 `ir::command_op` |

字节区间是**解密后资源里的偏移**（标签表 `0..0xE10`，正文 `0xE10..`），无法解析的行整行记 `unknown`（`engines/eagls/src/ir.rs:18-19`）。移植导出顺序：读全部脚本（脚本封包成员 + 脚本目录里的散文件补丁，`engines/eagls/src/port.rs:55-116`）→ 全部转 IR → `port_scene` 映射核心事件、`port_text` 规范文字 → 资源 / 角色 / 台词 / 变量 → `ir/` → `ext/eagls/`（`engines/eagls/src/port.rs:1-5,320-514`）。

## 5. 虚拟路径与覆盖机制

EAGLS 没有补丁包格式，**补丁就是散文件**（`engines/eagls/src/merged.rs:1-6`）。`Merged::build` 把封包成员和同类散文件合并成“引擎实际看到的资源”一张表（`engines/eagls/src/merged.rs:145`）：

| 资源 | 引擎查找次序（前者优先） | 出处 |
| --- | --- | --- |
| 图片 | 散 `名.bmp` → 散 `名.png` → 散 `名.gr` → 封包 `名.bmp` → 封包 `名.png` → 封包 `名.gr` | `engines/eagls/src/images.rs:37-47` |
| 声音 | 散 `.wav` → 封包 `.wav` → 散 `.ogg` → 封包 `.ogg` | `engines/eagls/src/merged.rs:3-5`、`engines/eagls/src/port.rs:186-195` |
| 脚本 | 散文件在前（同名的散文件是成员的 update） | `engines/eagls/src/port.rs:53-54` |

顶栏“虚拟路径”开着时，游戏根节点直接列合并结果，已合并进虚拟树的 `.idx` / `.pak` 被封包外的散文件替换后不再重复列出（`engines/eagls/src/browse/mod.rs:435-465`、`:319-350`）。`Merged` 还提供三样东西给预览用：`updates()`（成员被谁替换）、`note(loc)`（说明串）、`overridden_base(loc)`（被覆盖的基版位置，用于生成红绿差异，`engines/eagls/src/merged.rs:222-266`、`engines/eagls/src/browse/mod.rs:474-496`）。

## 6. 资源视图与预览映射

### 6.1 `children`

| 位置 | 返回 | 出处 |
| --- | --- | --- |
| `Loc::Path(root)` 且虚拟路径开 | `merged.items(None)`：合并后的树 | `engines/eagls/src/browse/mod.rs:442` |
| `Loc::Path(目录)` | 子目录在前、按名字排序；成对的 `NAME.idx` + `NAME.pak` 合成一项（大小取 `.pak`） | `engines/eagls/src/browse/mod.rs:321-350` |
| `Loc::Path(封包)` | 成员列表；成员数 > 200（`vnab_kit::groups::LEVEL_MAX`，`crates/vnab-kit/src/groups.rs:22`）时按图库分组（仅 CG 封包，声音/脚本封包绝不触发脚本解析） | `engines/eagls/src/browse/mod.rs:280-317` |
| `Loc::Engine(EaglsLoc::Group)` | 虚拟文件夹这一层：先文件夹（带成员数与总大小）再成员 | `engines/eagls/src/browse/mod.rs:410-420` |
| `Loc::Engine(MergedLoc)` | 合并树的某一层 | `engines/eagls/src/browse/mod.rs:457-459` |

### 6.2 `load` 与 `Body` 变体

`load` = `content::load` + 合并视图的说明/差异（`engines/eagls/src/browse/mod.rs:471-497`、`engines/eagls/src/browse/content.rs:318`）。种类按“引擎怎么用它”定，只有没有签名约定的才读 64 字节文件头（`engines/eagls/src/browse/content.rs:37-113`、`engines/eagls/src/classes.rs:1-39`）：

| 种类 | `Body` 变体 | 说明 |
| --- | --- | --- |
| `.gr` / BMP / PNG | `Body::Image` | GR 解密解压成 BMP 再转 RGBA8 |
| `.dat` 脚本 | `Body::Text`（带 `Table`） | 排版后的文本 + 语句表，可编辑回编 |
| OGG / WAV | `Body::Audio` | 宿主解码 |
| 影片 | `Body::Video`，有配乐时 `MovieSource::Scored` | 配音从脚本算（`engines/eagls/src/movies.rs:1-20`） |
| `EAGLS.INI` / `.txt` / `.toml` | `Body::Text` | 其他无签名的一律十六进制 |
| 存档 | `Body::Info` 摘要 + 单独的状态块预览 | `engines/eagls/src/browse/content.rs:667-678` |

### 6.3 立绘 / CG 划分与差分合成

引擎没有“立绘表”：一张图由哪几张叠成，是游戏脚本算出来的。图库因此真的把游戏的绘制例程跑一遍（`engines/eagls/src/vm.rs` 沙箱 + `engines/eagls/src/screen.rs` 画面状态），每次调用后看层里现在显示什么（`engines/eagls/src/gallery.rs:1-18`）：

| 步骤 | 规则 | 出处 |
| --- | --- | --- |
| 分类 | 例程画出的图大多带成片透明（抽样 ≤9 张，半数以上透明像素 > 5%）→ 立绘，否则 CG / 背景 | `engines/eagls/src/gallery.rs:449-456` |
| 立绘两级 | 人物（名字开头相同的）→ 身体（同一张底图上换表情） | `engines/eagls/src/gallery.rs:9-15` |
| 人物归属 | 用“这一组在场时说话的人”投票，分数 = 组内次数² ÷ 该人总次数，需 ≥3 次且占比过阈值 | `engines/eagls/src/gallery.rs:466-470` |
| CG 两级 | 名字开头 → 再细一段；脚本没直接写名字的图归 CG 页“其余” | `engines/eagls/src/gallery.rs:14-17` |
| 合成 | 第一层整块拷入（连透明度），其后按自身 alpha 覆盖、透明度累加并封顶 255；状态 2 的层按“颜色字节非 0 才盖”处理 | `engines/eagls/src/images.rs:317-370` |
| 单层预览 | `render_layer` 只解目标层，其余层仅读文件头算画布 | `engines/eagls/src/images.rs:277-300` |

图库还充当浏览器里的虚拟文件夹骨架：立绘 / CG → 类别（游戏的例程名）→ 一级 → 二级（`engines/eagls/src/browse/groups.rs:1-20`），结果按游戏指纹缓存在 `engine/eagls/gallery`（`engines/eagls/src/images.rs:421-470`）。

存档列举：读游戏目录 `Save\` 下的 `*.sav`，按文件名分两种布局——`GlobalSave.sav` 是全局存档（1 块），`<前缀>NNN.sav` / `Auto<前缀>N.sav` 是存档槽（2 块，各含 16 字节 `SYSTEMTIME`）（`engines/eagls/src/save.rs:1-33`、`:141-151`）。`Save\` 目录是命令行与浏览器的固定入口，`save export/import` 也接受 `--only` 选文件名（`engines/eagls/src/cmd/sav.rs:18-50`）。

## 7. 命令行

`vnab eagls [-g 游戏目录] [-w 工作目录] [-j 线程数] <命令>`，全局选项另有 `--index-key` / `--data-key`（两个必须一起给，`engines/eagls/src/cmd/mod.rs:77-86,202-206`）。分派入口 `engines/eagls/src/cmd/mod.rs:214-231`：

| 命令 | 子命令 | 作用 | 代码位置 |
| --- | --- | --- | --- |
| `info` | — | 密钥与来源、各封包布局/容量/种子/成员种类 | `cmd/mod.rs:384` |
| `pak` | `list` | 列成员 | `cmd/mod.rs:560` |
| `pak` | `extract` | 解包到 `archive\unpack\<封包>\` | `cmd/mod.rs:642` |
| `pak` | `pack` | 回封（`--sync` 同步新增与删除） | `cmd/mod.rs:841` |
| `scr` | `export` | 脚本导出可编辑文本（`--raw` 不排版） | `cmd/mod.rs:949` |
| `scr` | `import` | `scr\wk` 里的文本写回并回封 | `cmd/mod.rs:1089` |
| `msg` | `export` / `import` | ◇◆ 翻译文本导出 / 回注 | `cmd/msg.rs:51` |
| `save` | `export` / `import` | 存档解成状态块、变量、缩略图 / 压回（`--thumb 位置:宽x高`） | `cmd/sav.rs:298` |
| `pic` | `export` | GR → PNG | `cmd/mod.rs:1120` |
| `pic` | `convert` | `fix_finish` 的 PNG 按原成员格式转回 | `cmd/mod.rs:1235` |
| `pic` | `import` | 用 `pic\new` 的图替换成员并回封 | `cmd/mod.rs:1285` |
| `pic` | `gallery` | 图库清单（`--render` 把合成好的图写到 `gallery\{sprite,cg,other}\`） | `cmd/mod.rs:1328` |
| `pic` | `viewer` | 立绘查看器 GUI（`--orig` 只看原图） | `cmd/mod.rs:229` |

文本类导出写 `txt`（覆盖），写回读 `wk`（`wk` 里没有的先从 `txt` 复制，已有的不动，`engines/eagls/src/cmd/mod.rs:21-22,345-351`）。

`port.rs` 的输出是一个 `vnab-port` v2 数据包（`engines/eagls/src/port.rs:320-514`）：

| 位置 | 内容 |
| --- | --- |
| `manifest.toml` | 画面大小与标题（`EAGLS.INI`）、`engine_version = "short-10000"` 之类的形状串、入口场景、`source_lang` / `player_names` |
| 资源 | 图片一律无损 PNG（`{id}.png`），声音与影片原样（`{id}.{ext}`） |
| 场景 | 每个脚本一个场景（IR → 核心事件） |
| `lines` / `characters` / `variables` | 台词、说话人（id 是原名，`{player:1}` 这类）、变量（`@`/`:` 进 `system`，`_` 进 `game`） |
| `ir/` | 每个场景一份无损 IR（`--ir`） |
| `ext/eagls/engine.toml` | 索引密钥、数据密钥、来源、`comma_speaker`、每个封包的 `layout` / `rows` / `members` / `seed` |
| `ext/eagls/ini.toml` | `EAGLS.INI` 原样设置树（按读取编码解码） |
| `ext/eagls/commands.toml` | 用到的命令：号、业务名、说明、IR 操作、出现次数 |
| `ext/eagls/scripts.toml` | 每个场景的出处、编码、种子、结束符 |

## 8. 已知限制与未实现项

| 限制 | 表现 | 出处 |
| --- | --- | --- |
| 24 位 GR 的行对齐世代判定 | 宽不是 4 的倍数时无法从 exe 判断老/新一代，只认唯一对得上的一种；两种都对不上或都对上就拒绝读写 | `engines/eagls/src/gr.rs:366-396` |
| 正文写法世代 | 排正文的函数认不出（一处都没有或不止一处）时 `text_form = None`，只能按正文实际形态处理 | `engines/eagls/src/exe.rs:52-70,42-43` |
| 脚本缓冲无法定位 | “500000 / 100000”来自反汇编，但 `ReadFile` 的调用是经寄存器传参，本工具还不能从 exe 定位它，所以只按 500000 拦、超 100000 只提醒 | `engines/eagls/src/script.rs:335-338` |
| 保留标签表的脚本 | 标签表与正文不符时原表原样保留，正文一改就拒绝写回（表里的位置属于旧正文） | `engines/eagls/src/script.rs:145-154` |
| 引擎读不动的索引 | 非 280004 / 400004 / 800004 字节一律报错，不按自洽修复 | `engines/eagls/src/pak.rs:208-218` |
| 0 字节成员 / 成员数上限 | 0 字节成员会让后续成员全部消失；成员数受哈希表长 − 1 限制（9972 / 18978） | `engines/eagls/src/pak.rs:325-333,364-378` |
| 说话人写法冲突 | 多个引擎 exe 的 `,数` 能力不一致时报错，要求移走不用的 exe | `engines/eagls/src/exe.rs:299-308` |
| 首字节表与正文编码 | 正文是 GBK 而 exe 未打补丁（上限仍是 0xA0）时会被引擎切错，工具会数出不匹配处并报错，要求指定 `--encoding` | `engines/eagls/src/script.rs:340-402`、`engines/eagls/src/game.rs:220-229` |
| 存档状态块字段 | 块内字段布局随版本变，不再往下拆：导出成原样二进制，改完再压回 | `engines/eagls/src/save.rs:26-30` |
| 存档缩略图位置 | 未知块大小时查不到已核实的位置，导出缩略图会报错，需 `--thumb 位置:宽x高` | `engines/eagls/src/cmd/sav.rs:28-30,70` |
| 图库推算的局限 | 脚本按书写顺序走、不管分支，每脚本从空画面开始；例程跑到步数上限还没画出图就放弃 | `engines/eagls/src/gallery.rs:8-18,65` |
| 影片配音推算 | 每个脚本开头当作没有声音在放，跨脚本的 BGM 不知道 | `engines/eagls/src/movies.rs:16-20` |
| 封包子目录 | 封包不支持子目录（EAGLS 的封包是一层平铺） | `engines/eagls/src/browse/mod.rs:902,915` |
