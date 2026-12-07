# workplace 工作流

`workplace/` 是这个项目的"工作台"：原游戏目录只读，所有导出、编辑、回封的中间产物都在这里，并且**路径契约由 `vnab_core::workplace` 唯一定义**（架构守卫测试强制）。理解这套目录，就理解了"改一个游戏"的完整流水线。

> 代码位置：`crates/vnab-core/src/workplace.rs`（477 行，模块头注释直接画出了整棵树）

## 1. 目录树

```text
workplace/
├─ archive/unpack/<封包>/<成员>        原样解包
├─ archive/out/<封包>                  回封的封包、要放回游戏目录的散文件（唯一出口）
├─ scr/{txt,wk,src,out}               反汇编原稿 / 工作稿 / 反编译源码 / 编回的单个脚本
├─ msg/{txt,wk}                        双行文本（◇◆）原稿 / 翻译工作稿
├─ data/{txt,wk}                       数据表文本原稿 / 工作稿
├─ cfg/{txt,wk,out}                    配置文本原稿 / 工作稿 / 编回的配置
├─ pic/{png,fix_pre,fix_do,fix_finish,new,layers,preview}
├─ gallery/{sprite,cg,other}           查看器导出，对应查看器三页
├─ save/{txt,wk,out}                   存档文本原稿 / 工作稿 / 压回的存档
├─ model/{unpack,txt,wk,out,flow}      模型包拆开 / TOML 原稿 / 工作稿 / 编回的包 / 信息流
├─ port/                               移植数据包（vnab-port v2）
└─ analysis/{exe.toml,natives.toml,names.txt}
```

默认位置是 `<游戏目录>\workplace`（`workplace.rs:34` 的 `default_for`），也是游戏目录里**唯一允许写入**的地方。用 `-w <目录>` 可以把整个工作台搬到别处（`vnab -g ... -w E:\Work\MyVN ...`）。

## 2. 路径常量表

| 常量 | 相对路径 | 用途 |
| --- | --- | --- |
| `ARCHIVE_UNPACK` | `archive/unpack/<封包>/<成员>` | 原样解包 |
| `ARCHIVE_OUT` | `archive/out/<封包>` | 回封产物与要放回游戏的散文件 |
| `SCR_SRC` | `scr/src/<封包>/<成员>` | 反编译源码（只供阅读） |
| `SCR_OUT` | `scr/out/<封包>/<成员>` | 编回的单个脚本（未封包） |
| `CFG_OUT` | `cfg/out/<文件>` | 编回的配置 |
| `SAVE_OUT` | `save/out/<存档>` | 压回的存档 |
| `PIC_PNG` | `pic/png/<封包>/<成员>.png` | 转换出的全部 PNG |
| `PIC_FIX_PRE` | `pic/fix_pre` | 挑出来要修的图（用户放） |
| `PIC_FIX_DO` | `pic/fix_do` | 修图工作文件（PSD 等，用户自己的） |
| `PIC_FIX_FINISH` | `pic/fix_finish/<封包>/<成员>.png` | 修好后导出的 PNG（用户放） |
| `PIC_NEW` | `pic/new/<封包>/<成员>` | 转回引擎格式的图；**回封读这里** |
| `PIC_LAYERS` | `pic/layers/<成员>/` | 分层图的单层与合成（只供查看） |
| `PIC_PREVIEW` | `pic/preview/<封包>/<成员>` | 修图预览输出 |
| `AUDIO_RAW` / `AUDIO_NEW` | `audio/raw/...`、`audio/new/...` | 音频原稿 / 替换用音频 |
| `MODEL_UNPACK` / `MODEL_OUT` / `MODEL_FLOW` | `model/unpack|out|flow/...` | 模型包拆开 / 编回 / 信息流 |
| `PORT` | `port` | 移植数据包 |
| `GALLERY` | `gallery/{sprite,cg,other}` | 查看器导出（三页各一目录） |
| `ANALYSIS_EXE` | `analysis/exe.toml` | 主程序里写死的数据 |
| `ANALYSIS_NATIVES` | `analysis/natives.toml` | 宿主函数表 |
| `ANALYSIS_NAMES` | `analysis/names.txt` | 封包文件名单（每行 `哈希:名字`） |

`Dir::note()`（`workplace.rs:59`）会把它渲染成 `workplace\archive\out` 这种给人看的写法，菜单与帮助文本里出现的路径都来自它。

## 3. 原稿 / 工作稿规则（最容易踩的坑）

六类文本各有两份目录：

| 域（`Text`） | 原稿 `txt` | 工作稿 `wk` | 内容 |
| --- | --- | --- | --- |
| `Scr` | `scr/txt/<封包>/<成员>.txt` | `scr/wk/...` | 反汇编 |
| `Msg` | `msg/txt/<封包>/<成员>.txt` | `msg/wk/...` | 双行文本（◇◆） |
| `Data` | `data/txt/<封包>/<成员>.toml` | `data/wk/...` | 数据表 |
| `Cfg` | `cfg/txt/<文件>.toml` | `cfg/wk/...` | 配置 |
| `Save` | `save/txt/<存档>.toml` | `save/wk/...` | 存档 |
| `Model` | `model/txt/<封包>/<成员>/<包里的文件>.toml` | `model/wk/...` | Live2D 的 moc3/JSON |

规则（`workplace.rs:28` 的注释就是规范）：

1. **导出写 `txt`**，每次导出覆盖；
2. **回编 / 回注 / 压回读 `wk`**；
3. `wk` 里没有的文件，第一次编辑时从 `txt` 复制一份（`wk_dir`/`wk_file`，控制台记一条）；
4. `wk` 里已有的**绝不覆盖**；
5. 两边都没有 → 报错（不会凭空造文件）。

