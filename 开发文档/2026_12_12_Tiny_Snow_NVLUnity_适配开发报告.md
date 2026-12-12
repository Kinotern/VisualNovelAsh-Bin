# Tiny Snow / NVLUnity 适配开发报告

日期：2026-12-12
状态：已完成资源调查；实施中

## 目标

让 vnab 识别 E:\SteamLibrary\steamapps\common\Tiny Snow，进入 .nvldata 后继续浏览 UnityFS 节点及 Unity SerializedFile 对象；预览能可靠识别的纹理、音频、视频、脚本，并为其余 Unity 对象提供类型树或原始字节查看与导出。游戏普通 Unity 资源和 StreamingAssets 视频也应可见。

## 现场证据

- 资源位于 TinySnow_Data/StreamingAssets/StandaloneWindows/TinySnow/：audios.nvldata（247,510,833 字节）、scripts.nvldata（1,304,712 字节）、textures.nvldata（287,715,185 字节）。
- TinySnow_Data/StreamingAssets/Data/video/ 另有 mmlogomov.mp4 与 scoppvmp4.mp4。
- 本地 CNGALTools/001.NVL/NVLUnity 的 GameDBV1.cs 给出 Tiny Snow 的 32 字节 UnityFS 头和 12 字节循环异或密钥。对三个实际样本只读试解密后均出现 UnityFS 魔术、格式版本 6、Unity 版本 2018.4.26f1；头中声明长度与物理文件长度相同。
- 参考工具只负责把 .nvldata 恢复为 UnityFS，再交给 AssetStudio；其脚本动态转储支持列表没有 Tiny Snow，因此不能把通用 TextAsset 浏览误称为已经反编译脚本。
- vnab 现有 NekoConne Unity 解析器支持 UnityFS、SerializedFile 类型树、Texture2D、Sprite 和对象树，但与 NekoConne 路径及 Unity 6000 的无树补丁耦合。其块表在 v6 不跳过 16 字节哈希；需要用 Tiny Snow 实例确认并修正。现有对象预览也没有完整处理 AudioClip 的外部数据和一般 VideoClip。

## 实现思路

1. 新建独立的 NVLUnity 引擎插件，以 Tiny Snow 目录布局作为强识别条件，避免误认其他 Unity 游戏。目录树保留游戏原始资源名。
2. 将参考算法写成短小的 Rust 过滤器：前 32 字节恢复已验证的 UnityFS 头，其后按文件绝对偏移对 12 字节密钥取模异或。恢复后验证魔术、版本、总长度和块表范围，错误明确指出所在层。
3. .nvldata 作为双层容器：第一层解密得 UnityFS；第二层按块表解压，展示节点；SerializedFile 节点继续按类和对象浏览。大包只在打开时解码，缓存当前包，避免扫描目录时同时展开近 540 MB 的内容。
4. 抽取或复用现有 UnityFS/SerializedFile 类型树解析，补齐 UnityFS v6 差异及样本实际使用的序列化版本。先对三个包统计节点、类 ID 和资源格式，再针对真实类型实现预览。对象始终可查看结构或导出原字节；支持的格式才标记为可直接播放。
5. 图片优先 Texture2D/Sprite；脚本优先 TextAsset 的文本与二进制结构；音频按 AudioClip 实际存储格式选择解码器；视频区分外层 MP4 与 Unity VideoClip 的流引用。若音视频编码器暂不支持，保留可导出资源及准确格式提示，不伪造播放成功。
6. 检查 TinySnow_Data 中普通 .assets、.resS、level* 与 StreamingAssets 的浏览入口；不要只显示三个 .nvldata。
7. 加边界检查和最小回归样本：错误头、错误长度、跨 32 字节分段过滤、块表与对象表越界；用游戏实际三包做只读清点。静态检查结束后交由用户自行编译和运行验收。

## 验收标准

- 从 Tiny Snow 根目录能识别引擎，三份 .nvldata 均可双击展开到 UnityFS 内部节点，继续进入对象列表。
- 列表能区分纹理、音频、脚本等对象；可直接预览的内容正常显示，不能解码的对象仍能查看类型、长度、结构或原字节。
- 外层 MP4 和 Unity 普通资源可发现、可查看或可导出。
- 三包解析异常、取消与重新打开不造成界面长时间无反馈；错误信息说明具体失败层。
- 文档末尾补充实测覆盖清单和剩余限制，不把“可列出”混同“可播放”或“可编辑”。

