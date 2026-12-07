# GUI 使用指南

这份文档只讲「怎么用」：从启动、浏览、预览、编辑，到导出与回封，按你实际会做的动作组织。界面上的每个按钮、菜单项、设置键与快捷键都按源码里的真实名字写，后面标出出处，方便你对着代码核对。技术原理请看 `03-图形界面` 系列的其它篇，这里不重复推导。

> 代码位置：`crates/vnab-gui/src/lib.rs`（启动参数与入口）、`crates/vnab-gui/src/app/`（主窗口、地址栏、查找、控制台命令）、`crates/vnab-gui/src/menu/registry.rs`（菜单项真名）、`crates/vnab-gui/src/preview/`（预览区）、`crates/vnab-gui/src/viewer/`（立绘查看器）、`crates/vnab-gui/src/settings.rs` / `settings_view.rs`（偏好与设置弹窗）

---

## 1 启动与初始状态

### 1.1 三种启动方式

界面本体是 `lib/vnab_gui.dll`，由 `vnab.exe` 在双击或 `vnab gui` 时加载；界面库只暴露一个入口 `vnab_gui_run`（crates/vnab-gui/src/lib.rs:233）。

| 启动方式 | 实际行为 | 起始状态 | 依据 |
| --- | --- | --- | --- |
| 双击 `vnab.exe` | 宿主标记「双击」，界面库**完全不解析命令行**，改看 exe 自己所在目录 | exe 在游戏目录内 → 该目录成为第 0 栏唯一的起始位置；不在游戏目录内 → 起始位置为空，显示起始页 | crates/vnab-gui/src/lib.rs:270-275、213-226 |
| `vnab gui "D:\Games\MyVN"` | 所有不以 `-` 开头的位置参数都成为起始位置（可给多个） | 第 0 栏列出这些目录 | crates/vnab-gui/src/lib.rs:80 |
| `vnab gui --viewer "D:\Games\MyVN"` | 单个独立窗口直接开立绘查看器（`-v` 等价） | 后台线程先识别引擎，成功才开窗 | crates/vnab-gui/src/lib.rs:65-68、181-205 |
| 追加 `-w E:\Work\MyVN` | 覆盖工作目录（`--work`、`--work=`、`-w=` 都认） | 查看器导出等写到这里而不是 `<游戏目录>\workplace` | crates/vnab-gui/src/lib.rs:69-76、52-53 |

要点：

- `--viewer` / `-w` 的值必须**非空且不以 `-` 开头**，否则按「缺值」记一条启动错误（crates/vnab-gui/src/lib.rs:65-72）。
- 未知的 `-` 开头参数不会静默忽略，会记成「未知的界面启动参数：…」（crates/vnab-gui/src/lib.rs:77-79）。
- `--viewer` 识别失败时不会只报错退出：它会退回主窗口，把那个目录当作起始位置打开，并把错误写进控制台「立绘查看器」分类（crates/vnab-gui/src/lib.rs:199-202）。
- 主窗口默认 1500 × 900、最小 760 × 480、标题 `vnab`，尺寸与最大化状态从设置里的 `window` 字段恢复（crates/vnab-gui/src/lib.rs:87-103）。

### 1.2 打不开时的表现

| 情况 | 你在界面上看到什么 | 依据 |
| --- | --- | --- |
| 参数写错 | 窗口照常开；控制台出现错误分类「启动参数」的记录 | crates/vnab-gui/src/lib.rs:168-170 |
| `browser.toml` 损坏 | 原文件先被改名成 `browser.toml.bad`，控制台出现「设置」分类错误，界面用默认设置继续跑 | crates/vnab-gui/src/settings.rs:232-246、crates/vnab-gui/src/lib.rs:163-166 |
| 没有引擎插件 | 控制台报「没有引擎插件：把 vnab_*.dll 放到 …」，插件加载失败逐条列出原因 | crates/vnab-gui/src/lib.rs:128-143 |
| 游戏识别/打开失败 | 顶栏引擎徽章变灰，「工具 ▾」「立绘查看器」「导出移植数据包」全部禁用，悬停写明原因 | crates/vnab-gui/src/app/top.rs:490-505 |
| 某一栏读取失败或被取消 | 该栏内容区直接显示错误文本；取消时提示「已取消 — 按 F5 刷新或重新点进来再读」 | crates/vnab-gui/src/app/view.rs:576-578、crates/vnab-gui/src/app/mod.rs:982-985 |
| 窗口本身开不出来 | 分配一个控制台、`eprintln!` 原因、等一次回车后退出 | crates/vnab-gui/src/lib.rs:118-124 |
| 预览解码失败 | 预览区中间显示错误文字，不会永久停在「读取中…」 | crates/vnab-gui/src/preview/mod.rs:920-946 |

---

## 2 主窗口布局图解

主窗口是仿 macOS Finder 的 Miller 分栏：自上而下四层——顶栏、工作区（分栏 + 预览）、底部控制台；全局搜索面板、设置弹窗、确认框都是覆盖在根节点上的延迟层。

```mermaid
flowchart TD
    ROOT["根节点 browser"] --> TOP["顶栏 42px：⌂ ‹ 打开文件夹… 文件… / 引擎名 工具▾ / 导出… 搜索 控制台 虚拟路径 主题 设置 EN"]
    ROOT --> MAIN["工作区 flex"]
    MAIN --> STRIP["Miller 分栏（第 0 栏＝起始位置）"]
    MAIN --> PREVIEW["右侧预览区"]
    ROOT --> CONSOLE["底部控制台停靠栏"]
    ROOT -.-> SEARCH["全局搜索面板（右侧 460px，Z_SEARCH）"]
    ROOT -.-> SETTINGS["设置弹窗（Z_MODAL）"]
    ROOT -.-> MENUS["菜单 / 滑块弹层（Z_POPUP）"]
```

| 区域 | 显示什么 | 能点什么 | 依据 |
| --- | --- | --- | --- |
| 顶栏（42 px） | 回起始位置、上一层、打开文件夹…、文件…、（游戏内）引擎名 + 地址栏 + 工具 ▾ + 立绘查看器 + 导出移植数据包、全局进度、导出…、搜索、控制台、虚拟路径、光暗、设置、`EN/中` | 全部是按钮，窄窗时「立绘查看器 / 导出移植数据包」折叠成「更多 ▾」 | crates/vnab-gui/src/app/top.rs:439-620；折叠见 :546-568 |
| 地址栏 | 当前路径（中间省略，悬停看全路径，空时提示「输入路径（Ctrl+L）」） | 点一下变输入框，下面弹补全 | crates/vnab-gui/src/app/top.rs:299-403 |
| 分栏区 | 第 0 栏固定是「起始位置」，向右每进一个容器多一栏；栏头有标题、条目数、缩略图开关、排序按钮 | 点行选中、双击进容器、拖栏间分隔条改宽（140–900） | crates/vnab-gui/src/app/view.rs:90-196、626-655 |
| 右侧预览区 | 标题行（« 折叠列表 / 聚焦预览徽章）、属性区、模式页签 + 查找框、内容 | 双击标题行进/出聚焦预览；右键出预览菜单 | crates/vnab-gui/src/preview/mod.rs:948-1028 |
| 底部控制台 | 折叠箭头 + 「控制台」、任务计数、面包屑；展开后有级别筛选、日志搜索、复制、任务区、日志区、`vnab ›` 命令行 | 点标题栏开合，拖顶边改高（120–900） | crates/vnab-gui/src/console.rs:173-224、954-1013 |
| 起始页（无起始位置时） | 虚线框「把游戏文件夹或文件拖进来」+ 打开文件夹… / 文件… 两个按钮 | 也可以直接把文件夹拖进窗口 | crates/vnab-gui/src/app/view.rs:821-859 |

> 窄窗时栏宽会先等比压缩到不低于 170 px，仍不够就从最左逐栏隐藏；预览区固定预留窗口宽的 42%（不小于 380 px）（crates/vnab-gui/src/nav.rs:13-16、242-265）。

---

## 3 基本操作

