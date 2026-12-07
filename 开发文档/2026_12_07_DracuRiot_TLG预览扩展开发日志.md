# Dracu-Riot TLG 预览扩展开发日志与任务

日期：2026-12-07。目标：让 KRKR 查看器直接预览 `E:\解包\Dracu-Riot\workplace\archive\unpack\fgimage` 中无法查看的立绘 TLG，同时检查已有 TLG5 解码路径。

## 先行调查

- 实盘目录有 1,330 个 `.tlg`：1,128 个文件头为标准 `TLG5.0\0raw\x1a`，202 个为 `TLGmux\0idx\x1a`；后者是多个独立 `TLGqoi` tile 的立绘容器，不能送入标准 TLG5 解码器。
- `engines/krkr/src/tlg.rs` 当前识别 TLG0/5/6（含两种定制魔数），`images::detect` 按内容识别；`TLGmux` 尚未被识别，因此文件浏览、尺寸读取、预览和元数据检查都到不了图像路径。
- 本地参考脚本 `yuzu/tlgqoi_mux_ref/batch_decode.py` 拼接 TLGmux；`decode_single.py` 解独立 TLGqoi；`batch_decode_clone.py` 解 `TLGqoi+QHDR` 多图容器及 `TLGref` 引用。对应格式说明也在该目录。参考脚本只作格式线索，Rust 实现需独立做边界检查和实盘像素验证。
- TLGmux 文件头包含通道数、画布宽高；`CMUX` 条目记录 tile 的 `(x,y,w,h,offset)`，tile 内是 QOI 变体。需确认偏移基址、tile 长度及透明覆盖规则，并对异常数据给明确错误。

## 实现思路

1. 写样本探针：按签名统计、抽取标准 TLG5 与 TLGmux 各类实例；检查标准 TLG5 是否真的存在解码失败。记录失败文件及错误，不把容器误判为 TLG5 算法错误。
2. 在 KRKR 图像识别层增添 TLGmux 签名，并让通用尺寸、解码、浏览预览与导出走统一路径。为 TLGmux 建立独立的只读解析/解码模块，保持现有 TLG5 写回逻辑不变。
3. 严格读取 `CMUX` 和 tile：校验数量、尺寸、坐标、偏移、QOI 数据边界及像素数；tile 按位置贴入透明画布，不允许损坏输入造成失控分配或悄悄填充错误像素。
4. 先用实盘样本和参考脚本比较像素或 PNG，再全量扫描 202 个 TLGmux 和 1,128 个 TLG5，检查错误及尺寸；必要时修复被扫描暴露的标准 TLG5 问题。
5. 为预览提供容器类型、画布尺寸、tile 数等元数据。评估 `TLGqoi` 单图、`TLGqoi+QHDR`、`TLGref` 的适配，按目标目录是否存在以及实现成本确定本次落地范围，并明确记录未完成项。
6. 跑 KRKR 相关测试、Clippy 和 Release 构建；提供可试用的插件或完整发布包，并更新本日志中的验证结果。

## Task

- [x] 建立开发文档与任务清单，再开始代码工作。
- [x] 复现并分类无法预览的样本，核查标准 TLG5。
- [x] 实现 TLGmux 识别、尺寸、解码、浏览预览和格式说明。
- [x] 用实盘文件验证立绘画面，并完成批量回归。
- [x] 检查 TLGqoi 单图、QHDR、TLGref；单图解码已实现，其他格式记录为后续样本驱动任务。
- [x] KRKR 单元测试与 Clippy 通过。
- [x] Release 构建、打包及更新本日志。

## 标准 TLG5 检查结果

全量逐个读取 `fgimage` 中的 1,128 个标准 `TLG5.0\0raw\x1a` 文件，使用现有 KRKR 解码器生成 RGBA，所有文件均成功；解出的宽高与头部一致。本目录没有复现标准 TLG5 解码故障。先前无法查看的主要原因是 202 个 `TLGmux` 文件的格式签名未被 KRKR 图片识别器接纳。

## TLGmux / TLGqoi 落地

- 新增 `engines/krkr/src/tlgqoi.rs`：识别 `TLGmux\0idx\x1a` 与不带 QHDR 的单张 `TLGqoi\0raw\x1a`，解析 CMUX 图块目录、每块 QOI 像素流及透明画布。新格式为只读，原始 TLG5 的编辑/写回路径未改变。
- KRKR 通用 `images::detect`、`size`、`decode` 和浏览预览、PNG 导出共用新解码器；查看器的元数据面板显示画布尺寸、通道和图块坐标与数量。
- 新解码器校验图像最大尺寸、CMUX 数量与表长、图块坐标、偏移、QOI 像素截断和运行长度；不会像参考 Python 脚本那样在截断时补最后像素。
- `兵馬a_0_685.tlg` 已解出 689×2892 的透明立绘，视觉检查无条带错位或色彩异常。全量 202 个 TLGmux 与 1,128 个 TLG5 均成功解码，尺寸一致。真实样本批量测试耗时约 9 秒。
- `cargo test -p vnab-krkr --lib`：229 通过、31 个需要其他外部样本的测试被忽略；`cargo clippy -p vnab-krkr --all-targets -- -D warnings` 通过。

## 后续格式边界

`batch_decode_clone.py` 所述的 `TLGqoi+QHDR` 是交错多图及 LZ4 分布流，`TLGref` 需要按 UTF-16 容器名与索引解析并访问相邻文件；当前 `fgimage` 没有这两种格式，也没有可做像素核对的 ev/sd 样本，因此本轮不把它们伪装成已支持图片。`TLGqoi` 单图已按 `decode_single.py` 的字节流方式实现，但本目录没有独立单图，已用人工构造的 QOI 色值与 run 指令测试。后续取得 ev/sd 实盘样本后，应补 QHDR 的 LZ4 带宽/分布重建、ref 解析与容器缓存，并与参考脚本逐像素比较。

## 构建与试用

`cargo build --release -p vnab-krkr` 通过。完整试用包为 `VisualNovelAsh-Bin-DracuRiot-TLGmux.zip`（75,537,359 字节）；包内 `plugin/vnab_krkr.dll` 与本次 Release 构建的 SHA-256 均为 `DAC694DD977B60CB7E85778AEC3073FA2FF10981326695B59FE6046D05FE0FCC`。原游戏目录和原始 TLG 文件均未修改。
