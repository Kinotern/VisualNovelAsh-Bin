# vnab-model：Live2D（Cubism）

`vnab-model::live2d` 把 Live2D Cubism 的整条链路做完了：moc3 逐段无损解析、moc3 ⇄ TOML、七种 Cubism JSON ⇄ TOML、包（ZIP）的拆合与重打包、信息流推导、以及运行时的求值 / 绘制。规范之外的东西（哪个 UserData 值表示马赛克、贴图预乘了没有、清单里的贴图名对应包里哪个文件）不进这一层，由引擎插件通过 `Conventions` 和取文件回调传进来。

> 代码位置：`crates/vnab-model/src/live2d/mod.rs`、`crates/vnab-model/src/live2d/moc3.rs`、`crates/vnab-model/src/live2d/raw.rs`、`crates/vnab-model/src/live2d/moc3_toml.rs`

## 1. 支持范围

### 1.1 moc3 版本与字节序

| 文件头版本号 | Cubism 版本 | 段数（已实现的段号个数） | 计数表项数 | 出处 |
| --- | --- | --- | --- | --- |
| 1 | 3.0 | 99 | 23 | `crates/vnab-model/src/live2d/raw.rs:20`、`:573`、`:351-353` |
| 2 | 3.3 | 100（+101 `quad_source`） | 23 | `raw.rs:24`、`:212`、`:573` |
| 3 | 4.0 | 100 | 23 | `raw.rs:23`、`:573` |
| 4 | 4.2 | 135（+102–136） | 32 | `raw.rs:24`、`:213-249`、`:573` |
| ≥5 | — | 报错 | — | `raw.rs:15-16`、`:440` |

版本上限是常量 `VERSION = 4`（`raw.rs:16`），解析时 `ensure!((1..=VERSION).contains(&version))`（`raw.rs:440`）。快路径 `parse_fast` 同样校验版本，只是跳过重序列化比对（`raw.rs:432-435`，测试 `raw.rs:604-606`）。

字节序由文件第 6 个字节的标志决定：0 小端、1 大端，其它值报错（`raw.rs:441-445`）。读写两侧都按这个标志选 `from_le_bytes` / `from_be_bytes`（`raw.rs:446-449`、`:471-478`、`:515`），写出时把标志回写（`raw.rs:519`）。大端文件的往返有测试（`raw.rs:589-593`）。

### 1.2 认得的 JSON 文件族

`Kind` 枚举列全了七种，按文件后缀认、不分大小写（`crates/vnab-model/src/live2d/json_toml.rs:167-200`）：

| `Kind` | 后缀 | 解析成 TOML 时的顶层节 | 出处 |
| --- | --- | --- | --- |
| `Model` | `.model3.json` | `[data]` + 键名照原样 | `json_toml.rs:183`、`:204` |
| `Motion` | `.motion3.json` | 同上，`Curves` 段做点/段结构校验 | `json_toml.rs:184`、`:236-239` |
| `Physics` | `.physics3.json` | 同上 | `json_toml.rs:185` |
| `Pose` | `.pose3.json` | 同上 | `json_toml.rs:186` |
| `Expression` | `.exp3.json` | 同上 | `json_toml.rs:187` |
| `UserData` | `.userdata3.json` | 同上 | `json_toml.rs:188` |
| `DisplayInfo` | `.cdi3.json` | 同上 | `json_toml.rs:189` |

后缀是 `.json` 但不属于这七种的，包层面直接报错（`crates/vnab-model/src/live2d/package.rs:46`）。

## 2. `moc3.rs` / `raw.rs`：段结构

### 2.1 文件布局

moc3 的排法在 `raw.rs` 头部写得很细（`raw.rs:1-11`），可核对的部分如下：

| 区域 | 偏移 / 大小 | 出处 |
| --- | --- | --- |
| 头 | 64 字节：`MOC3`、版本、字节序标志，其余 0 | `raw.rs:3`、`:516-519` |
| 段表 | 偏移 64 起 160 项，每项 4 字节（按文件字节序） | `raw.rs:32`、`:450`、`:556-560` |
| 段表之后 | 到 `0x7C0` 全是 0（Core 给段表留了 `0x780` 字节） | `raw.rs:29-30` |
| 各段 | 从 `0x7C0` 起按段号依次排 | `raw.rs:30`、`:520-554` |
| 对齐 | 普通段 64 字节，字符串段（`Elem::Id`）8 字节 | `raw.rs:359-362` |
| 段落尾部 | 补 0 到 64 的整数倍 | `raw.rs:555` |
| 运行区 | `Elem::Runtime`，8 字节一项，文件里全是 0 | `raw.rs:48-49`、`:551` |
| 字符串 | UTF-8、`\0` 结尾、其余补 0，最长 63 字节 | `raw.rs:546-548` |

