# KiriKiri 引擎插件（XP3 封包、虚拟路径与资源视图）

vnab 的 KiriKiri 2 / Z 引擎插件（crate 名 `vnab-krkr`，引擎 id `krkr`）负责：识别游戏、还原 XP3 封包索引与过滤器、把多个封包拼成引擎眼中的虚拟路径、解出 TLG/PIMG/PSB 资源，并把改动回封成封包。本文件只描述本插件（`engines/krkr`）能证实的实现，验证方式以源码行号给出。

> 代码位置：`engines/krkr/src/lib.rs`、`engines/krkr/src/engine.rs`（模块清单与 `Engine` 实现）

本表中的 `文件:行` 一律相对 `engines/krkr/src/`；涉及核心 crate 时写全 `crates/vnab-core/src/...`。

---

## 1. 插件定位与注册

`lib.rs` 把 40 余个模块全部导出，构成「封包 + 过滤器 + 脚本 + 图片 + 浏览/命令/移植」的完整后端（`engines/krkr/src/lib.rs:12-56`）。插件对外只有两个入口：`KrkrEngine`（引擎描述）和 `engine::PLUGIN`（隔着 DLL 的接口校验用的常量）。

| 项 | 内容 | 位置 |
|---|---|---|
| 插件结构体 | `pub struct KrkrEngine;`（零尺寸，`Debug + Clone + Copy`） | `engine.rs:15-16` |
| 注册 | `register_engine!(KrkrEngine);` | `engine.rs:18` |
| 引擎 id / 名 | `"krkr"` / `"KiriKiri"` | `engine.rs:24-30` |
| 描述 | 「KiriKiri 2 / Z 引擎（XP3 封包 / TJS2、KAG、SCN 脚本 / 翻译文本 / TLG、PIMG 图片 / Live2D、E-mote / 虚拟路径 / 立绘与 CG）」 | `engine.rs:32-38` |
| 打开 | `open` / `open_task` → `browse::KrkrGame::open(_task)` | `engine.rs:50-56` |
| 命令行 | `run` → `cmd::run`，`help` → `cmd::TOOL.help()`，`menu` → `cmd::menu()` | `engine.rs:68-78` |
| 插件接口测试 | 直接调用与经 DLL 调用结果需一致（`vnab_core::plugin::verify`） | `lib.rs:90-112` |

`register_engine!` / `Tool` / `Engine` trait 由 `vnab_core` 提供（`lib.rs:3-4` 的 `#[macro_use] extern crate vnab_core;`）；宏展开细节不在本 crate 内，未确认。

---

## 2. 识别证据

识别是「exe 特征串 + 目录特征」两道，逻辑优先级由宿主按 `Engine` trait 决定，本插件只提供两个判据。

| 判据 | 实现 | 位置 |
|---|---|---|
| exe 特征串 | `PE_MARKER = b"tTVPXP3Archive"`，且必须同时有 `b"TVP(KIRIKIRI)"` 或 `b"TVPGetFunctionExporter"` | `engine.rs:21`、`engine.rs:40-43` |
| 目录特征 | `game::archives(dir, dir/workplace)` 能找出至少一个 XP3，则返回「封包 `<名>`（XP3）」作为证据串 | `engine.rs:45-48` |
| 目录特征的反例测试 | 空目录 `layout_evidence` 为 `None`；放进一个 XP3 后为 `Some` | `engine.rs:97-105` |

`tTVPXP3Archive` 是引擎自己的类名，插件 DLL 里也会引用它，所以 `pe_evidence` 额外要求主程序导出插件接口（`engine.rs:41` 注释）。`layout_evidence` 复用 `game::archives`，因此「子目录本身是另一个游戏」的排除规则在这里同样生效（`game.rs:46-51`）。

### 2.1 格式支持表

`support()`（`engine.rs:58-66`）：

| 类 | 内容 |
|---|---|
| `archive` | `.xp3`、`head("XP3\r\n")` |
| `image` | `.tlg`、`.pimg`、`.pbd`、`.dref`、`.png`、`.jpg`、`.bmp`、`.gif`、`.webp`、`.ktx`、`.l2d` |
| `script` | `.ks`、`.tjs`、`.scn`、`.psb`、`.txt`、`.csv`、`.stand`、`.sinfo` |
| `audio` | `.ogg`、`.opus`、`.wav` |
| `video` | `.amv`、`<ffmpeg>` |

支持表要与仓库文档比对（`docs/support.md`），仓库不含该文件时测试直接跳过（`engine.rs:86-95`）。

---

## 3. XP3 封包完整结构

模块头把结构写清楚了：头是 11 字节记号加索引位置；索引块是「标志 + 长度 + 内容」；内容是 `File`/`Hxv4`/其他块的序列；`File` 里含 `info`、`segm`、`adlr`（`xp3.rs:1-6`）。

### 3.1 文件头

| 偏移 | 类型 | 含义 | 位置 |
|---|---|---|---|
| `0x00` | 11 × u8 | `"XP3\r\n \n\x1a\x8bg\x01"` | `xp3.rs:21` |
| `0x0B` | u64 LE | 索引块位置（从封包开头算，不含 exe 前缀 `base`） | `xp3.rs:309` |

首 11 字节若不是记号、但文件以 `MZ` 开头，则在 PE 各段之后（overlay）按 16 字节对齐找记号，作为「附在 exe 后面的封包」并把该偏移记为 `base`（`xp3.rs:123-140`、`xp3.rs:219-226`）。`is_xp3` 走同一判据（`xp3.rs:143-158`）。

### 3.2 索引块

| 偏移 | 类型 | 含义 | 位置 |
|---|---|---|---|
| `+0` | u8 | `flag & 7`：0 不压缩，1 zlib，其他报错；`flag & 0x80`：后面还有一块索引（下一块的 8 字节位置紧跟在数据末尾） | `xp3.rs:313-318`、`xp3.rs:341-345` |
| `+1` | u64 LE | `stored`（存长） | `xp3.rs:321` |
| `+9` | u64 LE | 仅 zlib 块：`size`（原长） | `xp3.rs:322` |
| 之后 | `stored` 字节 | 块体（zlib 时 `inflate` 到 `size`） | `xp3.rs:324-325` |

