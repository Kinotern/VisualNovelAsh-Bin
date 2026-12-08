# E-mote Windows 图集模型省略 `meshDivision` 的修复

## 排查结果

- 用户截图对应 `emotewin.xp3` 的 `バニラ/dx_e-mote3.0バニラ私服a_鈴あり.psb`，报错图层 `all_parts/全体構造/■全体レイアウト`。该层 `meshTransform: 0`，省略了 `meshDivision`；原版 `emote.xp3` 中对应图层写的是 `meshDivision: 10`。
- 只读统计 Windows 图集样本：アズキ有 129 层 `meshTransform: 0` 且省略该字段，213 层实际变形且字段齐全；バニラ样本分别为 123 层、188 层。`emotewin_low` 的アズキ样本也是同一布局。
- FreeMote 的 `Krkr2CommonConverter.cs` 中有针对 `meshDivision == 10` 可省略的转换逻辑注释；本地数据也表明被省略的是无网格变形层。现有解析器无条件 `num(v, "meshDivision")`，因此在第一个布局层中止。
- 对已导出的原版、アズキ高低画质及截图中的バニラ高画质样本做字典层级检查：所有图层的其他当前必填键，以及 21 个动作各自的必填键，均齐全；缺失集中在无网格变形层的 `meshDivision`。

## 任务

- [x] 无网格变形且缺 `meshDivision` 时使用原版默认值 `10`；字段存在时仍校验数字类型，实际变形层缺字段继续报错。
- [x] 补解析回归检查，并在 NEKOPARA 条件样本检查中覆盖高、低画质模型的图层解析。
- [x] 检查其他当前必填图层字段在 Windows 样本中的缺失情况，避免下一字段继续同类报错。
- [x] 格式与差异静态检查；按用户要求不编译、不打包。

## 开发日志

- 2026-12-08：先对照截图对应的バニラ PSB 与原版アズキ图层，再对アズキ、バニラ Windows 模型统计 `meshTransform` 与 `meshDivision` 同层出现情况；核对 FreeMote 转换代码中的默认值注释，确定仅对无网格变形层补值。
- 2026-12-08：仅在 `meshTransform == 0` 且字段不存在时补 `10`；字段存在但格式错误、或启用网格却缺字段，仍报错。补单元检查及截图对应的バニラ样本条件检查；字典层级检查未发现其他当前必填键缺失。`rustfmt --check`、`git diff --check` 通过。未编译或运行测试。
