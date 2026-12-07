# CatSystem2（cs）

`vnab-cs` 是 CatSystem2 引擎插件：识别游戏、解析并回封 `KIF` 封包（`.int`）、解码 HG-2/HG-3 图片与 ANM 动画、反汇编与回编 CST/KCS/FES 脚本、导出与回注剧本文本，并提供资源浏览后端、立绘查看器和移植数据包导出。本篇按“识别 → 封包 → 图像 → 脚本与文本 → 虚拟路径 → 资源视图 → 命令行 → 限制”的顺序记录实现依据，结论均可在源码行找到出处。

> 代码位置：`engines/cs/src/`（相对仓库根；62 个文件、24 536 非空行）

## 1. 插件定位、注册与识别

### 1.1 元信息

| 项 | 值 | 出处 |
| --- | --- | --- |
| crate / 产物 | `vnab-cs`，`crate-type = ["cdylib"]` | `engines/cs/Cargo.toml:1-11` |
| `id()` | `cs` | `engines/cs/src/engine.rs:20-22` |
| `name()` | `CatSystem2` | `engines/cs/src/engine.rs:24-26` |
| `description()` | `CatSystem2：INT 封包 / HG 图片 / CST 剧本 / KCS 脚本 / ANM / FES / 数据表 / 存档 / 立绘` | `engines/cs/src/engine.rs:28-34` |
| 主要依赖 | `blowfish`（封包加解密）、`flate2`（zlib）、`jpeg-decoder`（`img_jpg`）、`png`、`memmap2`、`rayon`、`toml` | `engines/cs/Cargo.toml:16-27` |

### 1.2 注册

插件实例是 `pub static ENGINE: CsEngine`，紧接 `register_engine!(ENGINE)` 把静态实例登记进 `vnab-core` 的引擎注册表；宿主按 `id()` 查找插件（`engines/cs/src/engine.rs:14-17`，注册表实现见 `crates/vnab-core/src/engine.rs:66-109`）。

### 1.3 识别证据

| 依据 | 实现 | 判据 |
| --- | --- | --- |
| `pe_evidence` | `engines/cs/src/engine.rs:42-44` | exe 里同时有 `CatScene` 与（`config\startup.xml` 或 `V_CODE2`）。`CatScene` 是 CST 文件头，`V_CODE2` 是封包名字密钥所在的 PE 资源名（旁边就是缺省 Blowfish 密钥 `windmill`） |
| `layout_evidence` | `engines/cs/src/engine.rs:47-60` | 有 `config\startup.xml` 或 `config.int`，且 `crate::game::archives` 在根目录找到至少一个文件头为 `KIF\0` 的 `.int`；返回证据串“N 个 KIF 封包 + config…” |
| `subdirs` | `engines/cs/src/engine.rs:62-64` | `["config"]`（配置文件目录；识别时允许从 `config` 子目录回溯游戏根，见 `engines/cs/src/engine.rs:150-151` 的测试） |
| `supersedes` | 未覆盖 | 采用 trait 缺省 `None`（`crates/vnab-core/src/engine.rs:85`） |
| 目录枚举 | `engines/cs/src/game.rs:247-269` | 根目录里 `is_kif`（只读文件头 4 字节）为真的 `.int`；`game_exes` 另取所有 `.exe`（`engines/cs/src/int/key.rs:127-137`） |

识别不看游戏标题、不看文件名：`pe_evidence` 只比对 exe 里的字符串，`layout_evidence` 只比对目录内容。

### 1.4 Support 表

`engines/cs/src/engine.rs:74-97` 声明，逐项为“扩展名 + 内容签名”：

| 类别 | 支持项 |
| --- | --- |
| archive | `.int`，`head("KIF\0")` |
| audio | `.ogg`、`.wav`（内容由宿主媒体层判断） |
| image | `.hg3` `head("HG-3")`、`.hg2` `head("HG-2")`、`.anm` `head("ANM\0")`、`.png` |
| script | `.cst` `head("CatScene")`、`.kcs` `head("KCS\0")`、`.fes` `head("FES\0")`、`.qdb` `head("KCDB")`、`.kx2` `head("KX2\0")`、`.set`、`.csv`、`.dat` `head("CSS\0")` |
| video | `.mpg`、`.wmv`、`.avi`、`.mp4`、`<ffmpeg>` |

`.set` / `.csv` / `.dat` 没有签名，只能按扩展名或游戏脚本里写明的表格位置认定（见 §6.4）。文件种类在 `engines/cs/src/kinds.rs:34-68`（`detect`）与 `engines/cs/src/tables.rs:1-12`（无签名表的定位）里统一判定。

### 1.5 模块划分

| 模块 | 文件 | 行数 | 职责 |
| --- | --- | --- | --- |
| `int` + `int/key` | `int.rs` / `int/key.rs` | 650 / 762 | KIF 封包解析、加解密、回封、名字密钥推导 |
| `hg` | `hg/mod.rs`、`hg/codec.rs`、`hg/dir.rs` | 1061 / 326 / 397 | HG-2/HG-3 容器、像素编码、PNG 往返 |
| `anm` | `anm.rs` | 450 | ANM 帧动画脚本（反汇编、时间轴） |
| `cst` | `cst/mod.rs`、`cst/text.rs`、`cst/disasm.rs` | 483 / 567 / 171 | CatScene 剧本、◇◆ 文本、反汇编 |
| `kcs` | `kcs/*`（7 文件） | 2 966 | KCS 字节码、表达式、宿主函数表 |
| `fes`、`qdb`、`set`、`kx2`、`csv`、`save` | 对应文件 | 198 / 458 / 286 / 158 / 145 / 544 | FES 外壳、KCDB 表、SET 树、KX2 网格、CSV、CSS 存档 |
| `merged`、`vpath`、`refs`、`game` | 对应文件 | 660 / 344 / 129 / 1436 | 引擎视角的合并视图、`startup.xml`、引用判定、游戏上下文 |
| `browse` | `browse/mod.rs`、`content.rs`、`vfs.rs`、`items.rs`、`tree.rs` | 1852 / 1298 / 270 / 240 / 124 | `Game` 实现、预览与回编 |
| `gallery`、`viewer`、`stand`、`charlist`、`cglist`、`tables` | 对应文件 | 746 / 908 / 89 / 220 / 247 / 440 | 立绘/CG 图库与合成 |
| `cmd` | `cmd/mod.rs` + 8 文件 | 144 起 | 命令行与交互菜单 |
| `port` | `port.rs` | 1200 | 移植数据包导出 |