第 0 段是计数表（32 项），第 1 段是画布（5 个 f32 + 1 字节标志，共 64 字节），这两段是特例（`raw.rs:87`、`:526-535`）。

### 2.2 段表（`SLOTS`：135 项，段号 2–136）

| 段号 | 组（`GROUPS` 项） | 字段 | 元素 | 起始版本 |
| --- | --- | --- | --- | --- |
| 2–9 | `parts` | `runtime`、`id`、`keyform_binding`、`keyform_begin`、`keyform_count`、`visible`、`enabled`、`parent_part` | Runtime / Id / I32 / Bool | 1 |
| 10–18 | `deformers` | `runtime`、`id`、`keyform_binding`、`visible`、`enabled`、`parent_part`、`parent_deformer`、`type`、`specific_index` | 含 `Enum["warp","rotation"]` | 1 |
| 19–24 | `warp_deformers` | `keyform_binding`、`begin`、`count`、`vertex_count`、`rows`、`columns` | I32 | 1 |
| 25–28 | `rotation_deformers` | `keyform_binding`、`begin`、`count`、`base_angle` | I32 / F32 | 1 |
| 29–48 | `art_meshes` | 4×`runtime`、`id`、`keyform_binding`、`begin`、`count`、`visible`、`enabled`、`parent_part`、`parent_deformer`、`texture`、`flags`、`vertex_count`、`uv_begin`、`position_index_begin/count`、`mask_begin/count` | `Flags` 是 1 字节 | 1 |
| 49–57 | `parameters` | `runtime`、`id`、`max`、`min`、`default`、`repeat`、`decimal_places`、`binding_begin/count` | F32 / Bool / I32 | 1 |
| 58 | `part_keyforms` | `draw_order` | F32 | 1 |
| 59–60 | `warp_deformer_keyforms` | `opacity`、`position_begin` | F32 / I32 | 1 |
| 61–67 | `rotation_deformer_keyforms` | `opacity`、`angle`、`origin_x`、`origin_y`、`scale`、`reflect_x`、`reflect_y` | F32 / Bool | 1 |
| 68–70 | `art_mesh_keyforms` | `opacity`、`draw_order`、`position_begin` | F32 / I32 | 1 |
| 71 | `keyform_positions` | `value`（x、y 交替） | F32 | 1 |
| 72 | `keyform_binding_indices` | `parameter_binding` | I32 | 1 |
| 73–74 | `keyform_bindings` | `begin`、`count` | I32 | 1 |
| 75–76 | `parameter_bindings` | `key_begin`、`key_count` | I32 | 1 |
| 77 | `keys` | `value` | F32 | 1 |
| 78 | `uvs` | `value`（u、v 交替） | F32 | 1 |
| 79 | `position_indices` | `value` | U16 | 1 |
| 80 | `drawable_masks` | `value`（-1 为空项） | I32 | 1 |
| 81–85 | `draw_order_groups` | `object_begin/count/total_count`、`maximum_draw_order`、`minimum_draw_order` | I32 | 1 |
| 86–88 | `draw_order_group_objects` | `type`、`index`、`self_group` | `Enum["art_mesh","part"]` | 1 |
| 89–97 | `glues` | `runtime`、`id`、`keyform_binding`、`begin`、`count`、`art_mesh_a/b`、`info_begin/count` | I32 / Id | 1 |
| 98–99 | `glue_info` | `weight`、`position_index` | F32 / U16 | 1 |
| 100 | `glue_keyforms` | `intensity` | F32 | 1 |
| 101 | `warp_deformers` | `quad_source`（格子里按双线性，否则两个三角形） | Bool | 2 |
| 102–103 | `parameters` | `runtime2`、`key_begin`、`key_count` | Runtime / I32 | 4 |
| 104–106 | `warp/rotation/art_mesh` | `color_begin` | I32 | 4 |
| 107–112 | `keyform_multiply_colors` / `keyform_screen_colors` | `r`、`g`、`b` 各三支 | F32 | 4 |
| 113–115 | `parameters` | `type`、`blend_shape_binding_begin/count` | `Enum["normal","blend_shape"]` | 4 |
| 116–118 | `blend_shape_parameter_bindings` | `key_begin`、`key_count`、`base_key_index` | I32 | 4 |
| 119–122 | `blend_shape_keyform_bindings` | `parameter_binding`、`keyform_begin/count`、`constraint_begin/count` | I32 | 4 |
| 123–128 | `blend_shape_warp_deformers` / `..._art_meshes` | `target`、`binding_begin`、`binding_count` | I32 | 4 |
| 129 | `blend_shape_constraint_indices` | `constraint` | I32 | 4 |
| 130–132 | `blend_shape_constraints` | `parameter`、`value_begin/count` | I32 | 4 |
| 133–135 | `blend_shape_constraint_values` | `key`、`weight` | F32 | 4 |

