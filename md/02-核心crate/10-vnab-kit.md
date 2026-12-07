# vnab-kit：引擎插件的共享工具箱

`vnab-kit` 是引擎插件专用的公共 crate：22 个源文件、9367 行，提供字节读写、像素缓冲、修图流程、调色板、虚拟分组、翻译文本、原子落盘、图库导出、预览小件、PSD 读写、TOML 格式化、Live2D 命令定义、引擎命令行骨架，以及从 exe 里静态恢复文件名的整套反汇编工具。宿主（核心、命令行、GUI）**不依赖它**——`lib.rs` 第一行就写明「改它不影响主程序」（crates/vnab-kit/src/lib.rs:1），依赖也只有 `vnab-core`、`anyhow`、`clap`、`iced-x86`、`rayon`、`serde`、`toml`（crates/vnab-kit/Cargo.toml:10-17）。

> 代码位置：`crates/vnab-kit/src/lib.rs`

## 1. 模块总表

| 模块 | 行数 | 职责 | 主要 API |
|---|---|---|---|
| `bytes.rs` | 268 | 带边界检查的字节游标与写入器 | `Reader`、`Writer`、`u16_at`、`u32_at`、`utf16`、`utf16_bytes`、`hex`、`unhex` |
| `pic.rs` | 393 | 修图流程：`pic\png` → `fix_finish` → `pic\new` | `Shape`、`Job`、`finished`、`convert`、`new_files`、`nothing_new` |
| `frame.rs` | 104 | 查看器导出用的图处理 | `trimmed`、`over_background` |
| `palette.rs` | 246 | 确定性中位切分 256 色 | `build_palette`、`map_to_palette`、`exact_indices` |
| `groups.rs` | 388 | 封包虚拟文件夹（只供浏览） | `Node`、`Skel`、`Plan`、`tree`、`stem`、`LEVEL_MAX` |
| `pairs.rs` | 263 | ◇◆ 双行翻译文本读写与检查 | `Pair`、`parse`、`sources`、`pairs`、`torn`、`nameless`、`Review` |
| `incremental.rs` | 200 | 原子写与增量回封底包判定 | `atomic_write`、`record_base_stamp`、`base_archive`、`base_stamp_path` |
| `gallery.rs` | 91 | `pic gallery`：列表与批量导出 | `run`、`group_name` |
| `preview.rs` | 139 | 预览小件：键值行、十六进制转储、时间、影片说明 | `split_comment`、`kv_rows`、`hex_dump`、`utc_datetime`、`video_body` |
| `psd.rs` | 1501 | 纯 Rust PSD v1 读写（8 位 RGBA，PackBits） | `PsdDoc`、`PsdLayer`、`PsdLayerKind`、`write`、`read`、`blend_to_key`、`key_to_blend` |
| `tomlfmt.rs` | 173 | 可读 TOML 输出（长数组带序号） | `to_string` |
| `l2d.rs` | 76 | Live2D 命令定义（各引擎共用） | `L2dCmd`、`ENGLISH` |
| `cli.rs` | 1035 | 引擎命令行骨架：帮助、双语、通用选项、概览报告 | `Tool`、`Common`、`InfoArgs`、`InfoReport`、`check`、`qty`、`viewer`、`Back` |
| `exe\mod.rs` | 360 | exe 硬编码文件名：程序收集与结果合并 | `Program`、`Hard`、`read`、`packed_programs`、`with_dlls`、`find_name`、`describe` |
| `exe\image.rs` | 660 | 32 位 PE 静态视图：节、导入表、全量反汇编、函数边界、RTTI | `Image::parse` 及查询方法 |
| `exe\fake.rs` | 258 | **仅测试**：手工拼最小 PE32 夹具 | `Arg`、`Call`、`exe`、`exe_wrapped`、`packed`、`exe_after_call` |
| `exe\names\mod.rs` | 992 | 静态数据流：找到「流到读取函数的字符串」 | `Options`、`Reader`、`Found`、`Analysis`、`analyze`、`analyze_only`、`functions_using`、`packed` |
| `exe\names\exec.rs` | 1805 | 单函数符号执行（摘要式） | `Run::new(…).exec()`、`Out`、`V`、`St` |
| `exe\names\imports.rs` | 122 | 导入函数语义表 | `Imp`、`Filter`、`of` |
| `exe\names\value.rs` | 168 | 值/路径/名字模型 | `Loc`、`Root`、`Path`、`Hole`、`Part`、`Name` |
| `exe\names\tests.rs` | 109 | 用 `fake` 夹具覆盖分析规则 | — |
| `lib.rs` | 16 | 模块声明 | — |

```mermaid
flowchart LR
    B[bytes] --> PIC[pic]
    P[palette] --> PIC
    F[frame] --> PIC
    PSD[psd] --> PIC
    TOML[tomlfmt] --> PIC
    PIC --> INC[incremental]
    CLI[cli] --> L2D[l2d] & EXE[exe::*]
    G[groups] & GAL[gallery] & PR[preview] & PA[pairs]
```

## 2. `bytes`：一切解析的地基

`Reader<'a>` 是带游标的只读视图，**每次读取都检查边界**，失败时报告偏移（crates/vnab-kit/src/bytes.rs:1）。