模块清单本身见 `engines/cs/src/lib.rs:13-50`。

## 2. 封包格式：INT（KIF）

### 2.1 头部与索引字段

| 偏移 | 类型 | 含义 |
| --- | --- | --- |
| 0x00 | `char[4]` | `KIF\0`（`engines/cs/src/int.rs:92`） |
| 0x04 | `u32` | 索引行数（含第 0 行） |
| 0x08 | 行 0 起点 | 每行固定 72 字节：名字 `[64]`（NUL 结尾、0 填充）+ `u32 偏移` + `u32 长度` |
| 0x08+72n | 行 n | 同上；加密封包的第 0 行名字是 `__key__.dat` |
| 表后 | 成员数据 | 每个成员前有一份 72 字节“上一行”副本（第一个成员前是第 0 行），最后一个成员延伸到文件尾 |

常量：`HEADER = 8`、`NAME_LEN = 64`、`STRIDE = 72`（`engines/cs/src/int.rs:39-42`）。索引策略与 `0x4BAC60` 处引擎的读法一致（注释见 `engines/cs/src/int.rs:19-22,116`）。

### 2.2 加密布局

第 0 行名字与 `__key__.dat` 不分大小写相等时，封包是加密封包（`engines/cs/src/int.rs:101-103,149`）。此时：

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 种子 | 第 0 行的**长度**字段（`HEADER+64+4` 起的 `u32`）；第 0 行的偏移字段读者不用 | `engines/cs/src/int.rs:150`，文档 `:10-11` |
| 数据密钥 | 早期 MT19937（`x → 69069x + 1` 初始化）由种子播种后的**第一个输出字**，按小端当 4 字节 Blowfish 密钥（`BlowfishLE`） | `engines/cs/src/int/key.rs:28-58`；`engines/cs/src/int.rs:581-583` |
| 定位字段 | 偏移字段先 `+ 行号`（模 2³²），再把 8 字节按两个小端字整体 Blowfish 解密，得到偏移、长度 | `engines/cs/src/int.rs:598-606` |
| 成员数据 | 按整 8 字节块解密，末尾不足 8 字节的部分是明文；因此可按块随机读 | `engines/cs/src/int.rs:586-596,208-228` |
| 成员名 | 用“名字密钥 + 行号”重新初始化 MT，首字 4 字节之和取低 8 位作起点，在 52 字母表 `zyx…aZYX…A` 上逐字节轮换（第 i 字节再转 i 位），非字母不变 | `engines/cs/src/int.rs:14-16,621-647` |

`first_mt` 只用到 MT 状态的第 0、1、397 字，用 LCG 跳步公式直接算出，不生成整张表（`engines/cs/src/int/key.rs:28-42`）。

### 2.3 名字密钥（`KeyData.Key`）的来源

```mermaid
graph TD
    A["--name-key 指定"] --> R["NameKey（u32）"]
    B["exe 资源 KEY_CODE/KEY<br/>逐字节异或 0xCD<br/>（缺失则用 windmill）"] --> C["Blowfish 密钥"]
    C --> D["解 V_CODE2/DATA<br/>到第一个 0"]
    D --> E["口令（CP932）"]
    E --> F["key_from_vcode：<br/>0xFFFFFFFF 起步，逐字节异或高位、<br/>左移 8 次（移出 1 时异或 0x04C11DB7）、取反"]
    R --> G["解成员名"]
    F --> R
    H["按封包内容签名反推 find_key"] --> R
```

| 步骤 | 规则 | 出处 |
| --- | --- | --- |
| 资源读取 | PE 资源 `KEY_CODE/KEY` 与 `V_CODE2/DATA`（`FindResourceA` 语义，资源有多种语言时报错） | `engines/cs/src/int/key.rs:3-9,317-334` |
| Blowfish 密钥 | `KEY_CODE` 每字节异或 `0xCD`；没有该资源时用 ASCII `windmill` | `engines/cs/src/int/key.rs:100-104` |
| 口令 | `V_CODE2` 按 8 字节块 Blowfish 解密，到第一个 0 为止（CP932）；长度不是 8 的倍数报错 | `engines/cs/src/int/key.rs:90-112` |
| 口令 → 名字密钥 | 初值 `0xFFFFFFFF`；每字节异或到最高 8 位，左移 8 次（移出 1 时异或 `0x04C11DB7`），再整体取反 | `engines/cs/src/int/key.rs:61-71` |
| 按内容反推 | 成员内容签名（`OggS`、`HG-3`、`CatScene`…）给出扩展名，于是知道该行轮换起点模 26；至少 10 条、至多 40 条约束，穷举 2³²（AVX2 + rayon），候选 ≤64 再逐个用全部封包核对 | `engines/cs/src/int/key.rs:460-517,543-617,694-761` |
| 核对 | 每个成员名解得成干净 CP932、同一封包内不重名、签名认得出的成员名带该扩展名（`a.cst.svn-base` 也算） | `engines/cs/src/int/key.rs:621-651` |
| 优先级 | 用户指定 → exe 的 `V_CODE2`（多个 exe 一致就用；不一致时用封包核对，恰好一个匹配才用）→ 内容反推 | `engines/cs/src/int/key.rs:221-302` |
| 缓存 | 进程内以（路径、大小、mtime）为戳；磁盘缓存作用域 `engine("cs", INDEX)`，魔术 `VNABCSK1` | `engines/cs/src/int/key.rs:170-258` |

### 2.4 读取与回封一致性