## 任务清单

- [x] 核对游戏路径、样本头、参考工具算法与现有插件结构
- [ ] 用实际样本确认 UnityFS v6 块表、节点及 SerializedFile 版本和类分布
- [ ] 实现 NVLUnity 识别、解密及双层容器浏览
- [ ] 接入图片、音频、视频、文本及通用对象查看
- [ ] 检查普通 Unity 资源入口
- [ ] 做静态检查与样本验证，回填覆盖清单和开发日志

## 实施日志（2026-12-12）

### 样本实测

只读取三包的加密头、块表和第一个压缩块，不写入游戏目录：

| 包 | UnityFS 块 | 节点 | SerializedFile | 对象类别 |
| --- | ---: | --- | --- | --- |
| scripts.nvldata | 33 | 1 个 CAB | v17 / 2018.4.26f1 | TextAsset 105、AssetBundle 1 |
| audios.nvldata | 1,898 | CAB + .resource | v17 / 2018.4.26f1 | AudioClip 3,057、AssetBundle 1 |
| textures.nvldata | 10,107 | CAB + .resS | v17 / 2018.4.26f1 | Sprite 1,405、Texture2D 1,405、AssetBundle 1 |

- 三包块表均跳过 16 字节哈希后才能得到有效块数和节点；原 NekoConne 解析器对 v6 未跳过该哈希。
- 类型树 v17 的节点长度为 24 字节；共享解析器过去按 32 字节读取，现按 v19 分界处理。
- audios 的 .resource 流开头实测为 FSB5；使用现有媒体层尝试解码。纹理 .resS 为原始贴图数据，按对象的偏移与长度读取，不整包解压。

### 已实现

1. 把 NekoConne 已有的 UnityFS、SerializedFile、类型树、LZ4 和纹理解码移入共享 vnab-unity crate，原插件改为引用同一实现。保留 Unity 6000 专用的无树补充数据。
2. 新增 vnab-nvlunity 插件，凭 Tiny Snow 的三份资源包定位游戏。
3. .nvldata 头修复和绝对偏移异或；块表只读解压；按需解压节点或单个流范围，避免纹理包约 1.32 GB 的解压后流整体驻留内存。
4. 原生文件树展示 TinySnow_Data 下的 .assets、.resS、.resource、level0、globalgamemanagers 和 StreamingAssets 视频；.nvldata 继续展开 CAB/资源流、类和对象。
5. Texture2D、直接纹理引用的 Sprite、TextAsset、AudioClip 和 VideoClip 接入预览；未知 Unity 类按类型树展示字段，保留原始字节导出路径。普通 MP4 使用文件路径播放，避免预先载入到内存。
6. 对缺少纹理格式、外部流、音视频解码失败等情况给出具体信息。单次资源读取限制 256 MB，避免误操作申请 1.32 GB 内存。

### 验证与待验收

- 用独立只读探针确认了三个包的头、块表、节点、SerializedFile v17、类 ID 和对象数，以及 FSB5 流魔术。
- 新增 crate 的 cargo fmt 检查通过；Cargo 工作区清单的离线只读元数据检查通过；git diff --check 通过。
- 按用户要求未编译、未打包。GUI 中纹理颜色、Sprite 裁切、FSB5 播放和脚本实际文字仍需用户编译后逐项验收。若 FSB5 的具体子编码未被随程序提供的 FFmpeg 支持，界面会显示解码原因并保留原始对象查看。超过 256 MB 的整条 .resS 流暂不能通过当前一次返回 Vec 的导出接口直接导出；其中单个贴图的按需预览不受此限制。

## 任务完成情况

- [x] 核对游戏路径、样本头、参考算法与插件结构
- [x] 确认 UnityFS v6 块表、节点、SerializedFile v17 与类分布
- [x] 实现 NVLUnity 识别、解密和双层容器浏览
- [x] 接入图片、音频、视频、文本与通用对象查看代码
- [x] 接入普通 Unity 文件与外层视频入口
- [x] 完成静态检查和样本探针验证
- [ ] 用户编译后的实际 GUI/播放验收

## 2026-12-12 复测问题与修订任务