索引绕圈（位置重复）直接报错（`xp3.rs:312`）。块体是一串「4 字节 tag + u64 长度 + 内容」（`xp3.rs:160-164`），按 tag 分流：`File` 进成员表；`Hxv4` 记为 `{offset u64, len u32, flags u16}`；其余原样保留以便回封时逐字节写回（`xp3.rs:329-340`、`xp3.rs:88-92`）。

### 3.3 `File` 块内的子块

| tag | 字段 | 位置 |
|---|---|---|
| `info` | `flags u32`、`size u64`（原长）、`stored u64`、`name_len u16`、`name_len*2` 字节 UTF-16LE 名字 | `xp3.rs:173-176` |
| `segm` | 重复项 `flags u32, offset u64, size u64, stored u64`，直到块尾 | `xp3.rs:177-183` |
| `adlr` | `u32` Adler-32（明文内容的校验和） | `xp3.rs:184`、`xp3.rs:190-191` |

约束（`xp3.rs:188-194`）：缺 `info`、缺 `segm`、缺 `adlr` 都报错（引擎 `XP3Archive.cpp` 找不到 `adlr` 也报读错）；`segm` 每段的 `flags & 7` 只能是 0 或 1。成员名里的 `\` 规范成 `/`（`xp3.rs:195`）。`Entry` 结构还带 `bindings`/`hashed`/`named`/`notice` 和 `File` 块原样字节 `chunk`（`xp3.rs:56-78`）。

### 3.4 索引里的 `FileHash`（Hxv4 名字表）

Hxv4 封包的索引里成员名是假名，真正的「目录哈希 + 文件哈希 + 成员密钥」放在一个 `Hxv4` 块指向的加密表里。表内容是按类型标签编码的 TJS 结构数据（大端），布局是「目录哈希 8 字节」与「[文件哈希 32 字节, [位置, 密钥, …]] 交替」（`hxv4.rs:184-211`）。

| 字段 | 类型 | 含义 | 位置 |
|---|---|---|---|
| `directory` | `[u8; 8]` | 目录名哈希（SipHash-2-4） | `hxv4.rs:172-176`、`hxv4.rs:359-360` |
| `file` | `[u8; 32]` | 文件名哈希（BLAKE2s-256） | `hxv4.rs:176`、`hxv4.rs:340-349` |
| `key` | u64 | 该成员的过滤密钥 | `hxv4.rs:177` |
| `open` | bool | 是否不掺整个游戏的密钥（`locator >> 32 & 1`） | `hxv4.rs:178`、`hxv4.rs:202` |

`locator` 高 16 位为 0 表示指向本封包（槽 0）；低 32 位按 14 位一组编码成 `U+5000` 起的假名（`hxv4.rs:200-202`、`hxv4.rs:262-272`）。解表用 `XChaCha20-Poly1305`：块体前 16 字节是 tag，nonce 用 `nonces[flags & 1]`，解出后按「u32 原长 + zlib 流」还原（`hxv4.rs:91-101`）。密钥不匹配直接报「Hxv4 索引的密钥不对」（`hxv4.rs:96-97`）。一个成员有多个名字而密钥不同时，插件报冲突而不用（`xp3.rs:381-397`）；名字表里有索引里没有的成员同样报不一致（`xp3.rs:398-410`）。

### 3.5 过滤器（filter）类型与算法

`Scheme` 是全部过滤器种类（`keys/mod.rs:40-53`），`apply` 是唯一的生效点（`keys/mod.rs:135-168`）。过滤发生在**解压之后、按成员内位置进行**（`xp3.rs:1-5`、`xp3.rs:558-567`）。

| 类型 | 参数 | 算法 | 位置 |
|---|---|---|---|
| `Plain` | — | 不处理 | `keys/mod.rs:137` |
| `Byte { shift }` | 右移位数 | 每字节异或 `(hash >> shift) as u8` | `keys/mod.rs:138` |
| `Pair` | — | `at <= 0x64` 或 `at & 4 != 0` 用 `hash >> 5`，否则 `hash >> 8` | `keys/mod.rs:139-142` |
| `Rolling { seed, period }` | 种子、周期 | `state = (hash ^ seed) & 0x7FFF_FFFF`，`state |= state << 31`，每步 `state = ((state & 0xFFFF_FFFE) << 23) \| (state >> 8)`，生成 `period` 字节流循环异或 | `keys/mod.rs:143-160` |
| `Cxdec(Filter)` | PARAMS + TABLE | 见 3.6 | `keys/mod.rs:161` |
| `Hxv4(Keys, Filter)` | 上述 + 成员密钥 | 见 3.6 | `keys/mod.rs:162-165` |

`--filter` 只接受 `plain`、`byte:<位数>`、`pair`、`rolling:<十六进制种子>:<周期>`；Cxdec / Hxv4 的参数在游戏文件里，不能手写（`keys/mod.rs:108-132`）。

选哪个过滤器靠「踩」：先抽最小的 16 个成员，再加「至少 4 KiB 的最小 4 个」（有的过滤器开头一段与后面不同），逐个候选试到抽查成员 Adler-32 全中；只中一个才用，零个或多个都记问题并要求 `--filter`（`xp3.rs:479-488`、`xp3.rs:430-466`）。找不到注册点时，由已知文件头（png/ogg/tlg/mpg 各取索引里最前 4 个）反推候选（`xp3.rs:490-519`）。每个成员读的时候还要用自己的 Adler-32 再核一遍（`xp3.rs:588-597`、`xp3.rs:611-625`）。

### 3.6 Cxdec 与 Hxv4 的算法与密钥派生

**Cxdec**（经典版与 Hxv4 共用一套解释器，`cxdec.rs:1-9`）：参数是 22 字节 `PARAMS` 和 1024 个 u32 的控制表。`PARAMS` 必须是三段排列 `(0,8)`、`(8,6)`、`(14,3)`（`cxdec.rs:92-100`）；`PARAMS[17]` 的第 0 位决定是否异或上备用表（经典版 `cxdec.rs:112-126`，Hxv4 `cxdec.rs:66-70`）；`kind = PARAMS[17] >> 7` 选随机数发生器：`kind == 0` 用 LCG，否则用 MT（`cxdec.rs:127`、`cxdec.rs:139-142`）；`mask`、`offset` 是 `PARAMS[18..22]` 的两个 u16（`cxdec.rs:138`、`cxdec.rs:149`）。按参数生成 128 段指令序列（每段上限 128 字节，`cxdec.rs:18`、`cxdec.rs:140-147`），`eval` 取 `value & 0x7F` 选段、`value >> 7` 当种子，跑两次并拼成 u64（`cxdec.rs:152-201`）。

一个成员的生效状态是一个分界点加两边各一组：

| 量 | 经典版 | Hxv4 | 位置 |
|---|---|---|---|
| `split` | `offset + (hash & mask)` | `offset + (mask & (key >> 16) as u32)` | `cxdec.rs:206-207`、`cxdec.rs:229` |
| 两侧字节 | `Side::new(eval(hash), 1)`、`Side::new(eval(hash ^ (hash >> 16)), 1)` | `Side::new(eval(key as u32), 0xA5)`、`Side::new(eval((key >> 32) as u32), 0xA5)` | `cxdec.rs:205-210`、`cxdec.rs:221-231` |
| 前缀 16 字节 | 全 0 | `cursor = !key` 起，每 8 字节 `!eval(cursor as u32)` 大端写入 | `cxdec.rs:222-227` |

`Side` 从 u64 里取：整段异或字节 `v as u8`（为 0 时换占位值），两个「额外异或点」`(v >> 48, (v >> 8) as u8)` 与 `((v >> 32 & 0xFFFF) + [相等则 +1], (v >> 16) as u8)`（`cxdec.rs:241-251`）。应用时先写前缀，再按 `split` 切成左右各异或自己的字节，最后在分界点正确的一侧补两个额外异或（`cxdec.rs:253-276`）。加密与解密是同一个运算（`cxdec.rs:6`）。

**Hxv4 密钥派生**（`hxv4.rs:1-5`、`hxv4.rs:38-72`）：

| 步骤 | 内容 | 位置 |
|---|---|---|
| 盐 | `salt = SHA3-224(PARAMS)`，取前 16 字节给 Argon2 | `hxv4.rs:42`、`hxv4.rs:46` |
| 慢哈希 | Argon2i v1.3，`Params::new(8, 3, 1, Some(64))`（8 KiB、3 遍、1 道、64 字节输出） | `hxv4.rs:44-47` |
| `index` | 索引 AEAD 密钥：`block(password, 0) ^ material` | `hxv4.rs:53` |
| `alternate` | 第二个 nonce 的来源：`block(params, 1) ^ material` | `hxv4.rs:54` |
| `holder` | 整个游戏的密钥：`block(unique, 2) ^ block(seed, seed[0..4] as u32)` | `hxv4.rs:55` |
| `nonces` | `index`/`alternate` 各取前 24 字节 | `hxv4.rs:56-60`、`hxv4.rs:71` |
| 控制表 | `SHAKE256(material)` 读 `TABLE*4` 字节；`PARAMS[17] & 1` 时再读一份异或上去 | `hxv4.rs:61-70` |

`block()` 是「逐字节 FNV 风格打散进 8 个 u32，再对 `input || words(LE)` 做 BLAKE2s-256」（`hxv4.rs:105-122`）。`holder()` 取第一个 nonce 的前 8 字节（`hxv4.rs:85-89`）。exe 里的加密资源（`RCDATA/STARTUP.TJS`、`RCDATA/BOOTSTRAP`）用另一条：`SHA3-384(UTF-16LE path || salt)` 铺成 16 个状态字，然后每 64 字节用 ChaCha8（4 次双轮）流异或，计数器异或进 `state[12]`（`hxv4.rs:125-168`）。名字哈希的默认媒体名后缀是 `"xp3hnp"`（`hxv4.rs:275-278`），可被 `STARTUP.TJS` 的媒体名替换（`hxv4.rs:74-82`）。

Hxv4 的名字恢复（封包里只有哈希）在 `names` 子模块：候选来自脚本/剧本/表/文本/图片与声音带的文字/exe 与插件的字符串，算哈希对上才认（`names/mod.rs:1-16`、`names/mod.rs:32-43`）。恢复源共 5 类：脚本引用、编号变体、跨游戏名字池、分段重组、导入名单（`names/mod.rs:32-46`）。

---

## 4. 虚拟路径合并与 override 链

KiriKiri 的存储模型是「每个封包是独立存储，成员写成 `封包名>成员`」；基础存储是游戏目录下的 `data` 封包，它的成员直接挂在根下（`game.rs:500-508`）。虚拟路径就是对这套规则的重建。

```mermaid
flowchart TD
  A[archives(): 根目录与一层子目录的 XP3] --> B[storages(): base=data.xp3 前缀为空, 其余 'x.xp3>']
  B --> C[own: 引擎完整路径 → 成员]
  C --> D[leaves: 只按文件名, 取同名的最后一份]
  B --> E[autopath::read(): 启动脚本的挂载次序]
  E --> F[按挂载先后重排 archives 并重建 storages]
  F --> G[autopath::table(): 文件名 → 候选列表]
  G --> H[跨封包同名: 低优先级每包只留实际生效的一份 → replaced/map/placed]
  H --> I[override_rules::analyze + apply: append_replace / 前缀钩子 / imagemap / 跨扩展名]
  I --> J[superseded: 单最高修订补丁取代旧修订]
  J --> K[反查索引 replaced_by_winner / intra_shadowed]
