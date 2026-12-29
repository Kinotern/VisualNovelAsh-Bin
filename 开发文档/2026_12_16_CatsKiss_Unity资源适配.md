# Cat’sKiss 貓研社 Unity 资源适配

## 目标与研究计划（实现前）

游戏目录：`E:\SteamLibrary\steamapps\common\Cat'sKiss 貓研社`。使用两个 gpt-6-luna 子代理分别研究封包组织与资源可查看性，主代理审核代码与真实样本。不执行游戏程序，不修改安装资源。

初步证据：CatKiss_Data 包含普通 SerializedFile、配对 .resS/.resource，以及 StreamingAssets/CatKissDialogue/Windows 下的资源束和场景文件。现有 NVLUnity 浏览器只自动识别三款 NVL 游戏；UnityFS 识别只接受 .nvldata，普通资源仅识别 level0，图库只扫描 NVL 专用纹理包。因此需要以实际魔数和有效类型树读取，而非套用 NVL 异或算法。

- [x] 统计 Unity 版本、普通资源与资源束、对象类型、类型树和外部流。
- [x] 接入游戏根目录识别；支持无扩展名及 .asset 资源束、所有 levelN。
- [x] 补齐类型树缺失时的可靠来源，不将其他版本布局强套到本游戏。
- [x] 验证贴图、Sprite、音频、文本、视频及通用结构浏览和提取，保留不支持项的明确诊断。
- [x] 图库覆盖普通资源和流式资源束，按实际命名/声明分类，不盲目合成所有差分。
- [x] 回归资源流读取与路径边界，按需读取大文件；进行真实安装样本检查并记录覆盖和限制。

提取保留原始对象/节点入口；图片使用实际解码像素，媒体使用对象声明的外部流范围。未知对象可以查看结构与导出原始字节，不宣称已转换为标准三维模型格式。开发产物不包含游戏资源。

## 研究结果与实现

真实版本为 Unity 2018.4.19f1，498份标准UnityFS v6，17份普通SerializedFile，总计515份解析成功。有效对象统计包括853个Texture2D、390个Sprite、81个AudioClip、6个TextAsset；这些是对象计数，包含重复素材及其Sprite视图，不是独立插画数量。样本未发现VideoClip，不能据此宣称视频解码已在本游戏验收。

资源束元数据为LZ4，实际数据块为LZMA。共享解析库和按范围读取器均补充LZMA；新增`lzma-rs 0.3.0`并同步Cargo.lock。LZMA输出大小、字典内存及读取范围均受限制；读取元数据可在获得所需前缀后停止，不解压后续整段像素。前缀路径只验证读取所需前缀，完整节点仍按声明长度解码。

