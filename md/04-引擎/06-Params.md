# Atelier Kaguya params（params）

`vnab-params` 是アトリエかぐや「params 系」引擎插件：识别游戏、解析 `params.dat`（引擎的每游戏配置与 LINK 密钥）、解包与回封 LINK3–LINK6 封包、解码 BMP / AP 家族 / ANM / PLT 图片、反汇编与回编 `[SCR-Ver5.x]` 脚本、导出与回注 `message.dat` 文本、读写存档与系统 ini，并提供资源浏览后端、立绘合成与移植数据包导出。`Start.exe` 里写死的数据（变量名表、GUI 对话框、各静态表位置）用静态反汇编提取，不运行程序。

> 代码位置：`engines/params/src/`（相对仓库根；69 个文件、31 672 非空行）

## 1. 插件定位、注册与识别

### 1.1 元信息与注册

| 项 | 值 | 出处 |
| --- | --- | --- |
| crate / 产物 | `vnab-params`，`crate-type = ["cdylib"]` | `engines/params/Cargo.toml:1-11` |
| `id()` / `name()` | `params` / `Atelier Kaguya params` | `engines/params/src/engine.rs:32-39`、`:14-22` |
| `description()` | `アトリエかぐや「params 系」引擎：params.dat、LINK 封包、scr 脚本、message.dat、图片、存档` | `engines/params/src/engine.rs:41-47` |
| 注册 | `pub static ENGINE` + `register_engine!(ENGINE)` | `engines/params/src/lib.rs:41-43` |
| 依赖要点 | `iced-x86`（主程序静态反汇编）、`image`/`png`（位图）、`memmap2`（封包映射）、`encoding_rs`；`windows-sys` 仅 Windows 且只用于 `FILETIME → SYSTEMTIME` | `engines/params/Cargo.toml:16-36`、`engines/params/src/archive.rs:495-497` |

`windows-sys` 的用途只有一处：解包时把封包条目的 `FILETIME` 时间戳转成本地时间（`FileTimeToLocalFileTime` + `FileTimeToSystemTime`，`engines/params/src/archive.rs:495-497`），不涉及进程读取。

### 1.2 识别证据

| 依据 | 实现 | 判据 |
| --- | --- | --- |
| `pe_evidence` | `engines/params/src/engine.rs:49-51` | exe 里**同时**有 `[SCR-PARAMS]` 与 `[SCR-MESSAGE]`（`PE_MARKERS`，`engines/params/src/engine.rs:24-27`）：前者校验 `params.dat`、后者校验 `message.dat`；不看文件名与游戏标题 |
| `layout_evidence` | `engines/params/src/engine.rs:53-64` | 根目录 `params.dat` 的前 12 字节等于 `[SCR-PARAMS]`；文件不存在或不足 12 字节算“不是”，其余 I/O 错误照报 |
| `subdirs` | `engines/params/src/engine.rs:66-69` | `["save", "save_chs", "workplace"]`（存档目录与工作目录） |
| `supersedes` | 未覆盖 | trait 缺省 `None`（`crates/vnab-core/src/engine.rs:85`） |
| 主程序定位 | `engines/params/src/exe/mod.rs:7-8`、`engines/params/src/vars.rs:1-12` | 游戏目录里**同时**含两个文件头字符串的 `.exe`；原版与本地化版各读一遍，内容必须一致（只有表的地址不同） |

### 1.3 Support 表

`engines/params/src/engine.rs:79-120`：

| 类别 | 支持项 |
| --- | --- |
| archive | `.arc`，`head("LINK")` |
| audio | `.ogg` `head("OggS")`、`.wav` `head("RIFF")` |
| image | `.bmp` `head("BM")`；`.ap` `head("AP")`；`.ap0` `head("AP-0")`；`.ap2` `head("AP-2")`；`.ap3` `head("AP-3")`；`.anm` `head("AN00"/"AN10"/"AN20"/"AN21")`；`.plt` `head("PL00"/"PL01"/"PL10"/"PL11"/"PL20"/"PL30")`；`.png` |
| script | `.scr` `head("[SCR-Ver5]"/"[SCR-Ver5.1]"/"[SCR-Ver5.2]"/"[SCR-Ver5.3]")`；`.dat` `head("[SCR-MESSAGE]")`、`head("[SCR-PARAMS]")` |
| video | `.mpg`、`.mpeg`、`.wmv`、`.avi`、`.ymv`、`.mp4`、`<ffmpeg>` |

### 1.4 模块划分

| 模块 | 文件 | 行数 | 职责 |
| --- | --- | --- | --- |
| `link` | `link.rs` | 567 | LINK3–LINK6 解析、流式写回、条目编解码分派 |
| `keyed` | `keyed.rs` | 216 | LINK flag 4：图片像素与 params 密钥异或（新旧两种走法） |
| `compress` | `compress/{bits,bmr,huffman,lzss}.rs` | 129/275/153/106 | 位流、BMR、Huffman、LZSS |
| `params` | `params/{mod,binary,toml_io}.rs` | 417/1037/301 | `params.dat` 版本、字段、二进制读写、TOML |
| `archive` | `archive.rs` | 693 | 解包/回封工作流 + `_link.toml` 清单 |
| `scr` | `scr/{mod,ops,asm,disasm,ir,syntax,layers}.rs` | 172 起 | `[SCR-Ver5.x]` 脚本 |
| `msg` | `msg/{mod,textfmt,config,legacy,workflow}.rs` | 264/814/263/319/408 | `message.dat` 与 ◇◆ 文本 |
| `pic` | `pic/{mod,anm,program,rle,png,work}.rs` | 914/1537/504/113/65/437 | BMP / AP / ANM / PLT |
| `save` | `save/{mod,data,env,finfo,global,secret,unread}.rs` | 228 起 | 存档与系统 ini |
| `exe` | `exe/{mod,image,table,kinds,exec,gui}.rs` | 388/…/253/308/1665/1899 | 主程序静态提取 |
| `compose` / `gallery` | `compose.rs` / `gallery.rs` | 990 / 551 | 图层合成与查看器数据 |
| `browse` | `browse/{mod,content,vfs,groups,tools}.rs` | 1638/983/323/139/591 | `Game` 实现、预览、虚拟文件夹 |
| `cmd` | `cmd/mod.rs` + 12 文件 | 108 起 | 命令行与交互菜单 |
| `port` | `port.rs` | 1441 | 移植数据包导出 |

