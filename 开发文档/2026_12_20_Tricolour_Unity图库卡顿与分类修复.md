# Tricolour CE / Futuro Unity 图库卡顿与分类修复

## 反馈、目标和范围

CE、Futuro 打开图库等待过久，立绘、CG、其他分类错误。上一轮只验证了单个 Unity 对象预览，不能据此判断完整图库可用。本轮覆盖两作完整图片索引、Utage Avatar 角色组合、Dicing 切块重建、差分选择和分类。

入口边界延续上一轮：Tricolour Lovestory 根目录只识别本层 KiriKiri；CE、Futuro 分别打开自身 Unity 安装。游戏文件只读，原始对象和素材仍可单独浏览、导出。

## 开发任务与完成情况

- [x] P01 核对两作资源布局、图片/音频命名空间、Utage Character/Texture 表、鉴赏配置与角色配置。
- [x] P02 增加有界元数据索引，避免索引阶段解码全量图片、读取大型音频正文和常驻整套 SerializedFile。
- [x] P03 普通 Unity 图库改为轻量目录与按需预览，保留 PathID、源节点作用域及原尺寸 PNG 导出。
- [x] P04 根据实际声明分类，重建 Dicing 图像，按 Avatar 分类选择互斥部件，原始图集和部件移入其他。
- [x] P05 补齐阶段、逐文件进度、资源数、读取量和耗时日志；错误带来源，支持取消。
- [x] P06 完成两作完整索引、所有 Avatar/Dicing 组抽检、差分像素验证、原尺寸导出、定向回归与严格 Clippy。

上述任务对应后端与实物资源验收。尚未人工操作最终 GUI 验收拖入、窗口布局和筛选交互，不能将自动化结果表述为已完成全部界面测试。

## 根因与实现

### 扫描与索引耗时

原实现扫描 CE 21,734 项、Futuro 1,067 项候选资源，其中包含大量语音；共享图库完整读取每个 SerializedFile，并将 Parsed 保留为图库来源。没有图片的文件也付出相同成本，索引阶段可能读取内联图片数组，同一个 LZMA 节点的多次范围请求还会重复初始化解码。

普通 Unity 入口现改用 `engines/unityplayer/src/gallery.rs`，共享专用图库的 Source/Record 公开接口保持兼容。实现包括：

1. 仅在存在 `.scenarios.asset`、官方资源根 manifest（AssetBundleManifest，包含 texture/ 与 sound/ 声明）及 texture 目录时，依据 Utage 图片资源命名空间排除 Sound 子树。缺少这些证据则回退到普通扫描；音频浏览入口不受影响。
2. 对其余来源，可用完整且仅声明 AudioClip 83、已知音频扩展名的旁车 manifest 排除纯音频束；混合、缺失或未知清单不会被当成纯音频。
3. 新增 `SourceMetadata`，读取有边界检查的文件头、对象表、类型树和所需对象前缀。大源按需范围读取，不为图库预先解码整图。未压缩 UnityFS 块按所需范围直接读取。
4. 当前源不超过 512 KiB 时允许一次临时批量读取，以减少重复 LZMA 解码；可能读到其中的小型负载，但不会解码为像素，处理后立即释放。最终图库不保留这份预取。
5. 独立来源最多 4 线程索引，按原文件顺序合并，保证对象键稳定。预览阶段按需解码，RGBA 缓存限制为 64 MiB / 16 帧，超限帧不进入缓存。
6. 保留来源长度/修改时间校验和对象范围校验，读取过程中取消或源文件变化会返回明确错误。单源异常记录来源后继续索引，取消向上传递。

实施过程中曾出现完整构建超过 60 秒，以及 CE 56.59 秒但角色数仍为 0 的失败结果。后者来自 standmode 的尾逗号后跟注释没有正确解析，已修复并加入回归；不能把这些中间状态算作完成。

### 分类依据

`texture/character` 同时包含角色、事件图和手机 UI，不能直接当作立绘目录。使用 Utage Character/Texture 设置、cglist 和 standmode 声明联合绑定，显式 CG 优先于目录推断。`Type=Sprite` 是绘制类型，不等同于角色分类。

- CE：`sharedassets2.assets` 的 cglist PathID 71、standmode PathID 78；level2 的 MonoBehaviour 4213 以 `(FileID=2, PathID=71)` 引用 cglist，脚本指向 HLCgGallery。角色配置绑定出 15 个 Avatar 来源。
- Futuro：`sharedassets0.assets` 的 cglist PathID 122、standmode PathID 141；level0 的 MonoBehaviour 5046 以 `(2,122)` 引用 cglist，同样指向 HLCgGallery。虽然部分名称沿用旧配置，该配置仍被实际引用，不能直接当作废弃内容。
- Futuro 的完整 Character 表仅声明 D2-CG 系列 Avatar 及缩放别名，没有独立角色立绘绑定；standmode 的旧角色名不能代替缺少的资源绑定。因此本次“立绘”页为 0，事件 Avatar 保留在 CG。
- CE 的 `spcg004_am_b.labels` 明确包含 BG004-am1-1 / BG004-am1-2，按游戏鉴赏声明进入 CG，不因图名或外观似背景而改类。
- 原始图集和部件进入“其他”的 CG 原始素材、立绘原始素材或图集与部件分组。索引不通过丢弃未分类图片虚报提速。