| 操作 | 怎么做 | 结果 | 依据 |
| --- | --- | --- | --- |
| 进入目录 / 封包 | 单击该行，或按 `→` / `Enter` | 在右侧开新栏并列举；同时清空预览 | crates/vnab-gui/src/app/mod.rs:1552-1577、crates/vnab-gui/src/app/actions.rs:175-230 |
| 返回上级 | 顶栏 `‹`，或 `←`、`Backspace` | 收起当前栏右侧全部栏并清预览；全宽预览时先退出全宽 | crates/vnab-gui/src/app/actions.rs:232-238、crates/vnab-gui/src/app/mod.rs:1649-1670 |
| 回到起始位置 | 顶栏 `⌂` | 只留第 0 栏，清空其选中 | crates/vnab-gui/src/app/top.rs:475-478、crates/vnab-gui/src/app/mod.rs:1633-1646 |
| 选中/展开列 | 选中容器即自动开下一栏；选中普通文件即收起右侧所有栏并载入预览 | 焦点（键盘 + 筛选框）跟着移到该栏 | crates/vnab-gui/src/app/mod.rs:1552-1577、1364-1371 |
| 移动选中行 | `↑` `↓`、`Home` `End`、`PageUp` `PageDown`（一次 15 行） | 越过边界停在首/末行 | crates/vnab-gui/src/app/actions.rs:68-172 |
| 列表 ↔ 缩略图网格 | 栏头「图片」小按钮（只在含图片的栏出现） | 全局开关 `image_thumbs`；切网格时过窄栏自动展开到 360 px，切回列表还原原宽 | crates/vnab-gui/src/app/view.rs:144-169、crates/vnab-gui/src/app/mod.rs:1409-1430 |
| 排序 | 点栏头 `名称 ↑` / `日期 ↑` / `大小 ↑` / `类型 ↑` | 下拉里选字段与升序/降序；排序按位置记忆 | crates/vnab-gui/src/app/view.rs:170-193、crates/vnab-gui/src/settings.rs:355-364 |
| 筛选当前栏 | 激活栏标题下的输入框（占位「筛选」） | 按空白切词，全部词都要命中；清空即还原 | crates/vnab-gui/src/app/mod.rs:1373-1389、crates/vnab-gui/src/nav.rs:92-105 |
| 多选 | `Ctrl` 点切换单行，`Shift` 点从锚点连选，`Ctrl+Shift` 追加范围；`Ctrl+A` 全选（只选非容器项） | 栏头显示「已选 N 个」 | crates/vnab-gui/src/nav.rs:187-237、crates/vnab-gui/src/app/menu.rs:467-472 |
| 跳到指定路径 | `Ctrl+L` 或 `Alt+D` 进地址栏，输入后 `Enter`；`↑` `↓` 选补全，`Tab` 补全，`Esc` 取消 | 逐层打开并选中目标；路径内含的虚拟文件夹也会被穿过 | crates/vnab-gui/src/app/top.rs:111-278、crates/vnab-gui/src/app/address.rs:95-135 |
| 打开预览 | 选中普通文件即载入；双击文件或按 `Enter` 进入/退出全宽预览 | 全宽时左侧只剩一条「列表」窄条，点它或 `Esc` 还原 | crates/vnab-gui/src/app/view.rs:660-696、crates/vnab-gui/src/app/actions.rs:226-229 |
| 取消选中 | 双击栏内**行下方空白处**（单击无效，防误触） | 该栏不再选中任何项，右侧收起，预览清空 | crates/vnab-gui/src/app/view.rs:585-608、1126-1137 |
| 拖动文件进窗口 | 拖到分栏 → 打开；拖到预览 → 导入/替换当前项 | 拖动时整窗显示虚线提示 | crates/vnab-gui/src/app/view.rs:861-887、1013-1020 |

---

## 4 菜单与快捷键

### 4.1 真实存在的快捷键

下表就是 `bind_keys` 里注册的全部键位（键上下文 `Browser`），没有列的键就是没有绑定（crates/vnab-gui/src/app/mod.rs:60-90）。