```

### 4.1 封包发现与次序

`game::archives` 只看内容不看扩展名（有的叫 `.bin`），跳过 `sig/dll/tpm/txt/html/ini/url/ico/wmv/mpg/mp4`（`game.rs:42-46`、`game.rs:60-61`）；跳过 `.`/`#` 开头的备份目录与工作目录；子目录自己带本引擎程序时不算进来（`game.rs:62-72`）。排序键是 `(名字是否不是 "data", 自然序, 路径)`，即 `data` 最先、其余按名字里的数字大小（`game.rs:73-94`）；启动脚本挂载的封包在装配时再排到最后（`game.rs:561-578`），因为自动搜索路径里后挂的覆盖先挂的。

### 4.2 自动搜索路径（`addAutoPath`）

`Mount` 有三种：目录（规范化、带结尾 `/`、相对基础存储）、封包根（`xxx.xp3>`）、封包内子目录（`xxx.xp3>sub/`）（`autopath.rs:34-43`）。`read` 读 `startup.tjs`，编译过的 TJS2 先用常量池关键字（`addAutoPath`、`setupSubFolders`、`patch_aftercall`、`dirlist`、含 `xp3` 等）预筛，命中才反编译（`autopath.rs:53-74`、`autopath.rs:107-112`）。

支持的游戏挂载机制（`autopath.rs:20-24`）：