| API | 语义 | 备注 |
|---|---|---|
| `pos` / `len` / `remaining` / `is_end` / `rest` | 游标与剩余量 | `rest` 不移动游标（bytes.rs:37-40） |
| `seek(pos)` / `align4()` | 绝对定位 / 跳到 4 字节对齐 | 越界报「偏移 0x… 超出数据末尾」（bytes.rs:42-53） |
| `take(n)` / `array::<N>()` | 取切片 / 定长数组 | `checked_add` + 「需要 n 字节，但只剩 m」（bytes.rs:55-68） |
| `u8/i8/u16/i16/u32/i32/u64`、`u32_be/u64_be` | 小端 / 大端整数 | 全部基于 `array()`（bytes.rs:70-104） |
| `size()` | `u32 as usize` | 长度/偏移（bytes.rs:107-109） |
| `count_u32(min)` | 数量 + 粗校验 | 每项至少 `min` 字节，装不下就报「数量 n 超出剩余数据」，防止坏数据把 `vec![0; n]` 炸掉（bytes.rs:112-119） |
| `cstr()` | NUL 结尾字节串 | 不含结尾 0；没有结尾报错（bytes.rs:122-128） |

`Writer` 是纯追加的小端写入器（bytes.rs:132-193），带三个长度上限助手 `len_u8` / `len_u16` / `len_u32`：超出类型上限时按名字报错（如「成员数为 70000，超出 u16 上限」，bytes.rs:175-197）。回封路径全部走它们，避免「长度字段截断」这类最难查的错。自由函数另有 `u16_at` / `u32_at`（不移动游标）、`utf16` / `utf16_bytes`（UTF-16LE，长度奇数与无效代理项报错）、`hex`（大写无空格）/ `unhex`（允许空白分隔）。

## 3. `pic`：修图流程的骨架

目录约定写在模块注释里（crates/vnab-kit/src/pic.rs:1-11）：

```text
pic\png\<封包>\<成员>.png          ① 导出的 PNG（多张一组是目录）
pic\fix_pre、pic\fix_do            ②③ 用户自己的（工具只建目录，不读不写）
pic\fix_finish\<封包>\<成员>.png   ④ 修好的 PNG
pic\new\<封包>\<成员>              ⑤ `pic convert` 转回；`pic import` 回封
```

| API | 行为 | 关键约束 |
|---|---|---|
| `Shape::{Single, Folder}` | 成员是一张图还是「多张一组」 | `Folder` 也可以是 `<成员>\` 目录或 `<成员>.psd`（pic.rs:24-42、111-133） |
| `Job { archive, member, shape, path }` | fix_finish 里归到一个成员的东西 | `label()` 给 `封包/成员`（pic.rs:33-50） |
| `finished(work, only, members)` | 把 fix_finish 里的文件归到成员 | 不匹配成员、游戏里没有的封包**都报错**，一张都不转（pic.rs:61-170）；`only` 只处理指定成员，不分大小写（pic.rs:89） |
| `convert(work, jobs, one, task)` | 逐项 `one(job) -> (bytes, same)`，全部成功才写 `pic\new` | `par_iter` 并行，先写 `.part` 再 rename；任一项失败即删掉全部 `.part` 并「pic\new 没有动」（pic.rs:181-246） |
| `new_files(work)` / `nothing_new()` | 列举 `pic\new` 给回封用 / 空目录提示语 | 跳过 `.part` 残留；没有 `<封包>\` 层报错（pic.rs:248-276） |

三处细节看得出踩过的坑：

1. **Unicode 小写会被切片**：`İ`（U+0130，2 字节）小写后变 `i̇`（3 字节），沿用「小写串的字节偏移」去切原串会 panic。`folder()` 因此沿原串逐层 `rsplit_once('/')`、只对父目录做 `to_lowercase()` 比较（pic.rs:113-125，测试 pic.rs:340-357）。
2. **旁车元数据**：`<成员>.meta.toml` 只有在同名 `<成员>.png` 存在且成员是 `Single` 时才算合法（pic.rs:101-109、360-392）。
3. **取消即回滚**：`convert` 每项先 `task.check()`，收尾时若被取消或任一失败，删除所有 `.part`、`task.end_quiet()`，再抛出取消错误（pic.rs:216-227）。

## 4. `frame` / `palette`

`frame.rs` 的两个函数都把「坏了就报错」写死：

| 函数 | 行为 | 校验 |
|---|---|---|
| `trimmed(f)` | 裁掉四周全透明的边，整张全透明则原样返回 | 必须 `channels == 4` 且 `pixels.len() == w*h*4`，否则「不是完整的 RGBA 图」（frame.rs:6-40） |
| `over_background(f, bg)` | 把图贴到背景上，结果不透明 | 背景可为灰度/RGB/RGBA，`to_rgba()` 后不能为空（frame.rs:42-67） |

两者都保留 `delay_ms`（动画帧延时，测试 frame.rs:86-90）；背景按最近邻缩放到画布大小（`by = y*bh/h`、`bx = x*bw/w`），这是「带背景导出」的统一规则（frame.rs:51-54）。

`palette.rs` 是确定性中位切分：`build_palette`（上限 `max_colors.min(256)`，颜色去重先按 RGB 排序以免受 `HashMap` 迭代顺序影响，不足上限时**无损返回原色表**，否则按最长轴 + 总像素数选箱、按累计像素数切半，palette.rs:83-129）、`map_to_palette`（精确命中走哈希，未命中按欧氏平方距离取最近色并缓存，palette.rs:131-171）、`exact_indices`（严格无损查表，任一像素不在调色板里就 `None`，palette.rs:173-196）。两者对同一输入一致（测试 palette.rs:203-220 断言 `map_to_palette == exact_indices`）。

## 5. `groups`：虚拟文件夹（只影响显示）

存在理由是「成员成千上万的封包不能是一条平铺长列表」，但它**不改变任何输出**：模块注释两次强调「只供浏览」（crates/vnab-kit/src/groups.rs:1-16），整包导出、回封、移植包一律按封包原结构。

| 常量/类型 | 值/字段 | 作用 |
|---|---|---|
| `LEVEL_MAX` / `SMALL` / `MAX_DEPTH` | `200` / `3` / `12` | 一层最多平铺多少成员（可被设置覆盖）/ 少于 3 个的组不单独成文件夹 / 按名字最多分几层（groups.rs:22-26） |
| `Page::{Sprites, Cg}` | — | 图库两页，`label()` 给标题加「立绘 · 」/「CG · 」前缀（groups.rs:29-55） |
| `Node` | `title / page / folders / members` | `count`、`all`（排序后的全部成员）、`path_to(member)`、`sum_by`（零分配统计）（groups.rs:36-103） |
| `Skel` / `Plan` | 骨架 + 「图名 → 路径」 | `Plan::place` 对一图多处的情况取**共同前缀**，保证每个成员只出现一次（groups.rs:189-221） |
| `tree(names, plan, max, key)` | 建树 | 成员数 ≤ max 返回 `None`；分完只剩一层也返回 `None`（groups.rs:304-327） |

按名字分组（groups.rs:116-185）：取全部名字的**公共前缀**（落回字符边界）→ 往后取「下一段」（字母/汉字取整词，数字/符号取一个字符）→ 分不出像样的组时退化为「一字符一段」→ 组内仍超上限就递归，到 `MAX_DEPTH` 停 → 标题正好停在词或数字中间时加 `…`。同层重名文件夹由 `dedupe` 加序号 `名字 (2)`，并用「已占用集合」避免与本来就存在的 `名字 (2)` 撞车（groups.rs:273-295，测试 groups.rs:350-361）。

## 6. `pairs`：◇◆ 翻译文本

格式只有四种行：空行、`//` 注释、`◇编号◇种类◇原文`、`◆编号◆种类◆译文`（crates/vnab-kit/src/pairs.rs:1-5）；其余一切（译文里换行、行首多空格、`#` 注释）都报**行号**，不当注释跳过。