这条规则的目的是：**你手改的东西永远不会被一次"重新导出"冲掉**。想回到原始状态，删掉 `wk` 里对应文件即可。

另外 `workplace::localized(work, archive, member)`（`workplace.rs:337`）负责回答"这一项有没有本地化版本"，查看器预览时会优先显示 `pic/new` 里的改动版；环境变量 `VNAB_VIEWER_ORIG` 可强制只看原稿（`workplace.rs:327` 的 `ORIG_ENV`）。

## 4. 修图流水线（5 步，`pic/` 的编号就是顺序）

```mermaid
flowchart LR
    A["① pic/png<br/>全部转 PNG"] --> B["② pic/fix_pre<br/>挑出要修的"]
    B --> C["③ pic/fix_do<br/>PSD 里修"]
    C --> D["④ pic/fix_finish<br/>导出成品 PNG"]
    D --> E["⑤ pic/new<br/>转回引擎格式"]
    E --> F["archive/out<br/>回封"]
```

| 步 | 谁做 | 说明 |
| --- | --- | --- |
| ① | 工具 | 把封包里的图像全转成 PNG，保留 `<封包>/<成员>.png` 层级 |
| ② | 人 | 从 `png` 复制想改的图到 `fix_pre`（工具只建目录，不搬） |
| ③ | 人 | 在 `fix_do` 里用 PSD 等工具修（工具**不读**这个目录，纯属你的工作区） |
| ④ | 人 | 把成品 PNG 放到 `fix_finish`，保持同样的 `<封包>/<成员>.png` 层级 |
| ⑤ | 工具 | 转回引擎原生格式写 `pic/new`；回封只读 `pic/new` |

`pic/layers` 与 `pic/preview` 是只读辅助：前者存分层图的单层与合成，后者存修图预览。

## 5. 回封与"唯一出口"

**回封读 `pic/new`、`scr/out`、`cfg/out`、`save/out`、`model/out` 这类"编回产物"，写 `archive/out`。** `archive/out` 是要放回游戏目录的唯一出口——工具不会替你覆盖原作，得你自己拷。

| 想改什么 | 放哪（工具读） | 产物在哪 |
| --- | --- | --- |
| 图片 | `pic/new/<封包>/<成员>` | `archive/out/<封包>` |
| 脚本文本 | `scr/wk/...` → 编回 `scr/out/...` | `archive/out/<封包>` |
| 双行文本 | `msg/wk/...` → 回注封包 | `archive/out/<封包>` |
| 配置 | `cfg/wk/...` → `cfg/out/...` | 按引擎约定 |
| 存档 | `save/wk/...` → `save/out/...` | 按引擎约定 |
| Live2D | `model/wk/...` → `model/out/...` | `archive/out/<封包>` |

`vnab-kit` 的 `psd.rs` 能直接写 PSD（带图层/通道），所以"分层图 → PSD → 修 → PNG → 转换"这条路是通的。

## 6. 路径安全

工作目录里的所有写入都要过 `fsx`：

| 保护 | 实现 | 效果 |
| --- | --- | --- |
| 游戏目录只读 | `fsx::protect(root)` 把根目录登记进 `PROTECTED`，`check_writable` 只放行 `root\workplace` | 越界写入直接报错 |
| 成员名不能逃逸 | `workplace::join_rel` 拒绝绝对路径、`..` | 封包里的恶意成员名写不到目录外 |
| Windows 文件名合法性 | `fsx::check_path_part` 禁 `< > : " \| ? *`、控制字符、结尾点/空格、22 个设备名 | 导出不会因为一个非法名整批失败 |
| 规范化比较 | `protect` 先 `resolve`（最近存在的祖先 `canonicalize`）再比较 | 联接点/大小写差异绕不过去 |

## 7. 一次典型的汉化流程（命令级）

```powershell
$g = "D:\Games\MyVN"
$w = "E:\Work\MyVN"

# 1. 看有什么
vnab -g $g -w $w identify
vnab -g $g -w $w info

# 2. 解包 / 导出文本
vnab -g $g -w $w <引擎命令：解包>
vnab -g $g -w $w <引擎命令：导出反汇编与双行文本>
#    → $w\archive\unpack、$w\scr\txt、$w\msg\txt

# 3. 翻译：在 msg\wk 里改（第一次编辑会自动从 txt 复制）
#    或用 GUI 打开 $w，在编辑器里直接改，保存即写 wk

# 4. 回注 / 回封
vnab -g $g -w $w <引擎命令：文本回注>
vnab -g $g -w $w <引擎命令：回封>
#    → $w\archive\out

# 5. 修图（见第 4 节五步）后回封

# 6. 自己把 $w\archive\out 里的文件拷回游戏目录（工具不覆盖原作）
```

各引擎的具体命令名不同，查 `06-工作流/02-CLI命令速查.md` 或对应引擎篇的命令表。

## 8. 排错

| 现象 | 原因 | 处理 |
| --- | --- | --- |
| 报"不能写进游戏目录" | 试图直接写游戏目录 | 用 `-w` 重定向，或只写 `workplace` |
| `wk` 里的修改回编后没生效 | 回编读的是 `wk`，但你可能改的是 `txt` | 改 `wk`（或让工具从 `txt` 复制过来再改） |
| 重新导出把翻译冲掉了 | 误改了 `txt` | 恢复办法：从 `wk` 抄回去；以后只改 `wk` |
| 图片改了没进封包 | 只放进 `fix_finish`，没执行第⑤步 | 先转 `pic/new`，再回封 |
| `路径段 X 不能用作文件名` | 成员名含 Windows 非法字符 | 正常防护；导出会用安全名 |
