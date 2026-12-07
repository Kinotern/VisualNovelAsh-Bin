# vnab-model：图像与纹理

`vnab-model` 里与引擎无关的二维图像部分由四个模块组成：`texture.rs`（KTX 容器、BC 块解码、mip 金字塔、改图后编回）、`raster.rs`（网格软件光栅化与合成）、`bcn.rs`（BC 块压缩编码）、`zip.rs`（自带 ZIP 读写，供 Live2D 打包）。这一层不认识任何具体引擎，只处理「一堆已经预乘好的贴图 + 一堆三角形」。

> 代码位置：`crates/vnab-model/src/texture.rs`、`crates/vnab-model/src/raster.rs`、`crates/vnab-model/src/bcn.rs`、`crates/vnab-model/src/zip.rs`

## 1. 模块分工

`lib.rs` 的模块声明把这四件事讲得很清楚（`crates/vnab-model/src/lib.rs:3-7`）：`raster` 是软件光栅化（透明度、混合、遮罩、乘色/屏幕色），`texture` 是贴图（KTX 容器、BC1–BC7、RGBA8）与各级缩小，`bcn` 是块压缩的**编码**，`zip` 是 Live2D 的 ZIP 打包。

| 模块 | 对外主类型 | 主要入口 | 依赖 |
| --- | --- | --- | --- |
| `texture` | `Image`、`KtxHeader`、`Texture` | `decode_ktx` / `decode_ktx_skip` / `encode_ktx_like` / `Texture::from_ktx` | `bcdec_rs`（解块）、`crate::bcn`（编块）、`rayon` |
| `raster` | `Blend`、`Draw` | `render` | `crate::texture::{Image, Texture}`、`rayon` |
| `bcn` | `Block = [[u8;4];16]` | `bc1` / `bc2` / `bc3` / `bc7` | 无外部依赖 |
| `zip` | `Entry`、`Zip` | `parse` / `parse_tail` / `read` / `rebuild` / `rebuild_with_ops` | `flate2` |

## 2. `texture.rs`：KTX 1 容器与「喂给 GUI 的那条路」

### 2.1 数据结构

`Image` 是最朴素的 RGBA8 位图（`crates/vnab-model/src/texture.rs:9-14`）；`KtxHeader` 把 KTX 1 的 12 个 u32 字段全部暴露出来，包含 `big_endian`（`:26-40`）。`Texture` 是绘制用的形态：**各级都是预乘 RGBA**，并保留原图尺寸（`:461-467`）。

| 类型 | 字段要点 | 出处 |
| --- | --- | --- |
| `Image` | `width`、`height`、`rgba`（直通 RGBA8） | `texture.rs:10-14` |
| `KtxHeader` | `big_endian`、`gl_type`、`gl_format`、`gl_internal_format`、`gl_base_internal_format`、`width`、`height`、`depth`、`array_elements`、`faces`、`mipmaps`、`kv_len` | `texture.rs:26-40` |
| `Texture` | `levels: Vec<Image>`、`width`、`height`（原尺寸） | `texture.rs:461-467` |

### 2.2 格式枚举：认得哪几种

`format_name` 决定界面上写什么（`texture.rs:92-101`），`decode_ktx_inner` 的 `match` 决定真能解哪几种（`texture.rs:333-351`），`encode_ktx_like` 的 `match` 决定能编回哪几种（`texture.rs:376-387`）。

| `glInternalFormat` | 名字 | 块字节 | 解码 | 编码（写回） |
| --- | --- | --- | --- | --- |
| `0x83F0` | BC1（`GL_COMPRESSED_RGB_S3TC_DXT1`） | 8 | `bcdec_rs::bc1`，随后把 A 强制写成 255 | `bcn::bc1(b, false)` |
| `0x83F1` | BC1（RGBA 变体，三色模式可透明） | 8 | `bcdec_rs::bc1` | `bcn::bc1(b, true)` |
| `0x83F2` | BC2（DXT3） | 16 | `bcdec_rs::bc2` | `bcn::bc2` |
| `0x83F3` | BC3（DXT5） | 16 | `bcdec_rs::bc3` | `bcn::bc3` |
| `0x8E8C` / `0x8E8D` | BC7（UNORM / SRGB_ALPHA） | 16 | `bcdec_rs::bc7` | `bcn::bc7` |
| `0x1908` / `0x8058` / `0x8C43` | RGBA8 | — | 直拷，但要求 `glType == 0x1401` 且 `glFormat == 0x1908`、长度恰为 `w*h*4` | `img.rgba.clone()` |