模块清单见 `engines/params/src/lib.rs:16-41`。

## 2. 封包与 `params.dat`

### 2.1 LINK 封包头部

| 版本 | 头部字段 | 出处 |
| --- | --- | --- |
| LINK3 | `"LINK3"` + `name[3]` | `engines/params/src/link.rs:3-5,153-167` |
| LINK4 / LINK5 | `"LINKn"` + `name[3]` + `u16 flags` | 同上 |
| LINK6 | `"LINK6"` + `u16 flags` + `u8 name_len` + `name[name_len]`（UTF-16LE） | 同上 |

### 2.2 条目与索引

每条目自描述：`u32 chunk_size`（含本字段）+ `u16 flags` + `u16 年` + `u8 月日时分秒` + 名字 + 载荷（直到 chunk 末尾）；表尾是 `u32 0`，其后可能有原样保留的尾随字节（`engines/params/src/link.rs:6-11,169-213`）。

| 字段 | 类型 | 含义 | 出处 |
| --- | --- | --- | --- |
| `chunk_size` | `u32` | 条目总长（含本字段）；0 表示表结束 | `:172-181` |
| `flags` | `u16` | 1 = LZSS，2 = BMR，4 = 像素与 params 密钥异或；LINK3 只有“非零即 BMR” | `:14-15,58-60,401-411` |
| 时间 | `u16 年` + 5×`u8` | `Timestamp`，导出成 `年-月-日 时:分:秒` | `:62-94,183` |
| 名字（LINK6） | `u16 n` + UTF-16LE | 长度奇数或有不成对代理项报错 | `:184-188,475-483` |
| 名字（其他） | `u8 n` + `[u8;2] reserved` + CP932 | CP932 解不出的字节无损转义 `{\xHH}` | `:189-195,469-472` |
| `offset` / `len` | `usize` | 载荷在封包中的绝对偏移与长度（解析时算，不落盘） | `:96-109,199` |

### 2.3 `params.dat`：版本、字段与密钥

`[SCR-PARAMS]v…` 文件头，支持 `v02`、`v03`、`v04`、`v05`～`v05.8`（版本号按 `major*10+minor` 存，`engines/params/src/params/mod.rs:14-46`）。文件顺序：文件头 → GameSystem → Pattern → （v02～v04 的 SceneLabel XOR 密钥）→ SceneLabel（`engines/params/src/params/binary.rs:36-63`）。解析后若还有未用字节立即报错，不静默忽略（`:46-60`）。

GameSystem 字段顺序（按版本裁剪，`engines/params/src/params/binary.rs:328-403`；版本表 `engines/params/src/params/mod.rs:336-354`）：

| 字段 | 类型 | 版本 | 含义 |
| --- | --- | --- | --- |
| `version_marker` | `u16` | v03+ | 布局标记（v02 没有） |
| `width` / `height` | `u32` | 全部 | 游戏画面尺寸 |
| `startup` | `u8 n` + 字节 | 全部 | 启动配置字节 |
| `title` / `append_title` / `brand` | 字符串 | 全部 | 标题、副标题、品牌（v02～v04 是短 ANSI + XOR 密钥，v05+ 是 UTF-16） |
| `copyright` | 字符串 | 仅 v02 | 版权 |
| `name_mode` | `u8` | 全部 | 0 不可改名、1 可改名、2 可改姓、3 姓名都可改 |
| `given_name` / `family_name` | 字符串 | 全部 | 默认名、姓 |
| `install` | `u8 n` × (`file`, `media`) | 全部 | 安装项 |
| `slots` | `u32 × 0/3/4` | v03+ | 文本资源槽计数；v05.2+ 是 4 个 |
| `xor_key` + `voices` / `byte_groups` / `sound_groups` | `u8` + 三张表 | v02～v05.1 | 旧式声音表 |
| `key` | `u32 n` + n 字节 | 全部 | **LINK flag 4 的 XOR 密钥**（可能 BMR 压缩，见下） |
| `name_selection` | `u8` | v05.5+ | 姓名选择模式 |
| `settings_present` + `setting1..3` | 3×`u8` 标记 + 设置树 | v05.2+ | 三棵设置树 |
| `triples` | `u32 n` × `[u32;3]` | v05.3+ | 三元组表 |
| `demos` | `u8 n` × (`[Demo3.0]` 程序) | v05.2+ | 开场/结尾演示 |
| `strings` / `places` | 字符串表 / (名字, `u32`) | v05.1+ | 字符串与地点 |
| `nested_name` / `nested` | 字符串 / 嵌套列表 | v05.4+ | 嵌套列表 |
| `thumbnails` / `scene_names` / `regist_cg` / `regist_scene` | 11 单元一组 | v05.3+ | 鉴赏画面 |

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 密钥位置 | `u32 n` + n 字节；解码时 `link_key()` 若以 BMR 魔术开头先 BMR 解压，长度必须是 32 的正整数倍 | `engines/params/src/params/binary.rs:430-434`、`engines/params/src/params/mod.rs:362-374` |
| 密钥用途 1 | LINK flag 4 的像素异或（`keyed::apply`） | `engines/params/src/keyed.rs:182-216` |
| 密钥用途 2 | `secret.ini` / `global.ini` 的标记与字（`0` 当 `0xFF`，越界取模） | `engines/params/src/save/mod.rs:21-27`、`engines/params/src/save/secret.rs:1-14` |
| 旧版编码 | v02～v04 字符串分“显示文字”与“标识符”两套编码（后者一般保持 cp932） | `engines/params/src/params/binary.rs:11-24` |
| 往返 | 读和写按同一张版本表，字段不靠原始字节拼接；未修改文件逐字节还原 | `engines/params/src/params/mod.rs:1-4`、`engines/params/src/params/binary.rs:1` |