用户实测的 uisel.tjs.compiled 被错误地以纯文本渲染，出现控制符转义和无意义长行。原因不是 .nvldata XOR 错误：抽取 827 字节原始脚本后，前缀是 FF + 小端类型名长度 + “NVLMaker.ScriptObjectExpression, Assembly-CSharp”，随后是 ScriptProperty[]、ScriptLiteral、ScriptDataString 等对象和字段。当前实现只要 std::str::from_utf8 成功就视为文本；UTF-8 允许 ASCII 控制字节，所以误判必然发生。

本地 NVLUnityScriptDumper 并未提供独立格式解析器。它向游戏进程注入 DLL，反射调用 NVLMaker.ProjectHelper.LoadScriptBinary(byte[]) 和 SaveScriptJSON(ast, JsonWriter)。工具手册的脚本支持列表不含 Tiny Snow。不能把该动态运行方案直接接进静态查看器，也不能把“提取可见字符串”称作完整脚本反编译。

修订任务：

1. 对 TextAsset 按实际内容识别：标准文字才进文本阅读器；NVLMaker 二进制 AST 进入结构化阅读器，保留类型、可读字符串和偏移；不支持的二进制明确说明并保持 Hex/原始导出。
2. 调查 AST 的 FF 类型名、FE 引用、字符串和数组布局。只解析经过多个脚本样本验证的结构；未知字段不推断语义，避免误导。
3. 对真实 audios 流的 FSB5 检查 codec 和 setup ID，与现有 GX4 FSB5 解码链对比，修正把 FSB5 直接送给通用音频解码器的问题。
4. 对 textures 的 Sprite/Texture2D 引用和外部 .resS 偏移做实际样本校验；确认预览失败时输出确切字段和值。
5. 继续按用户既有要求，不代替用户编译或打包；用只读样本探针和静态检查验证，完成后记录仍需 GUI 验收的项目。

### 修订实施与样本核对

- 将 Unity `TextAsset.m_Script` 作为预览与原始导出的实际内容。先识别 NVLMaker 编译脚本，再判定普通 UTF-8 文本；含 NUL 或非换行、制表符的控制字节不再误入纯文本阅读器。`uisel.tjs.compiled` 的 827 字节样本起始为 `FF 30 00 00 00` 与 `NVLMaker.ScriptObjectExpression, Assembly-CSharp`，随后是属性、字面量和数据字符串类型。可读视图仅列出识别到的字段与取值，Hex 保留完整字节。
- `section 01.bkscr.compiled` 的 139,209 字节样本含数百段中文叙事文本，按文件中出现顺序提取供阅读。此视图没有还原条件、跳转、表达式或完整 AST；界面明确写出这一点。二进制结构的具体偏移仍通过 Hex 查看。参考项目的 `LoadScriptBinary`/`SaveScriptJSON` 是运行时 IL2CPP 调用，不能当作已公开的静态反编译算法。
- `audios.nvldata` 的首个 FSB5 样本实测 mode `0x0F`（Vorbis），setup ID `0xD6E0BBD4`；共享的 setup 表包含该 ID。预览现先复用 GX4 的 FSB5→Ogg 封装，再进入媒体解码器，并在属性里展示 FSB5 头或具体错误。FSB 解析器和 setup 表移到 `vnab-unity`，GX4 继续引用同一份代码。
- `textures.nvldata` 的类型树包含 `m_RD`、`m_SpriteAtlas`、`m_RenderDataKey`、`textureRect`、`settingsRaw` 和 `m_StreamData`；抽样 Texture2D 对象有 1600×900、BC1 格式以及 `archive:/CAB-… .resS` 外部流路径。Sprite 增加图集引用与渲染键查找；遇到旋转图集明确报出 `settingsRaw`，避免错误裁切。

### 本轮验证与剩余范围

- 独立只读探针检查了真实脚本对象、类型树字段、纹理对象头、FSB5 codec 与 setup ID。`cargo metadata --offline --locked --no-deps`、`cargo fmt -p vnab-nvlunity -p vnab-unity -- --check` 和 `git diff --check` 通过。
- 按用户要求没有编译、打包或启动 GUI。运行时图片颜色与 Sprite 图集裁切、音频播放效果、脚本阅读界面仍需用户编译后验收。当前脚本视图是保守的可读内容提取，完整 NVLMaker AST 静态反编译尚未实现；若要提供可编辑且可回写的脚本，需单独逆向序列化格式并建立回写验证。