| API | 返回 | 错误条件 |
|---|---|---|
| `parse(text)` / `sources(text)` | `Vec<(id, kind, 译文/原文)>` | 同上的行格式错误 |
| `pairs(text)` | `Vec<Pair>` 按 ◇ 顺序 | 缺 ◆ / 缺 ◇ / 两行种类不同（pairs.rs:87-105） |
| `torn(text)` | 疑似被切断的条目编号 | 一条开了括号没闭合、后面同种类的某条才闭合（pairs.rs:126-155） |
| `nameless(text)` | 没有说话人的对话编号 | 正文整句 `「…」` 且前一条不是 `name`/`disp`（pairs.rs:157-172） |
| `Review` | 导出时收集 + 最后统一 `warn_list` | 只警告、不改输出（pairs.rs:174-213） |

`read()` 里三个易忽略的细节：BOM 允许出现在文件开头（pairs.rs:30）；同一编号的 ◇ 或 ◆ 出现两次报错并指出第一次所在行（pairs.rs:59-64）；`torn` / `nameless` 跳过 `kind == "str"` 的参数串（pairs.rs:135-137），因为参数本来就是一段一段的。

## 7. `incremental`：原子落盘与增量底包

| API | 行为 | 代码位置 |
|---|---|---|
| `atomic_write(dest, write_fn)` | ① `fsx::check_writable` ② 建父目录 ③ 把 `<dest>.vnab-part-<pid>-<seq>` 交给 `write_fn` ④ `rename` 覆盖；任一步失败删临时文件 | incremental.rs:43-62 |
| `base_stamp_path(out)` / `record_base_stamp(orig, out)` | `<out>.vnab-base` / 记录原封包指纹 | incremental.rs:20-26、96-101 |
| `base_archive(orig, out, can_reuse)` | 仅当 `out` 存在、指纹一致、`can_reuse(out)` 为真时复用 `out`；否则回退 `orig` | incremental.rs:103-119 |

指纹是「长度 + mtime + 首尾各 4 KiB 内容摘要」，用 `vnab_core::cache::Stamp` 算摘要，格式为 `v1 / len= / mtime= / digest=` 四行（incremental.rs:64-94）。即使原封包被换成**同长度**的新版本，指纹也会变（测试 incremental.rs:196-198），避免把上一版产物混进新版本。`atomic_write` 的文档特意提醒：若 `write_fn` 自己也读 `dest`（增量复用 `archive\out` 作底包），必须在返回前释放句柄，否则 Windows 上 `rename` 会因占用失败（incremental.rs:41-42，正确姿势见测试 incremental.rs:166-174）。

## 8. `gallery` / `preview`

`gallery::run(v, work, bases, render, stills, task)`（crates/vnab-kit/src/gallery.rs:26-66）：遍历 `v.index()` 的每个分组，逐项 `variants(key)` 计数并截前 3 个示例名建表；`stills(key)` 决定「一项里静止的图有几张」，只有这些进批量导出列表（动作画面太多，不批量写）；`render == false` 只列目录并写合计行；`render == true` 按 `Shelf::ALL` 分页写到 `workplace::gallery(shelf)`，非空的页各写一行 `Line::ok(Cat::Export, …).to(&out, bases)`；每项循环都 `task.check()?`，可被 Ctrl+C 打断（gallery.rs:31-63）。`group_name` 处理「页名重复」：类名与页名相同时只留标题（「立绘 · 萌美奈」→「萌美奈」），空标题留页名（gallery.rs:68-77，测试 gallery.rs:83-90）。

