# DDLC Plus：脚本驱动的立绘与完整CG合成

## 实施顺序（编码前）

目标是将现有独立Sprite/纹理浏览扩展为可核验的组合，保留原始素材入口。不把“所有图像可解码”作为“完整组合正确”的证明。不执行游戏及其DLL。

- [ ] 静态分析DDLC.dll、Assembly-CSharp.dll及实际label/语言资源，找到图像定义、脚本指令、组合规则和调用链。
- [ ] 确认身体、脸部、服装、互斥条件、画布、坐标、透明度及图层顺序；记录真实声明来源，不凭文件名枚举笛卡尔积。
- [ ] 实现有边界的静态声明读取与组合计划，未知动态条件保留诊断；每个状态只选择其明确指定的差分。
- [ ] 图库加入立绘组合和完整CG，保留原始分片；预览、缩略图和导出共用同一计划。
- [ ] 验证头脸位置、互斥替换、背景/底图及当前表情、透明边缘、真实声明覆盖和导出。

首先调查实际游戏数据再决定实现接口。需要逆向的记录类型、函数及调用链；完整CG以声明画布为基准，不能用素材自动包围盒冒充镜头。脚本中的条件分支分开保留，不把所有路径累加到一个画面。未知运行时代码不直接执行。

## 实现前核实的格式与调用链

使用本机ilspycmd只读反编译DDLC.dll、Assembly-CSharp.dll、SimpleExpressionEngine.dll，未加载执行游戏程序集。`Blocks.OnAfterDeserialize`以blockkeys/blockcontents重建2160个块，`contents`描述符按type/index引用各类指令，不能按showContents数组顺序代替执行顺序。

依据实际字段元数据恢复Blocks布局，精确验证全部2160个标签与键一一相等，恰好消费3,106,164字节至对象末尾；这里保存的是字段布局JSON，不是脚本正文或反编译C#。复核发现bool需要4字节对齐、表达式属性不能当字段，已由完整边界验证排除误读。

802条im.Composite声明明确指定左右身体、服装与单个表情。运行时真正调用链为`RenpyLoadImage.Immediate → ActiveImage.GetAssetFor → Resources.Load<GameObject>(key) → Instantiate`；CompositeSpriteParser在现有程序集内没有调用点，不能单凭其存在就认定运行时直接执行字符串合成。

发现高清素材与脚本逻辑坐标不同：例如sayori身体/表情原图1440×1440，声明画布960×960。实际Prefab子Transform为0.6666667、Sprite pixelsToUnits为1。实现需要读取真实Prefab层级、Sprite裁剪偏移及缩放；不能把高清原图按1:1直接铺入脚本画布。调用链同时确认画面1280×720，默认位置(0.5,1)、锚点(0.5,1)，不能按任意居中默认值猜测。

## 组合验证中发现的实际问题

- 紧密打包的 Sprite 不能只按矩形裁图：矩形区域内可能夹有邻图。已读取 m_VertexData、m_IndexBuffer、m_SubMeshes、pivot/PPU，使用三角网格的覆盖区域限制透明度；同时恢复裁剪前画布。Monika 身边的额外头发/脸部碎片已在输出样图中消失。
- 单张图的 Prefab 对象名常为 `*_original`，并不等于图片路径。分类改用 Blocks 的 fullImageDetails 中实际引用的 `cg/` 与 `plus_cg/`，避免漏掉支线 CG。
- 不把所有 exp 文件互斥地按文件名随意删除：游戏也有明确同时显示不同局部的情况，例如 sayori_exclusive_2 的 s_cg2_exp1 与 s_cg2_exp3。以 contents 中的 show/hide/scene 顺序为准；同一 tag 的新 show 替换旧图，不同 tag 则按游戏声明保留。
- Solid 只识别已验证的常量表达式字节码，不执行 Python。变换支持数值表达式、参数绑定、main/onshow/onreplace 条件、画布尺寸、位置、锚点、缩放、透明度和旋转；循环随机、动态父子容器等不能猜测的内容保留诊断，继续研究。


## 适配归属修正与当前边界

专用实现已迁入 engines/ddlcplus/src/composition，独立插件为 ddlcplus，界面名称为 DDLC Plus · Unity。公共资源浏览在 crates/vnab-unity-browser；本实现不再位于 engines/nvlunity。

迁移前后同一安装样本保持 806 个可出图角色组合、176 个可出图脚本 CG 状态；另有 2 个动态角色容器和 312 个不能完整静态求值的 CG 路径保留诊断。这些是静态路径/布局数量，不是独立 CG 张数。常规身体/表情按真实预制体与脚本组合，不能据此宣称全部动态 CG 已完成。