出处：解码分支 `crates/vnab-model/src/texture.rs:333-351`，编码分支 `:376-387`。

BC1 的两种内部格式行为不同，这一点有测试兜着：`0x83F1` 的三色模式里索引 3 是「透明的黑」，`0x83F0` 解出来是不透明的黑（`texture.rs:334-339`，测试 `:733-738`）。

### 2.3 通道

- 内存里永远是 RGBA8 四通道，没有单通道 / 双通道 / 索引色路径（`Image` 只有 `rgba` 一个缓冲，`texture.rs:10-14`）。
- `Texture` 各级都是**预乘**的：`Texture::new(img, straight, skip)` 里 `straight = true` 表示原图没预乘，需要就地预乘（`texture.rs:471-474`、`:494-497`）；`premultiply` 按每块 4096 像素分块并行，`a == 255` 跳过、`a == 0` 置黑（`:562-586`）。
- `sample` 返回的是 0–1 的预乘 RGBA（`texture.rs:508-529`），`sample_alpha` 是只取 A 通道的快路径，专供遮罩光栅化（`:533-551`）。
- 反预乘只发生在最后一步：`raster::render` 出图时按 `p[k] / a` 除回去（`raster.rs:420-430`）。

### 2.4 mip 各级（缩小）

| 环节 | 行为 | 出处 |
| --- | --- | --- |
| 头里级数 | `KtxHeader.mipmaps`，0 表示「自动 / 1 级」 | `texture.rs:57`、`:213` |
| 跳级解码 | `decode_ktx_skip(b, skip)`：走一遍长度字段到目标层再解，不先解最大层 | `texture.rs:297-299`、`:317-332` |
| `Texture::from_ktx` | `skip > 0` 且 KTX 自带多级时直接跳到对应层级解码，仍保留原尺寸 | `texture.rs:478-481` |
| 跳过的高分辨率级 | `from_base` 里继续按 `min_side = 16` 折半，记实际跳过数 | `texture.rs:486-490`、`:479` |
| 自建金字塔 | 只要当前级两边都 > 16 就再 `half()` 一级 | `texture.rs:500-502` |
| 采样级别选择 | `level(step)`：按 `log2(step)` 四舍五入，`step <= 1.5` 用第 0 级 | `texture.rs:554-558` |
| 单趟合缩 | `downsample_pow2`：一次 `2^k × 2^k` 盒式缩，顺带融合预乘 | `texture.rs:589-675` |
| 折半 | `half`：1px 维度钳制到末行/末列，避免除 2 变暗 | `texture.rs:678-706` |

`texture.rs:794-800` 的测试专门验证非方 1px 贴图缩小时不变暗（8×1 缩成 4×1 后颜色仍是原值）。

### 2.5 改图之后编回原来的 KTX

`encode_ktx_like(img, old)` 的契约是：头的 64 字节与键值段原样照抄，格式、级数照旧，尺寸必须一致，各级从新图每次缩一半（2×2 平均）重新编（`texture.rs:357-401`）。它先走一遍原文件的各级长度字段并要求「正好到文件尾」（`:369-374`），然后从第 0 级开始，每级 `encode` 后写 `长度 + 数据` 并补到 4 字节（`:389-399`）。

块编码走 `compress`：按 4×4 切块，边上不满的块重复最后一行 / 列，整块缓冲预分配、按行 `par_chunks_mut` 并行，无逐块堆分配（`texture.rs:404-422`）。

### 2.6 交给 GUI 的路径

有两条，互不复用：