### 2.4 密钥异或（flag 4）的两种走法

| 走法 | 规则 | 出处 |
| --- | --- | --- |
| 新（LINK5/6） | 第 n 块用从 `(n*32) % key_len` 开始的 32 字节密钥 | `engines/params/src/keyed.rs:40-51` |
| 旧（LINK3/4） | 第 n 块用从 `((n*8) % (key_len/32)) * 4` 开始的 32 字节 | `engines/params/src/keyed.rs:53-65` |
| 余量 | 先按 4 字节整块顺序异或，最后 1–3 字节与密钥**倒序**异或 | `:67-77` |
| 只变换像素区 | BMP 从 `bfOffBits` 起；AP/AP-2/AP-3 从头部之后；AN（AN00/01/20/21）、PL 逐个图片体按尺寸算区间 | `:92-215` |
| 别的数据 | 引擎同样跳过（依次认 BMP、AP、AN、PL，都不是就原样返回），这里也原样返回 | `:3-5,206-215` |

### 2.5 读取与回封一致性

| 阶段 | 做法 | 出处 |
| --- | --- | --- |
| 只读容忍截断 | `Archive::parse_partial` 在条目越界但“确实是文件被截断”时保留前面完整的条目并记 `truncated`；大小字段本身不合理照样报错 | `engines/params/src/link.rs:145-227` |
| 流式回封 | `write_to` 逐条写条目头 + 载荷，调用方可直接借映射切片，不整包驻留内存 | `:294-348` |
| 解包清单 | 解包目录旁写 `_link.toml`：版本、头部 flags/名字、来源、`trailing`、每条目的 flags/时间/名字原始字节/`hash`/`payload_hash` | `engines/params/src/archive.rs:1-59` |
| 回封 | 内容未改（哈希相同）且原封包载荷哈希匹配 → 沿用原压缩数据；改过的才重新压缩/加密；清单、文件、原封包有一项对不上就报错且不写输出 | `engines/params/src/archive.rs:1-6,297` |
| 压缩/加密开关 | `PackOptions { compress, encrypt }`；关掉时去掉对应 flags（引擎按 flags 决定是否解压/解密，去掉后照样能读） | `engines/params/src/link.rs:436-463`、`engines/params/src/cmd/link.rs:66-79` |
| 索引缓存 | 封包成员表缓存在 `engine/params/index`，带显式格式版本号 + 源文件大小/mtime 戳 | `engines/params/src/cache.rs:1-30` |

## 3. 图像

### 3.1 容器一览

| 格式 | 结构 | 出处 |
| --- | --- | --- |
| `AP` | `"AP"` + `u16 宽`(偏移 2) + `u16 高`(偏移 6) + 像素（12 起，每像素 4 字节，长度必须正好 = 宽×高×4） | `engines/params/src/pic/mod.rs:729-744` |
| `AP-0` | `"AP-0"` + `u32 宽`(4) + `u32 高`(8) + 灰度像素（12 起，1 通道） | `:714-717` |
| `AP-2` | `"AP-2"` + `i32 x`(4) + `i32 y`(8) + `u32 宽`(12) + `u32 高`(16) + 像素（24 起，4 通道） | `:718-721` |
| `AP-3` | 同 AP-2，多一个 `u32 位深`(20) 必须为 24；像素 3 通道，行跨补齐到 4 | `:722-728` |
| `BMP` | 8 / 24 / 32 位，行自下而上；32 位第 4 字节引擎不用（按不透明导出）；8 位保留原索引、引入新颜色时重建调色板 | `engines/params/src/pic/mod.rs:517-660` |
| `ANM`（AN00/AN10/AN20/AN21） | 画布/帧表/命令表 + 图片体 | `engines/params/src/pic/anm.rs:1-9` |
| `PLT`（PL00/01/10/11/20/30） | `"PL"` + 2 字节子版本 + 图片体 | `engines/params/src/pic/anm.rs:8` |

`Kind::detect` 只看文件头（`engines/params/src/pic/mod.rs:58-73`）；`decode` 入口 `engines/params/src/pic/mod.rs:242`，静态图回封 `rebuild_static`（`:405`），动画 `anm::rebuild`（`engines/params/src/pic/anm.rs:793`）。回封一律以**原文件为底**：只改写像素区，文件头、行尾填充、控制表、尾随字节保留，帧未改时直接返回原文件（`engines/params/src/pic/mod.rs:3-5`）。

### 3.2 图片体子版本（AN21 `[PIC]` 与 PL 共用）