从游戏资源束实际导出的同版本Texture2D、AudioClip、TextAsset类型树保存在`crates/vnab-unity/data/unity_2018_4_19f1.json`，只对版本精确匹配时启用；不提交模型、贴图或音频。Sprite资源没有可借用的内嵌类型树，按2018.4字段顺序独立解析，限制到精确版本，校验数组、偏移和有限坐标。字段布局核对参考[AssetStudio Sprite](https://github.com/Perfare/AssetStudio/blob/master/AssetStudio/Classes/Sprite.cs)与[Mesh/VertexData](https://github.com/Perfare/AssetStudio/blob/master/AssetStudio/Classes/Mesh.cs)，未执行游戏代码。

浏览器识别根目录、CatKiss_Data、无扩展名与.asset资源束以及全部levelN；对象继续按类显示。图像和媒体只读对象声明的外部流，资源束按声明名称匹配，不任取第一个resS。普通文件有明确路径却找不到时返回错误，不误用其他resource流。文本导出使用TextAsset正文，音频提取使用实际音频载荷。

图库扫描普通assets及StreamingAssets纹理资源束，Texture2D和Sprite都保留入口；按真实`texture/character`、`texture/event`、`texture/bg`目录识别立绘、CG和背景，未知来源保留其他分类。各素材独立显示，不把不同表情堆在一起。图库提供PNG导出；未知对象与原始节点保留序列化数据和通用结构入口。

首轮媒体检查发现PCM16被送入仅支持Vorbis的封装路径。新增单子声音PCM16的WAV提取，按帧数截取数据并保留采样率和声道覆盖字段。另补充真实音效所需Vorbis setup `0x20591E7A`、`0x6D39BF3E`、`0x961F2E55`，来自项目既有固定版本[vgmstream码表](https://github.com/vgmstream/vgmstream/blob/3a833c7bde6b2dab5f6051aa0863cb475e54acf7/src/coding/libs/vorbis_codebooks_fsb.h)，首项SHA256为`854e54698ec8dccf4ac20f95e16dc5608bd5f685beff7ae9ee24d3ce2efeeacf`，其余哈希逐项保留在源码中；以Rust文本数组保存，附许可证。

## 已完成验证与验收边界

全量515份序列化资源解析通过；33组图库出图样本通过，包括5组缺内嵌Sprite类型树的普通assets。相同33组样本在前缀优化前69.92秒，优化后6.05秒；此数字包含建索引和抽样渲染，不等同于每台电脑的启动时间保证。

单位测试覆盖LZMA无size-header解码、前缀一致性、截断/尺寸边界，以及PCM16样本保真与短数据拒绝。实际安装测试通过环境变量`VNAB_CATSKISS_GAME`指定游戏，默认忽略；`VNAB_CATSKISS_ALL_PIXELS=1`开启图库逐项像素检查。资源解析测试导出类型树到系统临时目录，或`VNAB_CATSKISS_TYPES_JSON`指定的研究目录，不写回游戏。

未知MonoBehaviour、Shader、Mesh等仍以已知类型树或原始字节查看，不声称转换为可编辑工程/标准三维模型。没有运行原游戏作画面逐像素对照；当前Sprite按矩形区域预览，未知旋转图集与跨文件纹理引用保持明确诊断。PNG提取不等于恢复游戏编辑工程或执行剧情。

### 最终回归

- 逐项出图：1242个有效图像视图全部通过（95.96秒）。853个纹理对象中有1个零尺寸占位，其原始对象仍可浏览，图库记录告警并排除出图；其余852个纹理与390个Sprite分别核验，不把重复视图计为独立插画。
- 媒体：跨普通资源检查4种真实Vorbis setup，实际解码5个AudioClip样本（含PCM16）及读取4个TextAsset正文，全部通过。这是按编码/来源抽样，不是81段音频的逐段听感验收。
- 提取：立绘、CG、其他各实际导出1个PNG，3个文件魔数校验通过（4.73秒），临时测试目录不属于游戏或仓库。
- 普通回归：NVLUnity 6项、共享Unity 13项通过；4项本地安装测试默认忽略，分别显式运行。普通库静态检查覆盖NVLUnity与共享解析库的NekoConne调用方，无新增警告；`git diff --check`通过。

复现时将`VNAB_CATSKISS_GAME`设为游戏根目录；类型树研究输出可用`VNAB_CATSKISS_TYPES_JSON`指定到临时目录。

```text
cargo test --release -p vnab-catskiss -p vnab-unity --lib --offline --locked
cargo test --release -p vnab-catskiss --lib --offline --locked collect_catskiss -- --ignored --nocapture
cargo test --release -p vnab-catskiss --lib --offline --locked catskiss_media_payloads -- --ignored --nocapture
cargo test --release -p vnab-catskiss --lib --offline --locked catskiss_gallery_pixels -- --ignored --nocapture
cargo test --release -p vnab-catskiss --lib --offline --locked catskiss_png_export -- --ignored --nocapture
```

逐项出图测试需另外设`VNAB_CATSKISS_ALL_PIXELS=1`；未设置时只渲染每组首个样本。尚待用户构建后核对GUI的显示、播放和批量导出操作，未将自动化像素可解码等同于游戏画面逐像素一致。

2026-12-19 后续：已拆分为独立 `vnab-catskiss` 适配器，上方复现命令同步改为该包。此页的旧分类与逐图验收记录属于初次实现；最新资源流单击、ResourceManager 分类、角色表分组及已知边界见 [CatsKiss 图库与资源单击预览修复](2026_12_19_CatsKiss图库与资源单击预览修复.md)。