出处：整个表就是 `raw.rs:88-249` 的 `SLOTS` 常量；组名表是 `raw.rs:252-285` 的 `GROUPS`。段表是照 `krkrlive2d.dll` 里 Cubism Core 换字节序（`0x1004B0D0`）与把段表换成指针（`0x10048130`）的两段代码反推出来的，这一点写在 `raw.rs:5-6`。

### 2.3 一致性检查

`Moc3::check` 相当于 Core 的 `csmHasMocConsistency`（`crates/vnab-model/src/live2d/moc3.rs:451-453`）：所有下标、范围、父子先后、枚举值、关键形个数都核对。可核对的具体项包括：十个开关字段只能取 0/1（`moc3.rs:461-477`）、网格标志只有低 4 位认得（`:478-480`）、参数键范围在 `key_values` 之内（`:481-483`）。检查通过后，求值与绘制直接按下标取，不再兜底（`moc3.rs:4`）。

`Ranges::get` 有一处细节：`count == 0` 时返回空范围，因为文件里的空范围起点可以写成 `-1`（`moc3.rs:33-42`）。

### 2.4 两条解析路径

| 入口 | 做不做 `write()` 往返比对 | 用在哪 | 出处 |
| --- | --- | --- | --- |
| `Raw::parse` / `Moc3::parse` | 做（逐字节） | 编辑、导出、包重打包 | `raw.rs:428-430`、`moc3.rs:255-257` |
| `Raw::parse_fast` / `Moc3::parse_fast` | 不做（仍做完整 `check`） | 只读预览与分析 | `raw.rs:432-435`、`moc3.rs:260-262` |

## 3. `moc3_toml.rs`：无损 TOML 往返靠什么保证

这是全文最值得盯的一节，因为「逐字节一致」不是靠小心，是靠**四道互相独立的闸**。

### 3.1 闸一：读的时候就把「照 Cubism 排法写一遍」比对过

`Raw::parse_inner(b, verify_roundtrip = true)` 在解析成功后立刻 `raw.write()`，再与原文件逐字节比（`raw.rs:492-501`）。不同就报错，并指出**最接近**的那个段名（`:496-499`）：

```rust
let again = raw.write()?;
if again != b {
    let at = again.iter().zip(b).position(|(x, y)| x != y)...;
    let near = (2..TABLE).filter(|n| present(version, *n)).filter(|n| offset(*n).is_ok_and(|o| o <= at)).max();
    let what = near.and_then(slot).map_or_else(|| "header".to_owned(), |s| format!("{}.{}", GROUPS[s.group], s.field));
    bail!("MOC3: the layout differs from the Cubism layout at byte {at} (near {what}; ...)");
}
```

也就是说：**能被 TOML 导出流程接受的 moc3，其段表、对齐、补 0、运行区、字符串尾部 0 都已经证明与写回算法一一对应**。这条解析路径是靠 86 个真实模型逐字节核对出来的（`raw.rs:8-11`）。

### 3.2 闸二：浮点按位模式保真

`float(x)` 要写出「读回来位模式不变」的最短文本（`crates/vnab-model/src/live2d/moc3_toml.rs:24-37`）：先 `format!("{x:?}")`，把文本解析成 `f64` 再转回 `f32` 比 `to_bits()`；不一样就退到 `f64` 的完整写法。`nan` / `inf` / `-inf` 单独处理，非规范 NaN 直接报错（`:26-31`）。测试逐值验证了 `0.1`、`-0.0`、`1e-30`、`3.4e38`、`MIN_POSITIVE`、`1e-45`、`16777217.0`：全部位模式不变（`:566-577`）。

读回来那一侧也有对应约束：TOML 的整数只有在「能精确表示为 f32」时才接受，`i64::MAX` 和 `16777217` 都报错（`moc3_toml.rs:362-372`，测试 `:573-576`）。

