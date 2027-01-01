# agent-debug：AI 离屏 GUI 驱动

当需要检查 vnab GUI 时，优先使用 Release/tools/agent-debug/vnab-agent-debug.exe，不要控制人类正在使用的桌面窗口。

## 发现与启动

- 可执行文件：Release/tools/agent-debug/vnab-agent-debug.exe
- 协议清单：Release/tools/agent-debug/agent-debug-manifest.json
- 完整协议：开发文档/2027_01_01_AgentDebug离屏界面开发日志.md
- 每个会话必须使用一个不存在的新目录；程序会在其中写入隔离的设置、缓存、临时文件、events.jsonl 和 PNG。
- 脚本模式：Release\tools\agent-debug\vnab-agent-debug.exe <new-session-dir> <commands.jsonl>
- 管道模式：Release\tools\agent-debug\vnab-agent-debug.exe <new-session-dir>，等待 ready 后逐行发送 JSON。

## 最小流程

{"op":"resize","width":1280,"height":800}
{"op":"open","path":"E:/path/to/file-or-directory"}
{"op":"state"}
{"op":"shot"}
{"op":"quit"}

支持 open、state、shot、click、right、hover、scroll、key、type、wait、until、choose、path、answer 和 quit。控件优先使用 state 返回的 id 或唯一 text；业务结果要检查列状态、密码弹窗、任务状态和输出文件，不能只看命令返回 ok。

## 明确边界

这是 GPUI TestWindow + DirectWrite 的本地离屏进程：不创建桌面窗口、不抢焦点、不发送系统鼠标键盘事件、不接收网络连接。PNG 是离屏场景渲染，不是桌面截屏。它仍可读取真实文件并执行解包、导出等写入操作，测试必须使用独立会话目录或明确的测试输出目录。
