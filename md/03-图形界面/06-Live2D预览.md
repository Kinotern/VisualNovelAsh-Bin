# Live2D 预览

`Body::Live2d`（`.l2d` 模型包）走一套独立预览器：左侧是可缩放平移的交互画布，叠加骨骼连杆、弯曲笼、网格线框与命中区；右侧是五页分析停靠栏（骨骼 / 参数 / 流向 / 驱动 / 元数据）。渲染不在 UI 线程发生——参数一变就把姿态请求丢给一个专职线程，该线程只保留最新请求，产出的画面与骨架几何再由主循环取回。

> 代码位置：`crates/vnab-gui/src/preview/live2d.rs`、`crates/vnab-gui/src/preview/mod.rs`、`crates/vnab-gui/src/preview/image.rs`

## 1. 结构总览

| 类型 | 角色 | 行号 |
| --- | --- | --- |
| `Live2dHost`（trait） | 宿主接口；主窗口 `Browser`（`live2d.rs:60-148`）与立绘查看器 `Viewer`（`crates/vnab-gui/src/viewer/mod.rs:1968`）各实现一次 | `live2d.rs:37-58` |
| `Bundle` | 后台解码好的完整模型包，跨线程只读共享 | `live2d.rs:158-174` |
| `Live2dState` | 全部交互状态（画面、参数、页签、选中、缓存、工作线程） | `live2d.rs:493-557` |
| `RenderWorker` | 专职单线程合并渲染工作器 | `live2d.rs:420-489` |
| `OverlayPaint` | 一次矢量叠加绘制所需的不可变快照 | `live2d.rs:1511-1523` |

`Live2dState` 由 `preview::show` 在内容到达时挂到 `Preview` 上（`mod.rs:532-534`），空内容时为 `None`（`mod.rs:192`）。

### 1.1 `Bundle`

| 字段 | 类型 | 用途 |
| --- | --- | --- |
| `model` | `Model` | 模型本体（参数、部件、变形器、网格） |
| `textures` | `Vec<Texture>` | 已解码贴图（按 mip skip 选取） |
| `flow` | `Flow` | 信息流：参数/变形器/网格/物理/动作/表情的双向依赖 |
| `view` | `ModelView` | 画布视图（含 `scale`） |
| `mosaic_cell` | `f32` | 马赛克单元尺寸（引擎包参数透传） |
| `expressions` | `Vec<(String, String, Result<Expression, String>)>` | `(名称, 相对路径, 解析结果)` |
| `motions` | `Vec<(String, String, Result<Motion, String>)>` | 同上 |
| `initial_params` / `initial_parts` | `Vec<f32>` | 初始姿态 |
| `initial_frame` / `initial_image` | `Arc<Frame>` / `Arc<RenderImage>` | 初始画面（像素与 GPU 纹理） |
| `initial_rig` | `Arc<RigGeometry>` | 初始骨架几何 |
| `inspect` | `InspectReport` | 元数据页报告 |

## 2. 模型加载

加载在后台解码线程完成，全程响应取消（`task.check()`）。

| 步骤 | 调用 | 行号 |
| --- | --- | --- |
| 1 | `Package::open_shared(l.bytes.clone())` 打开 `.l2d` 包 | `live2d.rs:188` |
| 2 | 读 `model3` 字节 | `live2d.rs:189-190` |
| 3 | 组装 `Conventions { mosaic, premultiplied }` | `live2d.rs:191` |
| 4 | `Model::open_fast(&model3, <读文件回调>, &conv)` | `live2d.rs:192` |
| 5 | `model.view(VIEW_MAX_SIDE)`（长边上限 2048） | `live2d.rs:194`、`live2d.rs:32` |
| 6 | 由 `view.scale` 推 mip skip：`scale ≤ 0.5` 时取 `floor(log2(1/scale))` | `live2d.rs:195` |
| 7 | `model.load_textures_par(<读贴图回调>, &decode_png, skip)` | `live2d.rs:196` |
| 8 | 表情解析：≤1 个时串行；更多时开 `2..=8` 个工作线程按原子下标分摊，结果按原序重排 | `live2d.rs:198-245` |
| 9 | 动作：直接复用 `Model::open_fast` 已解析的结果，避免二次解压 `motion3.json` | `live2d.rs:246-255` |
| 10 | `Flow::of_loaded_with_drivers(&pkg, model.moc(), &motion_refs, &expr_refs)` | `live2d.rs:259` |
| 11 | 初始姿态 `model.pose(None)` → 参数与部件不透明度 | `live2d.rs:261-263` |
| 12 | `model.render_with_rig(&pose, &textures, view, mosaic_cell)` 同时得到画面与 `RigGeometry` | `live2d.rs:264` |
| 13 | `render_image(&initial_frame)` 上纹理；空画面报错 | `live2d.rs:268-269` |
| 14 | `model.inspect_report()` 供元数据页 | `live2d.rs:270` |

