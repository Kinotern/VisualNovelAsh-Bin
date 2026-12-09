# NEKOPARA Vol. 3 KCS、TAG、PSZ、CST 预览修复

## 目标与约定

依据游戏安装样本修复 `kcs.int` 的 KCS 报错，并补齐 `pcm_tag.int` 的 `.tag`、`psz.int` 的 `.psz`、`scene.int` 的 `.cst` 预览。先定位格式和当前调用链，再实现；用户自行编译与 GUI 复测，本轮不代编译或打包。

## 初步证据与参考

- 用户截图：`Select.kcs` 报“cp932、gbk 都解得开；剧本说话人名 38 个与 startup.xml voice 0 个不匹配”。这是共用 `Read::resolve` 的编码仲裁误用于 KCS。
- Vol. 3 的 `psz.int` 有 135 个 `.psz` 成员，体积约 214.8 MB；`pcm_tag.int` 是 `.tag` 的主要来源。先核对文件签名与数据结构，不能仅凭扩展名把 `.psz` 当成 PSB。
- 开源参考：[TriggersTools.CatSystem2 的脚本格式说明](https://github-wiki-see.page/m/trigger-segfault/TriggersTools.CatSystem2/wiki/Script-Formats)、[CST 结构说明](https://github-wiki-see.page/m/AtomCrafty/TriggersTools.CatSystem2/wiki/CST-Scene)、[GARbro 的 CatSystem2 支持](https://github.com/morkt/GARbro)、[CatSystem2 扩展名调查](https://github-wiki-see.page/m/trigger-segfault/TriggersTools.CatSystem2/wiki/Brute-Forcing-KIF-Archives)、[FreeMote 的 PSZ 外壳说明](https://github.com/UlyssesWu/FreeMote/wiki/PSB-Shells%2C-Types%2C-Platforms)。TAG 的字段含义须以实际字节和关联音轨核对。

## 任务

- [x] 提取四类代表样本，记录签名、字段、现有预览失败点与开源实现的适用范围。
- [x] KCS：修正无 voice 表时的编码判定，保证字节码反汇编内容可读且可回编。
- [x] TAG：确认与 OGG/LV 的关系，提供适合人阅读的结构化预览。
- [x] PSZ：核对为 PSB 压缩外壳；复用 PSB/E-mote 解码与静态图像预览能力。
- [x] CST：核对当前通用编码报错与剧本文本视图，修正并保留显式编码设置。
- [x] 样本结构核验与静态检查；不编译、不打包。新构建的 GUI 行为待用户复测。

## 开发日志

- 2026-12-08：建立计划。KCS 截图报错与上轮 FES 相同，先查自动编码仲裁；确认 Vol. 3 `psz.int` 包含 135 个 `.psz`。
- 2026-12-08：解包 `kcs.int`、`pcm_tag.int`、`psz.int`、`pcm_a.int`，复用已解出的 `scene.int`。旧构建对 `Select.kcs` 与 `01.cst` 指定 CP932 后均能导出可读反汇编；当前自动模式在 CP932/GBK 同时可解时错误调用全游戏 voice 表核对。
- 2026-12-08：895 个 TAG 文件长度均为 24 的倍数，每条前 20 字节是 NUL 补齐的 ASCII 标签、后 4 字节是 LE 数值；有 7 个文件的数值不递增，因此预览保留原顺序。`A_01_002.tag` 数值 2714，对应 OGG 长 4.648 秒；把秒数作为“毫秒推算”展示，并保留原数值。
- 2026-12-08：135 个 PSZ 文件均有 `PSZ\0` 外壳；抽样 zlib 解压为 PSB v4。FreeMote 的 `PszShell` 同样按 16 字节头 + zlib 处理。项目已有 PSB/E-mote 源码；新增无插件入口的内部共享库以供 CatSystem2 预览静态姿势和结构树。
- 2026-12-09：补查全部 135 个 PSZ：压缩长度字段与文件长度一致，流式解出的前 8 字节全是 PSB v4、加密标志 1；无外壳长度或签名异常。PSB 解析器会从加密头校验和推断密钥，必要时仍尝试 NEKOPARA 已知密钥。
- 2026-12-08：旧版 CLI 对提取出的 `kcs.int`、`scene.int` 文件夹显式指定 CP932，73 份 KCS/CST 脚本全部成功导出；这是对既有解析/排版的样本验证，不代表新构建已运行。TAG 的 895 份记录由独立脚本全部通过长度和标签结构检查。
- 2026-12-08：`rustfmt --check`、`git diff --check` 通过；Cargo.lock 已登记新共享库。未做编译、打包或 GUI 运行验证，用户构建后重点检查 `Select.kcs`、`01.cst`、`A_01_002.tag`、`ca01_l_body_1.psz`。
- 2026-12-09：用户构建报 `vnab-psb` 缺少 `bcdec_rs`。共享 E-mote 源码在 BC3 纹理解码处直接调用它；已将该依赖加入共享库清单和 Cargo.lock，并逐项核对同一批源文件的其他外部 crate 路径。
- 2026-12-09：用户的下一次全工作区 Release 构建成功。`vnab-psb` 的 7 条 dead_code 警告来自共享 PSB 源码中仅 KiriKiri 插件使用的流式索引辅助函数；在共享库的模块声明处局部允许，保留原插件的告警行为。另一条未来兼容警告来自 GUI 的 `gpui → stacksafe → stacksafe-macro → proc-macro-error2 2.0.1`，与本次 PSB 改动无关。