| 键 | 动作 | 作用 | 依据 |
| --- | --- | --- | --- |
| `↑` / `↓` | `MoveUp` / `MoveDown` | 地址栏在编辑时改走补全；命令行聚焦时翻历史；Hex 行编辑时换行；否则列表步进 | crates/vnab-gui/src/app/actions.rs:68-128 |
| `Shift+↑` / `Shift+↓` | `SelectUp` / `SelectDown` | 扩展多选 | crates/vnab-gui/src/app/actions.rs:130-142 |
| `Home` / `End` | `MoveHome` / `MoveEnd` | 跳到首行 / 末行 | crates/vnab-gui/src/app/actions.rs:144-158 |
| `PageUp` / `PageDown` | `PageUp` / `PageDown` | 上/下 15 行 | crates/vnab-gui/src/app/actions.rs:160-172 |
| `→` | `MoveRight` | 容器进子栏；可展开的 exe/dll 展开内嵌文件 | crates/vnab-gui/src/app/actions.rs:175-197 |
| `Enter` | `Enter` | 先确认模态框；否则进容器 / 展开内嵌 / 切换全宽预览 | crates/vnab-gui/src/app/actions.rs:200-230 |
| `←` / `Backspace` | `Back` | 退出全宽或回父栏 | crates/vnab-gui/src/app/actions.rs:232-238 |
| `Ctrl+C` | `CopySelection` | 按最近点击的区域复制：控制台选区 / 属性区 / 编辑器 / 预览选区 | crates/vnab-gui/src/app/actions.rs:240-257 |
| `Ctrl+A` | `SelectAll` | 属性区 / 控制台 / 当前栏 | crates/vnab-gui/src/app/actions.rs:259-282 |
| `Ctrl+S` | `SaveEdit` | 编辑页保存；Hex 视图保存字节 | crates/vnab-gui/src/app/actions.rs:284-295 |
| `F5` | `Refresh` | 重新打开游戏并重列全部栏、重解预览（先问未保存修改） | crates/vnab-gui/src/app/actions.rs:297-302、crates/vnab-gui/src/app/menu.rs:486-491 |
| `Ctrl+`` ` `` | `ToggleConsole` | 开合底部控制台 | crates/vnab-gui/src/app/actions.rs:304-309 |
| `Ctrl+,` | `OpenSettings` | 开/关设置弹窗 | crates/vnab-gui/src/app/actions.rs:311-320 |
| `Esc` | `CloseOverlay` | 自顶向下关：确认框 → 未保存提示 → 设置（先收编码选择器）→ 菜单/滑块 → 全局搜索 → 全宽 → 聚焦预览 → 清多选 | crates/vnab-gui/src/app/actions.rs:331-358 |
| `Space` | `PlayPause` | 图层焦点时切该层显隐，否则播放/暂停动画、音频、影片 | crates/vnab-gui/src/app/actions.rs:360-373 |
| `Ctrl+F` | `GlobalFind` | 打开全局搜索面板 | crates/vnab-gui/src/app/find.rs:111-170 |
| `Ctrl+I` | `ToggleProps` | 属性区收起/展开（写进设置 `props_folded`） | crates/vnab-gui/src/app/top.rs:280-289 |
| `Ctrl+L` / `Alt+D` | `EditAddress` | 地址栏进入输入状态 | crates/vnab-gui/src/app/top.rs:276-278 |
| `Tab` | `CompleteAddress` | 补全地址栏当前候选（目录后补 `\`） | crates/vnab-gui/src/app/top.rs:241-251 |

编辑器和输入框各有一套自己的键位，只在焦点落在它们身上时生效：编辑器有 `Ctrl+Z` / `Ctrl+Y` / `Ctrl+Shift+Z` / `Tab` / `Shift+Tab` / `Ctrl+Home` / `Ctrl+End` 等（crates/vnab-gui/src/preview/editor.rs:91-130）；单行输入框有按词删除、按词移动、`Enter` 提交、`Esc` 关闭等（crates/vnab-gui/src/input.rs:50-71）。预览区另有 `Ctrl+A`（选区）与 `Shift+Enter`（查找上一个）（crates/vnab-gui/src/preview/mod.rs:55）。

### 4.2 列表行右键菜单

菜单固定五段：`Primary`（看/编辑/排序）→ `Export`（导出）→ `Clipboard`（复制/定位）→ `Write`（写回，全部标红）→ `Manage`（列表管理）。菜单项名字全部来自注册表（crates/vnab-gui/src/menu/registry.rs:369-588）。

| 菜单分组 | 菜单项 | 快捷键 | 作用 | 何时可用 | 依据 |
| --- | --- | --- | --- | --- | --- |
| 看 | 立绘查看器… | — | 打开该游戏的立绘查看器窗口 | 第 0 栏，且该行是已识别的游戏 | registry.rs:412 |
| 看 | 打开内嵌文件 | — | 把含内嵌资源的 exe/dll 当容器在下一栏展开 | 单选、非容器、引擎声明可展开 | registry.rs:452-461 |
| 看 | `排序依据：名称/日期/大小/类型`、`升序`、`降序` | — | 改这一栏的排序并记住 | 栏内（depth > 0） | registry.rs:590-609 |
| 导出 | 引擎声明的导出项（Canonical → Secondary） | — | 各引擎自己的导出动作（如「导出为 PSD」） | 单选，且引擎返回了导出动作 | registry.rs:295-301、441-443 |
| 导出 | 导出全部原文件… | — | 整棵子树按原字节导出 | 单选且是容器 | registry.rs:444-450 |
| 导出 | 导出原文件（导出原件） | — | 导出当前这一项的原字节 | 单选文件 | registry.rs:462-469 |
| 导出 | 导出为 PNG… / WAV / FLAC / MP3 / M4A / OGG / MP4 / MKV / UTF-8 文本… | — | 宿主通用格式转换；引擎已声明同类产出时自动隐藏 | 单选文件，按媒体类型出项 | registry.rs:220-260、470-475 |
| 导出 | 导出原文件（已选 N 个）… | — | 多选批量导出原文件 | 多选 | registry.rs:481-488 |
| 导出 | `PNG/WAV/...（已选 N 个）…` | — | 多选批量同格式转码（只在所选媒体类型全一致时出现） | 多选且全为同类文件 | registry.rs:489-499 |
| 导出 | 解开 `<壳名>` 壳 → `<文件名>.crack.exe` / 解开…并另存为… | — | 静态脱壳，默认写同目录、不覆盖 | 单选磁盘上的加壳可执行文件 | registry.rs:271-292、526-531 |
| 导出 | 导出这一栏的全部原文件… | — | 整栏原样导出 | 顶栏 `导出…` 下拉、栏目空白菜单 | registry.rs:376-385、538-548 |
| 导出 | 导出移植数据包 | — | 生成 `<work>\port` 移植包 | 第 0 栏的游戏行；备注写 `workplace\port` | registry.rs:399-404、419-423 |
| 复制 | 复制名称 / 复制路径 / 在资源管理器中显示 | — | 复制或定位 | 单选；后两项只在磁盘路径上出现 | registry.rs:310-318 |
| 写回 | 引擎声明的写回项（替换 / 新增 / 删除） | — | 交给引擎把改动写进产物；删除类排最后 | 单选、非缺失项、引擎给了 `import_actions` | registry.rs:303-308、556-581 |
| 写回 | 引擎工具里的 `Section::Write` 项 | — | 同上，由工具执行 | 同上 | registry.rs:503-523 |
| 列表管理 | 从列表中移除 / 全部移除…（后者弹确认框） | — | 只影响起始位置列表，不删磁盘文件 | 第 0 栏 | registry.rs:425-435 |

### 4.3 栏头、栏目空白与顶栏下拉

| 菜单表面 | 菜单项 | 快捷键 | 依据 |
| --- | --- | --- | --- |
| 栏头排序按钮 | 名称 / 日期 / 大小 / 类型，升序 / 降序 | — | crates/vnab-gui/src/menu/registry.rs:613-619 |
| 栏目空白右键 | 全选 | `Ctrl+A` | crates/vnab-gui/src/menu/registry.rs:626 |
| 栏目空白右键 | 刷新 | `F5` | crates/vnab-gui/src/menu/registry.rs:628 |
| 栏目空白右键 | 排序四项 + 升/降序 | — | crates/vnab-gui/src/menu/registry.rs:629-632 |
| 栏目空白右键 | 导出这一栏的全部原文件… | — | crates/vnab-gui/src/menu/registry.rs:633-638 |
| 顶栏 `工具 ▾` | 按 `Tool::group` 分组，非危险项在前、写回/危险项标红在后；工具还在取时显示加载占位 | — | crates/vnab-gui/src/menu/registry.rs:644-671 |
| 顶栏 `更多 ▾`（窄窗） | 立绘查看器… / 导出移植数据包 | — | crates/vnab-gui/src/menu/registry.rs:675-684 |
| 顶栏 `导出…` | 只含导出组 + 「导出这一栏的全部原文件…」；栏还在读时显示「正在读取当前栏…」，未选时显示「先选择文件」 | — | crates/vnab-gui/src/app/menu.rs:206-268、581-585 |

### 4.4 预览区菜单

| 表面 | 主要菜单项 | 快捷键 | 依据 |
| --- | --- | --- | --- |
| 预览标题 / 图片 / 音频 / Live2D | 引擎导出项、预览独有导出（首帧/当前帧/全部帧/GIF/单层/全部图层/WAV/Live2D 包等）、导出原文件、脱壳、写回、复制名称/路径/定位 | — | crates/vnab-gui/src/menu/registry.rs:688-693、321-363 |
| 文本 / 表格 / 结构 / Source / Hex | 展开全部红绿块 / 折叠全部红绿块；树视图下「折叠 / 展开」单节点；「格式化 JSON」/「显示原文」 | 复制 `Ctrl+C`、全选 `Ctrl+A` | crates/vnab-gui/src/menu/registry.rs:697-725 |
| 编辑器（修改页） | 剪切 / 复制 / 粘贴 / 全选，撤销 / 重做，导出与写回 | `Ctrl+X` / `Ctrl+C` / `Ctrl+V` / `Ctrl+A`；撤销 `Ctrl+Z`、重做 `Ctrl+Y`（无选区时剪切/复制禁用） | crates/vnab-gui/src/menu/registry.rs:729-740 |
| 视频画面 | 音轨（≥2 条时出现）、配乐选择、「无声」 | — | crates/vnab-gui/src/menu/registry.rs:742-798 |
| PE 检测页 | 切换到 Hex 视图 / 返回 PE 检测、脱壳两项、复制 PE 摘要 | — | crates/vnab-gui/src/menu/registry.rs:802-817 |
| 字体页 | 切换到 Hex 视图、复制家族名 | — | crates/vnab-gui/src/menu/registry.rs:821-832 |
| Studio 检视面板 | 全部展开 / 全部折叠 / 复制全部元数据 | — | crates/vnab-gui/src/menu/registry.rs:836-846 |
| 图层行 | 只显示这一层（备注「Alt+点眼睛」）、只看这一层的像素、引擎导出、导出这一层 PNG…、导出当前显示的整图 PNG…、导出全部图层 PNG（文件夹）…、导出原文件、复制图层名、替换这一层 PNG…（需可写）、引擎写回 | — | crates/vnab-gui/src/menu/registry.rs:851-909 |

### 4.5 控制台、属性区、搜索结果与查看器

| 表面 | 菜单项 | 快捷键 | 依据 |
| --- | --- | --- | --- |
| 控制台日志 | 复制 / 复制全部 / 全选 | `Ctrl+C`、`Ctrl+A` | crates/vnab-gui/src/menu/registry.rs:913-925 |
| 属性面板 | 复制 / 复制全部 / 全选 | `Ctrl+C`、`Ctrl+A` | crates/vnab-gui/src/menu/registry.rs:929-941 |
| 单行输入框 | 剪切 / 复制 / 粘贴 / 全选 | `Ctrl+X`、`Ctrl+C`、`Ctrl+V`、`Ctrl+A` | crates/vnab-gui/src/menu/registry.rs:945-952 |
| 全局搜索结果 | 跳转定位、全部展开 / 全部折叠、复制路径、复制命中行 | — | crates/vnab-gui/src/menu/registry.rs:956-974 |
| 查看器舞台 | 适应窗口、原始大小（100%）、裁边、导出当前 PNG、导出本组、复制名称 | — | crates/vnab-gui/src/menu/registry.rs:978-995 |
| 查看器分组行/缩略图 | 查看此分组、查看此差分、导出当前 PNG、导出本组、导出本页全部、复制名称 | — | crates/vnab-gui/src/menu/registry.rs:999-1022 |

> 菜单打开时 `Esc` / `↑` / `↓` / `Home` / `End` / `Enter` / `Space` 在捕获阶段就被接管，`PageUp` `←` `→` `Backspace` `Tab` 一律吞掉防穿透（crates/vnab-gui/src/menu/render.rs:28-56、crates/vnab-gui/src/app/actions.rs:26-55）。

---

## 5 搜索

### 5.1 打开与填写

1. 顶栏 `搜索` 按钮或 `Ctrl+F` 打开面板（再按一次把焦点放回查询框）。面板贴右侧、宽 460 px（crates/vnab-gui/src/app/find.rs:111-170、443-455）。
2. 上面一行是查询框（占位「搜索当前游戏：名字、文本、反汇编、十六进制」），下面一行是目标筛选（占位「搜索对象筛选（正则，如 \.tlg$ 或 ^scenario/）」）（crates/vnab-gui/src/app/find.rs:113-116）。
3. 目标筛选右边的 `对象正则` 芯片决定它是正则还是普通子串包含（crates/vnab-gui/src/app/find.rs:474-489）。
4. 芯片行五个开关：`名字`、`内容`、`十六进制`、`区分大小写`、`正则`；右边是 `搜索` / `停止`（运行中变成停止）（crates/vnab-gui/src/app/find.rs:496-517）。

### 5.2 双正则怎么配合

- `正则` 作用在**查询**上（匹配文件名与文本/反汇编内容）；`对象正则` 作用在**要搜哪些文件**上（匹配路径/名字）。两个是独立的开关，所以「内容用正则 A、目标路径用正则 B」是正常用法（crates/vnab-gui/src/app/find.rs:496-508、475-487）。
- 查询与目标都为空时不发起搜索；只填目标（查询为空）时也只按路径筛（crates/vnab-gui/src/app/find.rs:204-209）。
- 正则编译失败会把对应输入框标红并把错误写进面板状态行，不会静默返回 0 结果（crates/vnab-gui/src/app/find.rs:212-232）。
- 回车等于点 `搜索`；再次搜索会先取消上一次（crates/vnab-gui/src/app/find.rs:127、188-190）。

### 5.3 结果与跳转

- 结果按文件分组：文件行 + 命中行（`名字` / `第 N 行` / `0x… · 形式`），超出的收成「更多」（crates/vnab-gui/src/app/find.rs:100-107、530-558）。
- 点命中行 → `jump_to`：必要时把所在文件夹加进起始位置，然后沿 `restore` 队列逐栏选中，载入预览后调用 `preview::locate` 定位到那一行/偏移（crates/vnab-gui/src/app/mod.rs:1802-1825）。
- 命中高亮由预览区的查找逻辑负责，跳转成功后可在预览里用 `↑` / `↓` 芯片或 `Enter` / `Shift+Enter` 在同一文件内继续前后找（crates/vnab-gui/src/preview/text.rs:2609-2635、crates/vnab-gui/src/preview/mod.rs:55）。
- 关闭面板（`✕` 或 `Esc`）会取消仍在跑的任务（crates/vnab-gui/src/app/find.rs:172-185）。

---

## 6 文本编辑

### 6.1 能编辑什么

选中文件后，预览区页签由内容决定：文本类给 `阅读` / `表格`（有表时）/ `结构`（有树时）/ `修改` / `合成预览`（叠图定义文本）/ `Hex`；字体给 `阅读` + `Hex`；PE 给 `PE 检测` + `Hex`（crates/vnab-gui/src/preview/text.rs:2331-2399）。

`修改` 页签的可用性有三种状态，直接把原因写在悬停里（crates/vnab-gui/src/preview/text.rs:2361-2376）：

| 状态 | 悬停里写的 | 含义 |
| --- | --- | --- |
| 可用 | 「保存到 <路径>」 | 这个文件有保存目标（封包内脚本/文本、可回写的 exe/dll 内嵌文本、游戏外 UTF-8 文本） |
| 置灰 | 「不能修改：<原因>」 | 载入时就拒绝编辑（例如工作副本不可读） |
| 置灰 | 「这个文件不能在这里修改：…」 | 只读载荷、工作目录输出等一律不给改 |

### 6.2 编辑栏上的按钮

| 按钮 | 作用 | 依据 |
| --- | --- | --- |
| 撤销 / 重做 | 编辑撤销栈，悬停提示 `Ctrl+Z` / `Ctrl+Y` | crates/vnab-gui/src/preview/text.rs:2231-2248 |
| 保存 | 写入保存目标；悬停写明 `保存到 <路径> (Ctrl+S)` | crates/vnab-gui/src/preview/text.rs:2249-2257 |
| 另存为 PE… | 只在 PE 内嵌文件上出现，另存到自选路径（默认 `<原名>.crack.<ext>`） | crates/vnab-gui/src/preview/text.rs:2258-2279 |
| 保存并回编 | 只在普通文本上出现，保存后交给引擎 `rebuild` | crates/vnab-gui/src/preview/text.rs:2280-2290 |
| 放弃修改 | 回到载入时的内容 | crates/vnab-gui/src/preview/text.rs:2291-2301 |
| 状态行 | `● 未保存 · <来源> · 修改 N 行 · 行 L, 列 C`，来源是「工作区副本 / 原文件 / 就地」之一 | crates/vnab-gui/src/preview/text.rs:2210-2218、2302-2307 |

### 6.3 保存写到哪里

| 载入来源 | 保存写去哪 | 依据 |
| --- | --- | --- |
| 工作区里已有的副本（`wk`） | 覆盖那个副本 | crates/vnab-gui/src/preview/text.rs:2212-2214 |
| 原文件（`wk` 里还没有） | 写到引擎给的 `edit.saved`，也就是工作目录的 `wk` 路径；目录不存在时引擎会先从 `txt` 复制一份 | crates/vnab-gui/src/preview/text.rs:2215、crates/vnab-core/src/workplace.rs:21-22、163-172 |
| 就地编辑（原文件本身就是 UTF-8 且允许） | 直接改那个文件，按原文件逐行换行符与 BOM | crates/vnab-gui/src/preview/text.rs:2216、845-856 |
| PE 内嵌文本 | 保存即回写输出可执行文件；`另存为 PE…` 可改目标 | crates/vnab-gui/src/preview/text.rs:2205-2209、1726-1770 |

工作目录默认是 `<游戏目录>\workplace`，是游戏目录里唯一允许写入的地方（crates/vnab-core/src/workplace.rs:34-36、crates/vnab-gui/src/app/mod.rs:1486-1488）。

### 6.4 保存 ≠ 回封

这是最容易踩的坑，两步是分开的：

1. **保存**（`保存` 按钮 / `Ctrl+S`）只把文本写进工作目录的 `wk` 副本（crates/vnab-gui/src/app/mod.rs:1488-1522）。此时游戏本体没有任何变化。
2. **回封**才产出能进游戏的东西：点 `保存并回编`（`rebuild = true`）→ 后台任务 `Game::rebuild` → 各引擎校验后原子写盘；日志里任务标题是「保存并回编 <文件名>」（crates/vnab-gui/src/preview/text.rs:1684-1704、crates/vnab-gui/src/app/mod.rs:1888-1908）。
3. 也可以不点按钮，改用右键 `Write` 组的引擎写回项 / 顶栏 `工具 ▾` 里的回封工具，或直接在控制台跑引擎命令（例如 `vnab krkr ...`，控制台会自动补 `-g <游戏根目录>`）（crates/vnab-gui/src/console.rs:934-952、crates/vnab-gui/src/app/mod.rs:2210-2219）。
4. 回封产物落在 `workplace\archive\out`，工具**不会**替你覆盖原作，需要你自己拷回游戏目录（crates/vnab-core/src/workplace.rs:72-73）。

> 回封模式下界面刻意不预先写 `wk`：只有后台回编成功，编辑栏才变成「已保存」（crates/vnab-gui/src/preview/text.rs:1686-1688、crates/vnab-gui/src/app/mod.rs:1898-1907）。

### 6.5 update 差异视图与 JSON 格式化

| 功能 | 怎么用 | 依据 |
| --- | --- | --- |
| update 红绿差异 | 文件带 `update` 对比时，页签行出现 `update 差异 +A -D` 芯片，点一下显示/隐藏红绿块；展开后再出现 `‹` `›`（上一处/下一处）和「折叠红绿块 / 展开红绿块」 | crates/vnab-gui/src/preview/text.rs:2445-2499 |
| 完全一致时 | 芯片变成「update · 与原版一致」，灰着不可点 | crates/vnab-gui/src/preview/text.rs:2454-2460 |
| 默认是否开 | 由设置 `show_update_diff` 决定（默认开） | crates/vnab-gui/src/settings.rs:168 |
| 代码块折叠 | `阅读` / `文本` 视图出现「折叠全部 / 展开全部」，针对函数与括号块；`修改` 页也有同名按钮 | crates/vnab-gui/src/preview/text.rs:2501-2537 |
| 格式化 JSON | `.json` 文件在 `阅读` 页出现 `格式化 JSON` 芯片，点一下按层缩进并画辅助线（只改显示，不改文件）；解析失败时芯片标红、显示原文，并把「第 N 行第 M 列：原因」写进控制台 | crates/vnab-gui/src/preview/text.rs:2540-2557、2562-2593 |
| 默认是否开 | 设置 `json_pretty`（默认开） | crates/vnab-gui/src/settings.rs:169 |

### 6.6 工具注释只读

`#!` / `//!` / `;!` 开头的程序注释行不可编辑，也不计入「修改 N 行」：光标落在这种行上时，编辑栏右侧出现 `程序注释（只读）` 小标，悬停解释「程序生成的说明注释（#! / //! / ;!）只读受保护，不可修改，也不计入修改与差异统计」（crates/vnab-gui/src/preview/text.rs:2308-2324）。想改这类行只能改生成它的工具参数，不能手改。

