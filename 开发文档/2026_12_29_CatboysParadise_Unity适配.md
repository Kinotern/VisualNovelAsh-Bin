# NEKOPARA - Catboys Paradise：Unity 资源查看适配

## 现象与范围

样本为 Windows Steam 版：安装根目录有配套 `UnityPlayer.dll`、`MonoBleedingEdge`、`NEKOPARA - Catboys Paradise_Data`。扫描到普通 Unity `.assets/.resS/.resource`、`level0` 至 `level4`，以及 `StreamingAssets` 下的 54 个 `.asset`、57 个 JPEG、3047 个 ACB 和 3046 个 AWB。文件扩展名只作为线索，须按签名与类型确认。

## 开发任务

- [x] 核对 `AdvMain`、`preinst`、`fullinst` 的职责与实际素材引用，验证现有 Unity 浏览和 PathID 读取。
- [x] 用游戏声明确定 CG、背景、角色及零件的归属；服装和表情必须按游戏声明互斥。整图和原始部件分开，未支持格式用明确诊断。
- [x] 复查 CRI ACB/AWB 的现有浏览与预览可复用性、以及脚本阅读，不把音乐和语音误当图像入库，不进行全量提取。
- [x] 加样本回归与合成校验、记录真实支持范围。不改动游戏安装。

## 样本证据与实施

- UnityFS 版本字符串为 `2019.4.28f1`，Managed 程序包含 Utage。场景包 `advmain.scenarios.asset` 内有 `settingList` 和 `importGridList`；`Character` 表共有 402 条 Dicing 声明，重复缩放行对应同一张原始图，按 `FileName + SubFileName` 绑定，不能叠加。16 份角色包包含 `textureDataList`。
- `Texture` 表为 37 张背景和 13 张事件图指向 JPEG。正式画面在 `fullinst/bg` 与 `fullinst/event`，7 张 `preinst/bg` 与 fullinst 同名图逐字节一致。九份 `texture/thumbnail/cg` 只供鉴赏列表使用。CG 的 `Thumbnail` 列能确定 3 张 `ev08`、2 张 `ev03` 分别属于同组。
- 3046 个 AWB 的首轨均为明文 `HCA\\0`、`ciph=0`。按 AFS2 声明的 ID 表、绝对偏移和对齐读单轨，保持原文件；ACB 至少显示实际 @UTF 结构。脚本沿用 Utage 网格现有阅读路径。

- 查到 5 个普通 SerializedFile 的内置 Sprite / Texture2D 缺 TypeTree，导致「其他」页和 file preview 漏项。用安装样本里实际内嵌的 Texture2D 树核对现有 2019.4 树（逐字段相同），用普通资源中的 Sprite 和 AudioClip 验证完整消费。为实测版本单独登记，不对其他未知补丁版本通配。


## 验收结果

- Catboys Paradise 资源回归通过：角色立绘 134 个声明视图、CG 13 张、背景 37 张、CG 缩略图 9 张；角色差分按 Utage Dicing 的 `FileName + SubFileName` 组合，不叠加互斥表情。
- 普通 Unity 对象补充 2019.4.28f1 的已核实内置 TypeTree：Texture2D 161、Sprite 119、AudioClip 1 均可解析；PathID 名称优先读取 MonoBehaviour 的 `m_Name`。
- CRI AFS2 / @UTF 支持已接入：ACB 显示 CueNameTable，AWB 按声明偏移列出轨道，明文 HCA 使用 Rust 解码；3046 个 AWB 首轨均为 `HCA\0`、`ciph=0`。
- `catboys_steam_gallery_and_cri`、内置 schema、严格 Clippy 通过。当前不执行 Utage 运行时逻辑，不把 CRI 音频加入图库图片分类。


## 复查任务：立绘组合与 CRI 播放

- [x] 逐项核对 Character 表的 `Pattern / FileName / SubFileName`，确认同一 Dicing 图不会跨服装或表情串用；对 `？？？` 占位行仅在同一文件存在唯一已知角色时归并，原始差分名保持不变。
- [x] 扫描 `preinst` 与 `fullinst` 下全部 ACB/AWB，验证 AFS2 偏移、ACB @UTF CueNameTable、明文 HCA 首轨和可播放采样；抽样外部 AWB 与 ACB 内嵌 AWB。
- [x] 检查音频对象的导出字节和播放状态，补回归测试后再标记完成。

## 复查完成记录

- 角色图库现按 `FileName + SubFileName` 选择单一 Dicing 声明，不再把互斥表情、服装或重复缩放行叠成一张图；`chara03_b1/b2` 中 Character 表写成 `？？？` 的行，只有同文件存在唯一的已知演员时才归并到该演员，仍保留原模式名称。回归结果为 16 个角色分组、134 个声明视图，0 项图库异常。
- CRI 回归覆盖 `preinst` 与 `fullinst` 的 ACB/AWB：ACB 可读 `@UTF/CueNameTable`，AWB 按 AFS2 的 ID、偏移、对齐列出轨道，明文 HCA 使用 Rust 解码；非 HCA 轨道保持二进制诊断，不伪装成可播放音频。
- `catboys_steam_gallery_and_cri` 通过：CG 13、背景 37、缩略图 9，Unity 内置对象 Texture2D 161、Sprite 119、AudioClip 1 均可解析；图库索引耗时约 0.3 秒，按需解码音频和图片。

## 全量资源复查（2026-12-29）

- [x] 复核 `StreamingAssets` 的全部图片来源：16 个角色 Dicing 资源包、10 个 cutin、18 个 manpu、9 个 CG 缩略图和 1 个剧情场景资源均被扫描；`fullinst/bg` 的 37 张背景与 `fullinst/event` 的 13 张 CG 全部进入图库，`preinst/bg` 的 7 张为已核实重复资源。
- [x] 递归扫描 `preinst/snd` 与 `fullinst/snd`，包括 `fullinst/snd/voice` 的嵌套目录；实测识别 3047 个 ACB、3046 个 AWB。所有 AWB 首轨均通过 AFS2 边界检查并识别为 HCA，抽样轨道能输出非静音 PCM。
- [x] 复查其他资源：cutin、manpu 和缩略图保持在“其他”或对应原始素材分组，逐项按需渲染无异常；音频银行不进入图片图库，仍可从文件树展开预览。
- [x] 回归测试 `catboys_steam_gallery_and_cri` 已扩展为递归音频审计，避免只检查顶层 `snd` 而漏掉 voice 子目录。

## AWB 逐轨解码复查

上一轮确认了 AWB 封包和首轨，实际只解码了抽样轨道，不能据此判断后续音轨。新增独立的 Steam 样本回归：递归枚举 `preinst/snd` 和 `fullinst/snd`，用资源查看器相同的入口逐轨解码，统计首轨和非首轨，检查输出帧数、声道长度和采样值；全静音单独计数，不视为解码失败。只在内存中验证，不导出音频。发现失败项时先记录封包、轨道和错误，再修改解码或索引逻辑。

- 实测：3046 个 AWB、3425 条音轨，其中 379 条不是首轨。3425 条均完整解码为有限值 PCM，失败 0，纯静音 0。非首轨分布：预装 BGM 5、流式音效 19、语音 200；完整安装 BGM 11、流式音效 144。完整安装的 3041 个独立语音 AWB 均为单轨。
- 回归名：`catboys_all_awb_tracks_decode`。测试固定封包及轨道数量，防止后续遗漏；本轮未发现需要修复的解码问题。未对声卡输出或主观听感做验收。
