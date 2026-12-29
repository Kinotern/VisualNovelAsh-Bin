# Tricolour Lovestory 多游戏目录边界与 Unity PathID

## 目标与约束（实施前记录）

- 拖入 Tricolour Lovestory 根目录，只识别本层 KiriKiri，不把 CE/Futuro 的 Unity 文件或证据递归混入。
- 单独拖入 TricolourLovestoryCE、TricolourLovestoryFuturo，分别识别、浏览对应 Unity 游戏；各自资源扫描、缓存及对象来源不越出所属游戏。
- 继续保留游戏内正常资源子目录和单文件浏览能力，不用全局关闭递归的方式破坏资源查看。
- 补查 Unity 对象 PathID 的显示、搜索定位、引用来源，按 SerializedFile 与节点区分相同编号；不把 PathID 当作全局唯一 ID。
- 本批处理目录边界与普通 Unity 浏览互操作，保留现有未提交改动。

## 任务

- [x] D01 核对实物三套入口及引擎检测/归一化调用链。
- [x] D02 修正根目录和独立子游戏的识别、扫描范围。
- [x] D03 完善 PathID 查看与定位，并核对跨文件对象身份。
- [x] D04 模拟目录回归、实物只读识别验证与定向检查。
- [x] D05 回填实现、验证和剩余边界。

## 分工

主流程实现并审核目录边界；子代理一审查引擎识别与回归范围；子代理二检查并完善 Unity PathID 查看。使用现有 API 统一处理 GUI 拖入、打开文件夹及 CLI，不按游戏标题写特殊优先级。

## 实现结果

1. 引擎识别按“本层 PE → 明确的本层布局 → 原资源布局与子游戏检查”处理。本层 KiriKiri 仅凭本层 XP3 小头声明所有权，子游戏的递归布局不能制造本层冲突。纯合集和仅含普通资源子目录的游戏保留原行为。
2. 新增 `engines/unityplayer`，引擎 ID 为 `unity`、产物名为 `vnab_unityplayer.dll`，与底层 `vnab-unity` 解析库区分。仅匹配本层 EXE、UnityPlayer.dll 和同名 `_Data/globalgamemanagers`，多套安装同层时不随意取第一套。各作图库来源仅扫描自身 `_Data`。
3. 单层 `*_data` 资源目录归一化仍需父目录安装证据；单独选中 CE/Futuro 或直属 assets 文件不会向上吞并原作。NVLUnity、DDLC Plus、Cat’sKiss、NekoConne 专用适配器明确优先于普通 Unity。
4. `local_layout_evidence` 已贯通插件 guest/host/环回验证，协议 ABI 升至 16，旧接口不能静默漏用本层边界规则。工作区、锁文件、自动插件构建/收集已覆盖新 crate。

## PathID 查看与引用

- 对象列表保留原名并显示有符号 PathID，增加“全部对象 · PathID”入口，可用现有筛选框按编号定位。
- 分类、全部对象、关联流指向同一文件＋节点＋对象位置；显示标签与导出原名分开保存。带扩展名、原名含 ` · PathID `、原名本身形如 `PathID -7` 均有回归。
- 属性显示 PathID、来源、SerializedFile、数据段内偏移。SerializedFile 属性最多展示 256 项 FileID 映射。
- PPtr 报告保留字段路径、FileID、PathID。本地引用显示目标名称，外部引用显示该源文件声明的路径，不提前遍历依赖。属性最多展示 64 项，结构文本报告最多 512 项，遍历深度 64、值数量 100,000。
- FileID=0 保持当前文件；跨节点引用优先解析本 UnityFS，再查外部文件，并拒绝歧义目标。负编号、相同 PathID 分布在不同文件/节点的情况均有测试。
- 全部对象和分类使用一致标签。搜索对相同对象表示去重；内容查询可共用读取，名称查询保留不同别名的匹配机会，目标路径过滤先于文件去重。

本批提供引用核对报告与编号筛选，没有实现引用一键跳转或全量依赖图。

## Unity 2019.4.33f1 图片预览补缺

实物测试发现主 assets 禁用了内嵌类型树，原 fallback 未注册此确切版本，导致 Texture2D / Sprite 只能显示原始状态。已补齐可审计 JSON：

