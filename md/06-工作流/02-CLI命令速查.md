# CLI 命令速查

`vnab` 的全部命令行入口：顶层子命令、七个引擎插件的命令树、通用约定，以及可直接复制执行的端到端场景。所有引擎命令树都是 clap 定义加 `vnab_kit::cli::Tool` 骨架（帮助文本、`-h`、`-g/-w/-j` 由骨架生成），因此下表中每一个选项名都能在源码里逐条对应。

> 代码位置：`crates/vnab-cli/src/lib.rs:218`（`dispatch`）、`crates/vnab-kit/src/cli.rs:479`（`Tool::command`）、`crates/vnab/src/main.rs:95`（`gui` 分流）

## 1. 调用形态

| 形态 | 行为 | 代码位置 |
| --- | --- | --- |
| `vnab` | 无参数进入交互菜单（选游戏目录 → 选菜单项） | `crates/vnab-cli/src/lib.rs:219` |
| `vnab -h` / `--help` / `help` | 打印顶层帮助：用法、各子命令一行说明、已加载引擎列表 | `crates/vnab-cli/src/lib.rs:151` |
| `vnab <引擎> [-g 目录] <命令> [子命令] [选项]` | 直接运行指定引擎的命令（首参必须命中引擎 id） | `crates/vnab-cli/src/lib.rs:253` |
| `vnab -g 目录 <命令> …` | 先按目录识别引擎，再运行该命令 | `crates/vnab-cli/src/lib.rs:255` |
| `vnab <引擎> -h` | 整棵命令树的帮助（`Tool::help()`，含通用选项与编码说明） | `crates/vnab-kit/src/cli.rs:565` |
| `vnab <引擎> <命令> -h` | 单个叶子命令的帮助（只列它自己的参数） | `crates/vnab-kit/src/cli.rs:597` |
| `vnab gui [目录…]` | 加载 `lib/vnab_gui.dll` 打开资源浏览器 | `crates/vnab/src/main.rs:95` |
| `vnab gui --viewer <游戏目录>` | 直接开立绘查看器 | `crates/vnab-gui/src/lib.rs:65` |

```mermaid
flowchart TD
    A["vnab ..."] --> B{"首参"}
    B -->|"-h / help"| C["顶层帮助"]
    B -->|"support / plugins / port / pe / unpack / search / identify"| D["内置子命令"]
    B -->|"引擎 id"| E["run_engine(引擎, 其后全部参数)"]
    B -->|"其他，且带 -g"| F["identify(-g 目录)"] --> E
    B -->|"其他，且无 -g"| G["未知命令，退出码 1"]
    B -->|"空"| H["交互菜单"]
```

**退出码与取消**（`crates/vnab-cli/src/lib.rs:200`）：

| 码 | 含义 | 来源 |
| --- | --- | --- |
| `0` | 命令正常跑完（含只打印帮助、识别到结果） | `crates/vnab-cli/src/lib.rs:201` |
| `130` | 任务被 Ctrl+C 取消 | `crates/vnab-cli/src/lib.rs:202` |
| `1` | 参数错误、文件不存在、引擎识别失败等任何 `Err` | `crates/vnab-cli/src/lib.rs:205` |

Ctrl+C 是**两段式**：第一次按下把当前任务标记取消并打印“正在停止……”，任务按既有逻辑收尾后以 130 退出；没有可取消任务时（菜单里、命令之间）第二次按下直接 `exit(130)`（`crates/vnab-cli/src/lib.rs:39`）。取消后写回类命令不会落半份产物，已写入的临时文件按各自的暂存逻辑清理。

## 2. 顶层子命令

| 命令 | 用法 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `identify` | `vnab identify <目录>` | 显示目录所属引擎与识别依据；合集目录列出各子游戏的引擎 | 无（多余参数报错） | `crates/vnab-cli/src/lib.rs:243` |
| `plugins` | `vnab plugins` | 列出已加载插件（引擎 id、名字、版本、dll 路径）与加载失败项 | 无 | `crates/vnab-cli/src/lib.rs:176` |
| `support` | `vnab support` | 按已装插件生成 Markdown 格式支持表并写到 stdout | 无 | `crates/vnab-cli/src/support.rs:7` |
| `search` | `vnab search -g <目录> [关键词] [选项]` | 全局搜索：内容正则 + 对象名/路径正则双过滤 | `-E/--regex`、`-t/--target`、`--names`、`--content`、`--hex`、`-s/--case`、`--limit`、`--no-virtual` | `crates/vnab-cli/src/search.rs:113` |
| `pe` | `vnab pe <PE 文件>` | 静态检测 PE 头、节表（权限与熵）、导入导出、版本信息、附加区、加壳判断 | 无（恰好一个位置参数） | `crates/vnab-cli/src/pe.rs:32` |
| `unpack` | `vnab unpack <exe> [-o 输出] [--info]` | 静态识别并解开 exe 壳（MPRESS / SdWrap / Enigma Virtual Box / Enigma Protector / SteamStub） | `-o/--out`、`--info` | `crates/vnab-cli/src/unpack.rs:64` |
| `port` | `vnab port -g <游戏目录> [-o 输出]` | 导出移植数据包（格式 `vnab-port` v2） | `-o/--out`、`--no-ir`、`--no-resources`、`--entry`、`--lang` | `crates/vnab-cli/src/lib.rs:267` |
| `gui` | `vnab gui [目录…] [--viewer <游戏目录>] [-w <工作目录>]` | 图形界面：资源浏览器 / 立绘查看器 | `--viewer`/`-v`、`-w/--work` | `crates/vnab-gui/src/lib.rs:60` |