### 3.3 闸三：字段集合严格闭合

- 写：字段名直接用 `raw::SLOTS` 里的段名，下标与 `*_begin` / `*_count` 照文件原样，运行区（文件里是 0）不写（`moc3_toml.rs:5-6`、`:59-70`）。网格的 `flags` 拆成 `blend` / `double_sided` / `inverted_mask` 三个字段（`:92-101`）。
- 读：`exactly` 逐表核对「多了什么、少了什么」都报错（`moc3_toml.rs:382-388`）；不认识的顶层节也报错（`:466-469`）；组里的项数就是计数表的个数（`:9`）。
- 布尔只能写 `true` / `false`，种类只能写名字（`:76-83`、`:414-418`）；名字最长 63 字节且不能含 NUL（`:421-425`）。

### 3.4 闸四：导出时再编一遍、再比一次

`package::to_text` 导出 moc3 的 TOML 之后，立刻 `from_toml` 再 `write()`，与原字节比，不一样就报错（`crates/vnab-model/src/live2d/package.rs:67-79`）。工作目录流程里还有第二条同样的闸（`crates/vnab-model/src/live2d/work.rs:111-117`）。

### 3.5 TOML 文本形状

| 组类别 | 写法 | 出处 |
| --- | --- | --- |
| `TABLES = [0,1,2,3,4,5,18,20]`（部件、变形器、弯曲/旋转变形器、网格、参数、绘制次序组、胶合） | `[[组]]`，一项一张表 | `moc3_toml.rs:19`、`:293-317` |
| 只有一个字段的组（如 `keyform_positions`） | `[组]` 下 `values = [ … ]`，按所属对象分行、一行最多 8 个 | `moc3_toml.rs:321-339` |
| 其它多字段组 | `[组]` 下 `rows = [ { … }, … ]` | `moc3_toml.rs:340-354` |
| 注释 | `#!` 头 + 每组一条 `#! —— 组名：个数` + 每项 `# 名字`，回编时忽略 | `moc3_toml.rs:274`、`:291-295`、`:103-244` |

注释信息不是装饰：`Notes` 会反查「这一项从哪开始属于谁」（部件名、变形器名、参数绑定的参数名、关键形绑定涉及的参数用 ` × ` 连起来）（`moc3_toml.rs:111-243`）。注释里的换行会被转义成 `\n`，否则会破坏 TOML 结构（`:265-267`，测试 `:580-589`）。

## 4. 磁盘 ↔ 内存 ↔ TOML

```mermaid
flowchart TB
  subgraph DISK["磁盘 / 包内成员"]
    Z["model3.json + *.moc3 + *.motion3.json<br/>+ 贴图 + 声音（ZIP 条目）"]
    TXT["model\\txt\\...\\*.toml（原稿）"]
    WK["model\\wk\\...\\*.toml（工作稿）"]
    OUT["model\\out\\...（编回的包）"]
  end
  subgraph MEM["内存模型"]
    RAW["raw::Raw<br/>逐段 Column（无损）"]
    MOC["moc3::Moc3<br/>求值用的各表"]
    PKG["package::Package&lt;B&gt;<br/>Zip + 字节缓冲"]
    FLOW["flow::Flow<br/>参数 → 变形器 → 网格"]
  end
  subgraph TOML["可编辑 TOML"]
    MT["moc3_toml::to_toml/from_toml"]
    JT["json_toml::to_toml/from_toml<br/>（7 种 Cubism JSON）"]
    FT["flow::Flow::to_toml<br/>（只读，不读回）"]
  end
  Z -->|"Package::open_bytes<br/>package.rs:158-160"| PKG
  PKG -->|"read"| RAW
  RAW -->|"moc3_toml::to_toml"| MT
  RAW -->|"Moc3::from_raw_owned<br/>moc3.rs:265"| MOC
  MT -->|"from_toml + write"| RAW
  RAW -->|"write()"| Z
  PKG -->|"json_toml::to_toml"| JT
  JT -->|"from_toml"| PKG
  MOC -->|"flow::of_moc<br/>flow.rs:149"| FLOW
  FLOW --> FT
  MT -->|"work::export<br/>work.rs:86-108"| TXT
  TXT -->|"work::import<br/>work.rs:176-260"| WK
  WK -->|"Package::rebuild_with_ops<br/>package.rs:274"| OUT
```