## 图库与搜索补充计划（2026-12-12）

### 已核对的缺口

- `NvlUnityGame` 尚未实现 `Game::gallery`，所以立绘查看器对 Tiny Snow 不能建立任何分类；普通浏览器能列图并不代表图库能搜到图。
- 独立只读索引探针核对 `textures.nvldata`：SerializedFile 共 2,811 个对象，含 Sprite 1,405、Texture2D 1,405、AssetBundle 1。Sprite 与 Texture2D 基本一一同名；图库以 Sprite 为展示入口，避免重复 2,810 项。普通资源树仍展示两类对象，方便检查源纹理。
- Sprite 名字中 `scfig*` 533 张、`cbcg*`/`spexcg*`/`excgfig*` 595 张、其余 277 张。`cbcg*_thum*` 与 `excgfig*_thum*` 属鉴赏 UI 缩略图，应从 CG 正片分到“其他”；`scbackground*`、`bgstaff*` 属背景。

### 实施任务

1. 基于真实 Sprite 索引建立“立绘 / CG / 其他”三页。按 `scfig`、`spexfig`、`cbcg`、`spexcg`、`excgfig` 等游戏资源名分类；未知前缀一律进入“其他”，保证没有素材因分类不明而丢失。
2. 索引阶段只读 SerializedFile 元数据与名字，图片在打开缩略图或大图时按需解码；变体标签保留完整资源名，让图库搜索可以命中编号、姿态和缩略图后缀。
3. 将背景素材接入图库背景列表；支持按 Sprite 导出 PNG，单项失败记录原因并继续其他项。
4. 核对两条搜索路径：图库搜索可查组名和完整变体名；全局搜索能遍历三份 `.nvldata` 的 UnityFS 节点、类与对象，名字、已提取的脚本文字及 Hex 各自按界面选项工作。对大 `.resS` 仅搜索名字，不整条读入内存。
5. 对分类总数、重复和遗漏做静态核对；用户编译后再验收 GUI 中的缩略图、分类及搜索结果。

### 图库实现与搜索审查结果

- 新增 `NvlGallery` 并接到 `Game::gallery`。只以 Sprite 建图库，Texture2D 仍保留在普通资源浏览器；每张 Sprite 用对象索引生成唯一键，避免 `black` 等重名资源覆盖。缩略图、大图和背景图均在请求时才读对应 `.resS` 区间与解码。
- 按实际名称分类，静态探针对全部 1,405 张 Sprite 的核对结果是立绘 536、CG 571、其他 298，合计恰为 1,405，无分类遗漏。`_thum` 系列进入“鉴赏缩略图”；背景、界面和未知素材分别进“其他”下的分组。立绘与 CG 的分组仍使用游戏资源前缀，变体标签保留完整名称。
- `scbackground*`、`bgstaff*` 同时列入可选背景；PNG 批量导出逐张处理并记录失败项。图库索引只读对象名字与类型，不在打开窗口时解码全部 1,405 张图。
- 图库搜索使用完整变体名、组名和键；`scfigrong_a_nol_024`、`cbcg01a_073`、`scbackground09f` 等名字都保留。全局搜索按游戏目录→`.nvldata`→CAB→类型→对象遍历，三包的对象类合计包含 TextAsset 105、AudioClip 3,057、Sprite 1,405、Texture2D 1,405；名字检索覆盖这些对象。TextAsset 的内容检索走已提取的阅读文字，Hex 走原始脚本字节。图片和音频按文件名可搜，原始字节搜索读取 Unity 对象数据，不跨越外部 `.resS`/`.resource` 媒体流；超 256 MB 的流节点只按名字匹配。
- 修复搜索时对每个对象重复解压同一 CAB 的问题：对象位置与游戏共用一个带锁的已解析节点缓存，批量并行搜索时同一节点只由一个线程读取，其余复用。切换到另一资源包时才换缓存。
- 先完成 Tiny Snow 的图库和搜索；后续按两款游戏自己的路径、密钥和素材名规则扩展，见文末记录。

