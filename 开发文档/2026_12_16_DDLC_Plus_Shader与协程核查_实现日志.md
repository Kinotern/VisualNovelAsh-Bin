# DDLC Plus：Shader、协程核查与动态预览实现日志

日期：2026-12-16。接续《实时遮罩与动画循环研究规划》。本轮先核查真实游戏，再实现；既有静态立绘/CG及其他引擎改动保留。

## 实现前核查

### Shader 资源链已经恢复

radare2 6.1.8 核对 `sharedassets2.assets` 文件偏移 `0x18ee0`：Material（class 21，pathID=10，AnimatedMask）的 Shader PPtr 为 fileID=1/pathID=5；外部表第 1 项为 `globalgamemanagers.assets`。

该文件 Shader（class 48，pathID=5）位于 `0x153b00`（十进制 1391360）、4524 字节。Shader 名 `DDLC/AnimatedMask`。平台数组只有 D3D11=4，LZ4 压缩 1156 字节，展开 2420 字节。展开段中的 VS DXBC 在 `0x46`，808 字节；PS DXBC 在 `0x526`，880 字节。radare2 核对 DXBC 容器头；使用系统 D3DDisassemble 解释令牌。UnityPy/AssetStudio 的 Shader 结构说明只辅助解析容器，不把导出文件的注释当作可运行 Shader。

研究结果保存在本机 `C:\Users\Kino\Documents\Codex\ddlcplus-shader-research`。项目不附带游戏 Shader 二进制/反编译文件，只记录推导和自写实现。

真实采样公式（a=MainTex 变换后 UV 的 Alpha，b=AlphaTex 原始 UV 的 Alpha）：

```
q = 2*b*b + a*a*a
lo = saturate(q*0.5)
hi = saturate(q*1.2)
x = saturate((1 - 1.5*T - lo)/(hi-lo))
out.rgb = AnimatedMaskColor.rgb
out.a = a * (1 - x*x*(3-2*x))
```

VS：MainTex UV=(u+UVTransform.x, abs(AnimatedMaskInvert-v-UVTransform.y))；AlphaTex UV=(u,v)。注意反相不是 `1-alpha`；颜色 Alpha 没有被 PS 使用。`hi==lo` 的 GPU 浮点边界必须专门验证。常量槽从 Shader 序列化映射核对：T=CB0 byte32，Invert=byte36，Color=byte48，UVTransform=byte64；纹理 MainTex=t0/s0，AlphaTex=t1/s1。

Shader Pass 引用 `_SrcMode/_DstMode` 决定 RGB 和 Alpha 混合，ZWrite关闭、Cull关闭。采样器过滤/寻址来自真实 Texture2D 元数据；不能统一猜为 Clamp。需要将素材实际采样参数与 GPU 资源一起保留。

### 协程的已证实规则与边界

radare2/rabin2 核对 UnityPS.dll：CoroutineManager.StartCoroutine RVA `0x2758/0x27a4`，StartCoroutineEx `0x2820/0x286c`，StopCoroutine `0x2984/0x2b14`，UnregisterCoroutine `0x292c`。DDLC.dll：RunNext `0x31c3e`，RunCoroutine `0x31b77`，RenpyEasedTransform.Update `0x3aaf5`。该 radare2 安装没有 CIL 插件，补用 System.Reflection.Metadata 只读解析 IL，未运行游戏 DLL。

管理器登记弱引用后调用 Unity MonoBehaviour.StartCoroutine，没有自己的属性优先级。StopCoroutine 先停 Unity 协程再清登记；Unregister 只清登记。BlockRunner.StopBlock 停主协程后停各 fork。ParentJump=true：父跳目标行、子从复制后的 nextLine 执行；fork 自身不强制 yield。分支共享 CurrentTransform，实际最后写入覆盖。

对实际 131 个 fork、63 个块的扫描找到 9 组子/子同属性写入，以及 6 组父/子静态交集，不能假设并行轨道互不影响。包括 y_cg2_dust1..4 的 Alpha，pluscredits_name_left 存在真实时间窗重叠。Unity 内部同帧恢复次序尚未证明；不得把某个自行选择的稳定顺序宣称与游戏逐帧一致。继续追 UnityPlayer 原生注册；在可证实范围外保留诊断。

## 本轮实现任务（实现前登记）

- [x] 增加有界的按需场景采样协议，跨 DLL 同步提高 ABI；不传 COM/trait 地址，不预烘焙无限帧。
- [x] 建立 Shader CPU 参考与 Windows GPU 合成验证，实测透明边缘/UV/阈值，避免据属性名猜公式。
- [x] ATL 状态推进保留 PC、等待、循环、随机状态、属性捕获；未知指令明确报出，不偷叠全部差分。
- [x] show/replace/hide 保持互斥标签；替换时撤销旧对象及其子协程。当前 hide 立即移除，延时 onhide 演出另列限制。
- [x] 预览后台求值/渲染，只保留最新请求和结果；暂停冻结时间，重置/定位重放固定种子。
- [x] 目标模块检查、具体限制补记；静态图库最终回归结果见下方。