| 机制 | 说明 | 位置 |
|---|---|---|
| `Storages.addAutoPath` / `addAutoSearchPath` | 字串或列表；`>` 结尾是封包，`/` 结尾是目录 | `autopath.rs:1213-1238` |
| `setupSubFolders` / `addArchiveWithSubFolder` | 展开成多个 `ArchiveDir` | `autopath.rs:20-23` |
| 修订正则 + `currev.ini` | `/^patch@r([1-9][0-9]*)\.xp3$/` 解析成前后缀；单最高修订只挂最高的，其余记 `superseded` | `autopath.rs:1131-1175`、`autopath.rs:1240-1254` |
| `AppendDataConfig` / `patch_aftercall` | `patch_append<N>`、`folder_append<N>`、`min`/`max`；`null` 表示禁用 | `autopath.rs:1020-1129` |

条件不求值、两边都走（多出来的挂载只在游戏真有那个封包/目录时才算数）（`autopath.rs:24`）。模式里 `\0` 代表一串数字，用于「数字通配」匹配（`autopath.rs:1203-1211`）。

装配时 `table()` 产出的表是「文件名 → 候选 `(键, (封包, 成员))`」，胜者是列表最后一项（`game.rs:591-594`）。跨封包覆盖时，每个低优先级封包只交出「该封包实际生效的那一份」，避免误删同封包内其他目录的同名独立文件（`game.rs:598-620`）；显示名用被替换那一份的目录大小写加生效成员的文件名（`game.rs:621-626`）。

### 4.3 override 链与 `override_rules` 语法

原生同名覆盖之外，还有脚本驱动的运行期重定向，规则全部要脚本证据才启用（`override_rules.rs:1-17`）：

| 规则 | 启用条件 | 依据类型 | 位置 |
|---|---|---|---|
| `append_replace*.txt` | 已加载脚本真的调 `loadConfigFile("append_replace…")` 并挂钩 `loadScenario` / `StorageData` 或写 `AppendFileReplaceMap` | `OverrideReason::AppendReplace` | `override_rules.rs:668-712`、`override_rules.rs:920-948` |
| 脚本条件前缀 | AST 证实 `SystemConfig.<Flag>` 为真、钩子未被注释、且真的返回 `前缀 + file` | `ScriptPrefix` | `override_rules.rs:950-983` |
| `imagediffmap*` / `imagenamemap*` | 脚本里有 `loadImageDiffMap` / `loadImageNameMap` 调用且表存在 | `ImageMap` | `override_rules.rs:1028-1091` |
| 同基名跨扩展名图像 | 脚本与引擎无扩展名加载器证实的扩展名族，且仅在跨封包、高优先级取代低优先级时 | `CrossExtImage` | `override_rules.rs:115`、`override_rules.rs:915` |

表名规则：`<base>.{txt,csv}` 与 `<base>_<数字>.{txt,csv}`（`is_numbered_config`，`override_rules.rs:258-264`）。行格式：`.txt` 以 TAB 分列、`.csv` 以逗号分列，跳过空行、`#` 与 `//` 注释，每格 trim（`override_rules.rs:280-309`）。

- `append_replace_N.txt`：一行两列 `源文件名 <TAB> 目标文件名`，只按文件名比较（`leaf_name`），两侧各取挂载优先级最高的一份（`override_rules.rs:925-945`）。
- `imagediffmap_N.txt`：`别名 <TAB> 目标`（第三、四列可选，`seton` + 图层名）（`override_rules.rs:1040-1066`）。
- `AppendDataConfig` 风格的字典赋值：支持 `"k" => val`、`k => val`、`k: val`，`min`/`max` 收整数，`patch_append*` 收字符串或列表、`null` 为禁用（`autopath.rs:1020-1129`）。
- 运行期多语言尾缀 `_cn`/`_en` 不作为无条件覆盖（`override_rules.rs:12`）。

`OverrideReason` 还负责给人看的说明（`describe_winner` / `short_note`，`override_rules.rs:45-85`）。

### 4.4 查询接口（属性栏与 diff 用）

| 接口 | 语义 | 位置 |
|---|---|---|
| `find(name)` | 先虚拟路径键，再完整引擎路径，最后只看文件名（`TVPGetPlacedPath`） | `game.rs:1081-1086` |
| `engine_path(a, i)` | 存储前缀 + 规范化成员名 | `game.rs:1088-1092` |
| `mount_rank(a, i)` | 该成员所在位置在自动搜索路径里的最高优先级（1 起；未挂载 0） | `game.rs:1100-1120` |
| `vfs_display_path(a, i)` | 浏览器里的展示路径（一律保留封包层级，被覆盖的显示在原封包位置） | `game.rs:1122-1137` |
| `override_chain(a, i)` | 原版 → 中间补丁 → 生效的封包列表与当前下标 | `game.rs:1262-1301` |
| `update_same_as_base(a, i)` | 生效 update 与原版是否逐字节一致（先比大小与 Adler-32，再读全文，结果缓存） | `game.rs:1183-1201` |
| `overridden_base` / `update` / `shadowed` | 原版来源、生效封包、是否被遮蔽 | `game.rs:1176-1181`、`game.rs:1314-1324` |