| 子版本 | 存法 | 出处 |
| --- | --- | --- |
| `00` | 每帧 (`x, y, w, h`, `u32 通道`, 像素) | `engines/params/src/pic/anm.rs:13-16` |
| `01` | `u32 通道` + 第一帧（画布大小），其后每帧画布大小的**原样差分** | 同上 |
| `10` | 第一帧完整，其后每帧 (`u8 通道步长`, `u32 长度`, 交错 RLE 差分) | 同上 |
| `11` | 第一帧完整 + `u16 未知`，其后每帧 (`u32 长度`, Huffman 差分) | 同上 |
| `20` | `u32 引擎跳过` + `u16 压缩方式`（3 = BMR、4 = LZSS），每帧 (`x,y,w,h,通道`, `u32 长度`, 压缩像素) | 同上 |
| `30` | `u32 通道` + `u8 块大小` + 第一帧完整，其后每帧 `u8 标志`：0 = 原样差分，否则 `u32 长度` + 块变换 | 同上 |

像素**自下而上**；差分 = 本帧字节 − 上一帧字节（按字节回绕）；引擎贴图位置 = 帧的表面原点 + 画布原点，子版本 20 的表面原点是“画布原点 + 帧 x,y”，01 / 30 是 0（`engines/params/src/pic/anm.rs:23-25`）。

### 3.3 动画播放程序与 PNG 往返

- `pic/program.rs` 解析 `.anm` 里的播放程序（命令表 → `Timeline`，`engines/params/src/pic/program.rs:24-67,312`），导出 `program.toml`（`engines/params/src/pic/anm.rs:39-40`）。
- 多帧图片导出成目录：每帧一张 PNG + `frames.toml`（`FRAMES_TOML`，`engines/params/src/pic/anm.rs:39,857-935`）；回封 `rebuild_from_dir`（`:1000`）。动画要求帧数与尺寸不变（`:799,817`）。
- 静态图可带旁车 `<成员>.meta.toml` 覆盖 AP-2 / AP-3 的 `(x, y)`（`engines/params/src/pic/mod.rs:76-120,405-433`）。

## 4. 脚本与文本

### 4.1 `[SCR-Ver5.x]` 脚本容器

```text
"[SCR-Ver5]" | "[SCR-Ver5.1]" | "[SCR-Ver5.2]" | "[SCR-Ver5.3]"
u32 代码长度, 代码（指令序列：u16 opcode, u16 长度（含这 4 字节）, 操作数）
"[SAVE]"  u32 n, u32[n]   存档点（指令的文件偏移）
"[LAYER]" u32 n, u32[n]   图层组在图层数据里的偏移
图层数据（直到文件末尾）
```

出处：`engines/params/src/scr/mod.rs:1-11`。程序计数器是相对文件开头的字节偏移；跳转目标为负表示“不跳转”。解析 `Script::parse`（`:54`）/ 编码 `build`（`:83`）/ 图层 `layers()`（`:110`）。

操作数布局严格解码：必须恰好用完指令长度，布局对不上或未知 opcode 都报错（`engines/params/src/scr/ops.rs:1-5`）。`text` / `menu` 的两组音效个数来自 `params.dat`（`slots[3]`、`slots[1]`，v05.2 以前报错，`engines/params/src/params/mod.rs:376-391`、`engines/params/src/scr/mod.rs:29-34`）。

### 4.2 指令表

opcode 与助记符（`engines/params/src/scr/ops.rs:124-192`）：

| opcode | 助记符 | 主要操作数 |
| --- | --- | --- |
| 1 | `calc` | `flags`、运算符、目标变量、左值、右值（`flags 0x02` 左值是变量、`0x08` 左值视为 0、`0x20` 右值是变量） |
| 2 / 3 | `flag_on` / `flag_off` | 标志号 |
| 4 | `end` | — |
| 5 | `wait` | `flags`（`0x02` 值是变量、`0x10` 带 aux）、值、aux |
| 6 | `update` | 图层组、效果、`flags`，尾随 `Status`（0x01）/ `Resource`（0x06）/ `Positions`（0x08） |
| 7 | `text` | `message`、`layers`、`music`、`sounds1`、`sounds2`、`effect`、`save` |
| 8 | `menu` | 模式、候选项、`text` 的同一组参数 |
| 9 / 10 | `sound` / `music` | 端口 + 资源号 / 资源号 |
| 11 | `jump` | 目标（负 = 不跳） |
| 12 | `file_jump` | `flags`（0x02 变量、0x04 立即数、0x10 带入口、0x80 清文件栈）、脚本、入口 |
| 13 | `compare` | 同 `calc`，写 `dest = (lhs cmp rhs)` |
| 14 / 15 | `jump_if` / `jump_unless` | `flags`、条件、目标 |
| 16 / 17 | `file_call` / `file_return` | 脚本 / — |
| 18 / 19 | `call` / `return` | 目标 / — |
| 20 | `program` | `flags`（0x02 变量、0x01 立即数）、命令号 |
| 21 | `title` | 原始字节（通常 CP932 + NUL） |
| 22 | `scene` | 场景号 |
| 23 / 24 | `date_window` / `date_reset` | — |
| 25 | `save_point` | 存档点 |
| 26 | `follow_jump` | `flags`、脚本 |
| 27 | `voice` | `i32` 列表 |
| 28 | `nop` | 原版忽略操作数，但仍原样保留 |

反汇编文本：每条指令一行，资源写 Pattern 里的名字（不唯一时写 `#编号`），变量写主程序里的变量名（没有时写 `v编号`），跳转写标签，`text` 上方注释显示说话人与原文；能推出的 `flags` 不写、推不出的写 `flags=0x..` 以保证逐字节回编（`engines/params/src/scr/disasm.rs:1-6`）。回编 `scr/asm.rs`，`scr/ir.rs` 另给结构化 IR。

### 4.3 `message.dat`