`preview.rs` 是若干互不相关的小件：`split_comment`（引号外的注释切分，ini 认 `;`/`#`、TOML 认 `#`、脚本只认 `;`，preview.rs:7-28）、`kv_rows`（键值文本 → `browse::Row`，`[节]` 行与 `键 = 值` 行分开，preview.rs:30-53）、`clock`（`m:ss.s`）、`hex_dump`（每行 16 字节带 ASCII 侧栏）、`civil_from_days` / `utc_datetime`（Howard Hinnant 算法，`const fn`）、`video_body[_inspect]`（探测影片，失败时给 `Body::Info` 说明「内置解码器无法打开」）。

## 9. `psd`：纯 Rust PSD 写出

`psd.rs` 读写 Photoshop PSD **v1**（`8BPS`，8 位 RGB/RGBA），写出用 PackBits RLE（crates/vnab-kit/src/psd.rs:1-13）。

| 类型 | 关键字段 |
|---|---|
| `PsdDoc` | `width/height`、`layers`（**原生自底向上**次序）、`composite`（RGBA8，`None` 写全透明）、`dpi`、`guides`、`alpha_channel_names`、`has_icc/has_exif/has_xmp`、`resource_ids`、`color_mode_data_len`、`has_global_mask`（psd.rs:15-42） |
| `PsdLayer` | `name`、`kind`、`opacity`（默认 255）、`visible`、`blend`（默认 `*b"norm"`）、`layer_id`、`clipping`、`flags`、`has_user_mask`、`fill_opacity`（`iOpa`）、`sheet_color`（`lclr`）、`protect_flags`（`lspf`）、`extra_tags`（psd.rs:44-87） |
| `PsdLayerKind` | `Image { left, top, width, height, rgba }`、`GroupOpen`（`lsct=1`）、`GroupClosed`（`lsct=2`）、`GroupDivider`（`lsct=3`）（psd.rs:89-96） |

层组的编码规则写在模块注释里：组在**底部**以 `GroupDivider` 开始，中间是组内子层（自底向上），**顶部**以 `GroupOpen`/`GroupClosed` 收口（psd.rs:3-5）。

`write` 的分段顺序（psd.rs:171-267）：

| 序 | 段 | 内容 |
|---|---|---|
| 1 | File Header（26 B） | `8BPS`、版本 1、6 字节保留、4 通道、高/宽、8 位色深、色彩模式 3（RGB） |
| 2 | Color Mode Data | 长度 0 |
| 3 | Image Resources | ResolutionInfo(1005)、可选 AlphaChannelNames(1006)、Guides(1032)、VersionInfo(1057) |
| 4 | Layer & Mask Info | `layers` 为空写 0；否则 layer info 长度 + layer info + 空全局蒙版 |
| 5 | Image Data | PackBits RLE（压缩标记 1）+ 每行长度表 + 数据 |

前置校验很硬：画布 1–30000、图层数 ≤ `i16::MAX`、`composite` 长度必须等于 `w*h*4`（psd.rs:172-198）。单层 4 个通道按 PSD 的 ID 顺序编码：`-1`=A、`0`=R、`1`=G、`2`=B，对应 RGBA 下标 `[3, 0, 1, 2]`（psd.rs:486-493）——写错这个次序会让 Photoshop 里红蓝互换。

### 混合模式映射表

`blend_to_key`（键 → 名称）与 `key_to_blend`（名称 → 键）互逆，未知名称**显式报错**而不是静默取 normal（psd.rs:98-168）：

| PSD 键 | 名称 | PSD 键 | 名称 |
|---|---|---|---|
| `pass` | pass_through | `over` | overlay |
| `norm` | normal | `sLit` | soft_light |
| `diss` | dissolve | `hLit` | hard_light |
| `dark` | darken | `vLit` | vivid_light |
| `mul ` | multiply | `lLit` | linear_light |
| `idiv` | color_burn | `pLit` | pin_light |
| `lbrn` | linear_burn | `hMix` | hard_mix |
| `dkCl` | darker_color | `diff` | difference |
| `lite` | lighten | `smud` | exclusion |
| `scrn` | screen | `fsub` | subtract |
| `div ` | color_dodge | `fdiv` | divide |
| `lddg` | linear_dodge | `hue ` | hue |
| `lgCl` | lighter_color | `sat ` | saturation |
| — | — | `colr` / `lum ` | color / luminosity |

`key_to_blend` 额外接受几种别名（`passthrough`、`mul`、`div`、`dkcl`、`slit`…），先 `trim()` 再小写比较（psd.rs:135-168）。

`read(bytes)` 校验 `8BPS`、版本 1、`depth == 8`、色彩模式 3、`channels >= 3`、尺寸有效（psd.rs:522-545），支持 Raw 与 PackBits RLE；单通道解码上限 `MAX_PLANE_BYTES = 512 MiB` 防畸形文件 OOM（psd.rs:12-13）。测试覆盖多层嵌套组、中文图层名、零尺寸层、`none` 合成、Raw RGB 三通道、DPI/参考线/图层块、蒙版与额外 tag（psd.rs:1143、1207、1265、1314、1360 起的 5 个 `#[test]`）。

## 10. `tomlfmt`：可读 TOML