`Game` 的字段就是这些索引本身（`map`、`own`、`leaves`、`placed`、`replaced`、`replaced_by_winner`、`intra_shadowed`、`base_of`、`override_reasons`），全部预建以便 O(1) 查询（`game.rs:212-270`、`game.rs:686-699`）。自动搜索路径、`.dref` 索引、脚本规则、世界（`World`）各有本地缓存魔数（`VAUT0001`…`VEXC0001`）（`game.rs:117-121`）。

---

## 5. 资源视图（`children` / `load` / `Content`）

浏览后端实现 `vnab_core::engine::Game`（`browse/mod.rs:153-310`）。位置类型 `KrkrLoc` 决定能进到多深（`browse/tree.rs:46`）：

| 变体 | 含义 |
|---|---|
| `Dir { arc, dir }` | 封包内目录（`/` 分隔） |
| `Entry { arc, index, member, shown }` | 封包成员（`member` 是真实名，`shown` 是虚拟路径展示名） |
| `Package { … dir }` / `Inner { … inner }` | 成员是 `.l2d`（ZIP）时当目录展开 |
| `Dpak { … }` / `DpakRes { … key, res_index }` | `.dpak`（装着图片的 PSB）展开成每张图 |
| `Vfs { game, dir }` | 虚拟路径视图（全部封包合并、算上 update） |
| `EmbeddedDir { game, exe, storage }` / `EmbeddedFile { game, file }` | exe / 插件 dll 本体内嵌的文件 |

`children` 只是 `list` 的静默包装（`browse/mod.rs:166-172`）；`list` 的分派是：根目录且开着虚拟路径 → `tree::vfs_items`；普通目录 → 读磁盘；XP3 文件 → `tree::archive_items`；`Loc::Engine` → 按 `KrkrLoc` 走目录/成员/包内/虚拟路径/内嵌（`browse/mod.rs:93-121`）。打开的 PE 内嵌文件在磁盘上被改动（脱壳、另存 `.crack.exe`）时会重新解析并切到最新载荷（`browse/mod.rs:180-188`）。

`load` 读编码取「设置里的 `read_encoding`」否则「引擎自己的读取编码」，再交给 `content::load` 解码成 `Content`（`browse/mod.rs:178-189`）。`Content` 的主体是 `Body`（`crates/vnab-core/src/browse.rs:762-785`）：

| `Body` 变体 | 用途 |
|---|---|
| `Image(Vec<Frame>)` | 静图或帧序列（按 `delay_ms`） |
| `Layered(Layered)` | 分层图（合成图 + 图层面板） |
| `Live2d(Live2d)` | Live2D 包（主程序用 `vnab-model` 渲染） |
| `Animation { frames, anim }` | 带独立播放程序的动画 |
| `Audio(Arc<Audio>)` | 音频 |
| `Text { lines, table, tree, syntax }` | 文本（可带表格/结构树/语法着色） |
| `Video(MovieSource)` | 影片 |
| `Info(Vec<String>)` | 只有说明行 |

`Content` 还带 `bytes`（原件）、`info`、`notes`（`prop`/`prop_hint` 写的属性行）、`edit`（保存与回编方案）、`merged`（拼合差分）、`diff`（update 与原版的差异块）、`inspect`（结构化检视报告）（`crates/vnab-core/src/browse.rs:845-868`）。`rebuild` 按 `edit.kind` 分派：存档、普通文本、PE 内嵌文件、封包成员（`browse/mod.rs:207-281`）。

---

## 6. TLG / PIMG 解码路径与分层

### 6.1 TLG

`tlg.rs` 读 TLG5、TLG6 与 TLG0 容器，写 TLG5（`tlg.rs:1-12`）。

`tlgqoi.rs` 另行只读支持 `TLGmux\0idx\x1a` 分块立绘和不带 QHDR 的单张 `TLGqoi\0raw\x1a`。TLGmux 的 CMUX 索引记录各块坐标、尺寸和偏移；各块独立以 QOI 变体解码后贴入透明画布。Dracu-Riot 的 `fgimage` 实盘 202 个 TLGmux 均通过完整预览与尺寸校验；1,128 个标准 TLG5 也全部解码成功。QHDR 多图容器和 TLGref 引用目前未适配，需对应实盘样本验证。

| 结构 | 布局 | 位置 |
|---|---|---|
| TLG0 | `"TLG0.0\0sds\x1a"` + u32 内层长度 + 内层 TLG + `{4 字节块名, u32 长, 内容}…` | `tlg.rs:4-5`、`tlg.rs:72-81` |
| TLG0 `tags` 块 | `"名字长:名字=值长:值,"` 连写、UTF-8、长度是十进制字节数 | `tlg.rs:5`、`tlg.rs:124-160` |
| TLG5 | 记号 + `u8 通道数` + `u32 宽` + `u32 高` + `u32 块高` + `u32 块长 × 块数`；每块每通道 `u8 方法(0=slide,1=原样) + u32 长 + 内容`，通道序 B G R A | `tlg.rs:6-7`、`tlg.rs:353-401` |
| TLG6 | 记号 + `u8 通道数` + 三个 0 + 宽/高 + 最长位数 + 各 8×8 块色彩滤波；每 8 行每通道 `u32 位数 + Golomb 码` | `tlg.rs:8-9`、`tlg.rs:403-427`、`tlg.rs:529` |