| 阶段 | 做法 | 出处 |
| --- | --- | --- |
| 解析索引 | 先按 64 字节名字试；明文封包再试 32 字节名字（老写法），两种都按索引逐行核对（名字非空、成员都落在索引之后的数据区），恰好一种匹配才认 | `engines/cs/src/int.rs:116-185` |
| 读成员 | `read` 整份解密；`read_at` 只解覆盖目标区间的整块（影片之类大成员可流式读，`MemberStream`） | `engines/cs/src/int.rs:197-228`、`engines/cs/src/browse/vfs.rs:108-133` |
| 回封 | `rebuild_to` 原样复制索引表与成员之间的间隔（含索引行副本），只有位置变了的那一行才重新 `encode_location`；间隔首尾若与原行相同就换成新行 | `engines/cs/src/int.rs:238-316` |
| 增删改 | `add_member_to` / `delete_member_to` / `replace_member_to` 流式写出，未改动成员直接拷贝原始密文字节，只对新内容按 64 KiB 分块加密 | `engines/cs/src/int.rs:392-461,463-540` |
| 新建 | `build`：`Layout::Plain` 或 `Layout::Encrypted { seed }`（加密布局必须给名字密钥）；名字 `/`→`\`、去重、长度 < 64 且不含 NUL、`__key__.dat` 为保留名 | `engines/cs/src/int.rs:319-330,463-512` |
| 索引缓存 | `to_cache_bytes` / `from_cache_bytes` 序列化索引到磁盘缓存池，恢复时校验所有成员偏移在文件长度内 | `engines/cs/src/int.rs:332-388` |

不改动时回封输出与原文件逐字节相同（`engines/cs/src/cmd/mod.rs:100-131` 的往返测试即以此为前提）。

## 3. 图像

### 3.1 HG-3 / HG-2 容器

| 结构 | 字段 | 出处 |
| --- | --- | --- |
| 文件头（12 字节） | `char[4]` `HG-3`/`HG-2`、`u32` 头长（=12）、`u32` 版本（HG-3 `0x300`；HG-2 `0x10`/`0x20`/`0x25`） | `engines/cs/src/hg/mod.rs:3-5,185-193` |
| 帧链 | 每帧的“下一帧偏移”相对本帧开头，0 = 最后一帧（延伸到文件尾） | `engines/cs/src/hg/mod.rs:5,752-782` |
| HG-3 帧 | `u32 下一帧偏移`、`u32 帧 ID`、标签链 | `engines/cs/src/hg/mod.rs:7,312-360` |
| HG-3 标签 | `char[8]` 名字（第一个 NUL 截断）、`u32 下一标签偏移`（相对标签头）、`u32 载荷长`、载荷、到下一标签前的多余字节 | `engines/cs/src/hg/mod.rs:8-9,317-338` |
| `stdinfo`（40 字节） | 宽、高、位深（24/32）、偏移 x/y、画布宽/高、透明、原点 x/y（`i32`） | `engines/cs/src/hg/mod.rs:10,343-357` |
| `img####` | 起始行、行数、数据流压缩长/解压长、命令流压缩长/解压长、两个 zlib 流 | `engines/cs/src/hg/mod.rs:11,236-248` |
| `img_jpg` / `img_al` | JPEG 文件；配 `img_al` 时是 `u32 压缩长` + `u32 解压长(=宽×高)` + zlib 的 alpha 平面 | `engines/cs/src/hg/mod.rs:12,555-600` |
| `ats####` / `cptype` / `imgmode` | 20 字节：`i32 x y`、`u32 宽 高 颜色`；`cptype`/`imgmode` 各 4 字节 | `engines/cs/src/hg/mod.rs:13` |
| HG-2 帧 | `0x00` 宽高深、`0x14` 四个长度、`0x24` 像素偏移/ID/画布/偏移/透明、`0x40` 下一帧、`0x44` 原点（仅 `0x25`） | `engines/cs/src/hg/mod.rs:15-18,362-398` |

### 3.2 像素编码（HG-2 与 HG-3 的 `img####` 共用）

| 步骤 | 内容 | 出处 |
| --- | --- | --- |
| 数据流 | zlib，解开是“复制段”里的原样字节 | `engines/cs/src/hg/codec.rs:4,48-64` |
| 命令流 | zlib，低位在前的位流：1 位“首段是否复制”、Elias gamma 总长 L、其后 gamma 段长，复制段/清零段交替 | `engines/cs/src/hg/codec.rs:5-6,72-112,207-219` |
| 平面拆分 | L 字节分 4 个平面（各 `L/4`），平面 p 的第 j 字节存第 j 组 4 个差值的 2 位（平面 0 占差值最高两位） | `engines/cs/src/hg/codec.rs:7-8,167-186,221-229` |
| 差值 | 8 位按 zigzag 存；首行按左边同通道像素预测，其余行按上一行同位置预测 | `engines/cs/src/hg/codec.rs:9,227-241` |
| 像素 | 行跨度 = 行字节补齐到 4，BGR / BGRA，**自下而上** | `engines/cs/src/hg/codec.rs:10,43-45,231-241` |
| 小图 L | 引擎给小图至少分配 1024 字节，所以 L 可能大于像素字节数 | `engines/cs/src/hg/codec.rs:13,262` |

解码入口：`codec::decode`（`engines/cs/src/hg/codec.rs:189`）← `Frame::decode`（`engines/cs/src/hg/mod.rs:468`，按 `img_jpg` 或 `img####` 分派）← `decode_rows`（`:534`，切片行号连续性与自下而上翻转、BGR(A)→RGBA）← `decode_jpeg`（`:555`）。编码入口 `codec::encode`（`engines/cs/src/hg/codec.rs:246`），替换像素用 `Frame::replace`（`engines/cs/src/hg/mod.rs:657`），整图重建 `Image::build`（`:809`）。

### 3.3 ANM 帧动画