1. **当「一张图」看**：`decode_ktx` → `Image`，被宿主直接折成 GUI 的帧。`vnab-gui/src/model.rs:504-506` 在魔数命中 KTX 时调 `vnab_model::texture::decode_ktx`，把结果包成 `Frame { width, height, channels: 4, pixels: rgba, delay_ms: 0 }`。
2. **当「绘制用贴图」看**：`Texture::from_ktx` → 预乘 + 多级，由 Live2D 预览器并行加载。`vnab-gui/src/preview/live2d.rs:196` 调 `model.load_textures_par(...)`，其内部对每个 KTX 走 `Texture::from_ktx`（`crates/vnab-model/src/live2d/mod.rs:969-983`）。

元数据检视是第三条独立入口：`inspect_ktx` 产 `InspectReport`（`texture.rs:153-288`），由 `vnab-media` 的 `inspect_media` 或引擎侧直接调用（`engines/krkr/src/browse/content.rs:367`）。

```mermaid
flowchart LR
  KTX["KTX1 字节"] --> H["ktx_header / ktx_info<br/>texture.rs:43 / :74"]
  KTX --> D["decode_ktx_inner<br/>texture.rs:301"]
  D -->|"BC1-3/7"| BLK["blocks + bcdec_rs<br/>texture.rs:440"]
  D -->|"RGBA8"| RAW["直拷"]
  BLK --> IMG["Image"]
  RAW --> IMG
  IMG --> F["GUI Frame（channels=4）<br/>vnab-gui/src/model.rs:506"]
  IMG --> T["Texture::from_base<br/>texture.rs:483"]
  T --> LV["levels：预乘 + 逐级 half<br/>texture.rs:499-502"]
  LV --> RAS["raster::render<br/>raster.rs:372"]
  RAS --> OUT["Image（反预乘）<br/>raster.rs:419-430"]
  IMG --> ENC["encode_ktx_like<br/>texture.rs:357"]
  ENC --> KTX2["同格式 KTX1 字节"]
```

## 3. `raster.rs`：位图与合成

### 3.1 `Draw`：一次绘制要什么

`Draw` 是引擎与光栅化器之间唯一的接口（`crates/vnab-model/src/raster.rs:27-46`）：

| 字段 | 含义 | 出处 |
| --- | --- | --- |
| `points` / `uvs` / `indices` | 顶点（像素坐标）、贴图坐标（0–1，左上原点）、三角形索引 `u16` | `raster.rs:29-31` |
| `texture` | 贴图下标（越界是错误，不是跳过） | `raster.rs:32`、`:84` |
| `opacity` | 整体不透明度 | `raster.rs:33` |
| `multiply` / `screen` | 乘色、屏幕色（3 通道） | `raster.rs:35-36` |
| `blend` | `Blend` 五选一 | `raster.rs:37` |
| `masks` | 遮罩组：`(若干 draw 下标, 是否反相)`，各组之间相乘 | `raster.rs:39` |
| `hidden` | 只当遮罩，自己不画 | `raster.rs:41` |
| `mosaic` | 不画贴图，把下面已画好的打成这么大（像素）的马赛克 | `raster.rs:43` |
| `cull` | 只画正面 | `raster.rs:45` |

### 3.2 求值顺序

1. `check` 逐条核对：索引数是 3 的倍数、索引不越顶点、坐标有限、`opacity`/`mosaic` 有限且非负、贴图下标在范围内、遮罩下标在范围内（`raster.rs:75-92`）。**下标不对是错误，不是少画**（测试 `:481-486`）。
2. 帧级去重遮罩列表，给每组分配整数槽位（`raster.rs:379-398`），避免每段每绘制线性比 `Vec<usize>`。
3. `prepare` 把每次绘制的三角形摊平：算面积、退化（面积 0）跳过、`cull` 时背面跳过、统一成正向、按 UV 面积比选 mip 级（`raster.rs:94-129`，级选择在 `:115-120`）。
4. 按行分段并行：`base_band = div_ceil(h, threads*2).max(BAND=32)`，有马赛克时把 band 向上取整到马赛克格子的整数倍，保证格子不跨段（`raster.rs:49`、`:399-409`）。
5. 每段里按 `draws` 原次序逐个 `Band::draw`，遮罩惰性求值并按槽缓存（`raster.rs:411-418`、`:231-240`）。
6. 全帧结束后统一反预乘成 RGBA8（`raster.rs:420-430`）。

### 3.3 `fill`：像素覆盖