- 通道数校验：TLG5 只 3/4，TLG6 允许 1/3/4（`tlg.rs:94-97`）。
- 定制 exe 会换记号并在宽高上附加掩码：`XXXYYY\0raw\x1a`（宽高 `^ 0xAB`）、`XXXZZZ\0raw\x1a`（`^ 0xAC`），其他未核实记号一律不认、不猜（`tlg.rs:26-31`、`tlg.rs:102-103`）。
- slide 解压用 4096 字节窗口；写回时一块 4 行，压缩不划算的段退回「原样」（`tlg.rs:33-42`、`tlg.rs:756-793`）。
- 尺寸有上限（单边 `1<<16`、总像素 `1<<28`）防坏文件（`tlg.rs:36-38`、`tlg.rs:104-106`）。
- `encode_like` 保留原来的容器与尾部块：TLG0 仍写 TLG0 并把标签块原样接回；原来 3 通道且新图全不透明时仍写 3 通道；掩码记号写回掩码（`tlg.rs:796-816`）。
- 其他格式（PNG/JPG/BMP/GIF/WebP/KTX/ICO/CUR/TIFF/TGA/DDS/QOI/PNM/HDR/EXR/Farbfeld/PSD）由 `images::Format` 统一认，种类只看内容不看扩展名（`images.rs:22-46`）。

### 6.2 PIMG 与图层表

PIMG 是 PSB 里的图层图：根字典有画布 `width`/`height`、图层列表 `layers`（从上到下）和各层图片资源 `<图层编号>.tlg`（`pimg.rs:1-12`、`pimg.rs:48-54`）。

| 概念 | 规则 | 位置 |
|---|---|---|
| 引擎读的根键 | `width`、`height`、`layers`、`<编号>.tlg` | `pimg.rs:49-54` |
| 图层字段（16 个） | `layer_type`、`name`、`left`、`top`、`width`、`height`、`type`、`opacity`、`visible`、`layer_id`、`group_layer_id`、`base`、`images`、`diff_id`、`same_image`、`layerFilename` | `pimg.rs:26-43` |
| 图层种类 | `layer_type` 0 是画的层、2 是组，其他不画 | `pimg.rs:69-71` |
| 图从哪来 | `psb://<文件>/<same_image 或 layer_id>.tlg`；编号 < 0 没有图 | `pimg.rs:5`、`pimg.rs:76-81` |
| 组归属 | 按 `group_layer_id` 找，只在组里找 | `pimg.rs:5`、`pimg.rs:74-75` |
| 画法 | 从下往上，最下面一张原样拷贝（`copyRect`），其余按混合模式与不透明度叠（`operateRect`） | `pimg.rs:6-7` |
| 不认识的字段 | 原样收进 `Layer::extra` / `Pimg::extra`，不猜含义 | `pimg.rs:9-12`、`pimg.rs:82-85` |

图层表（`.pbd` 数据包、PSD 导出的 `.txt`）用同一套图层结构，只是图是单独文件 `<表名>_<图层编号>`（`sheet.rs:1-2`）；`.txt` 的 14 列次序是引擎写死的 `PSDInfo.infonames`，超出 14 列的非空列不丢弃、进 `extra`（`sheet.rs:17-22`、`sheet.rs:42-61`）。

拼图统一成 `Plan { width, height, parts }`，每个 `Part` 带位置、大小、不透明度、混合方式（`TVPLayerType` 或 `COPY = -1`）和「图在哪」（`Place::Member` / `Place::Resource`）（`compose.rs:29-79`）。按名字找图时没写扩展名的会补上引擎认的 9 种位图扩展名，多个不同扩展名并存时按挂载优先级裁决，仍无法区分才报错（`compose.rs:25-26`、`compose.rs:129-133`）。

分层视图（`layered.rs`）：各层显隐照游戏的 `isShowLayer`（自己与各级层组都可见才画），合成照 `pimg`；界面布局里「一次只显示一层」的组（KAGEX `@prof` 绑定的组）默认只留最下面一层显示（`layered.rs:1-4`、`layered.rs:25-53`）。没有像素的层按字段如实说明（占位层、非 0/2 的 `layer_type`），合成时不画（`layered.rs:55-71`）。

---

## 7. 提取回封与逐字节一致

回封入口 `repack_with_ops`（替换 / 新增 / 删除），先写独立临时文件再改名（`xp3.rs:815-851`）。`write_with_ops` 是核心（`xp3.rs:895-1020`）：

| 步骤 | 做法 | 位置 |
|---|---|---|
| 过滤必须已知 | `scheme.is_none()` 直接拒绝回封 | `xp3.rs:907-908`、`xp3.rs:833` |
| Hxv4 限制 | 只允许原地替换已有成员，新增/删除报错 | `xp3.rs:834-843`、`xp3.rs:897-906` |
| 改动的成员 | 用新内容重算 Adler-32，按原成员的过滤器加密（`filter` 用 `probe.adler = 新值`），原来压缩过的再 deflate（压不小就存原样），`flags = 原段 flags & !7 \| 压缩位` | `xp3.rs:916-931` |
| exe 前缀 | `base > 0` 时先把前缀字节原样写出 | `xp3.rs:935-938` |
| 头到第一段数据之前 | 原样搬（含版本 2.30 的假索引块） | `xp3.rs:939-941`、`xp3.rs:1023-1027` |
| 未改动成员 | 逐字节搬原段数据；多个成员共用同一段时只写一次（`moved` 表按 `(offset, stored)` 去重） | `xp3.rs:943-972` |
| 索引重建 | 按原 `chunks` 顺序写回，`Hxv4` 块的数据原样搬并把 `offset` 改指新位置；新增成员追加在末尾；索引整体 `deflate` | `xp3.rs:983-1011` |
| 索引位置回填 | 写进 `index_slot()`（版本 2.30 的链式槽）对应位置 | `xp3.rs:1013-1017`、`xp3.rs:1029-1043` |

**一致性的边界**（源码可证的两句话）：