Json.NET 风格配置支持注释、尾逗号，且不破坏字符串内的注释符号。Futuro 实物还存在一处数组相邻字符串缺逗号，仅在读取副本中兼容并记录诊断，不改游戏原文件。无依据的普通语法错误不会被任意补全。

### Avatar 与 Dicing 合成

Avatar 读取实际 categories、tag、互斥 Sprite 引用及画布尺寸。按游戏分类顺序叠放，按默认标签和当前选择决定每类部件；不把全部表情同时叠加，也不擅自按未使用的 sortOrder 重排。变体键包含每类选择，预览、缩略图和导出使用同一选择结果。

Dicing 按实际 cellSize=64、padding=3 等配置重建，使用声明的图集引用和 atlasName，不将索引高位猜成图集编号。处理自下而上的单元顺序、末行末列裁剪、透明单元及跳过标记；每个逻辑图像使用自己的 cellIndexList。原始图集仍可独立查看。

## 实物验收

安装版本为 Unity 2019.4.33f1。以下是本机文件缓存已有的情况下测量的索引耗时，不保证其他磁盘或首次冷读取相同。

| 项目 | CE | Futuro |
| --- | ---: | ---: |
| 图库候选文件 | 1,019 | 134 |
| 最新完整索引耗时 | 7.08 秒 | 0.39 秒 |
| 立绘组 / 基础视图 | 15 / 15 | 0 / 0 |
| CG 组 / 视图 | 188 / 1,321 | 25 / 84 |
| 其他组 / 视图 | 884 / 2,605 | 111 / 421 |
| 资源异常 | 0 | 0 |
| 保留的 Serialized 元数据字节 | 4,422,909 | 745,061 |
| 索引结束后保留的临时预取字节 | 0 | 0 |
| 逐组检查的 Avatar / Dicing 组 | 78 | 25 |
| 确认改变像素的差分切换 | 29 | 15 |

“基础视图”不展开角色所有分类的笛卡尔积，表情、身体等通过组合选项切换。元数据字节仅是索引保留的 Serialized 数据，不等同于进程总内存。

逐组检查覆盖每个 Avatar/Dicing 组，并验证每组 Dicing 的首尾逻辑图像；不是穷举全部角色组合。该批量合成测试总计 206.41 秒，其中当次索引为 CE 7.88 秒、Futuro 0.93 秒；不可将批量渲染耗时当作打开图库耗时。

已导出并目视检查 CE EV01_a01（1280×720）、chiguo-A（1125×1507）及 Futuro D2-CG1-2（2100×1080），没有看到切块错位或全部表情叠加。缩略图、原尺寸画面和差分切换另有自动验证。验收汇总见 `验收数据/2026_12_20_Tricolour_Unity图库验收.tsv`，游戏图片和配置原文不加入仓库。

## 回归与复现

使用 `--profile fast --locked --offline` 定向检查；`VNAB_SKIP_PLUGINS=1` 避免生成不相关插件产物。

最终结果：Unity 浏览器 25 项单测通过；普通 Unity 适配器 14 项单测通过、6 项实物探针默认忽略；其中同版本类型树探针已另行执行通过。两包严格 Clippy、Cat’sKiss / DDLC Plus / NVLUnity 的库检查及工作区锁定元数据检查全部通过。完整图库与逐组合成实物验收已按上表独立执行。

- `cargo test -p vnab-unityplayer -p vnab-unity-browser --lib`：覆盖来源范围、临时预取释放、源变化/取消、分类、配置容错、Avatar 互斥与顺序、Dicing 重建等。
- `cargo clippy -p vnab-unityplayer -p vnab-unity-browser --lib --tests -- -D warnings`：严格检查。
- `cargo check -p vnab-catskiss -p vnab-ddlcplus -p vnab-nvlunity --lib`：共享修改的适配器兼容性检查，不宣称这些游戏全部功能完成验收。
- 设置 `VNAB_TRICOLOUR` 为三色绘恋根目录，运行忽略测试 `tricolour_complete_galleries_load_and_preview` 可重做完整索引和代表组预览；另设 `VNAB_GALLERY_EXHAUSTIVE=1` 才逐组渲染。
- `audit_same_version_type_trees` 显式读取 white.asset 和 bgm01.asset，避免图库排除音频后审计漏掉 AudioClip 元数据。

本轮没有实现 Unity 全部 MonoBehaviour 的业务模拟、剧情相机或完整动画系统；本报告的合成结论限于已声明的 Avatar / Dicing 静态图像与可选择差分。