---

## 7 图片与图层

### 7.1 缩略图与单图查看

| 操作 | 怎么做 | 依据 |
| --- | --- | --- |
| 列表里看缩略图 | 点栏头「图片」按钮切到网格；卡片长边缩略图 160 px，网格行高固定 122 px，卡片理想宽 104 px、间距 6 px | crates/vnab-gui/src/app/thumbs.rs:20-39、crates/vnab-gui/src/app/view.rs:198-394 |
| 缩略图加载态 | 加载中画图片占位图标，失败画占位并把原因追加到悬停提示 | crates/vnab-gui/src/app/thumbs.rs:41-46、crates/vnab-gui/src/app/view.rs:260-292 |
| 缩放 / 平移 | 滚轮缩放（以指针为锚点，范围 0.05×–32×）；拖动平移；双击在「适应窗口」与 100% 间切换 | crates/vnab-gui/src/preview/image.rs:16-119 |
| 舞台控制条 | 右上角悬浮条：`标尺`、`定位框`、`适应`，以及通道与缩放；`»` 收起以免挡画面 | crates/vnab-gui/src/preview/image.rs:332-408 |
| 底部状态栏 | 缩放百分比、像素尺寸（带 DPI）、色彩模式（RGBA/8 等）、非 RGBA 时的通道标记、帧序号与延时、光标处像素 | crates/vnab-gui/src/preview/image.rs:206-234、193-204 |
| 通道 / 直方图 / 调色板 | 右侧 Studio 停靠栏的上组三个页签；下组是 `属性` / `元数据` | crates/vnab-gui/src/preview/image.rs:939-1011 |
| 多帧动画 | 帧条（帧数 ≥ 2 时出现）+ 控制条：‹ ›、播放/暂停、`使用动画程序`、倍速/帧率数值框、`复位` | crates/vnab-gui/src/preview/image.rs:743-817 |