| 偏移 | 类型 | 含义 |
| --- | --- | --- |
| 0x00 | `char[4]` | `ANM\0` |
| 0x04 | `u32` | 未知（实测 0） |
| 0x08 | `u32` | 指令数 |
| 0x0C | 20 字节 | 未知（实测 0，原样保留） |
| 0x20 | 指令数 × 68 字节 | `u32 指令编号` + 8 × (`u32 参数类型`, `i32 值`)；类型 0 常量、1 变量（值是变量号）、2 标签 |

出处：`engines/cs/src/anm.rs:3-12,22,87-109`。时间单位是 1/60 秒。

主要指令（`engines/cs/src/anm.rs:25-44`，18 条）：

| 编号 | 助记符 | 参数 | 说明 |
| --- | --- | --- | --- |
| 0 | `frame` | 帧 ID、最短、最长 | 显示该帧并等待 |
| 1 | `set` | 变量、下限、上限 | 取随机值 |
| 2 | `loop` | 变量、目标 | 变量 > 0 时减一并往下走，否则跳转 |
| 3 / 4 | `jump` / `if` | 目标 /（值、目标） | 直接跳 / 值 > 0 跳转 |
| 5–10 | `ife` `ifn` `ifg` `ifs` `ifge` `ifse` | 两个值 + 目标 | 比较跳转 |
| 11 | `max` | 变量 | 变量 ← 最大帧 ID |
| 12 / 13 | `blend` / `disp` | 不透明度 0–255 / 开关 | 混合、显隐 |
| 14 / 15 | `pos` / `wait` | x, y / 最短, 最长 | 位置、等待 |
| 16 / 17 | `add` / `sub` | 变量、值 | 加减 |

`Anm::parse`（`:87`）/ `build`（`:111`）逐字节往返；`disasm` 写 `@标签`、`v编号`（`:128-178`）；`timeline` 展开成播放序列（`:214`），供预览与移植包使用（`engines/cs/src/kinds.rs:295-323`）。

### 3.4 图片导出与回封

- 单帧导出 `<成员>.png`，多帧导出目录 `<成员>/NNN_idID.png` + `frames.toml`；`frames.toml` 里 `[[frame]]` 的顺序即回封顺序，删段删帧、调序调序、去 `source` 并给 PNG 即新增帧（`engines/cs/src/hg/dir.rs:1-6,18-55`）。
- 回封时 PNG 不存在或与原帧像素相同就沿用原帧数据，因此原样导入逐字节相同（`engines/cs/src/hg/dir.rs:5-6`）。
- 单帧图还可带旁车 `<成员>.meta.toml` 覆盖元数据（`engines/cs/src/hg/dir.rs:57-60`）。

## 4. 脚本与文本

### 4.1 CST（CatScene 剧本）

文件：`char[8] "CatScene"` + `u32 压缩长度`（0 = 未压缩）+ `u32 解压长度` + zlib 数据（`engines/cs/src/cst/mod.rs:3-10`）。解压后：

| 偏移（相对正文） | 类型 | 含义 |
| --- | --- | --- |
| 0 | `u32` | 脚本长度（= 解压长度 − 16） |
| 4 | `u32` | 输入组数 n |
| 8 | `u32` | 记录偏移表位置（= 8n） |
| 12 | `u32` | 文本池位置 |
| 16 | n × (`u32` 记录数, `u32` 首条记录) | 输入组 |
| — | m × `u32` | 每条记录在文本池里的偏移 |
| — | m × (`u8` 0x01, `u8` 类型, 文本, `u8` 0x00) | 记录 |

出处：`engines/cs/src/cst/mod.rs:11-20`。

| 类型 | 含义 | 出处 |
| --- | --- | --- |
| `0x02` | 等待输入（`input`，一组结束） | `engines/cs/src/cst/mod.rs:40,105-107` |
| `0x03` | 换页（`page`，一组结束） | 同上 |
| `0x20` | 正文（`msg`） | `:42` |
| `0x21` | 说话人（`name`） | `:43` |
| `0x30` | 命令（`cmd`） | `:44` |
| `0xF0` / `0xF1` | 调试用源文件名 / 行号 | `:45-46` |

输入组按“点一次鼠标”切分（`02`/`03` 结束一组，末尾剩余另成一组）；只有原文件正是这样切、文本池首尾相接时才重建，否则改动报错、未改动原样交回（`engines/cs/src/cst/mod.rs:22-24,198-216`）。解析 `parse_with`（`:179`），生成 `build`（`:217`）。

### 4.2 KCS（虚拟机脚本）

| 偏移 | 类型 | 含义 |
| --- | --- | --- |
| 0x00 | `char[4]` | `KCS\0` |
| 0x04 | `u32` | 版本（只支持 2） |
| 0x08 | `u32` | 程序版本（低 16 位主、高 16 位次；选宿主接口表用） |
| 0x0C | `u32` | 头长 `0x34` |
| 0x10 | `u32` | 代码长度 |
| 0x14 | `u32` | 字符串区偏移（= 头长 + 代码长度） |
| 0x18 / 0x1C | `u32` | 字符串个数 / 字符串区长度 |
| 0x20 / 0x24 | `u32` | VM 存储区大小 / 栈大小 |
| 0x28 / 0x2C | `u32` | 解压后总长（含头）/ 未知（实测 0） |
| 0x30 | `u32` | 解压目标容量（引擎按它分配缓冲，不能小于 代码 + 字符串区） |
| 0x34 | zlib | 解压得到 代码 + 字符串区；字符串区是 `个数 × (u32 池内偏移, u32 VM 地址)` + 字符串池（每个字符串后跟两个 NUL） |

出处：`engines/cs/src/kcs/mod.rs:3-17,252-274`。

操作数是 5 字节：1 字节标志 + 4 字节值；标志低 4 位是值类型（0 word、1 u8、2 u16、3 u32、4 f32、6 未知），`0x20` 有符号、`0x10` 值取存储区、`0x40` 从栈弹出、`0x80` 宽标志（`engines/cs/src/kcs/mod.rs:74-93`）。

指令表 `OPS` 共 0x45 项（`engines/cs/src/kcs/mod.rs:103-174`，按 `0x687EC8` 分派表核对；`0x3F`/`0x40` 为空）。主要指令：