```text
"[SCR-MESSAGE]ver4.0"  u8 加密  u8 密钥
i32 n, n × (u16 字节数, 文本)              说话人名
i32 n, n × (u16 字节数, 文本)              选项
i32 n, n × (i32 字节数, 正文块)            正文块：i32 文本字节数, 文本, u8 语音数, 语音名（UTF-16, NUL 结尾）
i32 n, n × (i32 名字下标, u8 k, i32[k])    Commands：脚本 text 指令的 msg 编号指向这里，k > 1 是分支
尾随字节（原样保留）
```

出处：`engines/params/src/msg/mod.rs:1-16`。加密时名字、选项和整个正文块与密钥逐字节异或；二进制层保存的是解密后的原始字节，编码由导出层决定，所以往返精确（`:12-13`）。

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 解析 / 生成 | `MessageFile::parse` / `build` | `engines/params/src/msg/mod.rs:65-147` |
| 旧版 ver2 / ver3 | 另一套块结构（`cstring 格式名` + 正文数，语音是 cstring），映射成同样的名字/选项/正文表，`legacy` 记原结构以还原 | `engines/params/src/msg/legacy.rs:1-25,59-160` |
| 编号检查 | `Commands` 的名字必须是 -1 或名字表内，正文必须是正文表内 | `engines/params/src/msg/mod.rs:178-206` |
| 编号解析 | `bodies_of(msg)`（text/menu 的 msg 号 → 正文）、`choice_of(choice)`（menu 的选项号 → 选项表） | `:208-236` |
| 编码探测 | 名字/选项/正文严格解码；几种编码都解得开时用 `params.dat` 里的名字核对（说话人是某个名字的一部分） | `:149-170` |

### 4.4 翻译文本：◇◆ 双行格式

与常见汉化工具的 ◇◆ 双行格式相同（`engines/params/src/msg/textfmt.rs:1-11`）：

```text
◇A0000000F◇原文          ◆A0000000F◆译文          说话人名（A + 十六进制下标）
◇B00000003◇choice◇原文   ◆B00000003◆choice◆译文   选项
◇C00000010◇name◇说话人   ◆C00000010◇name◇说话人   正文的说话人（只读，改名请改 A 段）
◇C00000010◇msg◇原文      ◆C00000010◆msg◆译文      正文；分支正文写成 msg◆branch01◆译文
```

（样例即 `engines/params/src/msg/textfmt.rs:3-11` 的模块注释。）

| 规则 | 内容 | 出处 |
| --- | --- | --- |
| 只读 ◆ 行 | ◇ 行是原文，导入时忽略 | `:10` |
| 换行与控制码 | 正文换行写 `\n`；玩家名等控制码写成 `message_config.ini` 里定义的占位符；其他字节写 `{\xHH}` | `:10-11`、`engines/params/src/msg/config.rs:1-26` |
| 分支 | `Commands` 有多条正文时标 `branch01…`；导入时按配置交换分支 | `:106-123`、`engines/params/src/msg/workflow.rs:39-75` |
| 严格性 | 解码后必须能编回原字节，否则整份报错并列出编号（`A…`/`B…`/`C…`） | `textfmt.rs:36-65` |
| 导出 / 导入 | `export` / `export_annotated`（带脚本归属注释，`:184,200`）、`apply`（`:319`） | — |
| 拆分 / 合并 | `split`（每个脚本一个文件，共用的进 `_shared.txt`，`:436`）、`merge`（`:588`） | — |
| 检查 | 导入后按 `message_config.ini` 的上限检查行宽/行数、占位符宽度，写检查报告 | `engines/params/src/msg/workflow.rs:77-210` |
| 引擎人名控制码 | `F0 40` = 名、`F0 41` = 姓（显示前用 `_mbsstr` 换成 env.ini 里的名/姓，对应 `{player:N}` 的 N=0/1） | `engines/params/src/msg/config.rs:19-22` |

命令行 `msg export` / `import` / `split` / `merge` 的默认位置：`msg\txt\message.txt`、`msg\wk\message.txt`、输出 `archive\out\message.dat`（`engines/params/src/cmd/msg.rs:21-99`）。

### 4.5 存档与系统 ini

| 文件 | 结构要点 | 出处 |
| --- | --- | --- |
| `save####_##.dat` / `qsave##.dat` / `asave##.dat` | 32 字节 CP932 魔术「データを改造すると誤動作します。」+ `u32 seed`（正文逐字节与 seed 最低字节异或）+ 三块（标题/描述；脚本编号、存档点、512×`i32` 变量；履历）；同名 `.bmp` 是缩略图 | `engines/params/src/save/data.rs:1-10,26` |
| `env.ini` | 环境设置；声音段布局随版本（v05.4 及以前“分类”、v05.5 起“分组”），已读变色开关 v05.6 起 | `engines/params/src/save/env.rs:1-20` |
| `global.ini` | 固定 32 个 `u16`，与 `key[i] \| key[half+i] << 8` 异或存放 | `engines/params/src/save/global.rs:1-6` |
| `secret.ini` | `u32 n, u8[n]`（CG）+ `u32 m, u8[m]`（回想），已解锁 = 密钥对应字节（0 当 FF） | `engines/params/src/save/secret.rs:1-12` |
| `unread.ini` | 三组 `u32 n, u8[n]`：Commands、选项、正文块的已读标记（早期只有前两组） | `engines/params/src/save/unread.rs:1-10` |
| `finfo.ini` | 封包目录缓存，两种布局（早期扁平文件表 / 后期树），由主程序类型信息定布局 | `engines/params/src/save/finfo.rs:1-19` |

文件名模式：`save%04d_%02d`、`qsave%02d`、`asave%02d` 加 `.dat`（`engines/params/src/cmd/save.rs:70-84`）。导出/写回都走 TOML 且带 `[file] kind`（`engines/params/src/save/mod.rs:1-13`）。