### 7.2 图层面板

分层图（PSD 类、`.pimg` 等）在预览右侧挂图层面板，行高 34 px，面板宽 240–560 px（crates/vnab-gui/src/preview/layers.rs:27-29、1814）。

| 操作 | 怎么做 | 结果 | 依据 |
| --- | --- | --- | --- |
| 眼睛显隐 | 单击图层行的眼睛格 | 取反该层，并按引擎的层组/互斥规则联动；改显隐会自动退出「只看这一层」 | crates/vnab-gui/src/preview/layers.rs:921-944 |
| 独显（Alt 点眼睛） | `Alt` + 单击眼睛 | 只显示这一层；再对同一层 Alt 点击恢复原来的显隐组合 | crates/vnab-gui/src/preview/layers.rs:927-935 |
| 连续开关 | 按住眼睛格往下拖 | 拖过的行统一成拖动开始时的状态 | crates/vnab-gui/src/preview/layers.rs:946-958 |
| 只看这一层的像素 | 面板上的 `只看这一层` 芯片，或行右键同名项 | 画布只显示选中层的自身像素 | crates/vnab-gui/src/preview/layers.rs:1866 |
| 层框 | `层框` 芯片 | 在画布上显示/隐藏选中图层的虚线边框 | crates/vnab-gui/src/preview/layers.rs:1851-1855 |
| 搜索 | 面板搜索框（占位「筛选图层…」） | 大小写不敏感子串，匹配层名与标签；输入时会自动穿透折叠组 | crates/vnab-gui/src/preview/layers.rs:442、276 |
| 筛选 | `全部` / `有像素` / `占位` / `仅可见` 四个芯片 | 按像素层、占位框、当前可见三种语义过滤 | crates/vnab-gui/src/preview/layers.rs:1717-1720 |
| 折叠 | `⊞` / `⊟` | 全部展开 / 全部折叠层组 | crates/vnab-gui/src/preview/layers.rs:1722-1723 |
| 就地编辑 | 改不透明度、改偏移、`替换这一层 PNG…` | 立刻重新合成；改动以覆盖形式存在，尚未落盘 | crates/vnab-gui/src/preview/layers.rs:1911、1941-1978 |
| 保存 / 放弃 | `保存图层修改` / `放弃修改` | 保存走引擎写回（`save_layers` 补丁），标题「保存图层修改 — <名称>」；放弃清空全部覆盖 | crates/vnab-gui/src/preview/layers.rs:1911-1925、2095 |
| 还原显示 | 右键里的「全部显示」/「还原为游戏默认显示状态」 | 前者全亮，后者按引擎给的默认显隐 | crates/vnab-gui/src/preview/layers.rs:1970-1978、961-984 |

### 7.3 分层图导出

| 导出项 | 产出 | 依据 |
| --- | --- | --- |
| 导出这一层 PNG… | `<下标 3 位>_<层名>.png` 单文件 | crates/vnab-gui/src/menu/registry.rs:870-875、crates/vnab-gui/src/preview/export.rs:345-349 |
| 导出当前显示的整图 PNG… | 按当前显隐合成一张 PNG | crates/vnab-gui/src/menu/registry.rs:876-879 |
| 导出全部图层 PNG（文件夹）… | 每层一个 PNG，目录名为文件名主干 | crates/vnab-gui/src/menu/registry.rs:880-885、crates/vnab-gui/src/preview/export.rs:237 |
| 单文件导出 | 弹「另存为」对话框；起始目录是上一次导出目录，没有则是游戏工作目录 | crates/vnab-gui/src/app/menu.rs:541-563、493-502 |
| 多项导出 | 弹选目录对话框，后台按树导出 | crates/vnab-gui/src/app/menu.rs:504-512 |

---

## 8 立绘查看器

立绘查看器是独立窗口（标题「立绘查看器 — <游戏目录名>」，1440 × 900、最小 960 × 600），复用主窗口已打开的引擎实例（crates/vnab-gui/src/viewer/mod.rs:57-67）。从主窗口进：顶栏 `立绘查看器`、起始位置行右键、窄窗 `更多 ▾`（crates/vnab-gui/src/app/top.rs:561-567、crates/vnab-gui/src/menu/registry.rs:412、677）。

### 8.1 三个页签

| 页签 | 内容 | 依据 |
| --- | --- | --- |
| 立绘 | 角色立绘（含表情/服装差分） | crates/vnab-core/src/engine.rs:312、crates/vnab-gui/src/viewer/view.rs:641-685 |
| CG | 事件 CG | crates/vnab-core/src/engine.rs:314 |
| 其他 | 背景、头像、UI 部件、特效等其余图像 | crates/vnab-core/src/engine.rs:316-317 |

页签由引擎在 `Gallery::index()` 里给出的 `shelf` 决定，界面不靠文件名猜（crates/vnab-gui/src/viewer/work.rs:234）。当前页签高亮、空页置灰，徽标写「组数 · 图数」；空页各有专属提示（crates/vnab-gui/src/viewer/view.rs:643-708）。每页的选中项、变体、缩放与两个搜索框互相独立，切页不会互相污染（crates/vnab-gui/src/viewer/mod.rs:70-77）。

### 8.2 筛选芯片与差分浏览

- 每个筛选维度一行芯片，维度里少于 2 个候选项时整行跳过；芯片标签为空时显示「标准」（crates/vnab-gui/src/viewer/view.rs:710-732）。
- 单击未选中的芯片才会切换，再点当前项不会撤销——每维度恒有一个值（crates/vnab-gui/src/viewer/view.rs:722-727）。
- 差分 = 变体选择 + 引擎合成：选不同变体（表情/服装）就是换一张引擎给出的合成结果，界面不自己叠图；分层图变体会带出图层面板（crates/vnab-core/src/engine.rs:271-280）。
- 搜索框（缩略图列上方）大小写不敏感，匹配标签、键与图层名（crates/vnab-gui/src/viewer/logic.rs:131-137）。

### 8.3 背景与显示开关

| 控件 | 作用 | 依据 |
| --- | --- | --- |
| `背景：<名称> ▾` | 下拉里选 `棋盘格`、`纯色`、游戏自带背景、自定义背景 | crates/vnab-gui/src/viewer/view.rs:230-241、1602-1641 |
| 颜色块（仅纯色时出现） | 点开取色，支持 `#rrggbb` 或 `r, g, b` | crates/vnab-gui/src/viewer/view.rs:242-264、1727 |
| `导入图片…` / `导入文件夹…` / `清空自定义` | 管理自定义背景 | crates/vnab-gui/src/viewer/view.rs:1639-1643 |
| `设为背景` | 把分层图最底下那层当预览背景 | crates/vnab-gui/src/viewer/view.rs:1530-1531 |
| `隐藏无法合成的图` | 开：缺素材/合成失败/只有占位层的组不列出，状态栏写隐藏了几个；关：照样列出并写原因 | crates/vnab-gui/src/viewer/view.rs:266-277 |
| `裁边` | 预览与导出裁掉四周透明边（动画共用一个框，分层图仍保留图层） | crates/vnab-gui/src/viewer/view.rs:279-290 |
| `带背景导出` | 导出时贴当前背景，且不裁边（棋盘格不算背景） | crates/vnab-gui/src/viewer/view.rs:292-302 |
| `浅色` / `深色` | 换主题；写回 `browser.toml`，主窗口跟着同步 | crates/vnab-gui/src/viewer/view.rs:327-334 |