## 执行与验证记录

收尾检查追加任务（实现前登记）：

- 为依赖音乐 Flag 的预览补充可见说明，不能凭空生成心跳。
- 延迟遇到未知指令时固定失败状态；重复请求不能越过错误，恢复需重置时间或种子。
- 重新核对 GPU 透明度转换优化的像素容差、耗时，以及跨插件通信/释放和实际图库回归。

### 接口与资源

新增 `vnab_core::scene`：按需 `Source::sample(time, seed, task)` 返回小型绘制列表，`texture(key, task)` 返回受校验的纹理和采样参数。`GalleryMedia::Scene` 配套更新 host/guest/wire/verify，ABI 从 13 提至 14，方法号 76/77；旧 DLL 明确拒绝。宿主持有远端句柄，释放走既有 reaper，取消状态跨调用传递。纹理/遮罩纹理、时间、矩阵、颜色、绘制项数量均有边界校验。

新增宿主公共 crate `vnab-scene`，游戏规则仍在独立 `engines/ddlcplus`；没有把 DDLC Plus 放回 NVLUnity。Windows 工作线程持有 D3D11 设备，硬件失败再试 WARP；着色器每个模块实例只编译一次。GPU 纹理 LRU 上限 256 MiB，输出使用一份 render target 与一份 staging texture，每次只回读当前帧。GUI 是后台离屏 GPU 合成、CPU 回读后显示，**不是零拷贝**。没有修改 GPUI 的设备私有接口。

真实材质的 `_SrcMode=5/_DstMode=1`，即 SourceAlpha/One；不能套 Shader 默认的 5/10。普通 Sprite 纹理先预乘透明度再过滤，Shader 输出前还原，减少图集透明边缘的彩色漏边；目标缓冲最终转回直通 RGBA。Alpha 转换使用 64 KiB 查表，避免逐通道浮点除法；Alpha=255 直接跳过。遮罩沿用真实过滤/寻址，Main/Alpha 两套 UV 分开处理。HLSL 是从已恢复公式自写，保留 CPU 对照实现。

### 动画执行与交互

- 执行器每秒 60 个逻辑步，保留 PC/调用栈、绝对 time、pause、repeat、fork、随机状态和 ease 起始值。显示侧跳帧不丢逻辑步；随机数由预览种子驱动，重置/倒退可重现，不冒充 Unity 未知全局随机历史。
- 核对全部 17 种 easing 的游戏枚举，修正该游戏 In/Out 命名方向；普通调用继承块起始时间，只有创建新 BlockRunner 才重置局部时基。`with None` 明确识别，不把未知转场当成 None。
- 按 RunShowInstruction 先运行 image/transform 的 main，再重启 transform 的 onshow/onreplace；image 的重启受 Show/Replace 属性位控制。以标签替换子对象，旧对象及子执行器一起释放，不累计互斥表情。
- 修正整数位置的 1280×720 归一化及父子绑定；Size 根据当前固有图像尺寸计算缩放。整层 ATL 按层名只启动/推进一次，多角色共享其结果，不给每个角色重复推进。
- `AnimatedMask`、`RectCluster`、`RectStatic` 统一进入按需求值；支持受限 `Solid`、`im.Crop`、`im.FactorScale` 表达式。Crop 读取原始图集，FactorScale 按原游戏 PointSampleResize 的比例/步长行为处理。只支持核验过的表达式白名单，不执行任意脚本。
- 噪点坐标按 ApplyPosition→ApplyAnchor→Size→PostRender 的实际链处理；不能在 Graphics.DrawTexture 的屏幕矩形上再加一次相机中心。
- GUI 提供播放/暂停、速度、前后 1 秒、重置和重新随机。暂停冻结动画/噪点/遮罩相位；定位或切图取消旧请求，迟到结果按代次丢弃；UI 不等待工作线程 join。每实例最多一个待执行请求和一个结果。
- “导出当前”保存当前显示的 GPU 帧；缩略图与批量静态导出使用 CPU 参考的 t=0。两者用途不同，不能用重新生成的首帧冒充当前动画帧。
- 未知指令若在后续时间才执行到，会固定记录失败状态，后续请求不能越过错误继续显示半更新对象；重置时间或换种子才能重新开始。取消只在完整逻辑帧边界检查。
- ClrFlag 按 IL 保持等待，不虚构音乐心跳。图库说明列出有关信号名；等待音乐的 lane 不妨碍独立可运行的其他 lane。

### 原生协程追踪补充

只读核对 UnityPlayer.dll：`StartCoroutineManaged2` 字符串 VA `0x1814fb548`，注册位置 `0x180938b6e`，函数 `0x18095c280`，再进入 `0x1808b61a0/0x1808b6bd0`。`0x1808b6dd3–0x1808b6de5` 将节点头插到 owner+0x70；`0x1808b6de8–0x1808b6def` 同步推进新协程到首次 yield。