## 5. 虚拟路径与覆盖

params 系**没有** update 补丁包机制（各封包独立），所以浏览器不做合并（`engines/params/src/browse/mod.rs:1-10`）。引擎的“查找规则”体现在三处：

| 机制 | 规则 | 出处 |
| --- | --- | --- |
| 资源引用解析 | 有 `:` 时第一个 `:` 之前是封包名、`:\` 之后是成员全名（含目录与扩展名）整体比较；没有 `:` 时最后一个 `.` 之后是封包名、之前是标题（成员名同样去目录与扩展名）；都不分大小写，从封包开头取第一个匹配，没有“去扩展名再试” | `engines/params/src/res.rs:1-10` |
| 引用判定 | `params.dat` 引用到的成员标“已引用”，其余保持 `Unknown`（避免把主程序直接加载的界面图误判为未引用） | `engines/params/src/browse/mod.rs:360-369`、`engines/params/src/browse/content.rs:194-216` |
| 汉化图叠加 | `pic\new` 里有对应图时预览/查看器/合成都用它（`pic viewer --orig` 只用原图） | `engines/params/src/gallery.rs:1-9`、`engines/params/src/browse/content.rs:523-528` |

虚拟路径开关打开时，游戏目录只隐藏工作目录与 `.bk`，其余磁盘文件与目录全部保留（`engines/params/src/browse/mod.rs:371-381`）。

```mermaid
graph TD
    R["脚本 / params.dat 里的引用"] --> A["封包:\\成员名<br/>（含目录与扩展名，整体比较）"]
    R --> B["标题.封包<br/>（去目录去扩展名后比较标题）"]
    A --> C["OpenArchive::resolve<br/>第一个匹配"]
    B --> C
    C --> D["按条目 flags 解码<br/>LZSS / BMR / 密钥异或"]
    D --> E["pic\\new 有汉化图时替换预览"]
```

存档列举：默认读游戏目录的 `Save` 与 `Save_chs`（`subdirs` 也把两者与 `workplace` 列为子目录），`save info/export/import/unlock` 都接受文件或目录（`engines/params/src/engine.rs:66-69`、`engines/params/src/cmd/save.rs:28-70`）。

## 6. 资源视图与预览映射

### 6.1 位置类型与 `children` / `load`

| 位置 | 用途 | 出处 |
| --- | --- | --- |
| `Loc::Path` | 磁盘目录/文件（封包、散文件、`Save`/`Save_chs` 里的 ini 与 dat） | `engines/params/src/browse/vfs.rs:1-20` |
| `ArcLoc::Entry { arc, index }` | 封包内成员 | `engines/params/src/browse/mod.rs:504-509`、`engines/params/src/browse/vfs.rs:22-45` |
| 虚拟文件夹 | 成员多且名字里没有 `\` 时分组：有图的封包按图库（立绘 → 人物 → 服装；CG → 分组），其余按名字；**只供浏览** | `engines/params/src/browse/groups.rs:1-30`、`engines/params/src/browse/mod.rs:337-389` |

`Game::children`（`engines/params/src/browse/mod.rs:515-530`）按位置分派（磁盘目录 / 封包 / 虚拟文件夹）；`Game::load`（`:535-540`）转 `content::load`（`engines/params/src/browse/content.rs:479`）。

### 6.2 `Content` 变体映射

| 输入 | 预览 | 出处 |
| --- | --- | --- |
| 磁盘影片（魔数识别） | `MovieSource::File` 流式播放，不读进内存 | `engines/params/src/browse/content.rs:484-502` |
| 封包内未压缩未加密的影片 | `MovieSource::Range`（按字节区间流） | `:503-522` |
| `pic\new` 有汉化图 | 直接解码汉化图并注明 | `:523-528` |
| OGG 视频 | 影片 | `:546-553` |
| OGG / WAV 音频 | `Body::Audio` + 波形与压缩说明 | `:554-563` |
| BMP / AP / AP-0 / AP-2 / AP-3 / ANM / PLT / PNG | `Body::Image`；有播放程序时 `Body::Animation`（各帧不带时长，按程序播） | `:564-565`、`:31-64`、`:799-907` |
| `[SCR-Ver5.x]` | 脚本表格（`TableKind::Script`），工作稿存在时显示工作稿 | `:575-600` |
| `message.dat` | 消息表格（`TableKind::Message`） | `:652-653` |
| ini / params.dat toml 等 | 键值表格（`TableKind::Kv`）或纯文本 | `:257-269,782` |
| 其他 | 十六进制 dump（前 64 KiB） | `:787` |

### 6.3 立绘 / CG：图层合成

```mermaid
graph TD
    P["params.dat Pattern"] --> I["items：资源表<br/>（名字 / files / position / convert）"]
    P --> L["layer_sets：图层组"]
    P --> G["groups / groups2：命名分组（CG 鉴赏）"]
    L --> C["compose::plans：每组一个方案"]
    G --> C
    C --> R["compose::render：按序叠图层<br/>CG 画布 = 外接矩形，其余 = 游戏画面"]
    R --> S["gallery：立绘按人物→服装，CG 按分组"]