`fill` 是唯一的三角形填充器：整体包围盒裁剪 → 行首算三条边的边函数与 UV → 内层按增量步进（0 除法）（`raster.rs:138-179`）。公共边按左上规则只归左边/上边，因此相邻三角形不会画两次（规则定义在 `:153`，判定在 `:169`）。mip 级与 UV 梯度也因此每像素只加常量（`du_dx`/`dv_dx`，`:157-158`）。

### 3.4 混合（`blend`）

颜色全程是预乘 RGBA（0–1），所以公式都很短（`raster.rs:357-369`）：

| `Blend` | 颜色 | Alpha |
| --- | --- | --- |
| `Normal` | `o = s + o*(1-s.a)` | 同式（四通道统一） |
| `Add` | `o.rgb = min(o + s, 1)` | `o.a = min(o.a + s.a*(1-o.a), 1)` |
| `Multiply` | `o.rgb = s*o + o*(1-s.a)` | 不变 |
| `Subtract` | `o.rgb = max(o - s, 0)` | 不变 |
| `Screen` | `o.rgb += s*o.a - s*o` | 不变 |

`Add` 单独更新 alpha 是为了「透明背景上加发光」不丢光晕，这条有专门的回归测试（`raster.rs:490-497`）。

### 3.5 遮罩

一组遮罩合成 `1 - Π(1 - a)`：初始全 1，每个遮罩网格覆盖处乘 `1-a`，最后整体取补（`raster.rs:206-229`）。只采样贴图 A 通道（`sample_alpha`，`:217`）。反相遮罩在取值时取 `1-v`（`:250`）。

惰性求值有三态（`raster.rs:183-190`）：`Uncomputed` → 本段首次用到时算；`Empty` → 本段没有任何遮罩网格落入范围，零分配；`Buf` → 本段覆盖度缓冲。非反相遮罩在段内为 `Empty` 时整次绘制（含马赛克）直接跳过（`:242-244`）。

### 3.6 「差分叠加」：马赛克的取快照 + 插值

马赛克不是画贴图，而是**读已经画好的像素**：先把当前段整段拷一份 `before`，然后对网格覆盖到的每个像素，取它所在格子中心的旧颜色，按 `opacity * covered(i)` 朝旧颜色插值（`raster.rs:334-353`，关键三步在 `:335`、`:340-341`、`:346-349`）：

```
o[k] += (s[k] - o[k]) * m      // s = before 里格子中心的颜色，m = opacity * 遮罩覆盖度
```

因为要「读旧值」，马赛克格子不能跨段，`band` 的计算因此被马赛克尺寸拉齐（`raster.rs:400-409`）；`mosaic` 大到超过图像高度时直接让 `band = h`，避免 `next_multiple_of` 溢出（`:405-407`，测试 `:507-508`）。

### 3.7 四种内层变体

`Band::draw` 按「有没有遮罩」「乘色/屏幕色是不是单位值」拆成四个特化分支，把不必要的工作整段省掉（`raster.rs:263-330`）：`(false,true)` 只乘 opacity；`(false,false)` 做 `c + screen*a - c*screen` 的屏幕色；`(true,*)` 额外乘覆盖度。这个 `c + screen*s[3] - c*screen` 就是 Cubic 的乘色叠屏幕色写法（`:285`、`:321`）。

## 4. `bcn.rs`：BC 块压缩

这里要先纠正一个常见误解：**`bcn.rs` 只做编码，解码不在这个文件里**。解码全部委托 `bcdec_rs`，在 `texture.rs` 解块（`texture.rs:336-343`）。`bcn.rs` 的定位写在文件头：给改过的贴图编回原来的格式用，画质不如专用压缩器但解出来都对（`crates/vnab-model/src/bcn.rs:1-5`）。

