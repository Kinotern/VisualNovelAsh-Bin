# E-mote Windows 模型省略 `src` 的解析修复

## 排查与证据

- `emotewin.xp3/アズキ` 的 `move_UD` 是 `type: 2` 布局图层。第 0、30、60 帧分别使用 `mask: 2/0/2`，没有 `src`；`emote.xp3` 中对应帧均为 `src: "layout"`，`mask: 3/1/3`。
- FreeMote `FreeMote.PsBuild/Converters/Krkr2CommonConverter.cs` 在 Windows 转换时主动删除 `layout` 与 `shape/...` 帧的 `src`，并在原点均为 0 时清除 `mask` 的最低位。
- 对本地导出的アズキ原版、Windows 高低画质 PSB 按图层关键帧顺序逐项核对：Windows 高、低画质均有 125 帧省略 `src`，其中 120 帧是 `type: 2`，原版全部为 `layout`；5 帧是 `type: 1`，原版全部为 `shape/point`。布局帧的 `mask` 分布为 0（65 帧）、2（51 帧）、18（4 帧）；形状帧的 `mask` 为 0（5 帧）。バニラ Windows 样本另有 97 帧省略 `src`，图层类型分布一致。
- 先前实现只允许 `mask == 0` 时省略 `src`，遗漏布局层的坐标、角度关键帧；因此仍在 `move_UD` 报错。`mask` 表示变换属性，不能据此判断图层来源。

## 实现任务

- [x] 将图层类型传给关键帧解析。仅对布局图层（`type: 2`）和形状图层（`type: 1`）恢复被转换器省略的来源，分别视为 `Layout` 与 `Shape`；其他图层缺 `src` 继续报错。
- [x] 增加 `mask: 0/2/18` 的布局帧、形状帧及普通贴图层缺来源的回归检查，并保留 Windows PSB 条件样本检查。
- [x] 静态检查代码格式与差异；按用户要求不编译、不打包，由用户自行构建体验。

## 开发日志

- 2026-12-08：定位アズキ `move_UD`，核对原版 PSB 与 FreeMote 转换规则；统计高低画质和バニラ样本中缺 `src` 的图层与掩码分布，确认应按图层类型恢复来源。
- 2026-12-08：解析时依据所属图层类型还原 `Layout` / `Shape`，不再以 `mask == 0` 判断；子动作与普通贴图层缺来源仍报错。补关键帧回归用例；`rustfmt --check` 与 `git diff --check` 通过。按用户要求未编译、未运行测试。