### 8.4 批量导出

| 按钮 | 范围 | 依据 |
| --- | --- | --- |
| `导出当前` | 当前这一项 + 当前变体 | crates/vnab-gui/src/viewer/view.rs:305-307 |
| `导出本组（N）` | 当前组里经搜索与筛选后仍然可见的全部变体 | crates/vnab-gui/src/viewer/view.rs:309-311 |
| `导出本页全部` | 整页所有组，按记住的筛选展开变体 | crates/vnab-gui/src/viewer/view.rs:314-316 |
| `停止` | 导出进行中出现，终止当前导出任务 | crates/vnab-gui/src/viewer/view.rs:319-321 |

- 输出目录优先级：本次手动选的目录 → `<work>\gallery\<page>` → 当前目录（crates/vnab-gui/src/viewer/mod.rs:1581）。
- `gallery\{sprite,cg,other}` 正好对应三页；`<work>` 默认是 `<游戏目录>\workplace`，用 `-w` 可改（crates/vnab-core/src/workplace.rs:118-126、116、34-36）。
- 状态栏左侧是导出进度条与 `<阶段> 完成/总数`，右侧是「输出：<路径>」和 `更改…`（crates/vnab-gui/src/viewer/view.rs:338-438）。
- 图层面板改过显隐后点导出当前，走的是本地合成当前可见状态的路径（所见即所得），而不是引擎批量导出；分层图导出落在 `gallery`，与 `pic\` 修图链路无关（crates/vnab-gui/src/viewer/mod.rs:1560-1571）。

---

## 9 音视频、字体与 PE 预览

### 9.1 音频

| 控件 | 作用 | 依据 |
| --- | --- | --- |
| `播放` / `暂停`、`停止` | 播放控制；播放位置可从频谱/波形上点或拖 | crates/vnab-gui/src/preview/audio.rs:567-580、241-250 |
| `频谱` / `波形` | 切换视图模式 | crates/vnab-gui/src/preview/audio.rs:582-593 |
| `选中即播放`、`循环`、`自动下一个` | 快捷开关，写回同名设置 | crates/vnab-gui/src/preview/audio.rs:596-611 |
| 频谱频率轴芯片 | 切换线性/对数等频率轴，会后台重建频谱 | crates/vnab-gui/src/preview/audio.rs:621-628 |
| 右侧 Studio | `属性` / `元数据` / `轨道与标记` | crates/vnab-gui/src/preview/audio.rs:461-476 |
| 转码导出 | 右键 → 导出为 WAV / FLAC / MP3 / M4A / OGG…（引擎已给同格式产出时自动隐藏） | crates/vnab-gui/src/menu/registry.rs:231-240 |

### 9.2 视频

| 控件 | 作用 | 依据 |
| --- | --- | --- |
| `播放` / `暂停`、`停止`、`+1帧` | 播放与单帧步进（步进会先暂停） | crates/vnab-gui/src/preview/video.rs:906-925 |
| 音量芯片 | 显示百分比或「静音」，旁边是音量滑块 | crates/vnab-gui/src/preview/video.rs:1006-1027 |
| `音轨 #N ▾` / `音轨 ▾` | 切换内嵌音轨（右键菜单里也有，含「自动选择」） | crates/vnab-gui/src/preview/video.rs:1063-1070、crates/vnab-gui/src/menu/registry.rs:742-753 |
| `无声 ▾` / `有声 ▾` | 选脚本配乐；右键菜单里逐条列出候选配乐与「无声」 | crates/vnab-gui/src/preview/video.rs:1105-1110、crates/vnab-gui/src/menu/registry.rs:755-766 |
| `选中即播放`、`循环`、`自动下一个` | 与音频同名同义 | crates/vnab-gui/src/preview/video.rs:1085-1097 |
| 右侧 Studio | `流与章节` / `属性` / `元数据` | crates/vnab-gui/src/preview/video.rs:837-845 |
| 转码导出 | 右键 → 导出为 MP4 / MKV | crates/vnab-gui/src/menu/registry.rs:241-250 |

### 9.3 字体

字体按内容头识别，不看扩展名；字节不落盘、不装系统，直接交给文字系统（crates/vnab-gui/src/preview/font.rs:92-97）。

| 区域 | 内容 | 依据 |
| --- | --- | --- |
| 集合（TTC/WOFF2 包 TTC） | 页签切换集合里的各个字体 | crates/vnab-gui/src/preview/font.rs:745、338-362 |
| 示例 | 两行固定示例，按 12/18/24/36/48/72 六种字号渲染 | crates/vnab-gui/src/preview/font.rs:60-62、757 |
| 自定义示例 | 输入框「输入要用这个字体显示的文字」，切文件后仍保留 | crates/vnab-gui/src/preview/font.rs:139、782 |
| 缺字 | 缺字画成**红框占位**而不是交给后备字体；下方列出缺的字与其 U+ | crates/vnab-gui/src/preview/font.rs:614、804-805 |
| 常用字符 | 拉丁补充、中日韩标点、平假名、片假名、全角 ASCII、半角片假名、简/日/繁字形对照；虚线框是没有的字 | crates/vnab-gui/src/preview/font.rs:813-824 |
| 常用汉字 | 按字频排序的网格，16 字一行 | crates/vnab-gui/src/preview/font.rs:111-112、832 |
| Unicode 区块覆盖 | 表：区块 / 范围 / 覆盖 / 区块大小 | crates/vnab-gui/src/preview/font.rs:890-897 |
| 深层表 | name 表、cmap 子表、fvar 可变轴、表目录（带校验结果） | crates/vnab-gui/src/preview/font.rs:900-963 |
| 导出 | 右键 → 导出（按字体建议扩展名写文件） | crates/vnab-gui/src/menu/registry.rs:251-257、crates/vnab-gui/src/preview/export.rs:239-242 |

### 9.4 PE 面板

| 区域 | 内容 | 依据 |
| --- | --- | --- |
| 顶部徽章 | `支持静态脱壳` / `检出已知壳 / 保护` / `含封装 / 运行时特征` / `未检出已知加壳特征` 四态之一 | crates/vnab-gui/src/preview/pe.rs:199-205 |
| 加壳与保护检测 | 每条 `findings` 带 `可脱壳` / `仅识别` / `提示` 标签与证据 | crates/vnab-gui/src/preview/pe.rs:222-242 |
| PE 基础信息 | 架构/类型、子系统、入口点、映像基址/大小、对齐、链接器、时间戳、整体熵、校验和、数字签名、TLS 回调、调试 PDB、安全缓解标志、Overlay | crates/vnab-gui/src/preview/pe.rs:407-498 |
| PE 节表 | 节名、虚拟大小、原始大小、权限、香农熵、标记（`高熵` 等） | crates/vnab-gui/src/preview/pe.rs:508-547 |
| 导入 / 导出表 | 有空表说明（「导入表为空或被加壳隐藏」） | crates/vnab-gui/src/preview/pe.rs:606-611、688 |
| 脱壳入口 | `脱壳到工作目录`、`脱壳另存为…`（选目标路径，绝不覆盖） | crates/vnab-gui/src/preview/pe.rs:356-392 |
| Hex | 右键「切换到 Hex 视图」或页签 `Hex`；改字节后可选「保存到工作目录」或「保存写回」（保存前自动审查） | crates/vnab-gui/src/menu/registry.rs:802-806、crates/vnab-gui/src/preview/text.rs:2116、2140 |

---

## 10 Live2D 预览

`.l2d` 模型包走独立预览：左侧可缩放平移的交互画布，右侧五页分析停靠栏（骨骼 / 参数 / 流向 / 驱动 / 元数据）（crates/vnab-gui/src/preview/live2d.rs:3236-3240）。