### `identify`

```powershell
vnab identify "D:\Game\MyVN"
```

识别成功时打印引擎 id（`engine::Folder::Game`）；合集目录打印 `Identified::games`（`crates/vnab-cli/src/lib.rs:246`）。

### `plugins` / `support`

```powershell
vnab plugins
vnab support > D:\tmp\support.md
```

`plugins` 的表格列是 引擎 / 名字 / 版本 / 文件，未加载的 dll 单独以错误行列出（`crates/vnab-cli/src/lib.rs:184`）；`support` 只输出 Markdown 正文，不含额外说明（`crates/vnab-cli/src/support.rs:8`）。

### `search`（双正则）

```powershell
vnab search -g "D:\Game\MyVN" "こんにちは" -E -t "\.ks$" --content
vnab search -g "D:\Game\MyVN" -t "\.tlg$" --no-target-regex
vnab search -g "D:\Game\MyVN" "0x1B" --hex --names
```

| 选项 | 含义 | 代码位置 |
| --- | --- | --- |
| 第一个位置参数 | 搜索词（`-E` 时按正则，否则按字面） | `crates/vnab-cli/src/search.rs:91` |
| `-E` / `--regex` | 关键词按正则解释 | `crates/vnab-cli/src/search.rs:61` |
| `-t` / `--target` | 只搜名字/路径匹配该模式的对象（默认也是正则） | `crates/vnab-cli/src/search.rs:62` |
| `--no-target-regex` | `--target` 按字面匹配 | `crates/vnab-cli/src/search.rs:69` |
| `--names` / `--content` / `--hex` | 搜文件名 / 搜文本内容 / 按十六进制搜；三者都不写时前两者同时开 | `crates/vnab-cli/src/search.rs:70`、`:74`、`:78` |
| `-s` / `--case` | 区分大小写 | `crates/vnab-cli/src/search.rs:82` |
| `--no-virtual` | 不平铺虚拟路径，直接扫物理目录 | `crates/vnab-cli/src/search.rs:83` |
| `--limit <条数>` | 每个文件最多报多少处 | `crates/vnab-cli/src/search.rs:84` |

关键词与 `--target` 至少要给一个，否则报错（`crates/vnab-cli/src/search.rs:105`）；`-g` 必给（`crates/vnab-cli/src/search.rs:99`）。正则语法在打开游戏/封包**之前**校验（`crates/vnab-cli/src/search.rs:119`）。

### `pe` / `unpack`

```powershell
vnab pe "D:\Game\MyVN\game.exe"
vnab unpack "D:\Game\MyVN\game.exe" --info
vnab unpack "D:\Game\MyVN\game.exe" -o "D:\tmp\game.crack.exe"
```

`unpack` 默认写到同目录 `<原名>.crack.exe`，目标已存在则直接报错拒绝覆盖，且绝不修改原文件（`crates/vnab-core/src/unpack/mod.rs:256`）；`--info` 只做检测、不写文件（`crates/vnab-cli/src/unpack.rs:70`）。

### `port`

```powershell
vnab port -g "D:\Game\MyVN"
vnab port -g "D:\Game\MyVN" -o "D:\out\port" --entry "start" --lang "ja" --no-resources
```

参数解析是最严格的一档：只认上表五个选项，任一未知参数、重复指定、缺值都报错并回显用法（`crates/vnab-cli/src/lib.rs:106`）；输出默认 `<工作目录>\port`（`crates/vnab-cli/src/lib.rs:279`）。

## 3. 七个引擎的命令树

七个引擎共用同一组通用选项（`-g/-w/-j/-h/-V`，见第 4 节），且都提供 `info` 的 `--all` / `--toml`（由 `vnab_kit::cli::check` 在测试里强制，`crates/vnab-kit/src/cli.rs:786`）。以下每张表只列各引擎自己的命令与选项。