| opcode | 助记符（操作数个数） | 说明 |
| --- | --- | --- |
| 0x00 | `nop` (0) | 空操作 |
| 0x01–0x14 | `add` `sub` `mul` `div` `mod` `and` `or` `not` `xor` `shl` `shr` `lnot` `land` `lor` `gt` `lt` `ge` `le` `eq` `ne` (2/1) | 算术、位、逻辑、比较 |
| 0x15–0x26 | `store`(2) `pre_inc` `pre_dec` `post_inc` `post_dec` `neg`(1)、`mod_store` … `or_store`(2) | 赋值与复合赋值 |
| 0x25 / 0x26 | `push`(1) / `pop_store`(1) | 栈 |
| 0x27–0x2A | `jz` `jnz` `jump`(1) / `call`(2) | 控制流（`branch_arg` 返回第 0 个操作数） |
| 0x2B | `native`(2) | 调宿主函数 |
| 0x2C | `return`(2) | 返回（第 1 个操作数是参数字节数） |
| 0x2D–0x30 | `drop` `push_addr` `push_ind` `store_block` | 栈与间接 |
| 0x31 / 0x32 | `reserve` / `release`(1) | 存储区分配 |
| 0x33–0x35 | `switch_pop`(0) / `case`(2) / `case_range`(3) | 分支表 |
| 0x36–0x39 | `u32_to_f32` `i32_to_f32` `f32_to_u32` `f32_to_i32`(1) | 浮点转换 |
| 0x3A–0x3C | `dup` `halt` `reset_stack`(0) | 杂项 |
| 0x3D / 0x3E | `local_addr`(1) / `index_addr`(2) | 取地址 |
| 0x41–0x44 | `debug_line` `debug_addr` `debug_push` `debug_pop` | 调试信息 |

反汇编文本由 `kcs::disasm` 生成（标签 `entry` / `fn_偏移` / `L编号`，字符串写 `"文字"@地址`，`engines/cs/src/kcs/disasm.rs:1-6`）；回编 `kcs::asm` 两遍（先按指令长度算标签偏移，再编码操作数，`engines/cs/src/kcs/asm.rs:1-6`）。KCS 内容未改时沿用原压缩流，回写逐字节相同（`engines/cs/src/kcs/mod.rs:66-72`）。

### 4.3 FES / QDB / SET / KX2 / CSS

| 格式 | 结构 | 出处 |
| --- | --- | --- |
| FES 界面脚本 | `FES\0` + `u32 压缩长`（0=未压缩）+ `u32 解压长` + `u32 保留` + zlib → CP932/CRLF 纯文本；工具只做外壳，不做语法检查 | `engines/cs/src/fes.rs:1-12` |
| FES 反汇编 | 只加排版（块间空行、缩进、`#OBJECT`/`#DEFINE` 按列对齐），回编时去掉；`.fes` 行的 `encoding=`/`newline=`/`end=`/`layout=` 必填 | `engines/cs/src/fes/layout.rs:1-24` |
| QDB（KCDB） | `KCDB` + `u32 压缩长` + `u32 解压长` + zlib → 列数、列(`名字[16]`, 类型 0 整数/2 字符串, 宽度)、行数、行宽、定长行 | `engines/cs/src/qdb.rs:1-10` |
| SET（立绘配置树） | 每节点 `u32 下一同级偏移`、`u32 第一子节点偏移`、`u32 数据长`、数据（`u32 编号` + 内容）；典型 `CharList.set` 四层 | `engines/cs/src/set.rs:1-10` |
| KX2（变形网格） | `KX2\0` + 4×`f32` 包围盒 + `u32 三角形数` + 每三角形 3 顶点 × (`f32 x,y,z`, `u32 颜色`) | `engines/cs/src/kx2.rs:1-8` |
| 存档（CSS 容器） | `CSS\0` + `u32 压缩长` + `u32 有效长` + `u32 标签` + zlib → 记录序列 `{u32 编号, u32 长度, 正文}`；可嵌套 | `engines/cs/src/save.rs:1-14` |

存档没有加密、校验和与版本号，标签与编号含义由各作系统脚本（KCS native 240/242/244…）决定，所以默认每条记录写十六进制，知道含义的用 `save export --text/--vars/--nested` 指定形态（`engines/cs/src/save.rs:11-14,67-98`）。

### 4.4 翻译文本：◇◆ 双行格式

一个剧本一个文本，按剧本内顺序列出（`engines/cs/src/cst/text.rs:1-19`）：

```text
◇00000000◇name◇久司朗                     ◆00000000◆name◆久司朗          说话人
◇00000001◇msg◇どうやら……ままに\n伝えざる…    ◆00000001◆msg◆译文             一句正文
// choice: 1 -> HD_06Ha
◇00000002◇choice◇光理にかけたい            ◆00000002◆choice◆译文           选项文字
```

（样例即 `engines/cs/src/cst/text.rs:3-8` 的模块注释。）

| 规则 | 内容 | 出处 |
| --- | --- | --- |
| 行结构 | ◇ 行原文、◆ 行译文，`//` 开头的行是注释；编号是该剧本里第几条（十六进制） | `engines/cs/src/cst/text.rs:13-15` |
| 正文合并 | 连续的正文记录在同一个对话框里接着显示，合成一条；回注时按译文里的 `\n` 数重新拆成多条，条数可变 | `:10-11,257-307` |
| 控制码 | 句尾“反斜杠 + 符号”（如 `\@`）不写进文本，回注时补回；句中照抄；控制字符写成 `{\xHH}` | `:12,111-137` |
| 选项 | 选择命令（`select` / `fselect`）后接的 `编号 目标 文字` 命令记录；前面可有 `if 条件` | `:17-19,84-109` |
| 严格性 | 格式坏、编号越界、种类不符、原文不符、重复、缺条 → 整份报错，什么都不写 | `:14` |
| 导出 / 回注 | `export_text`（`engines/cs/src/cst/text.rs:213`）/ `import_text`（`:308`），命令行 `msg export` / `msg import`（`engines/cs/src/cmd/msg.rs:19-45`） | — |

