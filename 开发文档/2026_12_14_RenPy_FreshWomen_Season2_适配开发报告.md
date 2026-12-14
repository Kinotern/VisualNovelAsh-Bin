# Ren’Py / FreshWomen Season 2 适配开发报告

日期：2026-12-14

## 已确认情况

- 主游戏包含 Ren’Py 7.5.3 / 8.0.3 共用版本源（构建号 22090809），不能用互联网其他版本的偏移代替当前格式。
- game 下有 12022 JPG、2671 WebP、310 PNG、454 WebM、7429 Opus、457 RPY、160 RPYC。160 个散文件 RPYC 均有对应 RPY；archive.rpa 含 scripts/settings/ripple.rpyc（与散文件重名，需单独验证归档版本）。
- RPA 为标准 RPA-3.0：zlib + pickle 字典，偏移和长度 XOR header key；支持多段与前缀。
- RPYC 为 RENPY RPC2 多槽结构；槽 1 为 zlib 压缩的 AST，不能作为普通文本读取，也不能执行 pickle。
- 两个附加游戏有独立 game / renpy 目录及大量 AVIF，需独立识别，避免扫描引擎 Python 库或跨游戏覆盖同名资源。

## 参考与实现边界

- 官方 loader.py：https://github.com/renpy/renpy/blob/master/renpy/loader.py
- 官方 script.py：https://github.com/renpy/renpy/blob/master/renpy/script.py
- 官方图像定义：https://www.renpy.org/doc/html/displayables.html
- unrpyc（MIT）：https://github.com/CensoredUsername/unrpyc ，参考 AST 解读方法，不引入 Python 运行依赖。
- rpatool：https://github.com/shizmob/rpatool （原仓库已归档，迁移至 Codeberg），仅作格式交叉参考。

采用纯 Rust 插件。Pickle 解析为带引用的数据图，不加载 Python 类、不调用 GLOBAL / REDUCE 指向的函数。设置解压、对象数、操作数和递归深度上限，检查段范围及取消请求。编译脚本输出可阅读的对话、流程和嵌入代码；复杂 screen / ATL 保留结构信息，不宣称完整反编译可回编。

## 任务

- [x] 插件注册、目录证据及独立游戏根目录识别。
- [x] RPA 2 / 3 安全索引、虚拟目录、分段与前缀读取，散文件优先。
- [x] RPYC 旧版 / RPC2 解压和非执行 pickle 解析；RPY 保留原文，RPYC 有源码时优先显示原文，仍独立验证二进制解析。
- [x] 图片 / 音频 / WebM 预览，视频直接使用流式播放器，避免预解码全片。
- [x] 图库扫描全部图像，依据脚本 scene / show / image 与目录分别标记剧情图、角色、UI；未确定素材保持可见，不猜测叠加全部表情。
- [x] 记录动态表达式 / ATL / screen 的静态解析边界，防止把动画帧强行合成单图。
- [x] 单元测试：恶意 pickle 不执行、损坏长度、共享引用、RPA 多段、取消。
- [x] 实际游戏核验：所有 RPA 成员、全部 RPYC、图库资源覆盖、代表性图像 / 音频 / 流式视频载体。

## 验证记录

实施后补充实际结果与剩余限制。

## AVIF 实测后追加方案

现有 FFmpeg 的原生 AV1 依赖硬件解码，在本机两个附加游戏的 AVIF 上返回无法获得像素格式。
选择 avif-decode 3.0.0（BSD-3-Clause）+ rav1d 1.1.0（BSD-2-Clause）纯 Rust 软件解码。
本地保留 avif-decode 源码以禁用 rav1d 默认 asm，不增加 NASM / 外置 C 库依赖；增加帧像素上限。
未采用 zenavif，其当前许可证为 AGPL / 商业双许可。新路径需要单独实盘解码验证，不能用资源数量代替成功解码。

## 实施与最终验证