默认 `toml` 序列化会把对象数组摊成大量 `[[x]]` 段。`tomlfmt::to_string(value, comment)` 改为（crates/vnab-kit/src/tomlfmt.rs:1-28、55-143）：开头把 `comment` 逐行加 `#! ` 前缀；放得进 `WIDTH = 150` 列的值写一行（`inline_within` 带预算，超出立即中止，避免对大子树反复整棵展开）；放不下的数组每项一行，**元素超过 4 个且含表/数组/字符串时行尾加 `# n` 序号**——脚本里的编号就是这个序号；多行内联表用 TOML 1.1 语法；键名不是纯 `[A-Za-z0-9_-]` 时自动加引号（tomlfmt.rs:51-53）。`round_trip` 测试用 40 项、含中文与空数组的结构验证 `toml::from_str` 能读回原值（tomlfmt.rs:158-163）。

## 11. `l2d`：Live2D 命令定义

各引擎的 Live2D 命令完全一样，因此定义在 kit 里，引擎只负责「找包、读字节、回封」（crates/vnab-kit/src/l2d.rs:1-8）：

| 子命令 | 作用 | 输出（工作目录下） |
|---|---|---|
| `export [封包…] [--only 成员]` | 包原样拆开；moc3、JSON 写成 TOML；写信息流 | `model\unpack`、`model\txt`、`model\flow` |
| `import [封包…]` | `model\wk` 的工作稿编回、重新打包并回封 | `model\out`、`archive\out` |
| `info <成员> [--arc 封包]` | 一个包的概览：moc3 版本、各项个数、文件 | — |
| `flow <成员> [--arc 封包] [--param 参数]` | 参数 → 部件/变形器/网格、物理与动作作用的参数 | `model\flow\<封包>\<成员>.toml` |

`L2dCmd` 用 `clap::Subcommand` 派生，中文说明写在 `///` 注释里；`ENGLISH` 表提供英文对照，由 `cli::Tool` 在英文界面整棵替换（l2d.rs:12-76、crates/vnab-kit/src/cli.rs:464-476）。

## 12. `cli.rs`：引擎命令行公共框架

这是 kit 里最大也最重要的文件（1035 行）：引擎只写自己的 `clap` 命令树与英文对照表，其余全部由这里统一处理。

```rust
pub struct Tool {
    pub id: &'static str,                                  // 引擎 id；name() 拼成 "vnab <id>"
    pub parser: fn() -> Command,                           // <Cli as clap::CommandFactory>::command
    pub english: &'static [(&'static str, &'static str)],  // 中文说明 → 英文（比较时忽略空白）
    pub game: (&'static str, &'static str),                // -g 的帮助文案
    pub encodings: (&'static str, &'static str),           // 帮助尾部关于编码的一段
}
```

（crates/vnab-kit/src/cli.rs:20-33）

`Common` 用 clap 的 `global = true` 定义五个全局项：`-g/--game`、`-w/--work`、`-j/--jobs`、`-h/--help`（`ArgAction::Help`）、`-V/--version`（cli.rs:42-61）。

- `-g` 的取值在这里只进 `Option<PathBuf>`；`-g DIR` / `--game DIR` / `-g=DIR` 的兼容由 `vnab_cli::game_arg` 与 clap 共同完成——`vnab::dispatch` 先剥出目录用于识别引擎，再把原始参数交给引擎（crates/vnab-cli/src/lib.rs:74-88、254-262）。
- `Common::run(f)`：指定了 `-j n` 就临时建 `rayon::ThreadPoolBuilder`（`n.max(1)`）并 `install(f)`，否则用全局池（cli.rs:63-74）。全局线程池只能设一次，所以每条命令用自己的。
- 帮助里的用法行会把 `vnab.exe` 换成 `vnab`，中文界面再换掉 `[OPTIONS]`/`<COMMAND>`（cli.rs:287-291）。

| 方法 | 行为 | 代码位置 |
|---|---|---|
| `parse::<C>(args)` | `try_get_matches_from` + `C::from_arg_matches`，**不让 clap 自己退出** | cli.rs:491-495 |
| `open::<C>(args, task)` | 空参数或 `-h/--help/help//?` → 把 `help()` 交给 `task.lines` 并返回 `Ok(None)`；`DisplayVersion`/`DisplayHelp` 同样走 `task`；其它错误换成「未知参数：X」+「用 vnab <id> -h 查看用法」 | cli.rs:497-522 |
| `help()` / `help_of(path)` | 自绘完整帮助（三种用法、全局选项、编码说明、每个子命令及参数）/ 某个子命令的帮助 | cli.rs:564-619 |
| `check(tool, menu)` | **测试期**校验：15 个必备命令齐全、`info` 有 `--all`/`--toml`、无任何别名、两种语言下帮助都列全、英文界面无 CJK 残留、每个菜单项都能解析成真命令 | cli.rs:784-841 |

必备命令清单是跨引擎的一致性契约（cli.rs:746-763）：`info`、`pak list|extract|pack`、`scr export|import`、`msg export|import`、`pic export|convert|import|gallery|viewer`、`save export|import`。`explain`（cli.rs:293-316）把 clap 的 `ErrorKind` 翻成中英说法，其中 `ValueValidation` 保留底层 `source()` 细节——所以 `pak list --count notnum` 的报错里能看到「digit」（测试 cli.rs:1025-1027）。

`InfoArgs` / `InfoFact` / `InfoArchive` / `InfoReport` 是 `info` 命令的公共形状（cli.rs:76-250）：`--toml` 时把完整结构化 TOML 写进 `task.stdout`（始终含全量封包），否则输出 `Pairs` 键值块 + 封包表 `Group`（`--all` 展开）+ 警告 + 合计行；`extra_columns` 允许引擎追加自定义列，表头 `>` 后缀表示右对齐。

