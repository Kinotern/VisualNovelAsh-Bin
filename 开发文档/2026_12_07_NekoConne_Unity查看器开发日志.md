# NekoConne Unity 查看器开发日志与 Task

日期：2026-12-07。目标：在 VNAB 中直接打开 `E:\SteamLibrary\steamapps\common\NekoConne`，按原始资源名浏览游戏的 Unity 资产和图片，不依赖事先导出数十 GB 的文件。`E:\解包\nekocon\md\研究报告` 是格式参考，实际文件和当前清单以游戏目录为准。整个游戏目录只读。

## 先行调查

- 游戏是 Unity 6000.2.15f1 / IL2CPP。`NekoConne_Data/data.unity3d` 是明文 UnityFS v8，约 147 MB；研究记录有 26 万余对象。现有 GX4 插件有 UnityFS/SerializedFile/类型树/Texture2D 解析代码，但基于 Aonatsu Line 的 v6/v7、v22 样本，须用本作 v8 和 Unity 6000 样本逐项验证，不直接宣称兼容。
- `resources/` 是哈希路径缓存，约 33,789 个资源：File 32,598，AssetBundle 1,191（研究报告 2026-12-03 版）。两份根 catalog 用 name-only XOR 解密后给出原始路径；路径每段为 `Base64url(MD5(段名 + "daee"))`。DDS 与 AssetBundle 用 `SHA512(name) || SHA512(SHA512(name))` 的 128 字节循环 XOR；ACB/AWB/USM 多为明文。实际文件需再次扫描确认版本。
- 主要预览目标：11,861 张 DX10 / BC7 DDS；1,191 个 UnityFS v8 AssetBundle，包含 Texture2D、Sprite、SpriteAtlas、TextAsset、MonoBehaviour 等；另有明文 `data.unity3d`。既有研究报告通过 UnityPy 完成全量导出，但 `E:\解包\nekocon\export` 当前不存在，所以查看器必须直接从安装目录读取、按需解密。
- 原报告的 4 个异常音频成员是 Git LFS 指针，需显示明确说明而不是误解码。CRI 音视频与 SQLCipher 库属于独立格式，不能因 Unity 查看器目标而伪装为已支持。

## 实现思路

1. 用真实文件重验两份 catalog、路径哈希和 XOR 规则，抽样检查 DDS、AssetBundle、`data.unity3d` 的头、尺寸、版本与对象表。
2. 独立注册 NekoConne 引擎，识别游戏目录而非仅靠游戏名；按 catalog 建立逻辑资源树，启动时只解析清单、按预览请求读取和解密单个成员。避免全量解包或 10 GB 的常驻内存。
3. 复用或抽取现有 UnityFS/SerializedFile 解析器，补齐 v8 / Unity 6000 兼容；提供 bundle 节点与对象列表、类型、PathID、名字/类型树，按需预览 Texture2D、Sprite、TextAsset。若复杂 SpriteAtlas 裁切或无类型树对象暂不可安全还原，显示结构化诊断和原始导出能力。
4. DDS 按 DX10/BC7 从加密缓存直接解码和预览，验证 sRGB、alpha 和 mip 选择。统一显示文件来源、加密状态、尺寸与格式，导出使用解密后的原件或 PNG。
5. 用本作多类样本、已知统计、图像像素和索引数量验证；补充单元与实盘测试、Clippy、Release 构建，更新文档与试用包。

## Task

- [x] 先建立开发日志、任务与边界。
- [x] 重验当前游戏安装中的 catalog、哈希、XOR、UnityFS v8 / DDS 样本。
- [x] 实现游戏识别、逻辑目录、按需读取和解密。
- [x] 实现 DDS 预览与 Unity bundle/对象查看，补齐可验证的 Texture2D/Sprite/TextAsset。
- [x] 完成实盘回归、文档、构建和试用包。

## 实现记录与实盘证据