1. **成员数据逐字节一致**：未改动的成员不重新编码，直接搬原段（`xp3.rs:959-971`）；`pak pack` 也只在「解包目录里的字节 ≠ 原成员字节」时才把成员记进改动集（`cmd/mod.rs:1236-1241`）。改写过的成员重新压缩，因此其字节会变（`xp3.rs:925-928`）。
2. **索引块不保证与原索引字节相同**：索引一律重新拼装并 `deflate_default`（`xp3.rs:1007-1011`），所以整个封包文件只在「成员数据 + 前导头」层面一致；索引的压缩输出取决于 zlib 实现，源码没有承诺与原索引逐字节相同。

其余保证：

| 机制 | 说明 | 位置 |
|---|---|---|
| 读时校验 | 每次读成员都核 Adler-32，不匹配报「过滤器对这个成员不对，或数据已损坏」 | `xp3.rs:611-625` |
| 原子落盘 | 多封包回封先全部写临时文件，0 失败才统一改名；失败即清理 | `cmd/mod.rs:864-962` |
| 增量累积 | 已有合法 `archive\out\<封包>` 时在其上增量叠加，并记录基础戳记；源封包变了自动退回原始封包重建 | `cmd/mod.rs:852-957`、`xp3.rs:895-926` |
| 从零建包 | `create_new` 只支持非 Hxv4；按索引里 `File` 块顺序写数据、最后写 zlib 索引 | `xp3.rs:853-893` |
| 只读游戏目录 | 输出都在工作目录（默认 `<游戏>\workplace`） | `game.rs:1`（模块注释）、`cmd/mod.rs:58-65` |

---

## 8. 命令与菜单结构

`cmd::TOOL` 声明 id、clap 解析器与中英说明（`cmd/mod.rs:58-70`）；一级命令是 `Cmd` 的 8 个分支（`cmd/mod.rs:90-115`），`menu()` 把它们交给宿主做菜单（`cmd/mod.rs:279`）。全局标志：`--filter`、`--psb-key`、`--datapack-iv`（`cmd/mod.rs:77-85`），另有 `Common` 的游戏目录/工作目录/线程数。

