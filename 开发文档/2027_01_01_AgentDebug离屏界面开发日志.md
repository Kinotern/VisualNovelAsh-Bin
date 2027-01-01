# 2027-01-01 · agent-debug 离屏界面与回归协议

## 用途与边界

让人继续用桌面版，测试进程单独运行真实的 GPUI 浏览器。它不查找也不连接正在使用的窗口，不需要桌面控制工具。只接收本地管道或脚本指令，不开监听端口，不通过系统鼠标、键盘、剪贴板或截屏获取数据。只在开发者主动构建的独立 Windows 程序中启用；不是在普通版里启动隐形服务。

- 入口：`crates/vnab-gui/src/agent_main.rs`、`agent_debug.rs`，Cargo feature `agent-debug`。独立进程的 APPDATA、LOCALAPPDATA、临时目录、缓存及个人密码本都在新会话目录下。使用程序旁的 lib、plugin 和 PSWBook 模板。默认关闭选中即播放和视频声音。单包直接解压默认改到会话目录；打开资源管理器被禁用。
- 窗口：GPUI TestWindow + DirectWrite，加载真实主题资源。所有输入发往内存里的窗口；时间、异步任务与绘制随指令推进。空闲时等待读入，后台工作需要用 wait 或 until 继续轮询。
- 图像：`third_party/gpui/src/platform/test/capture.rs` 从已经绘制的 GPUI 场景与贴图生成 PNG，非屏幕截图。支持常用背景、边框、字形、图标、位图；渐变、阴影、自绘路径、 GPU 视频表面等不保证与桌面像素一致。当前协议面向主浏览器，不覆盖独立查看器窗口、系统 IME、原生文件对话框或桌面 GPU 验收。
- **不是文件系统沙箱**：浏览器仍可读取真实文件，主动执行写入、解包、导出等会产生真实结果，需要使用隔离样本或单独输出目录。事件与 PNG 包含界面可见的文件名、文本，保留在本机，不随发行版分发。协议不回写原始输入命令，避免将密码写入脚本。

## 构建与使用

先完成正常 Release 构建，再执行 `pwsh -File scripts/build-agent-debug.ps1`。需有离线 Rust 依赖及 Python 3。脚本构建可选程序、执行回归、再复制到 Release；正常打包脚本不收录它，重新收集普通 Release 后按需重建。

脚本模式：`Release\tools\agent-debug\vnab-agent-debug.exe 新会话目录 指令.jsonl`。父目录必须已有，会话目录不得已存在。UTF-8 每行一条 JSON，错误时停止；检查退出码、会话内的 `events.jsonl` 和 `frame-序号.png`。Windows 图形子系统程序在 PowerShell 里建议使用 `Start-Process -WindowStyle Hidden -Wait -PassThru` 或 Python subprocess 调用。
管道模式：仅传新会话目录，重定向 stdin/stdout；收到 ready 后发一行读一行，失败返回 ok=false，可重新取状态。EOF 或 quit 结束。示例见 `scripts/test-agent-debug.py`。

```jsonl
{"op":"resize","width":1280,"height":800}
{"op":"open","path":"E:/galgame/游戏本体/euphoria/另一份"}
{"op":"until","target":{"id":"row:1:0"},"ms":5000}
{"op":"state"}
{"op":"shot"}
{"op":"quit"}
```

- state 返回列标题、选中项、加载状态、任务数、密码提示、虚拟对话框和元素矩形 [x,y,宽,高]，单位为逻辑像素。row:栏序号:显示行号 从 0 开始，排序或滚动后重新读取。文字仅取前 256 字符，遮挡时以下次实际命中结果为准。
- click、right、hover、scroll 和 until 接受 target：`{"id":"row:1:3"}`、`{"text":"设置"}` 或 `{"x":100,"y":80}` 三选一。文字必须唯一；scroll 另带 dy（像素）。支持 `{"op":"key","key":"escape"}`、`{"op":"type","text":"测试"}`、`{"op":"wait","ms":300}`。最长单次等待 600 秒。
- open 直接给绝对路径；点击打开按钮后，按 open_picker 的类型用 choose + paths 数组回应。path_picker 为真时，用 path + path 文件名选择会话内输出。传 null 取消选择。普通确认提示仅接受 choices 列出的 answer + button。

## 2027-01-01 · agent-debug 首次验收

- 构建：agent-debug feature 严格 Clippy、离线 Release 编译通过。普通主界面 180 项测试和既有 4 项离屏专项通过。首次普通测试受系统临时目录权限影响，补设工作区 TEMP、APPDATA 和压缩包夹具后复测通过。脚本和管道双进程测试验收了并发时根目录互不影响、图片尺寸不同、打开目录选择器、坏请求恢复及拒绝覆盖已有会话。
- Release/tools/agent-debug/vnab-agent-debug.exe 在 NDM6E 源视频目录按行点击，确认锁定成员，右键按显示文字选提取并解包，点击密码本第 2 项后输入框掩码正确，Esc 取消并核实弹窗关闭；另用坐标和键盘输入将 4 项筛成 1 项。4-2 真视频选中 ZIP 后第四栏实际出现 APK。测试轮询进程 MainWindowHandle 均为 0，未使用桌面输入。证据：target/agent-ui-audit/release-ndm/frame-0010.png、release-filter2/frame-0009.png、release-apk-wide/frame-0009.png 及各目录的 events.jsonl。
- 已知差异：输入框 placeholder 不一定出现在文字列表中（例如「筛选」），可取 PNG 后按坐标点击。等待时可用 until 等指定元素；命令返回 ok 只表示事件发送成功，不能当作业务成功，需检查列 error、目标行、弹窗和输出文件。旧版 YPF 0x1C4 的不支持状态也经真实界面确认，见图库日志。
- 本地只新增可选助手，未覆盖普通 GUI、CLI、插件或密码本。程序 SHA-256： 026F05E30B62CA2DFE8ACEAB0DFEBD28AF6E10983F4988161CFF59CBCCAE97E5