工作流：`msg export` 写 `<工作目录>\msg\txt\<剧本>.txt`（同名剧本分属多个封包时放 `msg\txt\<封包>\`），`msg import` 读 `msg\wk`（缺的先从 `txt` 复制），回封到 `archive\out`（`engines/cs/src/cmd/msg.rs:19-35,64-90`）。`msg import --encoding` 是写回编码，读取编码用 `--read-encoding`（`engines/cs/src/browse/mod.rs:273-294`）。

## 5. 虚拟路径与覆盖

### 5.1 `config\startup.xml`

`<INT>` 表把“类别”映射到封包、缺省扩展名与散文件目录；另有标题、画面、变量区、声音种类、存档目录等设置（`engines/cs/src/vpath.rs:1-16`）：

```text
<INT>
  <int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00>
  <int22><name>pcm_a</name><int>pcm_a.int</int><ext>ogg</ext><dir>sound\a</dir></int22>
  <need00>0</need00> …
</INT>
```

| 项 | 规则 | 出处 |
| --- | --- | --- |
| 槽位上限 | `intNN` 48、`needNN` 32、`vNN` 32、`groupNN` 8、`localN`/`globalN` 各 8；超出报错 | `engines/cs/src/vpath.rs:7-10` |
| 名字补全 | 名字第一个字符之后有 `/` 或 `\` 直接用；否则末段无点就加 `.扩展名`，前加 `封包/`（`bg01a_111` → `image.int/bg01a_111.hg3`） | `engines/cs/src/vpath.rs:12-16,43-51` |
| 命令行写法 | `image:bg01a_111`（类别 + 冒号 + 名字） | `engines/cs/src/vpath.rs:16`、`engines/cs/src/vpath.rs:252-260` |
| 解析顺序 | 补丁包 → 散文件目录 → 类别封包 | `engines/cs/src/game.rs:1000-1018` |

### 5.2 引擎实际看到的资源（合并视图）

```mermaid
graph TD
    Q["脚本引用 类别:名字"] --> P["① 补丁包 update??.int<br/>只按成员名匹配；编号大的先"]
    P --> L["② 类别的散文件目录<br/>（相对游戏目录）"]
    L --> A["③ 类别的封包 封包.int"]
    A --> N["都没有 → 找不到"]