| 格式 | 函数 | 字节 | 做法 | 出处 |
| --- | --- | --- | --- | --- |
| BC1 | `bc1(px, alpha)` | 8 | 端点取块内沿主方向投影的两头；`alpha=true` 时 A<128 的像素用索引 3（三色模式） | `bcn.rs:97-142` |
| BC2 | `bc2` | 16 | 4 位显式 alpha（`a*15/255`）+ BC1 颜色（四色） | `bcn.rs:145-153` |
| BC3 | `bc3` | 16 | alpha 端点取块内 min/max，8 档插值 + BC1 颜色 | `bcn.rs:156-180` |
| BC7 | `bc7` | 16 | **只用 mode 6**：1 个子集、RGBA 端点 7 位 + 1 位 P、4 位下标 | `bcn.rs:198-231` |
| BC0–BC6H | — | — | 未实现（没有对应函数） | `bcn.rs:1-5` |

共享的几何工具是 `axis`：用协方差最大特征向量（幂迭代 8 次）当主方向，把像素投影后取两头当端点；初值取「离均值最远的像素」，避免正交红/绿块协方差乘积归零（`bcn.rs:26-94`，注释在 `:34`，测试在 `:266-271`）。

BC1 的两种模式靠端点次序区分：四色模式要求 `c0 > c1`，三色模式要求 `c0 <= c1`（`bcn.rs:113-121`）。BC7 mode 6 的低位约束是把第一个像素下标压到 < 8：不满足就交换端点、全体下标取 `15-k`（`bcn.rs:209-214`）；随后按 mode 6 的位序拼装（mode 位在 bit 6，`:215`；端点 4×7 位、两个 P 位、首下标 3 位其余 4 位，`:221-229`）。

## 5. `zip.rs`：自带 ZIP 读写

### 5.1 为什么自己写

从模块注释和函数契约能读出的三个硬约束：

1. **读取只走一条窄路**：只认 APPNOTE 的中央目录 + 存储/Deflate，ZIP64、分卷、加密、没标 UTF-8 又非 ASCII 的名字一律报错；结尾记录按「注释长度正好到文件尾」认（`crates/vnab-model/src/zip.rs:1-4`、`:69-73`、`:79-80`、`:93`、`:96-101`）。
2. **重写必须逐字节保真**：未改动条目的本地头、压缩数据、数据描述符、中央目录记录、各项次序全部照原样搬（`zip.rs:185-187`）；`rebuild` 在没有任何改动时输出与原文件完全相等，这条是测试断言（`zip.rs:467-468`）。通用 ZIP 库的默认行为是重新打包，做不到这一点。
3. **拒绝而不容忍**：条目路径要过 `check_name`（拒 NUL、前导 `/`、`..` 段、盘符前缀，`zip.rs:46-57`）；本地各项必须紧挨着且按中央目录次序、中央目录必须正好接在结尾记录前（`:220`、`:246`）；数据描述符若有签名/无签名都必须与目录一致（`:226-240`）。

### 5.2 支持的条目属性