贴图解码 `decode_png` 用 `image` crate 转成 RGBA8 的 `ModelImage`（`live2d.rs:176-179`）；`image_to_frame` 再包成核心库的 `Frame`（`live2d.rs:181-183`）。因此 GUI 侧不解 BCN / 纹理压缩格式，压缩贴图由 `vnab_model` 在 `load_textures_par` 里处理。

## 3. 状态结构

`Live2dState` 按职责分组（`live2d.rs:493-557`）：

| 分组 | 字段 | 行号 |
| --- | --- | --- |
| 加载 | `bundle: Option<Arc<Bundle>>`、`error: Option<String>` | `live2d.rs:494-495` |
| 当前画面 | `frame`、`image`、`rig`、`render_error` | `live2d.rs:496-500` |
| 姿态 | `params: Vec<f32>`、`parts: Vec<f32>` | `live2d.rs:501-503` |
| 手动覆盖 | `param_overrides: HashMap<usize, f32>`、`part_overrides: HashMap<usize, f32>` | `live2d.rs:505-506` |
| 视图 | `zoom: Zoom`、`stage: Rc<Cell<Bounds<Pixels>>>`、`hover_pixel`、`click_down` | `live2d.rs:508-511` |
| 叠加开关 | `show_skeleton`、`show_warp`、`show_mesh`、`show_hit_areas` | `live2d.rs:513-516` |
| 页签与选中 | `tab: Tab`、`selected: Option<Selection>` | `live2d.rs:518-519` |
| 骨架树 | `collapsed: HashSet<TreeKey>`、`skel_query`、`skel_search`、`skel_scroll`、`detail_scroll`、`skel_rev`、`skel_cache` | `live2d.rs:521-527` |
| 参数页 | `param_query`、`param_search`、`param_scroll`、`param_tracks`、`param_rev`、`param_cache` | `live2d.rs:529-534` |
| 流向页 | `flow_filter`、`flow_query`、`flow_search`、`flow_selected`、`flow_scroll`、`flow_detail_scroll`、`flow_rev`、`flow_cache` | `live2d.rs:536-543` |
| 驱动页 | `active_expr`、`active_motion`、`motion_time`、`motion_playing`、`motion_loop`、`motion_accum`、`seek_track`、`drivers_scroll` | `live2d.rs:545-552` |
| 渲染 | `worker: Option<RenderWorker>`、`dirty_render: bool` | `live2d.rs:554-555` |

配套枚举：

| 枚举 | 变体 | 行号 |
| --- | --- | --- |
| `Tab` | `Skeleton` / `Params` / `Flow` / `Drivers` / `Meta` | `live2d.rs:290-297` |
| `Selection` | `Part(usize)` / `Deformer(usize)` / `Mesh(usize)` | `live2d.rs:301-305` |
| `TreeKey` | `Part(usize)` / `Deformer(usize)` / `Unassigned` | `live2d.rs:309-313` |
| `SkelRowKind` | `Part` / `Unassigned` / `Deformer { index, is_rotation }` / `Mesh` | `live2d.rs:317-322` |
| `ParamRow` | `Group { name, count }` / `Param { index }` | `live2d.rs:335-338` |
| `FlowFilter` | `All` / `Param` / `Deformer` / `Mesh` / `Physics` / `Motion` / `Expression` | `live2d.rs:342-351` |
| `FlowNode` | `Param` / `Deformer` / `Mesh` / `Physics` / `Motion` / `Expression`（均带 `String` id） | `live2d.rs:355-362` |

`FlowNode::id` 取出 id（`live2d.rs:365-369`），`badge` 给出页签内的中文/英文短标签（`live2d.rs:371-380`），`matches_filter` 做筛选（`live2d.rs:382-392`）。`FlowDetail` 承载「上游 + 下游 + 只读标签」三块（`live2d.rs:397-403`）。

## 4. 渲染回路与帧循环

```mermaid
flowchart LR
    E["拖动滑块 / 应用表情 / 播放动作"] --> D["params/parts 更新 + dirty_render = true"]
    D --> S["submit_render：worker.submit(params, parts)"]
    S --> W["vnab-l2d-render 线程：只取最新请求<br/>pose_with → render_with_rig"]
    W --> R["take_result"]
    R --> T["tick：替换 frame/image/rig，丢弃旧纹理"]
    T --> P["OverlayPaint.paint + paint_image"]
```