## 2027-01-01 · 同密码自动穿透内层归档

- agent-debug 使用新版 Release 助手复测真实 NDM6E：不显示桌面窗口，密码本第 2 项 acgs 只按一次回车；任务状态为完成，输出 62 个文件、4,191,205,366 字节。target/agent-ui-audit/release-reuse-2/events.jsonl 保存协议记录。
- target/agent-ui-audit/different-release-2/events.jsonl 复测外层 acgs、内层不同密码：外层后出现第二个 Directory 层密码提示，Esc 取消，输出目录保持不存在。

## 2027-01-01 · Release agent-debug 再验证同密码单回车

- 使用当前 Release/tools/agent-debug/vnab-agent-debug.exe 新建会话，从真实 NDM6E_如何定制快捷键输入【PC】.mp4 开始，按主浏览器流程选中锁定的【PC】EUPHORIA.zip，右键「提取并解包内嵌文件…」，选择密码本 acgs，只按一次 Enter。
- 任务最终状态为完成、无密码弹窗、无运行中任务；耗时 49.7 秒。会话输出目录 target/agent-ui-audit/release-reuse-final/【PC】EUPHORIA 核验为 62 个文件、4,191,205,366 字节。事件记录：target/agent-ui-audit/release-reuse-final/events.jsonl。agent-debug 进程无桌面窗口，未占用人类桌面。

## 2027-01-01 · 新 AI 发现入口

- 以前 agent-debug 只有开发日志间接说明，发现性不足。现在根目录 AGENT_DEBUG.md 是首要入口，README 的“AI 离屏 GUI 测试”章节链接到它；Release 目录带有 AGENT_DEBUG.md 和 agent-debug-manifest.json。manifest 明确声明可执行文件、JSONL 协议、命令列表、离屏模式、无桌面窗口、无网络监听和新会话目录要求。
- 以后新 AI 先读取 AGENT_DEBUG.md，再读取 Release/tools/agent-debug/agent-debug-manifest.json 和本日志，不需要使用桌面控制工具。普通 Release 打包脚本也会复制 AGENT_DEBUG.md；agent-debug 可执行文件仍按可选助手单独构建，不混入普通 vnab 启动流程。

## 2027-01-01 · Release 目录整理

- 普通用户根目录只保留 vnab.exe、vnab-cli.exe、README、许可证、lib、plugin 和 PSWBook。AI/开发专用文件移动到 Release/tools/agent-debug/：vnab-agent-debug.exe、AGENT_DEBUG.md 和 agent-debug-manifest.json。
- 根目录 AGENT_DEBUG.md、README、测试脚本和本日志均已切换到新路径；scripts/build-agent-debug.ps1 会将助手复制到 tools/agent-debug。普通收集脚本只复制说明文档，不把可选助手混入普通运行根目录。

## 2027-01-01 · 编译产物与测试缓存整理

- 项目根目录的四个 TOML 都是 Cargo/Rust 工具链必需配置，不能移动：Cargo.toml、rust-toolchain.toml、rustfmt.toml、clippy.toml。其余测试生成的 browser.toml 位于 target 下的隔离会话目录。
- 已把旧审计输出、离屏会话、解包临时结果和测试日志集中到 target/_audit/2027-01-01/；target 根部保留 debug、fast、release、plugin-build 等编译目录及 Rust 自己的缓存标记。此次移动不删除源码、Release 或构建缓存。
- target 下遗留的 softpal-re 目录被其他进程/ACL 拒绝移动，已保留原位；它不是 TOML 配置，也不影响普通 Release。后续新测试应继续使用 target/_audit 下独立会话。

## 2027-01-01 · target 旧产物清理完成

- 按用户确认清理 target/debug、target/fast、target/plugin-build 和旧 target/_audit 审计输出。target 从约 99.99 GB 降到 14.05 GB，工作区从约 100 GB 降到约 14.63 GB。
- 保留 target/release、Release 成品和源码；当前 Release GUI 与 target/release/vnab_gui.dll SHA-256 仍一致。后续重新跑开发测试会重新生成 target/fast 或新的会话目录，这是正常的临时编译空间。

## 2027-01-01 · 云端构建改为提交即 Release

- .github/workflows/build-windows.yml 现在在 main 收到非文档提交时自动运行 Windows Release 构建、收集和上传压缩包；仍保留 workflow_dispatch 手动入口。构建失败会在同一 workflow 直接报错，不上传产物。
- .github/workflows/check-windows.yml 改为只负责 PR 快速检查和手动检查，不再与 main push 的 Release 构建重复运行。README 已同步说明触发关系。