本轮静态检查：`cargo fmt -p vnab-nvlunity -- --check`、`cargo metadata --offline --locked --no-deps`、`git diff --check` 通过；用户将自行编译和验证 GUI 搜索、缩略图及导出。

## 同引擎后续样本：昙花与梦末

用户要求先完成《茸雪》（Tiny Snow）的图库和搜索，再处理《Epiphyllum in Love》（昙花）及《Dream Ending》（梦末）。参考项目 `GameDBV1.cs` 将后两者列为 V100，将茸雪列为 V101；V100 的 UnityFS 头版本字符串为 `2018.4.0f1`，V101 为 `2018.4.26f1`，三者使用不同的 12 字节异或密钥。独立只读探针对三部游戏 `textures.nvldata` 的文件长度与按各自参数还原的 UnityFS 声明长度核对一致：茸雪 287,715,185 字节、昙花 320,564,998 字节、梦末 128,004,459 字节。V100 头比 V101 短一字节，块表偏移必须由实际头字符串计算，不能套用固定偏移。

后续任务：按解密后的 UnityFS 头与声明长度选定明确的游戏配置；用三个包逐一检验 SerializedFile 类和外部流；分别核对 Sprite 命名后配置图库分类，未知前缀保留在“其他”；搜索路径和缓存继续复用已经完成的茸雪实现。梦末另有 `patch.nvldata`，需要检查其资源覆盖关系，不能仅凭额外包存在就假定与主包合并规则。

### V100 图片索引实测

独立只读探针按 V100 的实际头长计算块表偏移，从两款游戏的 `textures.nvldata` 取出 SerializedFile 对象表：昙花有 Sprite 1,278、Texture2D 1,278、AssetBundle 1；梦末本体有 Sprite 607、Texture2D 607、AssetBundle 1。梦末 `patch.nvldata` 的类型顺序与本体不同，含 Sprite 374、Texture2D 374，另有音频等对象。补丁 Sprite 与本体 Sprite 名称交集为 0，所以图库应把 374 张补充素材一起列入，不能只扫描主纹理包，也无同名覆盖需要推断。

素材前缀与茸雪不同：昙花有 `figyin`、`fighua`、`figteacher`（立绘），`thcg`、`thmov`、`vcr`（CG/剧情图帧），`thbg`（背景）；梦末本体有 `mmfig`（立绘）、`mmcg`/`mmqcg`（CG）、`mmbg`（背景），补丁有 `figabig`/`figasm` 等人物素材、`cgas`（CG）和 `background`。分类需按作品设置；未知名称始终保留在“其他”。

### 两款游戏的适配实施

- 引擎识别加入《Epiphyllum in Love》和《Dream Ending》各自的 `StreamingAssets/StandaloneWindows` 路径；仍要求目录里同时有 `textures.nvldata`、`scripts.nvldata` 和 `audios.nvldata`，避免误识别普通 Unity 游戏。
- `Bundle::open` 对 `.nvldata` 依次尝试三套明确的头与异或密钥，通过还原后的 UnityFS 魔术、版本字符串和声明长度等于文件长度选择配置。块表位置继续从实际头字符串读取，因此兼容 V100 与 V101 的一字节差异。
- 图库按作品前缀分类，只索引 Sprite；《Dream Ending》将 `textures.nvldata` 和 `patch.nvldata` 的 Sprite 合并，键包含来源包序号与对象序号，重名也不会互相覆盖。两包元数据一起参与缓存签名；渲染和导出按来源取对象与外部纹理流。搜索仍可通过普通资源树遍历两个包的对象名。
- 本地只读对象表核对显示预期索引数为《Epiphyllum in Love》1,278 张 Sprite，《Dream Ending》本体 607 张加补丁 374 张，共 981 张。未知前缀进入“其他”，不作为过滤条件。
- 独立只读头部探针对三款游戏共 10 份 `.nvldata` 逐一核对还原后的 UnityFS 声明长度，全部与实际文件长度一致；其中包含《Dream Ending》的 `patch.nvldata`。静态检查：`cargo fmt -p vnab-nvlunity -p vnab-unity -- --check`、`cargo metadata --offline --locked --no-deps`、`git diff --check` 通过。按用户要求未编译、打包或启动 GUI；两款游戏的实际 Sprite 裁切、音视频和搜索操作仍待用户运行后验收。