### 4.1 工作线程

| 机制 | 实现 | 行号 |
| --- | --- | --- |
| 线程命名 | `"vnab-l2d-render"` | `live2d.rs:428` |
| 请求槽 | `WorkerShared.latest: Option<RenderReq>`，新请求直接覆盖旧请求 | `live2d.rs:413-415`、`live2d.rs:465-472` |
| 等待 | `Condvar`，`latest` 为空且未 `stop` 时阻塞 | `live2d.rs:431-440` |
| 单次求值 | `model.pose_with(&params, Some(&parts))` → `model.render_with_rig(...)` → `image_to_frame` → `render_image` | `live2d.rs:442-451` |
| 结果槽 | `WorkerShared.result: Option<RenderOut>`，`RenderOut = Result<(Frame, RenderImage, RigGeometry), String>` | `live2d.rs:410`、`live2d.rs:416` |
| 线程启动失败 | 把错误放进 `result` 槽，由 `tick` 正常显示 | `live2d.rs:458-461` |
| 停止 | `stop` 置位并唤醒；`Drop` 也调用 `stop` | `live2d.rs:479-489` |

### 4.2 `tick`

`tick(dt, cx) -> bool`（`live2d.rs:1071-1094`），由主循环统一推进（`mod.rs:671-673`）：

1. 先 `drain_render` 取回后台产物；取到就替换 `frame` / `image` / `rig`，旧纹理若不是初始纹理就 `drop_image`（`live2d.rs:1096-1117`）。
2. 若在播动作且动作可用：按动作自身 `motion.fps` 算步长 `1/fps`，累计 `dt`（夹紧到 `0..0.25`），够一步就 `step_motion_time` 推进时间并按新时间采样参数（`live2d.rs:1073-1089`）。
3. 若 `dirty_render` 为真，提交一次渲染请求（`live2d.rs:1090-1092`）。

`step_motion_time` 是纯函数：时长非法返回 `(0.0, false)`；到达末尾时循环回绕或停在末尾（`live2d.rs:1179-1185`）。

### 4.3 立即刷新

拖拽与点击这类高频交互不等下一帧轮询，直接调 `flush_render`（`live2d.rs:1131-1135`）把挂起请求立刻交给工作线程；画布与参数页、驱动页的多处交互都走它（例如 `live2d.rs:1882`、`live2d.rs:2272`、`live2d.rs:2762`）。

## 5. 参数滑块与双向信息流

### 5.1 值 → 模型（拖动）

| 步骤 | 实现 | 行号 |
| --- | --- | --- |
| 滑块轨道边界 | `param_tracks: Rc<RefCell<HashMap<usize, Bounds<Pixels>>>>`，渲染时写入 | `live2d.rs:532` |
| 拖动入口 | `Drag::Live2dParam { index }`（`mod.rs:110`），经 `start_live2d_param_drag` 设置 | `live2d.rs:101-105` |
| 比例 → 值 | `frac = (x - track.x) / track.w`，`value_from_frac(min, max, frac)` | `live2d.rs:870-873`、`live2d.rs:1170-1174` |
| 写回 | 更新 `params[i]` 与 `param_overrides[i]`，置 `dirty_render` | `live2d.rs:876-879` |
| 变化阈值 | 新旧差 > `1e-5` 才认为变化，避免抖动手感 | `live2d.rs:874` |
| 清除覆盖 | `clear_param_override`（双击单参数）重新合成姿态 | `live2d.rs:884-887` |

### 5.2 模型 → 值（回写）

界面上的滑块位置不是从模型反查的，而是直接由 `self.params[index]` 与模型给的 `min`/`max` 算出比例（`param_frac`，`live2d.rs:1161-1167`）。因此动作播放、表情切换、手动覆盖这三条写入路径都会让滑块位置在同一帧内跟着动，不需要额外的同步通道。

### 5.3 覆盖的叠写顺序

所有姿态合成统一为「默认姿态 → 动作或表情 → 手动覆盖」三段（`recompose_pose`，`live2d.rs:925-940`）：

| 顺序 | 动作 | 行号 |
| --- | --- | --- |
| 1 | `params = bundle.initial_params`、`parts = bundle.initial_parts` | `live2d.rs:927-928` |
| 2 | 有活跃动作：`model.evaluate_motion(motion, motion_time, &mut params, &mut parts)`；否则有活跃表情：`model.apply_expression(expr, &mut params)` | `live2d.rs:929-937` |
| 3 | `apply_overrides` 把 `param_overrides` / `part_overrides` 逐项写回（越界安全） | `live2d.rs:938`、`live2d.rs:1138-1149` |
| 4 | `dirty_render = true` | `live2d.rs:939` |