| 命令 | 子命令 | 作用 | 代码位置 |
|---|---|---|---|
| — | （全局） | `--filter` 指定过滤器、`--psb-key` PSB 密钥、`--datapack-iv` DataPack IV | `cmd/mod.rs:72-88` |
| `info` | — | 游戏概览：过滤器与密钥、各封包 | `cmd/mod.rs:92-93`、`cmd/mod.rs:463` |
| `pak` | `list` | 列成员 | `cmd/mod.rs:119-123` |
| `pak` | `extract` | 解包到 `archive\unpack\<封包>\`（可 `--skip-audio`、`--only`） | `cmd/mod.rs:124-134` |
| `pak` | `pack` | 回封差异成员到 `archive\out\`（`--sync` 同步新增/删除，仅非 Hxv4） | `cmd/mod.rs:135-142`、`cmd/mod.rs:1192-1258` |
| `pak` | `build` | 从目录从零打包一个新的非 Hxv4 XP3 | `cmd/mod.rs:143-151`、`cmd/mod.rs:1260-1276` |
| `scr` | `export` | 脚本 / PSB / 文本导出成可编辑文本到 `scr\txt\<封包>\<成员>.txt` | `cmd/mod.rs:156-166` |
| `scr` | `source` | TJS2 字节码反编译成源码到 `scr\src\<封包>\<成员>` | `cmd/mod.rs:167-174`、`cmd/mod.rs:1288-1302` |
| `scr` | `compile` | `scr\src` 里的源码编译成字节码并回封 | `cmd/mod.rs:175-182`、`cmd/mod.rs:1304-1311` |
| `scr` | `import` | `scr\wk` 工作稿编回并回封 | `cmd/mod.rs:183-193`、`cmd/mod.rs:1459` |
| `msg` | `export` / `import` | 翻译文本（◇◆ 双行）导出到 `msg\txt\`、`msg\wk` 回注 | `cmd/msg.rs:20-33` |
| `pic` | `export` | 图片导出 PNG 到 `pic\png\<封包>\` | `cmd/pic.rs:28-36` |
| `pic` | `convert` | `pic\fix_finish` 里修好的 PNG 按原格式转回到 `pic\new\` | `cmd/pic.rs:37-42` |
| `pic` | `import` | 用 `pic\new` 的图替换原成员并回封 | `cmd/pic.rs:43-47` |
| `pic` | `layers` / `compose` | 分层图列图层（序号/层组/名字/位置/大小/不透明度/混合/显隐）、按显隐导整图或单层 | `cmd/pic.rs:48-78` |
| `pic` | `gallery` / `viewer` | 按资源目录列立绘/CG/背景、立绘查看器 | `cmd/pic.rs:79-86` |
| `save` | `export` / `import` | 存档导出成文本与缩略图、`save\wk` 压回 | `cmd/save.rs:17-24` |
| `l2d` | `export` / `import` / `info` / `flow` | Live2D 包导出拆包、TOML 编回、概览、信息流（命令定义在 `vnab_kit`） | `cmd/mod.rs:109-111`、`crates/vnab-kit/src/l2d.rs:13` |
| `names` | `recover` / `export` / `import` | Hxv4 文件名恢复、导出名单、导入名单 | `cmd/names.rs:15-21` |

`run` 先处理 `pak build`（不需要打开游戏），其余都先 `Game::open_options`（带过滤器/密钥/IV），把打开过程的问题汇总成一条警告，再 `dispatch`（`cmd/mod.rs:220-254`）。

---

## 9. 引擎设置项

| 设置键 / 参数 | 作用 | 位置 |
|---|---|---|
| `read_encoding` | 没有记号的文本按什么编码读；空或 `auto` 用引擎自己的读取编码 | `browse/mod.rs:27`、`browse/mod.rs:32-38` |
| `write_encoding` | 写回编码（只用于本来不是 Unicode 的文本，默认与原来相同） | `browse/mod.rs:29`、`cmd/mod.rs:191-192` |
| 全局「虚拟路径」开关 | 根目录列出的是「全部封包合并、算上 update」还是真实磁盘 | `browse/mod.rs:98`（`virtual_paths(settings)`，定义在核心 crate） |
| `psb_key` | 加密 PSB 的 32 位密钥；裸数字按十进制，`0x` 前缀按十六进制；NEKOPARA Vol. 1 经 XP3 验证后自动使用 `742877301`，显式设置优先 | `game.rs`、`cmd/mod.rs` |
| `datapack_iv` | DataPack（`.dat`/存档）的 AES-CBC IV，明文或 `hex:` | `game.rs:262-263`、`cmd/mod.rs:203-217` |
| `filter` | 强制指定过滤器（游戏里找不到或多种都匹配时） | `game.rs:275`、`cmd/mod.rs:222-229` |

引擎自己的读取编码与代际由 `text::engine_profile` 从 exe 里读（`text.rs:141`），代际名在顶栏显示为 `KiriKiri Z` / `KiriKiri 2` / `KiriKiri`（`game.rs:302-311`）。

---

## 10. 移植导出（`port.rs`）

导出格式是 `vnab-port` v2（`port.rs:1`）。原则是「一切照引擎、KAG / KAGEX 框架和游戏自己的脚本」：没有依据的种类、说话人显示名、缩略图、解锁一律不写，找不到的引用写进 `[[unresolved]]`，看不懂的命令原样写成 `native`（`port.rs:1-4`）。

| 项 | 规则 | 位置 |
|---|---|---|
| 资源集合 | 合并、算上 update 之后的虚拟路径 | `port.rs:5-6` |
| 种类 | 先 `other`（影片 `video`），剧本用到的再定：语音、音乐、立绘部件、CG；多种用法的是 `other` | `port.rs:5-6`、`port.rs:66-72` |
| 引用解析 | 写了扩展名按名字找（自动搜索路径），没写的找同名不同扩展名；多个都在的不猜，算找不到 | `port.rs:7` |
| KAG 剧本 | 标准标签写核心事件；`cond`/`[if]` 只在条件能解析成「变量 比较 常量」时写 `if`，其余 `native` | `port.rs:8-10` |
| 未解析清单 | 条件与 `eval` 用 TJS 语法分析，读不懂的列在 `ext/krkr/unparsed.toml` | `port.rs:9-10` |
| SCN 剧本 | 正文、选项、`preevals`/`postevals`、`nexts`（`type` 0=next、1/3=exit、2=endrecollection） | `port.rs:11-13` |
| `envupdate` | 声音对象按 KAGEX `EnvMusicObject`/`EnvSoundObject`；图层的显示需照引擎 `getImageData`，**没有做**，只留 `native` | `port.rs:13-15` |
| 屏幕与标题 | `Config.tjs` 顶层的 `scWidth`/`scHeight`/`System.title` | `port.rs:16` |
| 原文语言 / 起始场景 | exe 版本资源语言（可 `--lang`）；启动脚本的 `kag.process`（可 `--entry`） | `port.rs:17` |
| 鉴赏 | KAGEX `sysscn` 的 `cgmode/scenemode/soundmode.tjs` 读 `cglist.csv` 等 | `port.rs:19-20` |

IR 层保留全部剧本与 TJS2 的无损内容，原来的 SCN 与文本放在 `ext/krkr`（`port.rs:22`）。批量解码以 `BATCH = 64` 个成员、`BATCH_BYTES = 128 MiB` 为一批，先并行解再按次序写（`port.rs:47-50`）。

---

## 11. 已知限制与未支持项

源码里写明不做或做不到的：

| 限制 | 依据 | 位置 |
|---|---|---|
| Hxv4 封包不能新增/删除成员，只能替换已有内容；也不能从零建 Hxv4 包 | 明确报错 | `xp3.rs:834-843`、`xp3.rs:853-856` |
| 索引里多个 `Hxv4` 块时不用（不知道用哪个） | 记问题 | `xp3.rs:367-370` |
| 一个成员的多份数据若密钥不同，不猜 | 记冲突 | `xp3.rs:381-397` |
| 过滤器认不出或多种都匹配时封包不可读，要求 `--filter` | 记问题 | `xp3.rs:433-466` |
| 未知段压缩方式（`flags & 7 > 1`）、未知索引压缩方式 | 报错 | `xp3.rs:192-194`、`xp3.rs:314-318` |
| PSB 的 `mzs`（Zstandard）外壳不支持 | 报错 | `psb.rs:394` |
| 原图带 `tRNS` 透明色键或非 8 位深的 PNG 不写回；GIF 不写回；16 位 BMP 不写回 | 明确报错/跳过 | `images.rs:468-472`、`images.rs:572-592`、`images.rs:712` |
| TLG 只写 TLG5（TLG6 读进来也写 TLG5，引擎按文件头认） | 模块注释 | `tlg.rs:796-797` |
| 未核实的 TLG 定制记号不识别，不用掩码猜 | 模块注释 | `tlg.rs:26-28` |
| 立绘定义里引擎认而这里没做的命令（`facegroup`、`fgname`、`fgalias` 等）明确不管 | 模块注释 | `sinfo.rs:16` |
| PIMG 里不认识的字段不解释，只原样显示 | 模块注释 | `pimg.rs:9-12` |
| 移植导出不做「图层显示」的引擎级求值，只留 `native` | 模块注释 | `port.rs:13-15` |
| PE 资源回写只在 Windows 上支持 | 报错 | `embedded.rs:1328` |
| 自动搜索路径读不出来时，各封包只作为独立存储列出、不按文件名替换 | 记问题 | `game.rs:540-546` |
| KAG 宏分析有步数上限（`MAX_STEPS = 8000`）、调用深度上限（40），超出即按「没走完」处理 | 常量 | `kag.rs:19-22` |
| `tjs2` 只支持版本 100（`TJS2100`） | 报错 | `tjs2.rs:47`、`tjs2.rs:1569-1572` |

另有两处「按设计不猜」的行为值得记住：跨扩展名图像覆盖只在跨封包且高优先级取代低优先级时生效（`override_rules.rs:15-17`）；自动搜索路径里条件不求值、两边都走（`autopath.rs:24`）。
