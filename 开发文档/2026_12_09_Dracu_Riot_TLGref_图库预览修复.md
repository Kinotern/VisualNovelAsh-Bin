# Dracu-Riot CG 图库 TLGref / QHDR 预览修复

## 运行反馈

用户在 Dracu-Riot 的立绘查看器选择 CG `101aa / ev101aa` 时，缩略图和主画面均显示“不是图”，右侧没有图层组成信息。最终核对的游戏目录为 `E:\解包\Dracu-Riot`。该条目已进入 CG 索引，失败发生在方案解析或图片读取阶段，不能把“已列出”当成“可预览”。

## 排查任务

1. 核对 `ev101aa` 在游戏的实际封包、扩展名、文件头、补丁覆盖关系和引擎虚拟路径，确认它是否为 PIMG、PSB 图层表或其他图像格式。
2. 沿 `viewer::families → Shape → compose::plan / sheet::open → PIMG 图层解码` 追踪返回“不是图”的位置，以同一游戏的可显示与失败样本作对照。
3. 对照本地 GARbro 的 `ArcFormats/Emote/ArcPSB.cs` 与 FreeMote 的 `FreeMote.Psb/Types/PimgType.cs`，核对 PSB/PIMG 的判定、资源键和图层引用。优先修复有样本依据的识别或路径问题；保留已有 PIMG 图层合成语义。
4. 增加能复现错误的针对性验证，检查图库缩略图、主预览、图层详情与导出使用同一结果。用户自行编译和试用。

## 初步源码证据

- 当前图库把 `Shape::Member` 交给 `compose::plan`，其 `Kind::Psb | Kind::DataPack` 分支尝试 `sheet::open`；若格式探测未识别则返回 `None`，图库转换为“不是图”。
- GARbro 将 `.pimg` 作为 PSB 容器扩展名，先取纹理，其次图层、资源块。FreeMote 判断 PIMG 时检查根部 `layers/width/height`，也允许“带点号键名且值为资源”的图片容器。两者证明不能只凭文件扩展名认定内部图层结构；实际样本仍须验证。

## 样本确认与方案修订

- `evimage.xp3/ev101aa.tlg` 只有 86 字节，签名为 `TLGref\0raw\x1a`，`QREF` 指向 `ev101__af7qc6.tlg` 第 0 层，画布 2560 × 1440。该失败样本不是 PIMG。
- Hxv4 用 UTF-16LE 的 `ev101__af7qc6.tlg` 加媒体域 `xp3hnp` 计算 BLAKE2s-256，结果 `B41F9CB6F02E9BE47D3BCF6C12D62A98EA585439BCF0693815E723D05E7A6683`，与 `evimage.xp3` 内的 5.5 MB 匿名成员相同。引用查找必须能跨过尚未恢复的哈希名。
- GARbro 的 `ImageTLG.cs::ReadREF` 解析 `QREF` 和层号，通过 VFS 打开目标；`ReadQOI/DecodeMultiLayerQOI` 解析 `QHDR/DTBL/RTBL`，把交错的多层像素流拆成指定层。`ArcTLG.cs` 还允许把各层作为虚拟图列出。
- FreeMote 的 `PimgType.cs` 只涉及 PSB/PIMG，不能修复本例。`gal_tachie_ai/yuzu/tlgqoi_mux_ref/batch_decode_clone.py` 另有同格式的参考实现。
- 当前 `images::detect` 不认 `TLGref`，且明确排除 `QHDR`；`compose::plan` 因此返回 `None`，图库显示“不是图”。

## 实施任务

1. 严格解析 `TLGref/QREF` 的目标、层号、尺寸，并在游戏成员解析层用 Hxv4 哈希映射定位目标；限制引用目标为同游戏的图片成员。
2. 实现 `TLGqoi/QHDR` 指定图层解码：验证表和偏移、LZ4 连续字典块、QOI 与 run 流、层数和尺寸。针对损坏或缺失目标给出具体错误。
3. 接通普通图片预览、图库缩略图、主画面与导出，共用一条解析路径；避免图库仅将引用标识为图片而渲染失败。
4. 用 `ev101aa` 和同组不同层验证像素内容、尺寸及输出；补充精简的格式单元测试。完成后记录实际结果与剩余限制。

## 实施与验证结果

- `tlgqoi.rs` 增加 QREF 名称、图层号、数量和画布的边界校验，以及 QHDR 的 `DTBL/RTBL` 表、QOI 像素流和带字典的 LZ4 run 流解码。目标只解指定图层。
- `Game::picture` 遇到 TLGref 时先找正常名称，再用 Hxv4 BLAKE2s 绑定定位未恢复名称的目标；把解出的图像供图库合成、缩略图、导出和普通封包预览共用。`images` 识别 TLGref/QHDR，元数据展示引用目标与图层。
- `cargo check -p vnab-krkr --offline` 通过。`qref_fields_and_bounds`、从原始提取物解码第 0/1 层的测试通过。
- 对 `E:\解包\Dracu-Riot` 的游戏封包验证 `ev101aa/ab/ac/ad/af/ag`、`ev301aa`、`sd101a` 共 8 个引用：尺寸、非空像素、图库合成与单图解码一致，且 `ev101aa` 和 `ev101ab` 内容不同。测试通过。
- 运行样本测试时顺手修复了 `emote/mod.rs` 中一处原有测试代码的解引用编译错误；产品逻辑未变。尚待用户用图形界面确认布局与观看体验。

## 后续反馈：`afterstory_cn/en/jp/tw` 显示“不是图”

- 四个成员位于 `data.xp3/uipsd/`，扩展名 `.pbd`，文件头 `TJS/ns0`，确实是可读的 DataPack。解出的根值是字典，字段包含 `evals`、`holdimage`、`names`、`result`、`uistates` 等；这是 UI 场景定义，不是 PSD 图层表。`pic layers` 也判定它们不是分层图。
- `sheet::probe_table_images` 对所有合法 `.pbd` DataPack 都返回 `Some`，即使 `open_from_datapack` 明确返回 `None`；`sheet::is_table` 也只检查 DataPack 文件头。`viewer::is_image` 又仅凭 `.pbd` 扩展名列入图库。UI 字典经过这两处误判进入图库，`compose::plan` 对它返回 `None`，界面显示“不是图”。这是图库索引的误收录，和前述 TLGref 解码问题不同。
- 修复计划：`probe_table_images` 和 `is_table` 都检查真实图层表结构，图库只收录探测通过的 `.pbd`；普通 UI DataPack 继续在封包浏览器以结构化数据查看。更新图库缓存版本，使旧索引失效。用游戏样本验证 `afterstory_*` 从图库消失，同时有效图层表仍可见；检查其他按扩展名收录的格式是否有同类误判。

### 结果

- `sheet::is_table` 对 PBD 解析实际根值；`probe_table_images` 在内容不是图层表时返回 `None`。图库的扩展名白名单不再无条件收录 `.pbd`，实际图层表仍由探测结果收录。
- 图库缓存魔数从 `VGAL0006` 更新为 `VGAL0007`，旧的误收录索引不会沿用。
- 对比 `afterstory_cn.pbd` 的 UI 字典与 `fgimage/ひよ里a.pbd` 的 24 图层立绘表，定向测试确认前者不进入图库、后者继续进入；`cargo check -p vnab-krkr --offline` 与该样本测试通过。`data.xp3/uipsd` 共列有 111 个 PBD，非图层表会由同一结构判断排除。