`apply_overrides` 只写能取到的下标（`params.get_mut(i)`），因此模型换包后残留的越界覆盖不会 panic（`live2d.rs:1139-1148`）。

## 6. 表情与动作驱动

| 操作 | 语义 | 行号 |
| --- | --- | --- |
| `apply_expression(idx)` | 再次点已选表情则取消；切换时停动作并清 `render_error`；表情解析失败时把原因写 `render_error` | `live2d.rs:964-985` |
| `clear_expression` | 只清表情，保留手动覆盖 | `live2d.rs:958-961` |
| `select_motion(idx)` | 再次点已选动作则停止并清时间；否则切到该动作 | `live2d.rs:988` |
| `select_motion_by_name` | 按动作名选择（供立绘查看器预选） | `live2d.rs:1019` |
| `step_motion(delta)` | 单步前后移动时间轴 | `live2d.rs:845` |
| `seek_motion_at(x)` | 时间轴拖拽定位；定位时暂停播放 | `live2d.rs:900-914` |
| `apply_motion_at` | 按当前 `motion_time` 重采样参数 | `live2d.rs:916-922` |
| `toggle_play` | 动作播放/暂停 | `live2d.rs:832` |
| `reset_pose` | 回初始参数、清空表情/动作与全部覆盖 | `live2d.rs:943-955` |
| `toggle_part_visibility` | 部件不透明度在 `0`/`1` 间切换并记为覆盖 | `live2d.rs:890-897` |
| `activate_pose_part` | 姿势互斥组切换 | `live2d.rs:1030` |
| `inspect_flow` | 从任意节点跳转到流向页并选中 | `live2d.rs:1049-1068` |

帧率来源严格取动作自身的 `motion.fps`，没有硬编码默认帧率（模块文档 `live2d.rs:3-4`；实现 `live2d.rs:1078`）。

## 7. 叠加渲染

`OverlayPaint` 是一次绘制的不可变快照（`live2d.rs:1511-1523`）：图像、帧尺寸、`RigGeometry`、`Zoom`、四个叠加开关、当前选中、边框与强调色。

`paint` 先算舞台矩形与 `to_screen` 闭包，然后按固定顺序绘制（`live2d.rs:1653-1783`）：

| 顺序 | 内容 | 细节 | 行号 |
| --- | --- | --- | --- |
| 1 | 棋盘格底 + 图像 + 边框 | `paint_checker`、`paint_image`、`paint_quad` | `live2d.rs:1663-1667` |
| 2 | 命中区虚线框 | `rig.hit_areas[].bounds`，虚线 `[6,4]`，色 `0xf472b6dd` | `live2d.rs:1670-1687` |
| 3 | 网格三角线框 | `show_mesh` 时画全部；另外总画「选中网格」与「选中部件的所有网格」 | `live2d.rs:1689-1714` |
| 4 | 弯曲变形器控制网 | `show_warp` 时按选中态决定画全部还是只画选中；选中网格会带出其所属变形器 | `live2d.rs:1716-1733` |
| 5 | 旋转变形器骨骼 | 父→子锥形连杆 + 枢轴点 + 角度朝向短线；沿父链跳过中间 Warp 找最近可见 Rotation 父级（上限 64 步） | `live2d.rs:1735-1780` |

单位绘制原语：

| 函数 | 作用 | 行号 |
| --- | --- | --- |
| `stroke_segments` | 分批画线段，每批 ≤ `MAX_PATH_SEGMENTS = 800`，保证单个 `PathBuilder` 顶点数不溢出 `u16` 索引 | `live2d.rs:1526-1540`、`live2d.rs:155` |
| `fill_dot` | 八边形近似圆点，零分配 | `live2d.rs:1543-1558` |
| `paint_bone` | 锥形连杆（宽头窄尾） | `live2d.rs:1561` |
| `paint_warp` | 弯曲笼网格线 | `live2d.rs:1598` |
| `paint_mesh_wire` | 网格三角线框 | `live2d.rs:1629` |

命中区还会在 UI 层额外画名称标签浮层，只画落在视口内的（`live2d.rs:1999-2032`）。

### 7.1 画布点击拾取