```

| 规则 | 出处 |
| --- | --- |
| 补丁包：`update??.int`，编号取文件名第 7、8 个字符里的数字（第 7 个不是数字当 0），编号大的先；编号相同报错 | `engines/cs/src/merged.rs:5-6,34-54` |
| 类别的散文件目录优先于封包；`startup.xml` 在枚举补丁包之前读，不受补丁包影响 | `engines/cs/src/merged.rs:7-10` |
| 补丁包新增的文件（哪个类别都没有同名）不归类别，单列在补丁包名下 | `engines/cs/src/merged.rs:12-13,351-362` |
| 合并顺序：startup.xml 用到的类别（补丁 → 散文件 → 封包）→ 不属于任何类别的封包 → 补丁包新增 | `engines/cs/src/merged.rs:230-338` |

### 5.3 未引用项

引用只标“引擎查找规则能确定”的（`engines/cs/src/refs.rs:1-7`）：不属于任何类别的封包成员 → 未引用；被同名补丁包/散文件盖住的那一份、被高编号补丁包盖住的低编号成员 → 未引用；其余标 `Unknown`（脚本里的资源名多是运行时拼出来的，不猜）。

### 5.4 存档列举

存档目录取 `startup.xml` 的 `<FOLDER><save>`，按引擎规则展开 `%USERPROFILE%`（→ `%APPDATA%`）、`%ProgramData%`、`%ALLUSERSPROFILE%`、`%title%`、`%brand%`，相对路径以游戏目录为起点，目录必须存在（`engines/cs/src/game.rs:1020-1056`）。存档在浏览器里就是该目录下的普通文件，靠 `CSS\0` 签名认种类（`engines/cs/src/save.rs:34-46`、`engines/cs/src/browse/mod.rs:835,955`）。

## 6. 资源视图与预览映射

### 6.1 位置类型

| 位置 | 用途 | 出处 |
| --- | --- | --- |
| `Loc::Path` | 磁盘目录/文件（含封包本身、散文件、存档） | `engines/cs/src/browse/vfs.rs:1-4,186-203` |
| `CsLoc::ArcDir { arc, prefix }` | 封包内目录，`prefix` 以 `\` 结尾 | `engines/cs/src/browse/vfs.rs:20-30` |
| `CsLoc::Entry { arc, index }` | 封包内成员 | 同上 |
| `MergedLoc` | 合并视图里的类别命名空间目录（虚拟路径开启时） | `engines/cs/src/merged.rs:554-580`、`engines/cs/src/browse/mod.rs:394-396` |

### 6.2 `children` / `load`

`children_task`（`engines/cs/src/browse/mod.rs:375-402`）按位置分派：根 + 虚拟路径 → 合并视图根 + 根目录其余正常项（跳过工作目录、`.bk`、已合并的 `.int`，`engines/cs/src/browse/mod.rs:226-257`）；磁盘目录 → `vfs::dir_children`；封包 → `vfs::arc_children`；`MergedLoc` → 合并视图项。

`load`（`engines/cs/src/browse/mod.rs:408-436`）先判“是不是游戏自己的文件”，是则取合并视图：附上 `notes`，并在有 update 覆盖时对两份文本生成 `diff`。真正的解码/转文本在 `engines/cs/src/browse/content.rs:482`。

### 6.3 `Content` 变体映射

| 种类 | 预览 | 出处 |
| --- | --- | --- |
| `Kind::Hg` | 解码成 PNG 帧序列；`pic\new` 有汉化图时展示汉化图并注明（`complete_diff` 补画布） | `engines/cs/src/browse/content.rs:124-296,605-644` |
| `Kind::Png` | 原样校验后展示 | `:595-604` |
| `Kind::Ogg` / `Wav` | 音频波形 + 循环标记 | `:548-594` |
| `Kind::Mpeg` / 影片 | `MovieSource`（封包成员流式读 + 时长） | `:301-387` |
| `Kind::Cst` | 剧本表格（说话人/正文/命令合并显示） | `:704-763,771-774` |
| `Kind::Kcs` | 反汇编文本 + 语法信息 | `:788-790` |
| `Kind::Fes` / `Qdb` / `Csv` / `Set` / `CgList` / `Kx2` | 表格（脚本 / 键值 / 网格） | `:764-796` |
| `Kind::Save` | TOML 结构树 | `:910-916` |
| `Kind::Anm` | 帧动画（时间轴驱动） | `engines/cs/src/kinds.rs:295-323` |
| 其他 | 十六进制 dump | `engines/cs/src/browse/content.rs:787` |

导出/导入动作：`export_actions`（`engines/cs/src/browse/mod.rs:813-867`）给出“导出帧目录（PNG + frames.toml）/ 导出 PNG / 转 WAV / 导出可编辑文本 / 导出存档 TOML / 原样导出”；`import_actions`（`:927-975`）给出“替换图片 / 导入帧目录 / 替换音频 / 原样替换 / 删除成员 / 添加成员”。

### 6.4 立绘与 CG 的划分与差分合成

| 结构 | 规则 | 出处 |
| --- | --- | --- |
| 图层命名 | `<名字>_<若干 0><选项字符>.hg3`：0 的个数是槽位号，最后那个字符是该槽选项（`ca01LL_1.hg3` = 槽 0 底图 1，`ca01LL_02.hg3` = 槽 1 选项 2） | `engines/cs/src/stand.rs:1-5,25-50` |
| 合成 | 每槽最多选一个，按槽位从小到大叠到同一画布；槽 0 必须有 | `engines/cs/src/stand.rs:3-5` |
| 立绘配置 | `config.int/CharList.set`：角色 → 立绘文件 → 预设分类 → 预设（编号 + 名字 + 组 + 帧代码）；帧代码每个字符对应一个槽（`@` 不变、`0` 不显示） | `engines/cs/src/charlist.rs:1-12` |
| CG 鉴赏表 | `config.int/cglist.dat`：组名 + 差分数 + 每差分的字段（`eb01,1,1,2,1,1` → `eb01_1`、`eb01_01`、`eb01_002`） | `engines/cs/src/cglist.rs:1-10` |
| 表位置从哪来 | 立绘配置 = FES 里 `CHTABLE`/`CHTABLE2` 对象的 `TABLE` 列；背景表 = `BGTABLE`/`BGTABLE2`；CG 表 = FES `cgreg_init`；名称表 = KCS `native 633` | `engines/cs/src/tables.rs:1-12` |
| 图库分组 | 只供浏览：立绘按“人物 → 服装”，CG 按鉴赏表的组、一个差分一个方案；缺层记进 `Gallery::missing` | `engines/cs/src/gallery.rs:1-20` |
| 查看器 | 图层按引擎次序（补丁包 → 散文件 → 封包）取生效的一份，`pic\new` 有汉化版时用它（`--orig` 只用原图）；解出的图层按名字缓存 | `engines/cs/src/viewer.rs:1-8` |

## 7. 命令行树与移植包

### 7.1 命令树

全局参数：`-g/--game`、`-w/--work`、`-j/--jobs`、全局 `--name-key <32 位十六进制>`（`engines/cs/src/cmd/mod.rs:36-46`）。命令定义见 `engines/cs/src/cmd/mod.rs:48-70`，分发 `:73-90`。

| 命令 | 子命令 | 作用 | 代码位置 |
| --- | --- | --- | --- |
| `info` | — | 文件名密钥、各封包成员数与种类 | `engines/cs/src/cmd/info.rs`（`mod.rs:82`） |
| `pak` | `list` | 列出成员（名字、偏移、大小、压缩，按需加 update 与引用列） | `engines/cs/src/cmd/int.rs:17-20,96-135` |
| `pak` | `extract` | 解包（成员原样解密）到 `archive\unpack\<封包名>\` | `engines/cs/src/cmd/int.rs:23-26` |
| `pak` | `pack` | 用 `archive\unpack` 里改过的文件替换成员，写 `archive\out\<封包名>` | `engines/cs/src/cmd/int.rs:28-31` |
| `pak` | `build` | 把目录打成新 `.int`（`--plain` 不加密） | `engines/cs/src/cmd/int.rs:33-40` |
| `pak` | `key` | 显示文件名密钥；`--find` 只凭封包内容反推 | `engines/cs/src/cmd/int.rs:43-46` |
| `pic` | `export` | 导出 PNG 到 `pic\png\<封包>\`，多帧图带 `frames.toml` | `engines/cs/src/cmd/pic.rs:21-25` |
| `pic` | `convert` | `pic\fix_finish` 的 PNG 无损编码回 HG，写 `pic\new` | `engines/cs/src/cmd/pic.rs:27-32` |
| `pic` | `import` | 用 `pic\new` 回封到 `archive\out\` | `engines/cs/src/cmd/pic.rs:33-37` |
| `pic` | `gallery` | 列立绘 / CG；`--render` 写入 `gallery\{sprite,cg,other}\` | `engines/cs/src/cmd/pic.rs:39-43` |
| `pic` | `viewer` | 立绘查看器（图形界面，`--orig` 只看原图） | `engines/cs/src/cmd/pic.rs:45-49` |
| `scr` | `export` | CST/KCS/ANM/FES 反汇编到 `scr\txt\<封包名>\` | `engines/cs/src/cmd/scr.rs:21-28` |
| `scr` | `import` | 读 `scr\wk` 回编并回封到 `archive\out` | `engines/cs/src/cmd/scr.rs:30-36` |
| `scr` | `natives` | 导出 exe 里的宿主函数表到 `analysis\natives.toml` | `engines/cs/src/cmd/scr.rs:38-41` |
| `msg` | `export` | 导出 ◇◆ 双行文本到 `msg\txt\<剧本>.txt` | `engines/cs/src/cmd/msg.rs:19-26` |
| `msg` | `import` | 读 `msg\wk` 回注剧本并回封 | `engines/cs/src/cmd/msg.rs:28-37` |
| `data` | `export` | QDB / SET / cglist / KX2 / CSV → TOML 或表格文本 | `engines/cs/src/cmd/scr.rs:47-54` |
| `data` | `import` | 读 `data\wk` 转回原格式并回封 | `engines/cs/src/cmd/scr.rs:56-62` |
| `save` | `export` | 存档 → TOML（`--text/--vars/--nested` 指定记录形态） | `engines/cs/src/cmd/scr.rs:67-83` |
| `save` | `import` | 读 `save\wk` 写回 `save\out` | `engines/cs/src/cmd/scr.rs:85-91` |

关键选项：`scr export --encoding`（读编码，默认 `auto`：逐个试 cp932、gbk、utf-8，几种都解得开时用游戏自己的数据核对）；`scr import --encoding`（写回编码）；`msg import --read-encoding` / `--encoding`；`save export --text <编号>`、`--vars <编号=区名>`、`--nested <编号>`（`engines/cs/src/cmd/scr.rs:26-36,72-83`、`engines/cs/src/browse/mod.rs:273-294`）。

菜单条目在 `engines/cs/src/cmd/menu.rs:25-86`（概览 / 封包 / 脚本与文本 / 图片 / 数据五组，`pak list`、`pak extract` 带二级提问）。

### 7.2 移植数据包（`port.rs`）

`export`（`engines/cs/src/port.rs:446`）输出“引擎中立核心层 + IR 保真层 + `ext/cs/`”：

| 产物 | 内容 | 出处 |
| --- | --- | --- |
| `manifest.toml` | 引擎 `cs`、标题/品牌/引擎版本（exe 版本资源）、画面尺寸、源语言（exe 版本资源语言，`--lang` 校验）、`native_tick`（`1000/fps`） | `engines/cs/src/port.rs:455-473,39-113` |
| `dialogue.toml` / `text/<lang>.toml` | 台词按 CST **输入组**切句；说话人记在 `ext/cs/speakers.toml`，显示名进 `text/` 的 `[names]` | `engines/cs/src/port.rs:8-11,304` |
| `resources/index.toml` | 资源（id、种类、尺寸、画布、偏移）；种类只写有依据的：CG 表/立绘配置/背景表点名的图、`movie` 类别的影片、`<VOICE>` 声音组种类，其余 `image` / `other` | `engines/cs/src/port.rs:5-6,117-141,488-555` |
| `characters.toml`、`variables.toml`、`gallery.toml` | 人物、变量、鉴赏分组 | `engines/cs/src/port.rs:659-731` |
| `files/` | 认不出的文件、`--resources` 时的原始资源 | `engines/cs/src/port.rs:815` |
| `ext/cs/startup.toml`、`scene_commands.toml`、`speakers.toml`、`extra_archives.toml` | 引擎专有表 | `engines/cs/src/port.rs:835-893` |
| `[[unresolved]]` | 找不到的引用（不属于任何类别的封包成员、解析不到的资源名） | `engines/cs/src/port.rs:3,491-493` |

明确不猜的：多帧图只给各帧不带时长；`.anm` 是程序（含变量、随机），不展平也不按名字配给图，反汇编写 `ext/cs`；语音、图片与台词的对应关系不猜，命令原样写成 `native`（`engines/cs/src/port.rs:7-11`）。

## 8. 已知限制

| 限制 | 说明 | 出处 |
| --- | --- | --- |
| 不支持的 HG-2 版本 | 只认 `0x10` / `0x20` / `0x25`，其余报错 | `engines/cs/src/hg/mod.rs:186-193` |
| 不支持的像素标签 | 以 `img` 开头但既不是 `img_jpg`/`img_al`/`img####` 的标签报错；同帧内 `img_jpg` 与 `img####` 并存报错 | `engines/cs/src/hg/mod.rs:475-492` |
| 位深 | 只支持 24 / 32；JPEG 帧只支持特定像素格式 | `engines/cs/src/hg/mod.rs:525-531,586` |
| 切片连续性 | `img####` 的行号必须连续覆盖整帧，否则报错 | `engines/cs/src/hg/mod.rs:496-511` |
| CST 输入组切法 | 不是“编译器习惯”切法的原文件改了就报错（未改的原样交回） | `engines/cs/src/cst/mod.rs:22-24,198-216` |
| KCS | 只支持版本 2；字符串区非顺序紧排报错 | `engines/cs/src/kcs/mod.rs:252,274` |
| SET | 节点链接不是标准写法时暂不支持 | `engines/cs/src/set.rs:89` |
| 加密封包缺密钥 | 名字密钥反推不出（约束不足 10 条或候选不止一个）时要求 `--name-key` | `engines/cs/src/int/key.rs:543-617` |
| 封包不完整 | 索引写的成员超出文件末尾打不开（无 `--partial` 之类的只读降级） | `engines/cs/src/int.rs:171-181` |
| 存档记录形态 | 不按作品结构猜，默认全十六进制；要看内容必须显式指定 `--text/--vars/--nested` | `engines/cs/src/save.rs:11-14` |
| 引用判定 | 只有“引擎查找规则能确定”的才标未引用，其余 `Unknown` | `engines/cs/src/refs.rs:1-7` |
| 名字宽度 | 明文封包按 64 或 32 字节名字二选一，两种都匹配时报错 | `engines/cs/src/int.rs:116-131` |
| 大小上限 | 单帧解码 256 MiB、存档解压 128 MiB、单个数值变量区 4M 项 | `engines/cs/src/hg/mod.rs:36`、`engines/cs/src/save.rs:30-32` |
| 移植包 | 不产出人物（`ext/cs/speakers.toml` 只记显示名）、不展平 ANM、不推语音对应 | `engines/cs/src/port.rs:7-11` |