| 属性 | 支持情况 | 出处 |
| --- | --- | --- |
| 压缩方法 0（Store） | 支持，且要求 `stored == size` | `zip.rs:141-144` |
| 压缩方法 8（Deflate） | 支持，`flate2::read::DeflateDecoder`，带预分配与 128 MiB 封顶防畸形头 OOM | `zip.rs:145-155` |
| 其他方法 | 报错 | `zip.rs:156` |
| 通用标志位 | 只认 1、2（压缩选项）、3（数据描述符）、11（UTF-8 名字），其余视为加密或不认识 | `zip.rs:43`、`:93` |
| 名字编码 | 位 11 置位按 UTF-8；否则只接受 ASCII（不言自明是 CP437 的情况不猜） | `zip.rs:96-101` |
| 名字规范化 | `\` 统一成 `/`，查找不分大小写 | `zip.rs:104`、`:120-128` |
| 目录条目 | 以 `/` 结尾，不进入索引；替换/删除的目标匹配要求 `!name.ends_with('/')`，所以目录项改不了 | `zip.rs:107`、`:257-259`、`:277` |
| 数据描述符（bit 3） | 认带签名 16 字节 / 不带签名 12 字节两种，重写时同步 CRC 与两个长度 | `zip.rs:226-240`、`:328-335` |
| ZIP64 / 分卷 / 加密 | 一律报错 | `zip.rs:79-80`、`:103`、`:93` |
| CRC-32 | 读完必校验 | `zip.rs:158-160` |
| 只解析尾部 | `parse_tail(tail, total_len)`：给 VFS 边读边解析用，不必持有整个文件 | `zip.rs:65-67` |

### 5.3 三个入口

- `Zip::parse` / `parse_tail`：建条目表 + 小写名哈希索引（`zip.rs:60-117`）。
- `Zip::read`：按条目取内容并校验长度与 CRC（`zip.rs:135-162`）。
- `rebuild(b, changes)`：只换内容（`zip.rs:189-191`）；`rebuild_with_ops(b, replace, add, remove)`：替换 + 新增 + 删除（`zip.rs:198-399`）。三个集合先做冲突检查（删除与替换不能重叠、新增不能重名、新增路径必须合法，`zip.rs:252-270`），再逐条决定「原样搬」还是「重编」（`:294-340`），新增条目按「Deflate 结果更小才压，否则 Store」写入（`:349-356`），最后回填结尾记录的四项（`:392-397`）。

Live2D 包的重建只经过这里：`crates/vnab-model/src/live2d/package.rs:269` 与 `:274` 分别调 `zip::rebuild` 与 `zip::rebuild_with_ops`。

## 6. 各引擎插件的实际使用点

用 `vnab_model::(texture|raster|bcn|zip)` 在整个仓库里 grep，命中全部集中在 `vnab-krkr` 与 `vnab-gui`：

| 使用点 | 用的是哪个 | 做什么 | 出处 |
| --- | --- | --- | --- |
| `vnab-krkr` 图片解码 | `texture::decode_ktx` | KTX 解成内部 `Image` | `engines/krkr/src/images.rs:9`、`:184` |
| `vnab-krkr` 图片编码 | `texture::encode_ktx_like` | 改过的图编回同格式 KTX（`Format::Ktx => ...`） | `engines/krkr/src/images.rs:579` |
| `vnab-krkr` 内容树 | `texture::ktx_header`、`inspect_ktx`、`ktx_info`、`format_name` | 列表里的尺寸/格式摘要与元数据面板 | `engines/krkr/src/browse/content.rs:344`、`:367`、`:837-838` |
| `vnab-krkr` 压缩包探测 | `zip::Zip::parse_tail` | 只读尾部就判断成员是不是 ZIP（Live2D 包） | `engines/krkr/src/browse/tree.rs:217` |
| `vnab-krkr` Live2D | `zip::{self, Zip}`、`texture::{self, Texture}` | 打开模型包、加载贴图 | `engines/krkr/src/live2d.rs:9-10`、`:41`、`:51` |
| `vnab-krkr` 表情合成 | `raster::{self, Draw}` | 把一叠立绘合成成图 | `engines/krkr/src/emote/mod.rs:18-19`、`:815`、`:833` |
| `vnab-krkr` 表情求值 | `raster::Blend`、`Draw` | 决定每个图层怎么叠 | `engines/krkr/src/emote/eval.rs:12` |
| `vnab-gui` 通用图像 | `texture::is_ktx`、`decode_ktx` | KTX 直接进预览（折成 `Frame`） | `crates/vnab-gui/src/model.rs:504-506`、`:598` |
| `vnab-gui` Live2D 预览 | `texture::{Image as ModelImage, Texture}` | 贴图加载与绘制 | `crates/vnab-gui/src/preview/live2d.rs:23`、`:196` |

`bcn` 没有直接的外部调用点：它只被 `texture::encode_ktx_like` 的内部 `encode` 闭包使用（`texture.rs:377-381`）。也就是说，引擎改完图只要调 `encode_ktx_like`，BC 编码就已经在里头了。

## 7. 两个容易踩的细节

- **大端 KTX 只报不认**：`ktx_header` 能读出 `big_endian`（`texture.rs:47-51`），`ktx_info` 遇大端直接返回 `None`（`:76-78`），`decode_ktx_inner` / `encode_ktx_like` 都要求 `0x04030201`（`:304`、`:360`），检视面板则把它记成警告（`:160-166`）。
- **只认纯 2D**：`depth == 0 && array_elements == 0 && faces == 1` 之外全部报错（`texture.rs:308-309`、`:364-365`）；方向只认默认的 `S=r,T=d`，写了别的方向直接报错（`:314-316`）。