| 步骤 | 实现 | 行号 |
| --- | --- | --- |
| 记录按下点 | `click_down = Some(ev.position)` 同时进入平移候选 | `live2d.rs:2155-2156` |
| 抬手判定 | 位移平方 ≤ 16（即 ≤ 4 px）才算点击，否则视为平移 | `live2d.rs:2166-2168` |
| 屏幕 → 模型坐标 | `pointer_to_model`（用舞台边界、帧尺寸与当前缩放） | `live2d.rs:1787` |
| 拾取 | `pick_mesh`：先按包围盒过滤，再按 `draw_order` 从大到小排序，逐三角形做重心坐标点含测试 | `live2d.rs:1201-1219` |
| 点含测试 | `point_in_triangle` 兼容顺/逆时针绕序，并排除退化三角形 | `live2d.rs:1189-1197` |
| 选中联动 | 选中网格的同时把流向页选中项切到该网格 | `live2d.rs:2173-2178` |

## 8. 右侧分析面板

五个页签的标题与徽标由 `DockTab` 构造（`live2d.rs:3236-3240`），停靠壳为 `vnab_studio::render_dock_shell("l2d-studio-dock", ...)`（`live2d.rs:3313`），面板宽度范围 `PANEL_W = (260, 680, 360)`（`live2d.rs:34`）。

| 页签 | 构建函数 | 行号 |
| --- | --- | --- |
| 骨骼 | `tab_skeleton` + `skeleton_detail_card` | `live2d.rs:2195`、`live2d.rs:2418` |
| 参数 | `tab_params` | `live2d.rs:2539` |
| 流向 | `tab_flow` | `live2d.rs:2770` |
| 驱动 | `tab_drivers` | `live2d.rs:2944` |
| 元数据 | `Live2dHost::live2d_meta_panel` → `studio::render_meta_panel` | `live2d.rs:130-144` |

行模型全部是预计算的扁平表，供虚拟化列表使用：

| 页签 | 行构建函数 | 行号 | 行高 |
| --- | --- | --- | --- |
| 骨骼 | `build_skeleton_rows`（Parts → Deformers → ArtMeshes） | `live2d.rs:1223` | `TREE_ROW_H = 26`（`:151`） |
| 参数 | `build_param_rows`（按模型分组） | `live2d.rs:1345` | `PARAM_ROW_H = 44`（`:153`） |
| 流向 | `build_flow_nodes` + `describe_flow_node` | `live2d.rs:1375`、`live2d.rs:1405` | `TREE_ROW_H` |

## 9. 状态持久化

手动参数与部件覆盖可以写回模型包：

| 步骤 | 实现 | 行号 |
| --- | --- | --- |
| 生成补丁 | `build_live2d_patch(param_ids, part_ids, param_overrides, part_overrides)` | `live2d.rs:1818` |
| 触发 | `Live2dHost::save_live2d_overrides`：取 `game`、`bundle`、补丁，空补丁不写 | `live2d.rs:114-126` |
| 写入 | `exec_write_item(..., action_id::WRITE_LIVE2D, title, patch.into_bytes(), cx)` | `live2d.rs:124` |
| 可用性 | `can_save_live2d`：只有存在 `game` 时才允许 | `live2d.rs:111-113` |

## 10. 性能考虑

| 手段 | 说明 | 行号 |
| --- | --- | --- |
| 单飞合并渲染 | 只保留最新姿态请求，拖动滑块时旧请求直接被覆盖丢弃，不会排队堆积 | `live2d.rs:413-415`、`live2d.rs:465-472` |
| 渲染与骨架同批 | 一次 `render_with_rig` 同时得到画面与 `RigGeometry`，不需要为叠加层再算一遍变形 | `live2d.rs:442-449` |
| 画布尺寸上限 | `VIEW_MAX_SIDE = 2048`，配合 `view.scale` 推出的 mip skip 减少贴图采样成本 | `live2d.rs:32`、`live2d.rs:194-196` |
| 纹理回收 | 替换画面时 `drop_image` 旧纹理，但跳过共享的初始纹理 | `live2d.rs:1103-1108` |
| 批渲染上限 | 每批 ≤ 800 段，避免 GPUI 的 `u16` 顶点索引溢出 | `live2d.rs:155`、`live2d.rs:1530` |
| 列表缓存 | `skel_cache` / `param_cache` / `flow_cache` 各配 `*_rev`，只在对应 `bump_*` 后重建 | `live2d.rs:526-543`、`live2d.rs:762-777` |
| 虚拟化列表 | 三个页签都用 `crate::scrollbar::list` + 固定行高 | `live2d.rs:2199`、`live2d.rs:151-153` |
| 结构分析防抖 | 编辑器侧另有大文件防抖（与本模块无关，见 `editor.rs:1547`） | — |

`bump_skel` / `bump_params` / `bump_flow` 递增对应修订号（`live2d.rs:762-777`），`skel_rows` / `param_rows` / `flow_nodes` 命中缓存则直接返回 `Arc`（`live2d.rs:777-808`）。
