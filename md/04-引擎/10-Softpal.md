# Amuse Craft / Softpal（softpal）

`vnab-softpal` 面向《想要传达给你的爱恋》（koikake）的 `PAC ` 封包和 GE-PGD 图像。它是独立插件，与 GX4 / NeXAS 的 `PAC VER-1.00` 不共用封包解析器。游戏目录只读。

## 识别与封包

- 根目录有多个以 `PAC ` 开头的 `.pac` 文件时识别该引擎；也检查程序中的 Amuse Craft / PGD 特征。
- 成员数位于 `0x08`，目录位于 `0x804`；每项为 32 字节名称、4 字节长度、4 字节绝对偏移。解析时验证首项偏移与目录末尾相等，并检查每项在文件范围内。成员名按 Shift-JIS 解码。
- 双击 PAC 列出内部成员，单项可看原始字节并导出；`bgm`、`se`、`voice` 的 OGG 可预览播放，BMP/TGA 与 MPG 使用通用预览器。

## 图片

- GE-PGD 支持本作使用的压缩方式 1 和 3；PGD3 从同名底图按坐标 XOR 叠加差分。无底图或损坏的切片会报告具体错误。
- 图片预览按原始分辨率解码；立绘、CG 与其他 PGD 可在独立图库中分组查看并批量导出 PNG。原件始终可单独导出。
- 本作实盘有 26 个 PAC、20,505 个成员、4,083 张 PGD，其中 326 张 PGD3 差分。测试结果和限制见 `开发文档/2026_12_07_1956_koikake_PAC适配日志.md`。

## MIX / ANI 查看与编辑

- MIX 是语音名列表，每条占 64 字节；预览按一行一条显示。编辑时保留原条目数量，每行最多 31 个 ASCII 字符。
- ANI 是二进制动画指令流；预览按指令列出位移、等待、矩形操作和持续时间，可修改十进制参数。尚未证实的效果保留操作码与 `value` 参数名，末尾附加数据仍原样显示。
- 15 个 DAT 已按类型识别：PAC 加载名单、UTF-16 文件名表、TEXT 文本池、32 位数值表、默认字体。前 14 个可编辑并回封；默认字体为二进制资源，只提供类型说明与原件导出。
- `SCRIPT.SRC` 实际是 `Sv20` 编译剧情脚本，显示准确的二进制脚本信息和 POINT 位置数，不再按普通文本显示乱码；尚不能安全按文本回编。
- 保存后在 `workplace/data/wk` 或 `workplace/scr/wk` 留下文本工作稿，并在 `workplace/archive/out` 生成回封 PAC。连续编辑会累积到同一输出 PAC；游戏原件不修改。
- 实盘 86 个 MIX、258 个 ANI、14 个可编辑 DAT 的文本往返均与原字节相同。逆向地址、调用链与限制见 `开发文档/2026_12_07_koikake_ANI_DAT可读化与遗漏检查.md`。

## 命令行

```powershell
vnab softpal -g "E:\SteamLibrary\steamapps\common\koikake" info
vnab softpal -g "E:\SteamLibrary\steamapps\common\koikake" list ev.pac
vnab softpal -g "E:\SteamLibrary\steamapps\common\koikake" extract ev.pac EV001A01.PGD D:\Export\EV001A01.png --png
```

`extract` 不加 `--png` 时导出 PAC 内原始成员字节；输出路径需明确指定。MIX、ANI、可编辑 DAT 的修改与 PAC 回封由图形预览完成；PGD 编码、默认字体和 `SCRIPT.SRC` 回编尚未提供。

## 参考

封包结构与 PGD 预测/差分算法对照用户提供的 GARbro-Mod 源码 `ArcFormats/Softpal/ArcPAC.cs` 和 `ArcFormats/Softpal/ImagePGD.cs`；适配结果以 koikake 实盘数据验证。