`work.rs` 的目录约定（`crates/vnab-model/src/live2d/work.rs:3-11`）：

```
model\unpack\<封包>\<成员>\<包里的文件>     原样拆开（JSON、moc3、贴图、声音……）
model\txt\<封包>\<成员>\<包里的文件>.toml   moc3、JSON 的 TOML 原稿（重新导出覆盖）
model\wk\<封包>\<成员>\<包里的文件>.toml   工作稿：编回读这里（没有的从 txt 复制，已有的不覆盖）
model\out\<封包>\<成员>                     编回的包（未封包；引擎另外回封到 archive\out）
model\flow\<封包>\<成员>.toml               信息流（只供查看）
```

路径不是硬编码字符串，而是 `Member` 的四个方法：`unpack` / `txt` / `wk` / `out` / `flow`（`work.rs:44-64`），由 `workplace::MODEL_UNPACK`、`Text::Model.txt()`、`Text::Model.wk()`、`workplace::MODEL_OUT`、`workplace::MODEL_FLOW` 拼出来。

## 5. `model.rs`：运行时模型与求值顺序

`model.rs` 头部把顺序写死了，并且声明「按 Cubism Core（版本 4 的 `csmUpdateModel`）的步骤」（`crates/vnab-model/src/live2d/model.rs:1-5`）：

| 步 | 做什么 | 出处 |
| --- | --- | --- |
| 1 | 参数限位（用到参数表的 `min`/`max`/`default`） | `model.rs:285-295`（`parameter`） |
| 2 | 参数绑定找键（超出键范围的不显示） | `model.rs:265-284`（`search`）、`:73-116`（`find` / `find_blend`） |
| 3 | 关键形的权重 | `model.rs:296-326`（`combine`） |
| 4 | 插值 | `model.rs:118-125`（`piecewise`）、`:378-418`（`interpolate`） |
| 5 | 变形器从上往下 | `model.rs:419-…`（`attach`，父→子） |
| 6 | 网格 | `model.rs:332-344`（`keyform_points`）、`:573-583`（`triangles`） |
| 7 | 胶合 | `model.rs:584-605`（`glue`） |
| 8 | 绘制次序 | `model.rs:606-…`（`draw_orders`） |

主入口是 `update(m: &Moc3, pose: &Pose) -> Result<Vec<Drawable>>`（`model.rs:159`）。输出 `Drawable` 是「一张网格这一刻的样子」：`visible`、`points`（画布单位，y 向下）、`opacity`、`order`、`multiply`、`screen`（`model.rs:11-21`）。输入 `Pose` 是参数数组 + 部件不透明度数组 + 整体不透明度（`model.rs:23-30`）。

## 6. `motion.rs` / `expression.rs` / `flow.rs`：求值顺序

### 6.1 `motion.rs`：曲线

`motion3.json` 被解析成 `Motion`（`Meta` 的 `Duration`/`Fps`/`Loop`/`AreBeziersRestricted`/淡入淡出/各种计数）+ 一组 `Curve`（`crates/vnab-model/src/live2d/motion.rs:99-114`）。曲线管三类目标，`Model` 只认 `Opacity` / `EyeBlink` / `LipSync` 三个 id，其它 id 报错（`motion.rs:84-88`、`:154-160`）。

分段只有四种：0 线性（1 点）、1 贝塞尔（3 点）、2 阶梯、3 反阶梯（`motion.rs:167-173`）。求值：`time` 落在哪一段就交给那一段（`motion.rs:184-194`）；段内线性插值走 `a[1] + (b[1]-a[1])*t`，贝塞尔先解三次贝塞尔的 x（除非 `AreBeziersRestricted`，那样直接用归一化 `t`）（`motion.rs:203-213`、`:219-…`）。

### 6.2 求值顺序（`mod.rs`）

`Model::pose(Option<(&Motion, f32)>)` 的顺序（`crates/vnab-model/src/live2d/mod.rs:1008-1035`）：

1. 取模型默认值（`Pose::new`）。
2. `pose3.json` 互斥组：每组第一个部件的「同名参数」设 1、其余 0（`mod.rs:1017-1025`）。
3. 有动作时逐曲线采样写参数与部件不透明度（`evaluate_motion`）。
4. 动作里 `Model` 目标的 `Opacity` 直接当整体不透明度（`mod.rs:1028-1030`）。
5. 没有动作时按互斥组刷新部件显隐（`apply_pose_groups`，`mod.rs:994-1006`、`:1032`）。