| 操作 | 怎么做 | 结果 | 依据 |
| --- | --- | --- | --- |
| 拖参数滑块 | 参数页每行的滑块 | 值写回姿态并立即重渲染；双击单个参数清除它的手动覆盖 | crates/vnab-gui/src/preview/live2d.rs:870-887 |
| 应用表情 | 驱动页的表情列表 | 再次点同一表情取消；切换表情会停动作 | crates/vnab-gui/src/preview/live2d.rs:964-985 |
| `清除表情` | 驱动页按钮 | 只清表情，保留手改的参数 | crates/vnab-gui/src/preview/live2d.rs:2960 |
| 播放动作 / 拖时间轴 | 动作列表 + 时间轴 | 按动作自身 fps 推进；拖时间轴时先暂停 | crates/vnab-gui/src/preview/live2d.rs:988-1019、900-914 |
| `复位姿态` | 画布工具条按钮 | 回初始参数并清空表情/动作/全部覆盖 | crates/vnab-gui/src/preview/live2d.rs:1951、943-955 |
| 叠加显示 | `骨骼` / `弯曲笼` / `网格线框` / `命中区` 四个芯片 | 分别开关连杆、变形网格、三角线框、命中区虚线框与名称标签 | crates/vnab-gui/src/preview/live2d.rs:1867-1870、1670-1783 |
| 画布拾取 | 在画布上单击（位移 ≤ 4 px 才算点击） | 选中网格，并把流向页选中项切到该网格 | crates/vnab-gui/src/preview/live2d.rs:2155-2178 |
| 流向筛选 | 流向页的 `参数` / `网格` / `动作` / `表情` 等芯片 | 过滤节点类型 | crates/vnab-gui/src/preview/live2d.rs:2859-2864 |

---

## 11 设置

设置弹窗是居中卡片（宽 680 px，最高占窗口 86%，点外部关闭），快捷键 `Ctrl+,`，顶栏 `设置` 按钮等价（crates/vnab-gui/src/settings_view.rs:576-652、crates/vnab-gui/src/app/top.rs:615）。

### 11.1 设置文件

- 位置：`%APPDATA%\vnab\browser.toml`（crates/vnab-gui/src/settings.rs:221-223）。
- 损坏：原文件改名为 `browser.toml.bad` 后报错，界面用默认值继续跑（crates/vnab-gui/src/settings.rs:232-246）。
- 手改数值越界会被钳制：`anim_fps` 1–60、`console_height` 120–900、面板宽度按自身范围、`cache_max_mb` ≤ 65536、`roots` 只留最近 12 项、`history` 只留 100 条（crates/vnab-gui/src/settings.rs:256-270）。
- 引擎专属设置存 `[engine.<id>]`；保存时只写该引擎当前声明过的键，旧键读到就丢（crates/vnab-gui/src/settings.rs:282-297）。

### 11.2 界面上能改的设置

| 卡片 | 设置项（真实键名） | 作用 | 依据 |
| --- | --- | --- | --- |
| 界面语言 | `lang`（`zh` / `en`，空则跟随系统） | `中文` / `English` 两个芯片，立即生效；切换会重建界面并整体重载 | crates/vnab-gui/src/settings_view.rs:191-199、crates/vnab-gui/src/app/view.rs:49-88 |
| 浏览 | `hide_unreferenced` | 「隐藏未引用的文件」开/关（关时淡化显示） | crates/vnab-gui/src/settings_view.rs:132-135 |
| 浏览 | `fill_diff` | 「预览时拼合差分」开/关，只影响预览 | crates/vnab-gui/src/settings_view.rs:136 |
| 触摸 | `mouse_pan` | 「鼠标左键拖动也滚动」，适配把触摸投成鼠标的远控 | crates/vnab-gui/src/settings_view.rs:168-189 |
| 文本编码 | `read_encoding` / `write_encoding` | 读取编码 / 写入编码两行，展开后是带筛选框的全量代码页列表；空值分别是「默认…」与「自动…」 | crates/vnab-gui/src/settings_view.rs:382-461 |
| 预览播放 | `anim_autoplay` / `anim_loop` / `anim_fps` | 动画自动播放、循环、手动帧率（1–60） | crates/vnab-gui/src/settings_view.rs:252-254 |
| 预览播放 | `audio_autoplay` / `looping` / `auto_next` / `movie_sound` / `spectrum_scale` | 选中即播放、循环、自动下一个、无声影片按脚本配乐、频谱频率轴 | crates/vnab-gui/src/settings_view.rs:256-265 |
| 本地缓存池 | `cache_max_mb` | 缓存目录、当前占用、容量上限（0/256/512/1024/2048 快捷芯片）、`打开缓存目录`、`清理失效缓存`、`清空缓存` | crates/vnab-gui/src/settings_view.rs:463-552 |
| 移植包导出 | `port_entry` / `port_lang` | 对应 `--entry` 与 `--lang`，留空由游戏数据决定 | crates/vnab-gui/src/settings_view.rs:554-574 |
| 引擎插件 | — | 插件名/版本/相对路径；带 `设置 ›` 的行可点进该引擎自己的设置页，加载失败标红写原因 | crates/vnab-gui/src/settings_view.rs:274-325 |

### 11.3 不在设置弹窗里、但在顶栏/预览区的开关

| 开关 | 落在哪个设置键 | 依据 |
| --- | --- | --- |
| 顶栏光暗（太阳/月亮图标） | `dark`（默认 `true`） | crates/vnab-gui/src/app/view.rs:7-15、crates/vnab-gui/src/settings.rs:159 |
| 顶栏 `虚拟路径` | `virtual_paths`（默认 `false`）；同时作为 `VIRTUAL_PATHS` 注入每个引擎设置表 | crates/vnab-gui/src/app/view.rs:18-37、crates/vnab-gui/src/settings.rs:320 |
| 栏头「图片」按钮 | `image_thumbs`（默认 `false`） | crates/vnab-gui/src/app/mod.rs:1409-1430 |
| 控制台开合 / 高度 | `console`（默认开）/ `console_height`（默认 220） | crates/vnab-gui/src/app/mod.rs:1194-1198、crates/vnab-gui/src/settings.rs:155-156 |
| 属性区收起 | `props_folded`（`Ctrl+I`） | crates/vnab-gui/src/app/top.rs:284-289 |
| 栏排序 | `sort`（按位置键记忆）+ `last_sort`（兜底） | crates/vnab-gui/src/app/menu.rs:474-483、crates/vnab-gui/src/settings.rs:355-364 |
| 起始位置 | `roots`（最多 12 项） | crates/vnab-gui/src/settings.rs:346-353 |
| 上次浏览路径 / 窗口尺寸 | `last_path` / `window` | crates/vnab-gui/src/settings.rs:116-118 |

> 全局读写编码、虚拟路径、拼合差分不是各自独立的引擎选项：它们由 `Settings::engine(id)` 统一注入成 `read_encoding` / `write_encoding` / `VIRTUAL_PATHS` / `FILL_DIFF` 四个键（crates/vnab-gui/src/settings.rs:301-334）。

---

## 12 控制台与任务

| 区域 | 内容 | 依据 |
| --- | --- | --- |
| 标题行 | `控制台` + 折叠箭头、任务摘要（「没有任务」/「N 个任务」/「N / R 个运行中」）、面包屑 | crates/vnab-gui/src/console.rs:173-207 |
| 级别筛选 | `信息` / `完成` / `警告` / `错误` 四个带计数的芯片，点一下隐藏/显示该级别；警告与错误只在计数非零时着色 | crates/vnab-gui/src/console.rs:227-262 |
| 日志搜索 / 复制 | 宽 180 px 的搜索框（占位「搜索日志」，`Ctrl+C` 也可复制）；按钮在有选区时变「复制选中」，否则「复制全部」 | crates/vnab-gui/src/console.rs:212-221 |
| 任务区 | 最多露出 4 行，超出自己滚动；每行「阶段 + 完成/总数 · 细节」和 `停止` 按钮；结束行写「完成 / 已停止 / 已取消 / 失败 + 用时」；`清除已完成` 一次清空 | crates/vnab-gui/src/console.rs:287-395 |
| 进度条 | 有比例按比例填；总数未知时是一段每 1400 ms 往返扫过、宽 0.3 的滑块 | crates/vnab-gui/src/console.rs:264-284 |
| 日志区 | 可拖选、右键 `复制 / 复制全部 / 全选`；点击空白不改选中 | crates/vnab-gui/src/console.rs:961-981 |
| 命令行 | `vnab ›` + 输入框（占位「输入命令，回车运行（↑↓ 历史）」）+ `运行` 按钮；有当前游戏时右侧提示「自动加 -g <根目录>」 | crates/vnab-gui/src/console.rs:934-952、crates/vnab-gui/src/app/view.rs:56 |
| 高度 | 拖控制台顶边改高，范围 120–900 px（并按窗口高度再夹一次） | crates/vnab-gui/src/console.rs:959-960、991-1008 |

### 12.1 进度与取消