### 3.1 bgi（BGI / Ethornell）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 主程序架构、分辨率、标题、封包格式与成员统计 | `--all` `--toml` | `engines/bgi/src/cmd/mod.rs:59` |
| `pak` | `list` | 列成员 | `[封包]...` | `engines/bgi/src/cmd/mod.rs:86` |
| `pak` | `extract` | 原样解包到 `archive\unpack\<封包>\` | `[封包]...` `--unwrap` `--only <成员>` | `engines/bgi/src/cmd/mod.rs:91` |
| `pak` | `pack` | 差异回封到 `archive\out\` | `[封包]...` `--sync` | `engines/bgi/src/cmd/mod.rs:102` |
| `pak` | `build` | 从目录新建 .arc | `<目录> <输出>` `--version <版本>`（默认 2） | `engines/bgi/src/cmd/mod.rs:110` |
| `scr` | `export` | 脚本反汇编到 `scr\txt\` | `[封包]...` `--encoding <编码>` `--only <成员>` | `engines/bgi/src/cmd/mod.rs:126` |
| `scr` | `import` | 回编 `scr\wk\` 并回封 | `[封包]...` `--encoding <编码>` | `engines/bgi/src/cmd/mod.rs:137` |
| `scr` | `vm` | 双虚拟机与扩展操作码注册表 | `--all` | `engines/bgi/src/cmd/mod.rs:145` |
| `msg` | `export` | 提取 ◇◆ 双行译文到 `msg\txt\` | `[封包]...` `--encoding <编码>` `--only <成员>` | `engines/bgi/src/cmd/mod.rs:155` |
| `msg` | `import` | 零漂移回注 `msg\wk\` 并回封 | `[封包]...` `--read <编码>` `--encoding <编码>` | `engines/bgi/src/cmd/mod.rs:166` |
| `pic` | `export` | CBG 等导出 PNG 到 `pic\png\` | `[封包]...` `--only <成员>` | `engines/bgi/src/cmd/mod.rs:181` |
| `pic` | `convert` | `pic\fix_finish` 转回原格式到 `pic\new` | `[封包]...` `--only <封包/成员>` | `engines/bgi/src/cmd/mod.rs:189` |
| `pic` | `import` | `pic\new` 回封到 `archive\out\` | `[封包]...` | `engines/bgi/src/cmd/mod.rs:197` |
| `pic` | `gallery` | 图库清单；`--render` 导出到 `gallery\` | `--render` | `engines/bgi/src/cmd/mod.rs:202` |
| `pic` | `viewer` | 立绘查看器（图形界面） | `--orig` | `engines/bgi/src/cmd/mod.rs:208` |
| `audio` | `export` | 音频导出到 `audio\raw\` | `[封包]...` `--only <成员>` | `engines/bgi/src/cmd/mod.rs:218` |
| `audio` | `import` | `audio\new` 回封 | `[封包]...` | `engines/bgi/src/cmd/mod.rs:226` |
| `save` | `export` | BGI.gdb → `save\txt\<存档>.toml` | `--encoding <编码>` `--only <存档>` | `engines/bgi/src/cmd/mod.rs:235` |
| `save` | `import` | `save\wk` 压回 `save\out\` | `--encoding <编码>` `--only <存档>` | `engines/bgi/src/cmd/mod.rs:244` |
| `data` | `export` | 数据表 → `data\txt\` | `[封包]...` `--encoding <编码>` `--only <成员>` | `engines/bgi/src/cmd/mod.rs:257` |
| `data` | `import` | `data\wk` 回编并回封 | `[封包]...` `--encoding <编码>` | `engines/bgi/src/cmd/mod.rs:268` |

表源：`engines/bgi/src/cmd/mod.rs:56`（`Cmd`）与 `:83`、`:123`、`:152`、`:178`、`:215`、`:232`、`:254` 六个子命令枚举。

### 3.2 bishop（BISHOP）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 主程序特征、标题、分辨率、脚本 MD5、VFS 槽与封包统计 | `--all` `--toml` | `engines/bishop/src/cmd/mod.rs:55` |
| `pak` | `list` | 列成员 | `[封包]...` | `engines/bishop/src/cmd/mod.rs:82` |
| `pak` | `extract` | 保留目录树解包 | `[封包]...` `--only <成员>` | `engines/bishop/src/cmd/mod.rs:87` |
| `pak` | `pack` | 差异回封 | `[封包]...` `--sync` | `engines/bishop/src/cmd/mod.rs:95` |
| `pak` | `build` | 新建 .bsa / .mod | `<目录> <路径>` `--version <版本>`（默认 3） | `engines/bishop/src/cmd/mod.rs:103` |
| `scr` | `export` | bsxx.dat 反汇编到 `scr\txt\bsxx.txt` | — | `engines/bishop/src/cmd/mod.rs:119` |
| `scr` | `import` | 校验/重建并写出 `archive\out\bsxx.dat` | — | `engines/bishop/src/cmd/mod.rs:121` |
| `msg` | `export` | ◇◆ 译文到 `msg\txt\bsxx\` | — | `engines/bishop/src/cmd/mod.rs:127` |
| `msg` | `import` | 回注，保持字节码 MD5 不变 | — | `engines/bishop/src/cmd/mod.rs:129` |
| `pic` | `export` | BSS 图像导出 PNG | `[封包]...` `--only <成员>` | `engines/bishop/src/cmd/mod.rs:135` |
| `pic` | `convert` | 按原 BSG 格式转回 `pic\new` | `[封包]...` `--only <成员>` | `engines/bishop/src/cmd/mod.rs:143` |
| `pic` | `import` | `pic\new` 回封 | `[封包]...` | `engines/bishop/src/cmd/mod.rs:151` |
| `pic` | `gallery` | CG 鉴赏 / 立绘分组；导出用 `--export` | `--export` | `engines/bishop/src/cmd/mod.rs:156` |
| `pic` | `viewer` | 立绘查看器 | `--orig` | `engines/bishop/src/cmd/mod.rs:162` |
| `audio` | `export` | OGG 导出到 `audio\raw\` | `[封包]...` `--only <成员>` | `engines/bishop/src/cmd/mod.rs:172` |
| `save` | `export` | 存档元数据 → `save\txt\` | `--only <成员>` `--thumb` | `engines/bishop/src/cmd/mod.rs:184` |
| `save` | `import` | 回写存档与缩略图到 `save\out\` | `--only <成员>` | `engines/bishop/src/cmd/mod.rs:193` |
| `data` | `export` | ini/cfg/cg.dat/scene.dat → `data\txt\` | — | `engines/bishop/src/cmd/mod.rs:203` |

注意 `pic gallery` 的导出开关是 `--export`，与其他引擎的 `--render` 不同（`engines/bishop/src/cmd/mod.rs:158`）。

### 3.3 cs（CatSystem2）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 文件名密钥、各封包成员数与种类 | `--all` `--toml` | `engines/cs/src/cmd/mod.rs:51` |
| `pak` | `list` | 列成员（含偏移、压缩、update、引用列） | `[封包]...` | `engines/cs/src/cmd/int.rs:19` |
| `pak` | `extract` | 解密原样解包 | `[封包]...` | `engines/cs/src/cmd/int.rs:24` |
| `pak` | `pack` | 只替换改动成员，回封到 `archive\out` | `[封包]...` | `engines/cs/src/cmd/int.rs:29` |
| `pak` | `build` | 新建 .int | `<目录> <输出>` `--plain` | `engines/cs/src/cmd/int.rs:34` |
| `pak` | `key` | 显示/反推文件名密钥 | `--find` | `engines/cs/src/cmd/int.rs:44` |
| `pic` | `export` | HG-3/HG-2 → `pic\png` | `[输入]...` | `engines/cs/src/cmd/pic.rs:23` |
| `pic` | `convert` | `pic\fix_finish` → `pic\new` | `[封包/成员]...` | `engines/cs/src/cmd/pic.rs:28` |
| `pic` | `import` | `pic\new` 回封 | `[封包/成员]...` | `engines/cs/src/cmd/pic.rs:34` |
| `pic` | `gallery` | 图库；`--render` 导出 | `--render` | `engines/cs/src/cmd/pic.rs:40` |
| `pic` | `viewer` | 立绘查看器 | `--orig` | `engines/cs/src/cmd/pic.rs:46` |
| `scr` | `export` | CST/KCS/ANM/FES 反汇编到 `scr\txt` | `[输入]...` `--encoding <编码>` | `engines/cs/src/cmd/scr.rs:23` |
| `scr` | `import` | `scr\wk` 回编并回封 | `[输入]...` `--encoding <编码>` | `engines/cs/src/cmd/scr.rs:31` |
| `scr` | `natives` | 导出 exe 宿主函数表 → `analysis\natives.toml` | `--exe <exe>` | `engines/cs/src/cmd/scr.rs:39` |
| `msg` | `export` | ◇◆ 文本到 `msg\txt` | `[输入]...` `--encoding <编码>` | `engines/cs/src/cmd/msg.rs:21` |
| `msg` | `import` | `msg\wk` 回注并回封 | `[输入]...` `--encoding` `--read-encoding <编码>` | `engines/cs/src/cmd/msg.rs:29` |
| `data` | `export` | QDB/SET/cglist/KX2/CSV → `data\txt` | `[输入]...` `--encoding <编码>` | `engines/cs/src/cmd/scr.rs:49` |
| `data` | `import` | `data\wk` 回编并回封 | `[输入]...` `--encoding <编码>` | `engines/cs/src/cmd/scr.rs:57` |
| `save` | `export` | 存档 → `save\txt` | `[文件]...` `--text <编号>` `--vars <编号=区名>` `--nested <编号>` `--encoding` | `engines/cs/src/cmd/scr.rs:69` |
| `save` | `import` | `save\wk` 写回 `save\out` | `[文件]...` `--encoding <编码>` | `engines/cs/src/cmd/scr.rs:86` |

另有全局选项 `--name-key <密钥>`（十六进制，exe 里没有 V_CODE2 或几个 exe 不一致时指定，`engines/cs/src/cmd/mod.rs:42`）。

### 3.4 eagls（EAGLS）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 密钥与来源、各封包布局、容量、种子、成员种类 | `--all` `--toml` | `engines/eagls/src/cmd/mod.rs:91` |
| `pak` | `list` | 列成员 | `[封包]...` | `engines/eagls/src/cmd/mod.rs:112` |
| `pak` | `extract` | 原样解包 | `[封包]...` `--only <成员>` | `engines/eagls/src/cmd/mod.rs:117` |
| `pak` | `pack` | 差异回封（可同步增删） | `[封包]...` `--sync` | `engines/eagls/src/cmd/mod.rs:125` |
| `scr` | `export` | 脚本 → 可编辑文本 | `[封包]...` `--encoding` `--raw` `--only <成员>` | `engines/eagls/src/cmd/mod.rs:137` |
| `scr` | `import` | `scr\wk` 写回并回封 | `[封包]...` `--encoding` | `engines/eagls/src/cmd/mod.rs:151` |
| `msg` | `export` | ◇◆ 译文到 `msg\txt` | `[封包]...` `--encoding` `--only <成员>` | `engines/eagls/src/cmd/msg.rs:28` |
| `msg` | `import` | `msg\wk` 回注并回封 | `[封包]...` `--read` `--encoding` | `engines/eagls/src/cmd/msg.rs:39` |
| `save` | `export` | 存档 → 状态块 + 变量 + 缩略图 | `--thumb <位置:宽x高>` `--encoding` `--only <存档>` | `engines/eagls/src/cmd/sav.rs:27` |
| `save` | `import` | `save\wk` 压回 `save\out` | `--thumb <位置:宽x高>` `--encoding` `--only <存档>` | `engines/eagls/src/cmd/sav.rs:40` |
| `pic` | `export` | GR 图片 → PNG | `[封包]...` `--only <成员>` | `engines/eagls/src/cmd/mod.rs:163` |
| `pic` | `convert` | 按原格式转回 `pic\new` | `[封包]...` `--only <成员>` | `engines/eagls/src/cmd/mod.rs:171` |
| `pic` | `import` | `pic\new` 回封 | `[封包]...` | `engines/eagls/src/cmd/mod.rs:179` |
| `pic` | `gallery` | 按脚本算出的分类清单；`--render` 导出 | `--render` `--encoding` | `engines/eagls/src/cmd/mod.rs:184` |
| `pic` | `viewer` | 立绘查看器（立绘、CG 两页） | `--orig` | `engines/eagls/src/cmd/mod.rs:193` |

全局密钥选项必须成对给：`--index-key <密钥> --data-key <密钥>`，只给一个直接报错（`engines/eagls/src/cmd/mod.rs:81`、`:84`，成对校验在 `:205`）。

### 3.5 krkr（KiriKiri）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 过滤器与密钥、各封包概览 | `--all` `--toml` | `engines/krkr/src/cmd/mod.rs:93` |
| `pak` | `list` | 列成员 | `[封包]...` | `engines/krkr/src/cmd/mod.rs:120` |
| `pak` | `extract` | 解包到 `archive\unpack` | `[封包]...` `--skip-audio` `--only <成员>` | `engines/krkr/src/cmd/mod.rs:125` |
| `pak` | `pack` | 差异回封 | `[封包]...` `--sync` | `engines/krkr/src/cmd/mod.rs:136` |
| `pak` | `build` | 新建非 Hxv4 XP3 | `<目录> <输出封包>` | `engines/krkr/src/cmd/mod.rs:144` |
| `scr` | `export` | 脚本/PSB/文本 → `scr\txt` | `[封包]...` `--encoding` `--only` | `engines/krkr/src/cmd/mod.rs:157` |
| `scr` | `source` | TJS2 字节码反编译 → `scr\src` | `[封包]...` `--only` | `engines/krkr/src/cmd/mod.rs:168` |
| `scr` | `compile` | `scr\src` 编译回字节码并回封 | `[封包]...` `--only` | `engines/krkr/src/cmd/mod.rs:176` |
| `scr` | `import` | `scr\wk` 编回并回封 | `[封包]...` `--read` `--encoding` | `engines/krkr/src/cmd/mod.rs:184` |
| `msg` | `export` | ◇◆ 译文到 `msg\txt` | `[封包]...` `--encoding` `--only` | `engines/krkr/src/cmd/msg.rs:22` |
| `msg` | `import` | `msg\wk` 回注并回封 | `[封包]...` `--read` `--encoding` | `engines/krkr/src/cmd/msg.rs:33` |
| `pic` | `export` | 图片 → `pic\png`（PSB/Live2D 另出内部图） | `[封包]...` `--only` | `engines/krkr/src/cmd/pic.rs:30` |
| `pic` | `convert` | 转回原格式到 `pic\new` | `--only <成员>` | `engines/krkr/src/cmd/pic.rs:38` |
| `pic` | `import` | `pic\new` 回封 | `[封包]...` | `engines/krkr/src/cmd/pic.rs:44` |
| `pic` | `layers` | 分层图列图层属性 | `<成员>` `--arc <封包>` | `engines/krkr/src/cmd/pic.rs:49` |
| `pic` | `compose` | 按显隐导出整图/单层到 `pic\layers` | `<成员>` `--arc` `--solo` `--show` `--hide` `--layer` `--out` | `engines/krkr/src/cmd/pic.rs:57` |
| `pic` | `gallery` | 图库清单；`--render` 导出 | `--render` | `engines/krkr/src/cmd/pic.rs:80` |
| `pic` | `viewer` | 立绘查看器 | `--orig` | `engines/krkr/src/cmd/pic.rs:86` |
| `save` | `export` | 存档 → `save\txt`（含缩略图 PNG） | `[文件]...` | `engines/krkr/src/cmd/save.rs:19` |
| `save` | `import` | `save\wk` 压回 `save\out` | `[文件]...` | `engines/krkr/src/cmd/save.rs:24` |
| `l2d` | `export` | Live2D 包拆到 `model\unpack` / `model\txt` / `model\flow` | `[封包]...` `--only <成员>` | `crates/vnab-kit/src/l2d.rs:15` |
| `l2d` | `import` | `model\wk` 编回 → `model\out` 并回封 | `[封包]...` | `crates/vnab-kit/src/l2d.rs:23` |
| `l2d` | `info` | 一个包的概览 | `<成员>` `--arc <封包>` | `crates/vnab-kit/src/l2d.rs:28` |
| `l2d` | `flow` | 参数驱动关系 → `model\flow\<封包>\<成员>.toml` | `<成员>` `--arc` `--param <参数名>` | `crates/vnab-kit/src/l2d.rs:36` |
| `names` | `recover` | 再找一遍 Hxv4 封包文件名 | — | `engines/krkr/src/cmd/names.rs:17` |
| `names` | `export` | 名单 → `analysis\names.txt` | — | `engines/krkr/src/cmd/names.rs:19` |
| `names` | `import` | 导入名单（哈希不匹配的丢弃） | `[文件]...` | `engines/krkr/src/cmd/names.rs:21` |

krkr 有三个全局参数：`--filter <过滤器>`（plain / `byte:<位数>` / pair / `rolling:<hex>:<周期>`）、`--psb-key <密钥>`、`--datapack-iv <向量>`（`engines/krkr/src/cmd/mod.rs:78`、`:81`、`:84`）。

### 3.6 params（アトリエかぐや params 系）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 各文件版本、封包、脚本与文本数量 | `--all` `--toml` | `engines/params/src/cmd/mod.rs:54` |
| `params` | `export` | params.dat → `data\txt\params.toml`（另存 .key.bin） | `[输入]` `-o <文件>` `--encoding` `--name-encoding` | `engines/params/src/cmd/params.rs:22` |
| `params` | `import` | TOML → `archive\out\params.dat` | `[输入]` `-o <文件>` `--encoding` `--name-encoding` | `engines/params/src/cmd/params.rs:32` |
| `params` | `info` | 版本、尺寸、资源数概要 | `[输入]` `--encoding` `--name-encoding` | `engines/params/src/cmd/params.rs:42` |
| `pak` | `list` | 列成员（**必须点名一个封包**） | `<封包>` | `engines/params/src/cmd/link.rs:18` |
| `pak` | `extract` | 解密解压，旁边写 `_link.toml` | `[封包]...` `-o <目录>` `--raw` `--no-audio` `--partial` | `engines/params/src/cmd/link.rs:23` |
| `pak` | `pack` | 按 `_link.toml` 回封 | `[目录]...` `-o <文件>` `--recompress` `--add-flags <flags>` `--new <版本>` `--arc-name` `--arc-flags` `--no-compress` `--no-encrypt` | `engines/params/src/cmd/link.rs:40` |
| `scr` | `export` | .scr 反汇编到 `scr\txt\scr` | `[输入]` `-o <目录>` `--encoding` `--message` `--message-encoding` `--only <名字>` | `engines/params/src/cmd/scr.rs:21` |
| `scr` | `import` | .txt → .scr（`--pack` 直接出新封包） | `[输入]` `-o <目录>` `--pack [文件]` `--encoding` | `engines/params/src/cmd/scr.rs:41` |
| `msg` | `export` | message.dat → `msg\txt\message.txt` | `[输入]` `-o` `--encoding` `--plain` `--ini` `--no-workflow` | `engines/params/src/cmd/msg.rs:37` |
| `msg` | `import` | 译文 → 新 message.dat | `[输入]` `--base` `-o` `--read-encoding` `--encoding` `--no-encrypt` `--key` | `engines/params/src/cmd/msg.rs:53` |
| `msg` | `split` | 按脚本拆分（共用段进 `_shared.txt`） | `-o <目录>` `--encoding` `--ini` | `engines/params/src/cmd/msg.rs:78` |
| `msg` | `merge` | 拆分目录合并回整份 | `[目录]` `--base` `-o <文件>` | `engines/params/src/cmd/msg.rs:89` |
| `pic` | `export` | 图片 → `pic\png`（动画按帧出目录） | `[封包]...` `--level fast\|best` `--only <名字>` | `engines/params/src/cmd/pic.rs:18` |
| `pic` | `convert` | `pic\fix_finish` → `pic\new` | `[封包]...` `--only <名字>` | `engines/params/src/cmd/pic.rs:29` |
| `pic` | `import` | `pic\new` 回封（共用 PackArgs） | `[封包]...` `--no-compress` `--no-encrypt` | `engines/params/src/cmd/pic.rs:37` |
| `pic` | `gallery` | 图库；`--render` 导出 | `--render` | `engines/params/src/cmd/pic.rs:44` |
| `pic` | `compose` | 按 params.dat 的 Pattern 叠图层 | `-o <目录>` `--orig` | `engines/params/src/cmd/pic.rs:50` |
| `pic` | `viewer` | 立绘查看器（不等窗口关闭） | `--orig` | `engines/params/src/cmd/pic.rs:59` |
| `save` | `info` | 每个存档一行概要 | `[路径]...` `--encoding` | `engines/params/src/cmd/save.rs:30` |
| `save` | `export` | 存档 → `save\txt\<存档目录名>` | `[路径]...` `-o <目录>` `--encoding` | `engines/params/src/cmd/save.rs:38` |
| `save` | `import` | TOML → `save\out` | `[路径]...` `-o <目录>` `--encoding` | `engines/params/src/cmd/save.rs:49` |
| `save` | `unlock` | secret.ini 全解锁 | `[路径]...` `--read` `-o <目录>` | `engines/params/src/cmd/save.rs:60` |
| `exe` | `export` | 主程序写死数据 → `analysis\exe.toml` | `-o <文件>` | `engines/params/src/cmd/exe.rs:16` |

`--no-compress` / `--no-encrypt` 属于共用的 `PackArgs`，`pak pack` 与 `pic import` 都吃（`engines/params/src/cmd/link.rs:67`）。

### 3.7 yuris（YU-RIS）

| 命令 | 子命令 | 作用 | 关键选项 | 代码位置 |
| --- | --- | --- | --- | --- |
| `info` | — | 版本、密钥、虚拟路径规则、各封包 | `--all` `--toml` | `engines/yuris/src/cmd/mod.rs:82` |
| `pak` | `list` | 列成员 | `[封包]...` | `engines/yuris/src/cmd/mod.rs:106` |
| `pak` | `extract` | 解包到 `archive\unpack` | `[封包]...` `--skip-audio` `--only <成员>` `--under <目录>` | `engines/yuris/src/cmd/mod.rs:111` |
| `pak` | `pack` | 差异回封 | `[封包]...` | `engines/yuris/src/cmd/mod.rs:125` |
| `scr` | `export` | 脚本/数据表 → `scr\txt`、`data\txt` | `[封包]...` `--encoding` `--raw` `--only` `--under` | `engines/yuris/src/cmd/mod.rs:134` |
| `scr` | `import` | `scr\wk`、`data\wk` 写回并回封 | `[封包]...` `--encoding` | `engines/yuris/src/cmd/mod.rs:151` |
| `msg` | `export` | ◇◆ 译文到 `msg\txt` | `[封包]...` `--encoding` `--only` `--under` | `engines/yuris/src/cmd/msg.rs:19` |
| `msg` | `import` | `msg\wk` 回注并回封 | `[封包]...` `--read` `--encoding` | `engines/yuris/src/cmd/msg.rs:33` |
| `save` | `export` | 存档 → `save\txt\<存档名>` | `[文件]...` `--encoding` | `engines/yuris/src/cmd/sav.rs:18` |
| `save` | `import` | `save\wk` 压回 `save\out` | `[文件]...` | `engines/yuris/src/cmd/sav.rs:26` |
| `cfg` | `export` | yscfg.dat / yssfs.dat → `cfg\txt` | — | `engines/yuris/src/cmd/cfg.rs:18` |
| `cfg` | `import` | `cfg\wk` → `cfg\out` | — | `engines/yuris/src/cmd/cfg.rs:20` |
| `pic` | `export` | 图片 → `pic\png` | `[封包]...` `--only` `--under` | `engines/yuris/src/cmd/mod.rs:163` |
| `pic` | `convert` | 转回原格式到 `pic\new` | `--only <名字>` | `engines/yuris/src/cmd/mod.rs:174` |
| `pic` | `import` | `pic\new` 回封 | `[封包]...` | `engines/yuris/src/cmd/mod.rs:180` |
| `pic` | `gallery` | 按框架定义列立绘 / CG；`--render` 导出 | `--render` `--encoding` | `engines/yuris/src/cmd/mod.rs:185` |
| `pic` | `viewer` | 立绘查看器 | `--orig` | `engines/yuris/src/cmd/mod.rs:194` |

全局选项 `--product <产品名>`：脚本密钥是产品名的 CRC32，默认从 exe 读，读不到或不匹配时才写（`engines/yuris/src/cmd/mod.rs:74`）。

## 4. 通用约定

| 约定 | 内容 | 代码位置 |
| --- | --- | --- |
| `-g` / `--game <目录>` | 游戏目录，**只读**；各引擎缺省值为当前目录（`cs`/`params` 会先判断当前目录像不像该引擎的游戏） | `crates/vnab-kit/src/cli.rs:48`、`engines/cs/src/game.rs:296`、`engines/params/src/cmd/game.rs:81` |
| `-w` / `--work <目录>` | 工作目录，默认 `<游戏目录>\workplace` | `crates/vnab-kit/src/cli.rs:51`、`crates/vnab-core/src/workplace.rs:34` |
| `-j` / `--jobs <数量>` | 并行线程数，默认等于 CPU 核数（每次命令自建线程池，不改全局设置） | `crates/vnab-kit/src/cli.rs:54`、`:65` |
| `-h` / `--help` | 统一由 `vnab-kit` 渲染：用法三行 + 通用选项 + 编码说明 + 每个命令及其参数；`vnab <引擎> <命令> -h` 只看一层 | `crates/vnab-kit/src/cli.rs:565`、`:597` |
| `-V` / `--version` | 打印版本号 | `crates/vnab-kit/src/cli.rs:59` |
| 只读保护 | 打开游戏目录即把它标记为只读，之后写进去（`workplace` 子目录除外）一律报错“拒绝写入游戏目录” | `crates/vnab-core/src/fsx.rs:14`、`:167` |
| 输出位置 | 一切产物写在工作目录下的固定子目录（`archive\unpack`、`archive\out`、`scr\txt`、`msg\wk`、`pic\png`、`pic\new`、`save\out`……） | `crates/vnab-core/src/workplace.rs:71`–`:113` |
| 原稿 / 工作稿 | 导出写 `txt`（覆盖），回编读 `wk`；`wk` 里没有的先从 `txt` 复制，已有绝不覆盖 | `crates/vnab-core/src/workplace.rs:21` |
| 编码写法 | 编码名 / WHATWG 标签 / 代码页号（`cp932` / `gbk` / `utf-8` / `936`……），`auto` 表示按引擎自己的规则试 | `crates/vnab-kit/src/cli.rs:623` |
| 参数位置 | 引擎 id 之后才解析，通用选项可以跟在任何子命令后面（都是 `global = true`） | `crates/vnab-kit/src/cli.rs:47` |
| 调试/纯文本 | 输出到管道时自动退化为无颜色纯文本，级别用 `· ✓ ! ✗` | `crates/vnab-cli/src/term.rs:4` |

## 5. 端到端场景脚本

以下路径均为占位，按实际游戏目录替换。所有命令在 PowerShell 里执行。

### ① 识别并浏览

```powershell
vnab identify "D:\Game\MyVN"
vnab plugins
vnab cs -g "D:\Game\MyVN" info
vnab gui "D:\Game\MyVN"
```

产物：`info` 只打印概览（不写文件）；`gui` 打开浏览器窗口，读的就是同一套 VDFS 视图（`crates/vnab/src/main.rs:95`）。

### ② 批量解包 + 导出文本

```powershell
vnab cs -g "D:\Game\MyVN" pak extract
vnab cs -g "D:\Game\MyVN" scr export --encoding auto
vnab cs -g "D:\Game\MyVN" msg export
vnab cs -g "D:\Game\MyVN" data export
```

产物：`workplace\archive\unpack\<封包>\`、`workplace\scr\txt\`、`workplace\msg\txt\`、`workplace\data\txt\`（`crates/vnab-core/src/workplace.rs:71`、`:83`）。

### ③ 修图后压回

```powershell
vnab cs -g "D:\Game\MyVN" pic export
# 把要修的 PNG 从 workplace\pic\png 复制到 workplace\pic\fix_finish（保持相对路径）
vnab cs -g "D:\Game\MyVN" pic convert
vnab cs -g "D:\Game\MyVN" pic import
```

产物：`workplace\pic\png\<封包>\<成员>.png` → `workplace\pic\new\<封包>\<成员>` → `workplace\archive\out\<封包>`（`engines/cs/src/cmd/pic.rs:22`、`:27`、`:33`）。与原图逐字节相同的不回封（`engines/cs/src/cmd/pic.rs:293`）。

### ④ 导出移植包

```powershell
vnab port -g "D:\Game\MyVN"
vnab port -g "D:\Game\MyVN" -o "D:\out\port" --lang "ja" --no-resources
```

产物：默认 `workplace\port\`（`vnab-port` v2，`crates/vnab-cli/src/lib.rs:279`、`crates/vnab-core/src/port.rs:15`）；`--no-ir` 不导脚本 IR、`--no-resources` 不导资源清单（`crates/vnab-cli/src/lib.rs:130`）。

### ⑤ PE 检测与脱壳

```powershell
vnab pe "D:\Game\MyVN\game.exe"
vnab unpack "D:\Game\MyVN\game.exe" --info
vnab unpack "D:\Game\MyVN\game.exe" -o "D:\out\game.crack.exe"
vnab pe "D:\out\game.crack.exe"
```

产物：`-o` 指定的脱壳文件；不给 `-o` 时是同目录 `<原名>.crack.exe`，已存在则拒绝覆盖（`crates/vnab-core/src/unpack/mod.rs:256`、`crates/vnab-cli/src/unpack.rs:81`）。脱壳后会打印 PE 自动审查结果。

### ⑥ 全局搜索定位台词

```powershell
vnab search -g "D:\Game\MyVN" "こんにちは" -E --content
vnab search -g "D:\Game\MyVN" -t "\.cst$" --content
vnab search -g "D:\Game\MyVN" "ヒロイン" -E -t "\.cst$" --limit 5 --names
```

产物：只打印命中（文件名 / 第 N 行 / 偏移），末尾一行汇总“扫描 N 个文件，命中 M 个文件（共 K 处）”（`crates/vnab-cli/src/search.rs:162`）。

## 6. 常见用法坑

| 坑 | 现象 | 正确写法 | 代码依据 |
| --- | --- | --- | --- |
| 参数写在引擎 id 前面 | `vnab -g D:\Game cs info` 被当成“自动识别 + 运行 `cs` 命令”，报未知命令 | 引擎 id 必须最前：`vnab cs -g D:\Game info` | `crates/vnab-cli/src/lib.rs:253` |
| `-g` 指到子目录或 exe | 报“不是已知的游戏目录” | `-g` 指到**含封包的根目录**（exe 所在层）；指到文件时 `cs` 会退回它的父目录 | `crates/vnab-cli/src/lib.rs:258`、`engines/cs/src/game.rs:284` |
| `port` 想当然加参数 | 直接报“vnab port 未知参数”并回显用法 | 只认 `-g/--game`、`-o/--out`、`--no-ir`、`--no-resources`、`--entry`、`--lang`，且不可重复 | `crates/vnab-cli/src/lib.rs:116` |
| 同名输出重复脱壳 | 报“目标文件已存在，拒绝覆盖” | 换 `-o` 或先自行改名；工具永不覆盖、永不改原文件 | `crates/vnab-core/src/unpack/mod.rs:256` |
| 目录含空格 | 参数被截断，报目录不存在 | 用引号：`-g "D:\My Game\VN"` | `crates/vnab-cli/src/menu.rs:27`（引号分组规则） |
| PowerShell 下带 `&` 的路径 | `&` 被当作调用运算符 | 用 `& "C:\path with & ampersand\vnab.exe" cs -g "D:\Game" info`，或先 `Set-Location` | `crates/vnab-cli/src/menu.rs:27` |
| `params pak list` 不给封包 | 报缺少参数 | `vnab params -g D:\Game pak list bgd.arc`（该引擎 `list` 只收一个封包） | `engines/params/src/cmd/link.rs:18` |
| `bishop pic gallery --render` | 报未知参数 | bishop 用 `--export`，其余引擎用 `--render` | `engines/bishop/src/cmd/mod.rs:158` |
| 以为 `-g` 会被写 | 游戏目录里多出 `workplace` 之外的文件 | 只有 `<游戏>\workplace`（或 `-w` 指定的目录）可写，其余写入被拒 | `crates/vnab-core/src/fsx.rs:167` |
| 在 `wk` 里手改 `txt` 的原稿 | 回编不生效 | 回编只读 `wk`；先让工具把 `txt` 复制成 `wk`，再改 `wk` | `crates/vnab-core/src/workplace.rs:21` |

补充两条小事实：`vnab <引擎> -h` 与 `vnab <引擎>` 等价（无参数也打印帮助，`crates/vnab-kit/src/cli.rs:499`）；交互菜单里编号 `0` 退出、`N+1` 切换游戏、`N+2`/`N+3` 打开浏览器/查看器（`crates/vnab-cli/src/menu.rs:282`）。