```

| 环节 | 规则 | 出处 |
| --- | --- | --- |
| 资源表 | `PatternItem`：`files`（文件名列表）、v05.7+ 的 `position`（名字 + x/y）、`convert`（名字 + flags） | `engines/params/src/params/mod.rs:288-316` |
| 合成 | 每个图层组一个方案，组里的资源按顺序叠放；CG 画布是所有图层的外接矩形，其余画在游戏画面大小的画布上 | `engines/params/src/compose.rs:1-8` |
| 位置语义 | `position` 项把坐标写成精灵的原点，**取代**图片文件头里的原点；其余用文件自己的原点，动画每帧画在原点 + 帧偏移 | `engines/params/src/port.rs:15-19` |
| 分类 | CG / 立绘 / 其他、人物、服装只供浏览 | `engines/params/src/compose.rs:8`、`engines/params/src/gallery.rs:1-9` |
| 导出 | `pic compose` 输出到 `gallery\{sprite,cg,other}`；缺素材的方案照样列出并说明缺什么 | `engines/params/src/gallery.rs:1-9`、`engines/params/src/cmd/pic.rs:49-56` |

## 7. 命令行树与移植包

### 7.1 命令树

全局参数：`-g/--game`、`-w/--work`、`-j/--jobs`（`engines/params/src/cmd/mod.rs:31-49,79-92`）。

| 命令 | 子命令 | 作用 | 代码位置 |
| --- | --- | --- | --- |
| `info` | — | 各文件版本、封包、脚本与文本数量 | `engines/params/src/cmd/info.rs`（`mod.rs:83`） |
| `params` | `export` / `import` | `params.dat` ⇄ TOML（另存 `params.key.bin` 密钥） | `engines/params/src/cmd/params.rs:20-40` |
| `params` | `info` | 版本、尺寸、资源数 | `engines/params/src/cmd/params.rs:41-45` |
| `pak` | `list` | 列条目（名字、大小、时间、引用） | `engines/params/src/cmd/link.rs:16-21` |
| `pak` | `extract` | 解包（解密 + 解压），旁写 `_link.toml`；`--raw` 原样、`--no-audio` 跳过音频包、`--partial` 容忍截断 | `engines/params/src/cmd/link.rs:22-37` |
| `pak` | `pack` | 按清单回封；`--no-compress` / `--no-encrypt` / `--add-flags` / `--new`（新建 LINK3–6） | `engines/params/src/cmd/link.rs:39-64` |
| `scr` | `export` | 反汇编到 `scr\txt\scr`（注释原文取自 `message.dat`，`--message none` 关掉） | `engines/params/src/cmd/scr.rs:19-38` |
| `scr` | `import` | `.txt` → `.scr`，`--pack` 直接生成新的 `scr.arc` | `engines/params/src/cmd/scr.rs:40-53` |
| `msg` | `export` / `import` | ◇◆ 文本 ⇄ `message.dat`（回注附检查报告） | `engines/params/src/cmd/msg.rs:35-75` |
| `msg` | `split` / `merge` | 按脚本拆分 / 合并 | `engines/params/src/cmd/msg.rs:77-99` |
| `pic` | `export` | 从封包导出图片为 PNG（动画是目录，每帧一张） | `engines/params/src/cmd/pic.rs:17-27` |
| `pic` | `convert` | `pic\fix_finish` 的 PNG 转回引擎格式，写 `pic\new` | `engines/params/src/cmd/pic.rs:28-34` |
| `pic` | `import` | 用 `pic\new` 回封到 `archive\out`（`--no-compress` / `--no-encrypt`） | `engines/params/src/cmd/pic.rs:35-42` |
| `pic` | `gallery` / `compose` / `viewer` | 列图库、按 Pattern 合成、图形界面查看器（`--orig` 只用原图） | `engines/params/src/cmd/pic.rs:43-61` |
| `save` | `info` / `export` / `import` | 存档概要、TOML 导出、写回 `save\out` | `engines/params/src/cmd/save.rs:28-58` |
| `save` | `unlock` | `secret.ini` 全解锁（`--read` 同时把 `unread.ini` 全标已读） | `engines/params/src/cmd/save.rs:59-70` |
| `exe` | `export` | 从主程序静态提取写死的数据到 `analysis\exe.toml` | `engines/params/src/cmd/exe.rs:14-18` |

关键选项：`params.* --encoding / --names-encoding`（旧版显示文字 / 标识符两套编码，`engines/params/src/cmd/params.rs:50-70`）；`msg` 的 `--config`（`message_config.ini`）、`--no-checks`（`engines/params/src/cmd/msg.rs:19-33`）；`scr import --encoding`（`engines/params/src/cmd/scr.rs:50-51`）。

菜单条目在 `engines/params/src/cmd/menu.rs:56-154`（概览 / 封包 / 脚本 / 文本 / 图片 / 存档六组）；`pak list`、`pak extract`、`pak pack`、`pic import` 带二级提问（回封会问是否重新压缩、重新加密，`engines/params/src/cmd/menu.rs:29-39,156-175`）。

### 7.2 主程序静态提取（`exe`）

| 件 | 作用 | 出处 |
| --- | --- | --- |
| `exe::image` | PE 映像、反汇编、函数边界、RTTI（复用 `vnab_kit::exe::image`） | `engines/params/src/exe/mod.rs:1-24` |
| `exe::table` | “代码怎么下标一张静态表”（`表 + i*步长`、`cmp i, N`） | `engines/params/src/exe/table.rs` |
| `exe::kinds` | 每种表的定位规则与读法；地址不写死，先用 RTTI 类名或代码里的字符串找到用表的函数 | `engines/params/src/exe/kinds.rs:1-12` |
| `exe::exec` | 按路径执行函数（静态）：寄存器、栈变量、堆对象、标志位能算出就算，算不出记“未知”；条件跳转算得出只走一边 | `engines/params/src/exe/exec.rs:1-20` |
| `exe::gui` | GUI 对话框控件：组表（每组 12 字节）与控件工厂分派表，描述符格式按控件类 | `engines/params/src/exe/gui.rs:1-17` |
| `vars` | 变量名表：引擎按名字查编号的函数依次查两张 `char*[]`（系统变量、本作变量），项数是 `cmp` 里的立即数 | `engines/params/src/vars.rs:1-12` |

`iced_x86` 用于上述反汇编与指令分类（如 `FlowControl::Call` + `NearBranch32` 建调用图，`engines/params/src/exe/mod.rs:22,65-88`）。

### 7.3 移植数据包（`port.rs`）

| 产物 | 内容 | 出处 |
| --- | --- | --- |
| `manifest.toml` | 引擎 `params`、标题、源语言（由编码定，或用 `--lang` / 引擎设置，冲突报错）、`entry`、`native_tick`（30 拍/秒） | `engines/params/src/port.rs:46-47,74-100,917-950` |
| `resources/index.toml` | 每个 LINK 封包的成员（`scr.arc` 除外）：图片无损转 PNG（偏移写进索引），多帧图给帧序列，声音/影片原样；id = `<封包名小写>/<成员名去扩展名>` | `:3-8` |
| `[[layout]]` | `params.dat` 的图层组，一个一份，部件按叠放顺序（引擎里没有人物，不写名字与部位） | `:6,951-989` |
| `dialogue` / 台词 | `message.dat`；场景每个脚本一个；IR = `Script::to_ir` | `:6` |
| `[[unresolved]]` | 解析不到的引用 | `:5,1243-1245` |
| `ext/params/params.toml` | 完整 `params.dat` | `:1247-1249` |
| `ext/params/engine.toml` | 两组音效个数、`slots`、用到的图层组、`ticks_per_second`、`menu_result` 变量、姓名模式 | `:1250-1262` |
| `ext/params/programs.toml` | `program` 子命令的行为说明（来自 v05.8 handler，24 条） | `:1263-1267`、`engines/params/src/scr/disasm.rs:21-50` |
| `ext/params/exe.toml` | 主程序里写死的数据 | `:1268-1271` |
| `ext/params/message_commands.toml` | `message.dat` 的 Commands 表 | `:1272-1275` |
| `ext/params/anim.toml` | `.anm` 的播放程序与时间轴（含与 `.plt` 的配对） | `:1298-1326` |

## 8. 已知限制

| 限制 | 说明 | 出处 |
| --- | --- | --- |
| `params.dat` 版本 | 只支持 v02、v03、v04、v05～v05.8；差一档都报“不支持” | `engines/params/src/params/mod.rs:28-40` |
| 早期 `params.dat` 的脚本音效 | v05.2 以前 `text`/`menu` 的两组音效个数没核实过，脚本解析不了 | `engines/params/src/params/mod.rs:376-391` |
| Pattern 项字段 | v05.7 之前的项不支持 `position` / `convert` | `engines/params/src/params/binary.rs:758` |
| LINK 版本 | 只有 LINK3～LINK6 | `engines/params/src/link.rs:294-298` |
| 截断封包 | 完整解析报错；`--partial` 解出的目录不能回封 | `engines/params/src/link.rs:121-123`、`engines/params/src/archive.rs:33-35` |
| 加密条目 | 没有 `params.dat` 密钥时报错，只能 `--raw` 原样解包 | `engines/params/src/archive.rs:106-115` |
| PNG 颜色类型 | 只支持解码出的 8 位系列 | `engines/params/src/pic/png.rs:55` |
| BMP | 只支持 8 / 24 / 32 位、无压缩（不支持 BITFIELDS） | `engines/params/src/pic/mod.rs:517-531` |
| AP-3 | 位深必须是 24（引擎只按 24 位读） | `engines/params/src/pic/mod.rs:722-728` |
| 动画 | 帧数与尺寸不可变；图片体子版本只支持 00/01/10/11/20/30；压缩方式只支持 3（BMR）/4（LZSS） | `engines/params/src/pic/anm.rs:247,353,799-817,988` |
| 帧通道数 | 只支持 1 / 3 / 4 | `engines/params/src/pic/anm.rs:141-145` |
| `message.dat` | ver4.x 与旧版 ver2/ver3；其他版本报错 | `engines/params/src/msg/mod.rs:70-83` |
| 存档字符串编码 | 由 exe 的代码页决定（原版 cp932、汉化版 gbk），`auto` 时靠 `message.dat` 核对，几个都匹配时要求指定 | `engines/params/src/cmd/save.rs:192-205` |
| `finfo.ini` | 文件里没有版本号，布局由主程序类型信息定；对不上布局报错 | `engines/params/src/save/finfo.rs:1-19` |
| `env.ini` / `unread.ini` 代际差异 | 声音段布局与三元组、已读组数按版本分支；文件里读不通就报错 | `engines/params/src/save/env.rs:1-20`、`engines/params/src/save/unread.rs:1-10` |
| 主程序 | 找不到含两个文件头字符串的 exe 时，变量名等退化（`v编号`）；几个 exe 内容不一致时报错 | `engines/params/src/exe/mod.rs:7-8` |
| 引擎设置 | `settings()` 返回空（不提供按引擎的可选设置，编码走宿主的两项全局设置） | `engines/params/src/engine.rs:122-124`、`engines/params/src/browse/mod.rs:37-48` |
| 引用判定 | 只有 `params.dat` 引用到的成员标“已引用”，其余 `Unknown` | `engines/params/src/browse/mod.rs:360-369` |
| 虚拟文件夹 | 分组只供浏览，不参与写回 | `engines/params/src/browse/groups.rs:1-3` |
| 移植包 | 不写人物（引擎里没有人物概念），`menu_result` 等引擎语义只在 `ext/params` 说明 | `engines/params/src/port.rs:6,1247-1262` |