- 一栏的列举超过 400 ms 才升级成带进度与 `停止` 的控制台任务；快列举不刷日志（crates/vnab-gui/src/app/mod.rs:943-970、crates/vnab-gui/src/app/later.rs:34）。
- 栏内读取中时，内容区只显示当前阶段、进度条和 `停止` 按钮，不渲染半成品列表（crates/vnab-gui/src/app/view.rs:548-575）。
- 顶栏的全局进度取「第一个未结束的控制台任务」，没有则取还在读、尚未升级成任务的栏；多个任务时文字加 `+N`，点它直接展开控制台（crates/vnab-gui/src/app/top.rs:88-97、406-436）。

### 12.2 插件报错显示在哪

插件加载失败与「没有任何引擎插件」都进主窗口控制台的 `Plugin` 分类（红色），路径与原因逐条写（crates/vnab-gui/src/lib.rs:128-143、110-116）。引擎工具与写回动作失败则以任务错误行形式留在控制台，并写进该任务的结束行（crates/vnab-gui/src/app/mod.rs:925-941）。

---

## 13 典型工作流

### 13.1 浏览并导出资源

1. `vnab gui "D:\Games\MyVN"`（或双击游戏目录里的 exe）打开主窗口。
2. 第 0 栏选中游戏 → 第 1 栏列出游戏目录（封包与散文件混排）；点栏头「图片」切网格看缩略图。
3. 需要挑文件时在激活栏筛选框输入词（如 `bg`），或 `Ctrl+F` 全局搜索内容。
4. 单选一个文件 → 右键「导出原文件」或「导出为 PNG…」→ 在另存为对话框里选路径（起始目录是上次导出目录，否则是游戏工作目录）（crates/vnab-gui/src/app/menu.rs:541-563）。
5. 多选 → 右键「导出原文件（已选 N 个）…」→ 选目录，后台按树导出（crates/vnab-gui/src/app/menu.rs:504-512）。
6. 整栏或整棵子树：栏内右键「导出全部原文件…」，或顶栏 `导出…` → 「导出这一栏的全部原文件…」（crates/vnab-gui/src/menu/registry.rs:444-450、538-548）。

### 13.2 改文本并回封

```mermaid
flowchart LR
    A["选中文本 / 脚本"] --> B["页签「修改」"]
    B --> C["编辑（工具注释行不可改）"]
    C --> D["保存 / Ctrl+S<br/>写入 workplace 的 wk"]
    D --> E{"要进游戏吗"}
    E -- 是 --> F["保存并回编（或 Write 组写回 / 控制台引擎命令）"]
    F --> G["workplace\\archive\\out"]
    G --> H["自己拷回游戏目录"]
```

1. 选中脚本/文本，点页签 `修改`；页签悬停会写「保存到 <wk 路径>」（crates/vnab-gui/src/preview/text.rs:2361-2363）。
2. 编辑。`#!` / `//!` / `;!` 行会直接挡住，光标落在上面时编辑栏提示「程序注释（只读）」（crates/vnab-gui/src/preview/text.rs:2308-2324）。
3. `保存` 或 `Ctrl+S`：只写 `wk`，游戏本体不动（crates/vnab-gui/src/app/mod.rs:1488-1522）。
4. 要生效：点 `保存并回编`（crates/vnab-gui/src/preview/text.rs:2280-2290），或在右键 `Write` 组选引擎写回项，或控制台跑引擎命令（会自动补 `-g`）（crates/vnab-gui/src/console.rs:934-952）。
5. 产物在 `workplace\archive\out`，工具不覆盖原作，要自己拷回（crates/vnab-core/src/workplace.rs:72-73）。
6. 想丢弃改动：编辑栏 `放弃修改`（crates/vnab-gui/src/preview/text.rs:2291-2301）。

### 13.3 修图回封

1. 导出/转换目标图为 PNG：右键「导出为 PNG…」（crates/vnab-gui/src/menu/registry.rs:224-230）。
2. 挑出要修的图放进 `workplace\pic\fix_pre`，PSD 等中间文件放 `pic\fix_do`（工具只建目录、不读这两处）。
3. 修好的 PNG 按同样的 `<封包>/<成员>.png` 层级放进 `pic\fix_finish`；再转回引擎格式写 `pic\new`——回封只读 `pic\new`（crates/vnab-core/src/workplace.rs:82-95）。
4. 用引擎的回封工具（右键 `Write` 组 / 顶栏 `工具 ▾` / 控制台命令）产出到 `archive\out`（crates/vnab-core/src/workplace.rs:72-73、102）。
5. 也可以在预览里就地图层修改：改显隐/不透明度/偏移或 `替换这一层 PNG…`，然后点 `保存图层修改`（crates/vnab-gui/src/preview/layers.rs:1911、1045）。

### 13.4 立绘批量导出

1. 顶栏 `立绘查看器`（或 `vnab gui --viewer "D:\Games\MyVN"`）。
2. 在 `立绘` / `CG` / `其他` 里选页签；用筛选芯片选表情/服装维度，用搜索框缩范围（crates/vnab-gui/src/viewer/view.rs:641-732）。
3. 需要透明边裁掉就勾 `裁边`；要贴背景就勾 `带背景导出` 并选好背景（crates/vnab-gui/src/viewer/view.rs:279-302）。
4. 点 `导出本组（N）` 或 `导出本页全部`；底部进度条与「输出：<路径>」跟着更新（crates/vnab-gui/src/viewer/view.rs:305-320、338-438）。
5. 默认落在 `<游戏目录>\workplace\gallery\{sprite,cg,other}`；要换目录点状态栏 `更改…`（crates/vnab-gui/src/viewer/mod.rs:1581、crates/vnab-gui/src/viewer/view.rs:428-438）。

---

## 14 界面限制

| 限制 | 具体表现 | 依据 |
| --- | --- | --- |
| 没有自动化 UI 测试 | 仓库里只有纯函数单测、菜单不变量矩阵与源码守卫测试；没有点击级端到端测试，改动后需要手动回归 | crates/vnab-gui/src/menu/tests.rs:126-156、crates/vnab-gui/src/scrollbar.rs:497-533 |
| 切语言会重建界面 | 换 `中文 / English` 会关闭所有浮层、忘掉已打开的游戏、重列全部栏并重解预览，正在进行的编辑会先走未保存确认 | crates/vnab-gui/src/app/view.rs:49-88 |
| 大目录首次列举慢 | 列举在后台线程做，超过 400 ms 才升级成带进度/停止的任务；期间该栏只显示阶段和进度条，看不到列表 | crates/vnab-gui/src/app/mod.rs:943-970、crates/vnab-gui/src/app/view.rs:548-575 |
| 缩略图有硬上限 | 队列最多 128 个待处理请求（超出淘汰最旧），内存里最多留 512 张；快速滚动时后面的卡片会晚一点出现 | crates/vnab-gui/src/app/thumbs.rs:29-32 |
| 菜单不可能为空壳 | 模型为空时 `MenuState::new` 返回 `None`，右键不弹框；所以有些位置右键「没反应」是设计行为 | crates/vnab-gui/src/menu/model.rs:349-356 |
| 全宽预览的 F11 提示没有绑定 | 悬停写「折叠侧边文件列表以最大化预览区（F11）」，但 `bind_keys` 里没有 `f11`，实际只能用「« 折叠列表」芯片、双击文件或 `Enter` | crates/vnab-gui/src/preview/mod.rs:948-961、crates/vnab-gui/src/app/mod.rs:60-90 |
| 查看器的页签/折叠提示未绑定 | 页签悬停写 `Ctrl+1/2/3`、折叠条写 `Ctrl+[` / `Ctrl+]`，但 `viewer/` 下没有任何 `KeyBinding`，这些只是提示 | crates/vnab-gui/src/viewer/view.rs:669-676、480、736 |
| 立绘查看器没有快捷键 | 全窗口没有按键绑定，所有操作都要点按钮或右键 | （在 `crates/vnab-gui/src/viewer/` 全目录检索 `KeyBinding` 无匹配） |
| 回封失败不写 wk | 「保存并回编」刻意不预先覆盖 `wk`，后台回编失败时 `wk` 仍是旧内容，界面也不会变成已保存 | crates/vnab-gui/src/preview/text.rs:1686-1688、crates/vnab-gui/src/app/mod.rs:1888-1908 |
| 游戏目录只读 | 除 `workplace` 子目录外，写入会被 `fsx` 拒绝；导出目标指到游戏目录会直接报错而不是静默覆盖 | crates/vnab-core/src/workplace.rs:34-36 |
| 只读载荷不能改 | 只读载荷、工作目录输出等文件的 `修改` 页签恒灰，悬停写明原因 | crates/vnab-gui/src/preview/text.rs:2364-2375 |

> 未确认：`Tool` 的完整字段集、各引擎 `children_task` / `rebuild` 的粒度由插件 ABI 定义，本文只按 GUI 侧调用点描述；具体「哪一步慢、哪一步会弹确认」以你实际引擎版本为准。