后续研究证据：DDLCMain_ProxyLib.NonGenned__UnhandledExpression_1608185468 实际实现 monika_alpha，为随 functionTime 变化的高次正弦透明度；t=0 时 alpha=0，可作为有明确时间标记的关键帧。RenpyScriptExecution 的 Goto 对未找到的静态标签只记录警告；需要据调用/跳转和未知表达式分别处理，避免把确定无操作的标签误当作丢失背景。动态父子容器、随机/遮罩效果仍需单独核实，不把所有差分累加填补缺口。

## 动态组合补全计划（本轮编码前）

先处理误报与有明确运行时证据的布局，验证每一步输出：

- [x] 根据 RenpyScriptExecution 区分缺失的静态 call（警告后无操作）、缺失 jump（已弹出当前块）和未知动态表达式，防止无关调用使后续 CG 全部失败。
- [x] 实现已核实的 monika_alpha 时间函数，提供明确时间的关键帧，不把灯光全部设为不透明。
- [x] 按 HasParent/Parent、实际子图像声明及 Transform 默认坐标构建容器；替换和隐藏以逻辑 tag 为边界，保留左右身体、脸、眼睛的真实顺序。
- [x] 有限随机分支只采用其已声明的范围和单个取值；结果标注所选值，不累加所有分支。动态噪点/遮罩保留明确提示，不伪造随机截图。
- [x] 对全部新可出图状态做像素检查，并比较角色、CG、原始素材导出与预览；记录剩余需要 GPU 材质求值的项目。

运行时证据来自只读反编译程序集：ApplyTransformData.ApplyPosition 以屏幕坐标计算位置后加父对象世界位置；ApplyAnchor 使用 GetSpriteSize；该函数取 SpriteRenderer 的 rect 与自身 localScale，不根据所有差分自动扩包围盒。父子容器必须在父原点坐标内组合，不能直接把每个子图当成独立全屏图。


## 本轮实现、验证与实际边界

实现位置：`engines/ddlcplus/src/composition`。`containers.rs` 处理显式 Parent/HasParent 的子图层、同名替换、隐藏与固定父画布；`finite_calls.rs` 只匹配已核实的 prefix + str(persistent.counter) 字节码，在已存在的数字标签中分别遍历。未知表达式仍保留错误，不执行游戏 Python。

核对 `RectCluster.PostRender`：其黑色矩形由 UnityEngine.Random.Range 每帧生成，不是缺失的身体或表情；n_cg1b 现在保留真实美术图层，并对随机噪点单独注明。`AnimatedMask` 和 `RectStatic` 同样作为程序效果记录，不把相关资源全叠到角色脸上。

Monika 灯光使用核实后的 `sin(functionTime / 8)^64 * 1.4`，提供 t=0 与 t=4π 秒的灯光采样；另外提供随机取值 0、1 的代表布局。标签只对实际使用灯光函数/随机分支的状态标注采样，不冒称整个 ATL 时间轴已在同一时间播放。相同像素计划去重，预览、缩略图、导出复用同一计划。

父子坐标还区分创建时父级缩放与后来姿态：ApplyPosition 写入世界坐标，子节点偏移先经过创建时父线性变换的逆变换，再随当前父姿态渲染，避免缩放两次。为此增加独立数值回归。单独立绘预览允许补透明边展示超出锚点的头发；剧情 CG 保持固定 1280×720 画布，不能因此改变镜头。

验证结果：

- release/offline/locked 的 DDLC Plus 库检查通过，无警告。
- 14 项普通回归通过，涵盖父坐标、缩放绑定、透明边缘、分支隔离、有限标签选择、灯光初始/峰值、有限随机选值和未知函数拒绝。
- 真实安装样本：809 个可出图角色组合、197 个去重 CG 状态，角色与 CG 的已识别组合失败均为 0；此前为 806/176、失败 2/312。数量表示布局状态，不是独立 CG 张数。
- 全量组合逐项生成像素缩略图并校验尺寸/缓冲；补透明边后再次验证角色、CG 样图、灯光采样和导出。目视复核 yuri oneeye、yuri stab_6、Monika 灯光及背景，头脸/眼睛位置正常；头发不再因预览根画布被裁掉。
- 角色、CG、原始素材 3 个 PNG 导出成功；最后一次图库建索引约 4.03 秒，采样解码单独发生，不作为启动时间混报。

**尚未完成的实时效果**：GPU AnimatedMask 材质、逐帧随机噪点、完整 ATL 循环/时间推进并未实时重现。本轮完成静态美术组合与有明确证据的灯光/随机代表状态，相关状态附注效果边界；“失败为 0”不等于原游戏每一帧效果全部复刻，也不等于运行时所有存档条件均已求值。原始素材入口保留。
