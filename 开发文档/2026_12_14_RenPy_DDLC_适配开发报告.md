# Ren’Py / Doki Doki Literature Club 适配开发报告

日期：2026-12-14

## 实际版本与资源调查

- 目标目录为 Steam 安装版 `Doki Doki Literature Club`，运行时包含 `renpy/`、`DDLC.py`、`DDLC.exe` 和 `game/`。`renpy/vc_version.py` 构建号为 2187；静态读取 `renpy/__init__.py` 得到版本元组 6.99.12.4.2187。启动脚本要求 Python 2.6+，因此不能假定新版 Python 3 pickle 字符串类型。
- `game/` 有 4 个 RPA 封包（audio、fonts、images、scripts），没有散装 RPY/RPYC。封包头是标准 RPA-3.0，XOR key 为 `42424242`；索引需要兼容旧 Python 2 pickle 编码。
- 游戏根目录（`game/` 之外）有四个 `characters/*.chr`：monika 是 PNG RGB 800×800，natsuki 是 JPEG RGB 528×647，sayori 是 Ogg Vorbis，yuri 是严格标准 base64 编码的 UTF-8 文本（解码 22,753 字节、22,481 字符，重新编码与原文件完全一致）。这些扩展名不能用于确定媒体类型；文本只显示，不执行。
- 基线 targeted 测试已能读取 RPA 归档，但图库剧情分类断言失败：`no scene images were identified`。需检查旧 Python 2 pickle 中字节字符串字段和实际 RPYC AST；反编译成功/输出非空本身不足以证明对白或图像语句已读出。

## 适配方案

- 保持 RPA-2/3、分段和前缀支持；按样本验证 Python 2 pickle protocol 2 的 BINSTRING / UNICODE、LONG 等安全解析。GLOBAL、REDUCE 只作为惰性节点保存，绝不调用 Python。
- 扫描 DDLC 的实际 RPYC 编译数据，适配必要的 RPC2 / AST 结构，输出可验证的对白、label、image、scene/show 内容；无法可靠恢复的内容明确作为静态/原始资源展示。
- 用魔数识别伪装媒体；`.chr` 图片进入其他素材图库，音频在文件浏览器播放，yuri 文本以可读文本显示并保持原始 bytes。避免把不相关图层自动合成。
- 保留原资源路径和原始字节，游戏目录只读；针对 DDLC 加入真实正文断言以及媒体签名预览测试。

## 验证记录

实施后补充扫描数量、脚本覆盖、正文 / 媒体预览结果、测试命令及已知限制。

## 已完成任务与实现

- [x] 由用户指定的 gpt-6-luna 子代理实现旧版 Bytes 字段文本读取、魔数预览、外置 CHR 与 Base64 正文读取；后续子任务实现 displayable.rs 静态表达式解析。
- [x] 主代理复审并接入图库、静态 ATL 脚本阅读、组件查找、透明合成、导出与回归验证。
- [x] 修复 Python 2 AST 字节字符串字段不可见的问题；仅有效 UTF-8 Bytes 可作为正文读取，二进制值保持原样。
- [x] 修复状态字典更新语义：相同字段后写入的值优先，不能让旧 duration=None 隐藏后续有时长的状态。
- [x] 支持 Image.code 及严格的单语句 RawBlock / RawMultipurpose 表达式。正确处理类默认 warp_function=None、circles="0"；含动画、时长、插值属性等情况不冒充静态定义。
- [x] 纯字面 im.Composite / Composite：限制表达式 64 KiB、组件 256、维度 32768、画布 64M 像素；拒绝调用、尾随代码和不完整参数，允许负偏移并正确裁切。
- [x] 根据 Character / DynamicCharacter 的 image 标签区分角色定义，不硬编码四个人名。命名表情与原始素材分别保留；不把表情差分全叠在一起。
- [x] 组件查找使用标准 images/ 前缀与大小写回退索引，保留原始路径；外置 characters/*.chr 不覆盖封包/散文件正式资源，不参与角色自动命名。
- [x] 建库只收集定义和组件引用，打开差分时按需解码和合成。图库保留全部原始图像、视频及魔数识别的 CHR 图像。
- [x] 文件列表使用 64 字节文件头判断 CHR 媒体类型；RPA 前缀读取正确跨越索引前缀和多段，不提前读取整份大资源。
- [x] Base64 文本预览保持原始 c.bytes；.chr 图片尺寸与文件类型验证，音频复用生产媒体后端。

新增模块：displayable.rs（子代理：静态语法与 AST）、gallery_composite.rs（主代理：合成与导出），实盘测试独立到 sample_tests.rs，通用单元测试不要求本地安装游戏。

## 主代理审核与验证结果

DDLC 本地实盘：579 项生效资源，4 个 RPA 中 573 个成员全部可读取；35 个 RPYC 独立解析为 37221 行静态阅读内容，验证真实对白、章节 label、全局 start 入口、scene/show 语句。

图库共 1229 个预览项：459 个原始可视资源和 770 个命名静态组合。770 个组合来自 751 条不同的字面合成表达式，角色别名可共用相同组件；按分页统计立绘 770、CG 91、其他 368。原始素材与外置/归档 CHR 图像均保留，不能把组合数量误当成资源文件数量。

独立像素审核：从封包读取 natsuki/2bl.png、2br.png、q.png，用 Pillow 在 960×960 上按源顺序合成，和真实图库渲染结果对比。复审发现通用浮点混合会在 455 个抗锯齿边缘像素上损失 1 级 RGB，已改用整数直通/Alpha 混合；最终逐像素一致，最大差值 0，RGBA SHA-256：`2875f709eb3a8340996a6f70bb96110dffdf965ecdc488ff014cb59392ee611a`。测试包含负偏移、透明边缘及半透明层叠。

CHR 验证：monika PNG 800×800、natsuki JPEG 528×647；yuri Base64 正文成功还原、原始字节与磁盘原件一致。通过当前生产 vnab_media.dll 的只读 ABI 探针单独验证 sayori Ogg：44100Hz、单声道、280028 帧。未在没有媒体后端的插件单元测试中用假音频代替真实解码。

验证命令：

- `cargo test --release -p vnab-renpy --lib --offline --locked -- --include-ignored --nocapture`，环境变量 VNAB_RENPY_GAME_DIR 指向 DDLC；13 项测试通过。
- FreshWomen 主游戏、ChloesDesireExpress、Julia In Japan 分别运行实盘回归：160 / 1355 / 209 个 RPYC 均通过；图库覆盖分别 15457 / 6787 / 7628，未发生资源漏收。
- `cargo clippy --release -p vnab-renpy --lib --tests --offline --locked -- -D warnings` 通过。
- `git diff --check` 通过。

## 边界与后续验收

完整 Python / ATL 动画、LiveComposite 动态掩膜与任意运行时条件不执行；保留结构阅读和原始素材。RPYB 缓存、存档状态、CHR 内进一步的隐写谜题不是本轮解析目标。命名图像定义当前按静态文件顺序收集，不声称模拟全部初始化优先级或条件分支。

仍需用户构建后验收 GUI：选择 DDLC 根目录，展开 RPA，检查对白阅读；立绘页选择角色和表情；其他页查看 CHR 图片；文件浏览器打开 CHR 音频与文本。实际 GUI 播放和交互没有作为本轮自动测试已通过的结论。