实现模块位于 engines/renpy：archive（RPA）、pickle（非执行对象图）、script（AST 阅读）、catalog（散文件/封包覆盖）、game（浏览与媒体）、gallery（图库）、avif（软件图像解码）。未将游戏 Python 解释器、反编译器脚本或游戏素材带入程序。

游戏扫描只进入选定游戏的 game 目录，排除 saves/cache/开发目录，不扫描附加游戏的 Python 标准库。主程序与附加游戏分别作为游戏打开。按引擎默认逆字典序处理封包，散文件覆盖同名成员；自定义 config.archives 顺序暂不执行推断。

| 游戏 | 生效资源数 | RPYC | 图库图片+视频 | 剧情引用归类 |
| --- | ---: | ---: | ---: | ---: |
| FreshWomen Season 2 | 23539 | 160 | 15457 | 11403 |
| ChloesDesireExpress | 10259 | 1355 | 6787 | 2225 |
| Julia In Japan | 8755 | 209 | 7628 | 3003 |

主游戏图库包含 15003 张图片和 454 段视频，未遗漏图片/视频文件。其余 4054 项按原目录保留在其他素材中，不能仅凭人物名或图片大小声称它们都是可合成立绘。角色定义是 Character 文本变量，并不等于存在可拆分的角色立绘。

从实际 quad_hd_hack.rpy 确认 _scan_images_directory_2 的 @N 高清图注册规则，补齐逻辑名到 @2 文件的引用与差分归组；不缩小原图像素。原来漏识别的高清剧情图不再全部归入其他。

验证命令与结果：

- cargo test --release -p vnab-renpy --lib --offline --locked -- --include-ignored --nocapture：主游戏 5 项测试全部通过；另以两个附加游戏目录分别运行实盘测试，均通过。
- 共 1724 个生效 RPYC 均独立解析，不依赖同目录 RPY；所有实际 RPA 的 4 个归档成员也分别读取，编译成员单独解析通过。
- 对主游戏 ep1_02_meet_lily 验证对白正文和 show 图像语句；主游戏 ep9 高清资源验证 CG 分类。
- RPA 2/3、非零 XOR key、多段+前缀、越界段、损坏 RPC2 槽、非法 memo、循环引用、取消，以及 GLOBAL/REDUCE 仅记录不执行等测试通过。
- JPG/PNG/WebP 各游戏存在的格式抽样解码；两个附加游戏各一张 AVIF 经新 Rust 软件路径成功解码。并未逐张解码整库图片。
- 使用当前生产 vnab_media.dll 的只读 ABI 探针验证 WebM 解出 1920×1080、60fps 视频帧；Opus 样本解出 48000Hz 单声道、56400 帧。不是仅检查扩展名。
- cargo clippy --release -p vnab-renpy --lib --tests --offline --locked -- -D warnings：通过。
- git diff --check：通过。

## 已知边界与用户验收

- RPY 优先显示原始文本；RPYC 缺少源码时显示静态 AST 阅读结果，不保证可原样回编。复杂 screen / transform / ATL 使用结构视图；嵌入 Python 只显示，不运行。动态表达式、layeredimage 条件与任意 Python Composite 尚不能重现完整游戏运行画面，不能把差分全部叠起来冒充结果。
- RPYB 是 Python 编译缓存，目前保留原始字节浏览，不作为剧情正文解析，也不读取执行存档。
- RPA 1、非标准加密/混淆 RPA、RPYC 混淆变体不在本轮承诺范围；遇到未知 opcode 明确报错。
- 软件 AVIF 当前为静态图；支持高位深及 Alpha 转 RGBA8，HDR 色调映射、动画 AVIF 未纳入本轮。
- 图库及封包解析已测试，GUI 实际操作仍需用户自行构建后验收：打开主目录/附加游戏目录、RPA 虚拟目录、RPY/RPYC 阅读、CG 高清差分、WebM 播放与 Opus 声音。