yield-null 的 `0x1808aec76–0x1808aec9f` 用 delay=0、flags=0xA 向 `0x1806412c0` 登记回调 `0x1808ae0f0`；回调 `0x1808ae15c–0x1808ae165` 再进入 MoveNext 路径 `0x1808af010`。计时树同 deadline 的插入在 `0x1806413e0–0x1806413fa` 走右侧，但**不足以证明同帧恢复 FIFO/LIFO**，还存在 frame gate 和阶段边界。

研究中一度怀疑 `0x1806430b0` 为常规 dispatcher，复核 vtable 后确认是析构槽，已撤回该判断。它不能用来证明运行期出队顺序。因此 9 组同属性竞争块继续明确拒绝动态求值，保留静态素材/诊断；没有擅自加一个覆盖优先级。

### Rust 依赖警告

原链路：GUI/Studio→GPUI 0.2.2→stacksafe 0.1.4→stacksafe-macro 0.1.4→proc-macro-error2 2.0.1。旧宏依赖触发未来 Rust 的私有 proc_macro 重导出问题（E0365）。stacksafe 的栈保护用途仍保留，将 GPUI 实际 Cargo.toml 的依赖固定为 1.0.3，连同宏升级；锁文件移除 proc-macro-error2 及其 attr。没有用关闭警告掩盖。

按用户提供的 `127.0.0.1:10090` 获取官方 crate，逐个与锁文件 SHA-256 对照后放入 Cargo 缓存；仅用于本次下载，没有修改全局代理或 Cargo 配置。`THIRD_PARTY_NOTICES.md` 补记本地依赖变更。目标检查已不再出现该 future-incompat 警告，不能由此保证所有未来 Rust 版本永不产生其他问题。

### 验证结果

| 检查 | 结果 |
| --- | --- |
| `cargo check -p vnab-ddlcplus -p vnab-gui --offline --locked` | 通过，无该未来兼容警告 |
| DDLC Plus 普通库测试 | 25 通过；10 个依赖本机游戏的测试默认忽略，另选实际样本执行 |
| 场景参考/输入校验测试 | 2 通过 |
| 插件通信测试 `vnab-core --lib plugin::` | 13 通过，包含场景往返、贴图采样参数、错误/取消传播与远端 Source 释放 |
| 本机效果检查 | 22/22：17 项程序效果，end_glitch1、yuri oneeye、Monika+dizzy、rewind/heartbeat 层；采样 0/0.5/2/10 秒及回跳、重复暂停时间 |
| 长循环状态 | 加速推进 600 秒逻辑时间，噪点始终 32 个绘制项；重置后同种子结果一致。不是连续十分钟 GUI 墙钟/RSS 测量 |
| D3D11 与 CPU 参考 | 8 个遮罩阈值/反相组合及 Sprite 过滤混合通过；预乘空间最大通道差不超过 2/255，阈值设为 3/255 |
| 720p 两层、180 帧微基准 | 预热首帧 17.511 ms；中位 4.555 ms、p95 8.200 ms、最大 19.471 ms；纹理缓存固定 2 项/512 字节。该结果不包含游戏索引/GUI 上传，不是全应用稳定 60 FPS 保证 |
| 最终图库 | 809 项立绘、192 项 CG，逐项缩略图及选定完整场景生成全部通过，0 失败；1001 条记录中 158 条启用实时预览，29 条保留静态预览及动态诊断。整项测试 215.69 秒，其中图库构建与逐项检查 187.69 秒，不能当作单纯打开图库耗时 |

最后复看 `n_cg2 exp1` 完整 1280×720 导出：背景、身体和单一表情正常，未出现互斥表情堆叠。所有收尾追加任务均已完成；上方“仍有边界”列的是尚未恢复/人工验收的范围，不能据本次通过把它们一并标为完成。

本机原始研究/测试输出位于 `C:\Users\Kino\Documents\Codex\ddlcplus-*`，源代码中的像素对照/逻辑测试可重跑；游戏资源与研究导出不作为仓库源码提交。

### 仍有边界

当前不是完整 Unity/剧情模拟器：原生同字段协程竞争、依赖 MusicSource 的心跳、交互等待、非 None 转场、延时 onhide 演出尚未完整恢复。遇到明确不支持的动态路径显示诊断，不把差分全部叠上。定位从该预览开始重放，上限一小时，尚未加入检查点；远距离定位仍可能等待，工作线程可取消。未做真实 GUI 连续十分钟的显存/RSS、快速切图和设备丢失人工验收，不能将自动化样本通过替代这些检查。

公开格式参考：[AssetStudio Shader 容器](https://github.com/Perfare/AssetStudio/blob/master/AssetStudio/Classes/Shader.cs)、[Shader 平台程序解压](https://github.com/Perfare/AssetStudio/blob/master/AssetStudioUtility/ShaderConverter.cs)。公式以本机游戏 DXBC 为证据，不以公开项目的通用导出注释为证据。