其余复用件：`qty`（「69 封包」/「69 archives」，cli.rs:37-40）、`read_encoding`（`auto` → `None`，其余交 `Codepage::parse`，cli.rs:622-625）、`Timer`（cli.rs:627-645）、`size`（重导出 `log::size`）、`Back` + `undecodable[_text]`（三种写回语义，cli.rs:650-689）、`nothing_written`（「N 项失败，什么都没写」）、`game_dirs`（概览开头的游戏目录/工作目录两行）、`viewer`（以 `gui --viewer <游戏目录> [-w …]` spawn 立绘查看器，cli.rs:710-727）。

### 最小接入示例

以下结构取自 `engines/params`（真实实现，可作模板）：

```rust
pub const TOOL: Tool = Tool {
    id: "demo",
    parser: <Cli as clap::CommandFactory>::command,
    english: help::ENGLISH,                          // 中文说明 → 英文
    game: ("游戏目录", "Game directory"),
    encodings: ("编码：cp932 / gbk / utf-8 …", "Encodings: cp932 / gbk / utf-8 …"),
};

#[derive(Parser)]
#[command(about = "vnab demo —— 示例引擎资源工具")]
pub struct Cli {
    #[command(flatten)]
    pub common: Common,            // -g / -w / -j / -h / -V
    #[command(subcommand)]
    pub cmd: Cmd,                  // 引擎自己的子命令树：Info(InfoArgs) / Pak(PakCmd) / …
}

pub fn run(args: &[String], task: &Task) -> Result<()> {
    // open 负责 -h / -V / 解析错误，这三种情况都不会走到下面
    let Some(Cli { common, cmd }) = TOOL.open::<Cli>(args, task)? else { return Ok(()) };
    let mut game = GameCtx::new(common.game.clone(), common.work.clone())?;
    common.run(|| match cmd {
        Cmd::Info(a) => info::info(&mut game, &a, task),
        Cmd::Pak(c) => link::run(&mut game, c, task),
    })
}

// 接到 Engine trait，并在测试里自检
fn run(&self, args: &[String], task: &Task) -> Result<()> { crate::cmd::run(args, task) }
fn help(&self) -> String { crate::cmd::TOOL.help() }
fn menu(&self) -> Vec<MenuEntry> { crate::cmd::menu::entries() }

#[test]
fn command_line() { vnab_kit::cli::check(&TOOL, menu::entries).unwrap(); }
```

（骨架对照 engines/params/src/cmd/mod.rs:31-92、engines/params/src/engine.rs:126-136、engines/params/src/cmd/mod.rs:99-107。）这三块就是接入的全部：帮助/双语/通用选项/退出语义由 `Tool::open` 负责，`Task` 负责输出、进度与取消，`check` 负责「命令齐全、无别名、双语完备、菜单项可执行」。

## 13. `exe\`：从 exe 里静态恢复文件名

整个子目录解决一个具体问题：很多引擎把资源名写死在 `.exe` 里，虚拟路径视图要把这些名字标成「exe 硬编码」（crates/vnab-kit/src/exe/mod.rs:1-7）。原则是**只读文件、不运行、不加载、不写死地址**。

### 13.1 `image`：32 位 PE 静态视图

`Image::parse(bytes)` 的流程（crates/vnab-kit/src/exe/image.rs:37-129）：`headers()` 取映像基址与节表（非 32 位 PE 直接报错）→ 找 RTTI 虚表与导入表 → **迭代最多 8 轮**：整节线性反汇编，只用「到得了的指令」里的 `call` 目标 + 虚表项 + 增量链接的 `jmp` 转跳作函数起点，再用新起点分段重新反汇编，直到起点集合不再变化（不收敛就报「函数起点反复变化」）。代码节里夹着跳转表，所以按函数起点**分段**解码；段数 ≥ 64 时按块并行，顺序严格一致（image.rs:131-183）。函数起点＝直接 `call` 的目标 ∪ RTTI 虚表项（image.rs:3）；判定「到得了」时排除 `ret`/`jmp`/`int3` 之后的对齐填充，避免把跳转表数据解成 `call`（image.rs:48-99）。

| 方法 | 语义 |
|---|---|
| `is_code(va)` / `is_data(va)` / `writable(va)`；`offset(va)` / `va_of(off)` | 地址落在哪类节、是否可写；文件偏移 ↔ 虚拟地址 |
| `u32(va)` / `i32(va)` / `read(va, size)` / `c_string(va)` | 按地址读 |
| `starts()` / `function(ip)` / `function_at(va)` / `index(ip)` | 函数起点、边界与指令下标 |
| `import(slot)` | IAT 项 → `(DLL, 函数名)`，按序号导入的是 `#序号` |
| `vtable_class(vt)` / `vtable_bases(vt)` / `all_vtables()` / `class_writers(class)` | RTTI 类名（去掉 `.?AV` 与 `@@`）与虚表写入点 |
| `data_pointers_to_code()` / `data_refs()` / `find_dwords(pat)` | 数据节里指向代码的指针、被引用的数据地址、按 dword 模式搜索 |

`operands(i)` 返回指令里的立即数与内存位移，用定长栈数组 `Operands` 零堆分配（image.rs:565-615）。

### 13.2 `fake`：测试用的最小 PE 构造器