- Texture2D 28、AudioClip 83：由两作自带普通 UnityFS 的 `Windows/texture/sprite/white.asset`、`Windows/sound/bgm/bgm01.asset` 导出，交叉确认同类树一致。
- Sprite 213、SpriteAtlas 687078895：核对公开 [TypeTreeDumps 2019.4.33f1 字段元数据](https://github.com/AssetRipper/TypeTreeDumps/blob/790599aa015fe0ad618b8e38abda90a5cc484c41/InfoJson/2019.4.33f1.json)，字段名、类型、层级及对齐与仓库既有树一致，再用两作主资源严格验证消费长度。
- 仅注册 `2019.4.33f1` 的这四类，不将所有 2019 版本视为同一种布局。来源说明已补充到 `THIRD_PARTY_NOTICES.md`，没有引入外部可执行程序或新运行时依赖。
- `audit_same_version_type_trees` 可通过 `VNAB_TRICOLOUR` 与可选 `VNAB_UNITY_SCHEMAS` 复现同版本资源元数据导出，不导出图像/音频负载。

## 验证结果

| 验证 | 结果 |
| --- | --- |
| 核心库单测 | 150 通过，4 项依赖外部样本的既有测试忽略 |
| Unity 解析库 | 14 通过 |
| Unity 浏览器 | 19 通过，含 8 项 PathID 回归 |
| 普通 Unity 入口夹具 | 2 通过；真实安装/导出审计默认忽略，另行手动执行通过 |
| KiriKiri 本层布局及真实根目录 | 2 通过，原作识别为 KiriKiri，29 个 XP3，未混入 CE/Futuro |
| 本轮核心及 Unity 四个 crate 严格 Clippy | `--lib --tests -- -D warnings` 通过 |

| 实物入口 | 候选 Unity 资源文件 | 主资源严格对象布局校验 | 实际预览样本 |
| --- | ---: | ---: | --- |
| TricolourLovestoryCE | 21,734 | 1,758 | resources.assets：Texture2D PathID 15、TextAsset 837、Sprite 961 |
| TricolourLovestoryFuturo | 1,067 | 466 | resources.assets：Texture2D PathID 7、TextAsset 333、Sprite 342 |

候选文件数仅表示扫描结果；没有将所有候选文件宣称为逐项成功预览。严格校验针对主资源中四个已补类型的字段读取，实际像素/文本预览另列样本。

复现使用 `--profile fast --offline` 定向测试；最终测试包括搜索别名后续名称命中、单次读取计数、导出扩展名、跨文件同号、引用界限等回归。所有实物测试只读游戏目录。

## 明确边界与后续项

- 普通 Unity 的原始 Texture2D/Sprite 按来源放入“其他”；完整角色/剧情 CG 合成需要游戏声明支持，本批没有靠图名猜测或叠加全部差分。
- `Resources/unity default resources` 实际为 2019.4.32f1，保持对象编号、来源和原始内容，不强行借用 2019.4.33f1 树；无可用树的专用类型仍明确显示原始状态。
- 引用报告不模拟全部 MonoBehaviour 业务语义。运行中替换同路径 assets 的既有 Parsed 缓存刷新限制尚在，替换后需要重新打开游戏。
- 尚未人工 GUI 验收拖入、筛选输入及窗口交互；本轮已验证共享后端入口、对象内容及插件协议。
- 扩展到全部相关适配器的严格 Clippy 试跑发现既有 DDLC Plus 27 项、NekoConne 测试浮点精度 8 项警告；未修改这些无关业务或黄金数据，未将全适配器严格检查宣称为通过。KiriKiri、Cat’sKiss、DDLC Plus、NVLUnity、NekoConne 五个受影响适配器的最终 `cargo check --lib --locked --offline --profile fast` 已通过；工作区锁定元数据及本轮差异格式检查通过。

## 后续图库任务已实施（2026-12-20）

上文“原始图片放其他、完整合成后续实现”是本批历史边界。CE / Futuro 的完整图库性能、Utage Avatar 组合、Dicing 重建与声明分类现已完成后端实物验收，详见 [图库卡顿与分类修复](2026_12_20_Tricolour_Unity图库卡顿与分类修复.md)。本页早期候选文件数包含音频，不作为新图库图片扫描数量；入口边界和 PathID 规则保持有效。