`evaluate_motion` 内部的细节值得单列（`mod.rs:1061-1112`）：先一次性采样全部曲线；`EyeBlink` 对属于 `EyeBlink` 组的参数**乘**、`LipSync` **加**；没被任何曲线写过的组内参数直接取组的值；最后再套一次互斥组（`:1100-1111`）。

表情是另一条独立的写参数路径：`apply_expression` 按 `Add` / `Multiply` / `Overwrite` 三种叠加方式写参数，最后按模型参数的上下限钳制（`mod.rs:1114-1130`）。`exp3.json` 侧的 `Blend` 缺省是 `Add`，不认识的写法则报错（`crates/vnab-model/src/live2d/expression.rs:8-13`、`:66-71`）。

### 6.3 `flow.rs`：信息流

`Flow` 是「谁影响谁」的静态推导（`crates/vnab-model/src/live2d/flow.rs:95-111`），四个入口按可复用程度递增：

| 入口 | 需要什么 | 产出的差别 | 出处 |
| --- | --- | --- | --- |
| `of_moc(&Moc3)` | 只有 moc3 | 参数 / 变形器 / 网格三条线 | `flow.rs:149` |
| `of_package(&Package)` | 整个包 | 以上 + 物理 + 动作 + 表情 + 姿势 + 参数组 + 命中区 + UserData | `flow.rs:566` |
| `of_loaded(&Package, &Moc3)` | 复用已解的 moc3 | 同上，省一次 moc3 解析 | `flow.rs:576` |
| `of_loaded_with_drivers(...)` | 复用 moc3 + 动作 + 表情实例 | 同上，省二次解析 | `flow.rs:583` |

`Flow::to_toml` 明确标注「只供查看、查找，不读回」（`flow.rs:771-772`），所以它不在无损往返的契约内。

## 7. `package.rs` / `work.rs`：包与工作目录

### 7.1 包内成员分四类

`FileKind::of(name)` 按文件名分（`package.rs:39-48`）：`.moc3` → `Moc3`；认得的那七种 JSON → `Json(Kind)`；`.ktx` / `.png` → `Texture`；其余（声音等）→ `Other`。扩展名是 `.json` 但不是那七种的报错。

| 类别 | 导出时 | 编回时 | 出处 |
| --- | --- | --- | --- |
| `Moc3` | 导成 `<文件>.toml`，并做无损往返校验 | TOML → `Raw` → `Moc3::from_raw` 一致性检查 → `write()` | `package.rs:67-79`、`:82-92` |
| `Json(_)` | 导成 `<文件>.toml` | TOML → JSON 字节 | `package.rs:76`、`:89` |
| `Texture` | 不进 TOML（走图片流程 `replace_textures`） | 同 | `package.rs:77`、`:285` |
| `Other` | 原样 | 原样 | `package.rs:77` |

### 7.2 重打包的要求

`Package::rebuild_with_ops` 只把**内容真的变了**的文件换掉：没变的连同本地头与压缩数据逐字节照旧；换掉的按原来的压缩方式重写，CRC、长度、位置跟着改（`package.rs:8`、`:269`、`:274`）。工作稿里意外多出来的「文本类成员」会被当成删除（`work.rs:246-251`），编回后与原包完全相同就返回 `Built::Same` 而不写盘（`work.rs:253-256`）。

`work::export` 的做法是「先在内存里全部验证并生成，全部成功后再批量写盘」（`work.rs:85-108`），避免半途失败留下改了一半的目录。

## 8. JSON 层的两个特殊约定

- **`json.rs` 保留数字原文与键次序**：`Json::Num(String)` 而不是 `f64`，因为 `60.0` 和 `60` 在 Cubism 排版里不一样（`crates/vnab-model/src/live2d/json.rs:9-18`）；`Style` 记住 BOM、LF/CRLF、末尾换行（`:20-26`）。解析器拒绝重复键（`:125`）与超过 128 层的嵌套（`:113`）。
- **`json_toml::to_toml` 的「零数据丢失」是双保险**：先走逐字节快路径；仅当只在空白、缩进或键序上与 Cubism 排版不同时，才回退到 `serde_json::Value` 语义等值校验，语义不等就报错（`crates/vnab-model/src/live2d/json_toml.rs:415-439`）。另外 `meta_problems` 会核对 JSON 里 `Meta.*` 声明的计数与内容实际是否一致，不一致只记提醒不改文件（`json_toml.rs:519`、`work.rs:195-199`）。