这个模块带 `#[cfg(test)]`（crates/vnab-kit/src/exe/mod.rs:9-10），**只在测试里编译**，不是产品代码里的「伪造 PE」工具。它手工拼一个最小 32 位 PE：一个 `.text`、一个 `.rdata`、一张导入表（crates/vnab-kit/src/exe/fake.rs:1-2）。

| API | 作用 |
|---|---|
| `Call { dll, func, args }` / `Arg::{Str, K}` | 描述「调一次导入函数，参数是字符串常量或常数」（fake.rs:4-27）；`Call::open(name, wide, disposition)` 生成 `CreateFileA/W`，`disposition` 3 = `OPEN_EXISTING`（读）、2 = `CREATE_ALWAYS`（写） |
| `exe(calls, extra)` | 按 `calls` 依次 `push 参数; call [IAT]`，最后 `ret`；`extra` 原样放进 `.rdata`（fake.rs:166-184） |
| `exe_wrapped(names, extra)` | 让每个名字先经过同一个包装函数（`open(name)` + `ret 4`），验证跨函数摘要（fake.rs:186-219） |
| `packed()` / `exe_after_call(name, noreturn)` | 把 `.text` 的 `SizeOfRawData` 改成 0 / 入口先调会 `RaiseException` 的函数、之后才 `CreateFileA`（fake.rs:221-258） |

### 13.3 `names`：静态数据流分析

模块开宗明义：找的是「字符串常量被代码引用，值一路流到打开/读取函数的名字参数」的那些字符串（crates/vnab-kit/src/exe/names/mod.rs:1-13）。读取函数有两个来源：① 导入的 Win32 / C 运行库函数，语义由 `imports::of` 给出；② 引擎自己的 `Reader { func, input, w, label }`——`func` 是地址、`input` 是哪个输入是名字、`w` 是 1（单字节）或 2（UTF-16）、`label` 是悬停说明里的称呼（mod.rs:33-41）；引擎按特征定位它，不写死地址。

**摘要式执行**（mod.rs:5-9）：每个函数算一份 `Summary`（哪些输入——寄存器、栈参数、它们指向的对象字段——会流到读取函数、往输入所指对象里写了什么名字、返回什么，mod.rs:78-91）；被调函数先算（调用图 SCC 按 DAG 分层，同层可并行，`order_levels` 用迭代版 Tarjan，mod.rs:404-492）；调用处按摘要把实参代进去，所以经包装函数、对象构造的名字也找得到；SCC 内跑两遍收敛，再对「调用时还没有摘要的」补算最多两轮（mod.rs:609-646）。

**取值模型**（`value.rs`）：

| 类型 | 含义 |
|---|---|
| `Loc::{Reg(u8), Arg(i32)}` | 函数入口的输入：寄存器序号（eax=0…edi=7）或入口 esp 之上的栈位置（`Arg(4)` = 第一个栈参数），`Loc::stack(n)` 换算（value.rs:3-30） |
| `Root::{In(Loc), Glob(u32)}` / `Path { root, steps, off }` | 路径起点；「从起点出发，每步取 `[当前+步]` 的 4 字节，最后加 `off`」，`plus`/`load` 构造，`label()` 打印成 `[eax+4]`（value.rs:32-91） |
| `Hole` | 算不出的一段：`Global(addr)`（运行时写入的全局缓冲）、`Module`（`GetModuleFileName`）、`CurDir`、`Format(s)`、`Arg`、`Marker(n)`、`Unknown`（value.rs:93-110） |
| `Part` / `Name` | 名字的一段（文件里的字符串常量 / 已解出的文字 / 某路径所指的名字 / 算不出）与拼接结果；`loose` 表示先后算不出，`built` 是推断出的「把名字装进对象」的函数（value.rs:112-168） |

**结果模型**：`Found { name, complete, tail, strings, site, func, chain, reader, holes, built }`（mod.rs:295-317）与 `Analysis { found, watched, consumers, incomplete }`（mod.rs:353-361）；`Found::detail(exe, at)` 生成悬停说明——哪个程序、字符串在文件偏移/地址多少、在哪个函数的哪条调用链上交给了哪个读取函数、哪些部分无法求值（mod.rs:319-351）。

**渲染规则**（mod.rs:815-894）决定什么算文件名：`complete = !loose && 所有段都 Some`；部分名字把算不出的段渲染成 `…`；只有扩展名的不算（`.sli` 这种是拼在别处的片段）；空缺 ≥ 3 段不算；设备名（`CON`/`NUL`/`COM1`…）不算；部分名字要有一段 ≥ 3 个字母数字且不只是扩展名（`informative`）；`tail` 取最后一段已知路径用于对游戏里的文件，若空缺是目录（当前目录/程序目录/运行时全局），后面直接是带扩展名的相对路径也接受。写进全局的名字由 `Globals::names` 展开（每目标最多 8 种可能、深度 ≤ 3），展不开的成为 `Hole::Global`「运行时写入的全局缓冲」（mod.rs:723-813）。加壳检测 `packed` / `packed_file` 的唯一判据是「可执行节在文件里是空的、虚拟大小 > 0」（mod.rs:965-989）。

### 13.4 `imports`：导入函数语义表