- 独立 `vnab-nekocon` 插件识别两份 catalog 与 `data.unity3d` 的组合。打开游戏只解密/解析 33,789 条清单；文件缓存路径及 DDS/AssetBundle 的 name-only XOR 均按原名动态计算。普通 ACB/AWB/USM 保持原始字节。原件读取接口对 catalog 成员返回解密后的字节，对 Unity 对象返回该对象的序列化字节。
- UnityFS v8 的块表后数据区按 16 字节对齐。本作 `character_list_bg.ab` 能解析 438 个对象（373 Sprite、2 Texture2D），主包包含大量序列化节点，不能只取第一个 `globalgamemanagers`；现在按「节点 → 类 → 对象」逐层展开、按需解析。资源树不会在打开时全量解压 1,191 个包。
- 全部主包序列化节点的对象表累计 **266,035** 项，与研究报告一致；子包 `character_list_bg.ab` 的 Sprite 可通过实际游戏浏览接口打开并显示裁切图。
- `data.unity3d` 的一部分 SerializedFile 关闭内嵌类型树。针对 Unity `6000.2.15f1`，从本作 `character_list_bg.ab` 导出 Sprite / SpriteAtlas / Texture2D 的原始类型树到 `engines/nekocon/data/unity_6000_2_15f1.json`，源码 JSON 可直接审计；版本不一致时不套用。TextAsset 的 `m_Name`、`m_Script` 按实际 `sharedassets4.assets` 字节布局读取。未提供类型树的其他类仍以原始对象字节和类型/PathID 查看，不假称解析字段。
- Sprite 优先使用 `m_RD.texture`；当资源在 SpriteAtlas 中时，依 `m_RenderDataKey` 找 `m_RenderDataMap`，解析其 Texture2D 与 `textureRect`，从 atlas 裁切。无本地纹理、跨文件引用或旋转打包的情况在属性栏明确给出诊断，仍可看对象字段/导出原件。此规则在本作 373 Sprite 的样本包及主包 Sprite 上复验。
- DDS DX10/BC7 按最高分辨率 mip 解码、翻转为屏幕坐标。`battle_thumb_bg_01.dds` 的整张 RGBA 像素与 `E:\解包\nekocon\md\rust\_test\png` 参考 PNG 逐字节一致。没有对其他 DXGI 格式宣称支持。

## 尚待验证的边界

- 主包的 MonoBehaviour 无内嵌类型树时只保留原始字节；CRi 音视频、SQLCipher 数据库不属于本次 Unity 图片查看范围。
- SpriteAtlas 旋转打包、外部文件 ID 非零的跨包引用尚未还原，预览会提示原因；材质、动画、骨骼等 Unity 对象可查类型与字段（有类型树时），不提供 3D 渲染。
- UnityFS LZMA 块明确报不支持；本作实盘样本用 LZ4/LZ4HC。

## 验证与交付

- `cargo test -p vnab-nekocon --offline --lib`：设置 `NEKOCONNE_GAME=E:\SteamLibrary\steamapps\common\NekoConne` 和 `NEKOCONNE_REFERENCE_PNG=E:\解包\nekocon\md\rust\_test\png` 后，18 项通过。覆盖清单数量、真实 DDS 对照图逐像素、子包 Sprite、主包 Texture2D/Sprite/TextAsset、266,035 对象表。
- `cargo clippy -p vnab-nekocon --offline --all-targets -- -D warnings`、`cargo build --release --offline --locked -p vnab-nekocon` 通过。新插件已复制到本机 `Release/plugin/vnab_nekocon.dll`；`Release/vnab.exe identify E:\SteamLibrary\steamapps\common\NekoConne` 识别为 `NekoConne / Unity`，`support` 中可见插件。
- 仓库只提交源代码、JSON 类型树、文档；`target/`、`dist/`、`Release/` 受 `.gitignore` 排除。试用时从 `Release/vnab.exe` 打开游戏根目录，点击 `普通资源` / `AssetBundles` / `data.unity3d`。