| `Imp` 变体 | 语义 | 例 |
|---|---|---|
| `Sink { arg, w, filter }` | 第 `arg` 个参数是文件名 | `CreateFileW`（arg 0, w 2）、`GetPrivateProfileStringA`（arg 5, w 1）、`fopen`（arg 0，带 `ReadMode(1)`） |
| `Copy` / `Cat` / `Format` | `dst ← src` / `dst` 后接 `src` / 按格式串写 | `lstrcpyA`、`lstrcatA`、`wsprintfA`、`snprintf` |
| `Combine` / `Append` | `a + \ + b` / `dst` 后接 `\` 和 `b` | `PathCombine`、`PathAppend` |
| `Module` / `CurDir` | 程序自身路径 / 当前目录 | `GetModuleFileName`、`GetCurrentDirectory` |

`Filter` 决定「这次调用算不算读」：`NotCreate(位置)`（`CREATE_NEW`/`CREATE_ALWAYS` 是写，不算）、`ReadMode(位置)`（模式串以 `w`/`a` 开头是写）、`Flag(位置, 需要的位)`（`LoadImage` 的 `LR_LOADFROMFILE`、`PlaySound` 的 `SND_FILENAME`）（imports.rs:5-36）。`A`/`W` 后缀在这里被剥掉并记下宽度（imports.rs:40-48、73-76）。

### 13.5 `exec`：单函数的符号执行

模块注释列了它依赖的四条 32 位 x86 固定规律（crates/vnab-kit/src/exe/names/exec.rs:5-11）：栈地址一律记成「相对函数入口 esp 的偏移」，`[esp]` 是返回地址、`[esp+4]` 起是参数；被调函数按自己的 `ret N` 弹栈，导入函数/间接调用后面紧跟 `add esp, N` 的是 cdecl，否则按 stdcall；`ebx/ebp/esi/edi` 调用前后不变、`eax` 是返回值、`ecx/edx` 调用后未知；开头 40 条内把算好的值放进 esp（`xchg eax, esp`、`mov esp, ecx`）的是 `_chkstk`，等价 `sub esp, eax`。

预算写死成常量防止分析时间失控（exec.rs:22-31）：`VISITS = 2`（同一块最多走两遍，条件跳转两边都走）、`STEPS = 60_000`（单函数最多执行多少条指令）、`CAP = 64`（摘要各项上限）、`PARTS = 8`（推断拼接时名字最多几段）、`LONG = 24`（代入调用处后最多几段）。`V` 是执行器的值域：未知、常数、从文件某处读来的字节、指针、字符串结尾位置、两指针之差、字符串长度及其取负（exec.rs:44-59）。字符串拼接有两条路径：导入函数（`strcpy`/`strcat`/`sprintf` 一类）按语义算（`import`，exec.rs:1216）；编译器展开的复制、找结尾循环、`rep movs`、`repne scas` 按指令算（`idiom`/`string_op`，exec.rs:1355、1661）；常量按 4/8/16 字节搬进缓冲也认。

### 13.6 `mod.rs`：程序收集与结果合并

`read(programs, options)` 是全流程入口（crates/vnab-kit/src/exe/mod.rs:189-266），四步：

| 步 | 内容 | 代码位置 |
|---|---|---|
| 1 准备（可并行） | 若原 exe 旁已有 `<原名>.crack.exe` 优先读它并在依据里注明；否则认出支持静态解壳的壳时**在内存里解壳**（不改盘、不执行）；剩余情况按 `at` 偏移切出映像并 `Image::parse`；最后 `names::packed` 判「读不出」 | mod.rs:125-187 |
| 2 构造选项 | 在调用方线程调 `options(&img)`（保持签名不需要 `+ Sync`），可拿到引擎认出的 `Reader` 列表 | mod.rs:200-214 |
| 3 分析（可并行） | `names::analyze(&img, &opts)` | mod.rs:216-230 |
| 4 合并去重 | 按原程序次序，同名取**排在前的**程序那处（小写作键）；「读不出」的项也占位 | mod.rs:232-265 |

配套小函数：`packed_programs(root)` 收集游戏目录这一层「被压缩/加壳」的 `.exe`（mod.rs:65-81）；`with_dlls(root, programs)` 追加「名字出现在某个程序里」的 `.dll`（mod.rs:83-100）；`covers(list, name)` 判断列表里是否已有某文件（`\` 与 `/` 等价、不分大小写，mod.rs:102-108）。

`find_name(exe, name)` / `describe(exe, hit, basis)` 是另一条独立路径：只在字节里找一个**已知**名字（ASCII 与 UTF-16LE 两种写法，前后不能是字母/数字/`_`/`.`，避免 `xstartup.tjs` 命中 `startup.tjs`），返回 `Hit { offset, form }` 并生成「<exe 名> 偏移 0x1A2B3C 处的 UTF-16LE 字符串 — <依据>」（mod.rs:268-325），供「核对某个名字是否写死在 exe 里」使用。

### 13.7 `tests`：覆盖点

`exe\names\tests.rs` 用 `fake` 夹具固定了九类行为（crates/vnab-kit/src/exe/names/tests.rs:1-109）：常量交给 `CreateFileA/W` 能读出、**新建写的 `save.dat` 不算**；经包装函数仍能找到且 `chain.len() == 2`；引擎自带 `Reader` 认得出；`wsprintfA` 拼出的名字 `complete == false`；空可执行节能识别、正常 PE 与 `MZ` 不误报；分隔符折叠/设备名/`informative` 边界；单字节 `krmovie.dll` 当 UTF-16 读返回 `None`；`RaiseException` + `int3` 之后的代码走不到；`mov [0xFFFFFFFC], eax` 不再因 `x += 4` 回绕 OOM。

接入要点归结为三句：二进制头一律走 `bytes::Reader`（数量字段用 `count_u32(min)`）；写盘一律走 `incremental::atomic_write`；加命令一律走 `cli::Tool` + `cli::check`，必备命令清单是硬约束（crates/vnab-kit/src/cli.rs:746-763）。
