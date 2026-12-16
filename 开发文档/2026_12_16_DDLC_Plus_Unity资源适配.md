# DDLC Plus Unity资源适配

## 实施计划（代码前）

目标：`E:\SteamLibrary\steamapps\common\Doki Doki Literature Club Plus`。两个gpt-6-luna子代理分别检查容器及资源查看缺口，主代理复核并实现。与原版Ren’Py DDLC分别处理；不执行游戏，不修改安装文件。

初查Unity版本为2019.4.20f1，包含普通assets与StreamingAssets/AssetBundles下的.cy资源。先确认真实文件头、平台和类型树，再选择解包路径，不能按后缀猜加密或直接套Cat’sKiss布局。

- [x] 核对.cy容器、Windows/OSX平台资源、普通assets类型及资源流。
- [x] 接入根目录与资源束浏览，按证据处理压缩/加密及类型树缺失。
- [x] 支持纹理、Sprite、TextAsset、AudioClip和其他对象的查看提取；未知对象保留原始字节。
- [x] 图库区分立绘、CG、背景与其他素材，互斥差分分别展示。
- [x] 真实样本解析、像素、媒体和提取回归，记录覆盖与边界。

先做只读格式调查，再实现；不把没有验证的资源称为完整场景合成，也不将不同平台重复包混在同一图库中。

## DDLCplusExtractHelper 核对

已阅读本地`E:\程序源码\github\DDLCplusExtractHelper`的README、Program.cs与analysis.cs。工具以十进制40（0x28）异或完整文件，输出.tmp后交由AssetStudio解析。analysis.cs给出平台选择、AssetBundles/Windows/<label>.cy路径与bg/cg/四名角色等常驻包。它不提供Unity对象、图像、音频或差分组合解析器，可用于外层解码及资源分组证据，不能等同于完整查看器。

主代理逐项实测basecredits、bg、bgm-coarse等样本：异或后为UnityFS v7，2019.4.20f1，头内声明大小与原始文件大小精确一致。Windows/OSX同名包长度差是平台资源差异，不能由此推断额外两字节尾部，也不放宽长度检查。实现为按范围读取时异或，保留原文件，不调用外部解密EXE，不复制分析示例代码。

## 当前实现与真实证据

Windows平台137个.cy，经0x28异或后全部以标准UnityFS v7解析，连同11份普通assets/level文件共148份SerializedFile解析通过；OSX目录不混入Windows图库。对象统计为2212个Texture2D、2324个Sprite、105个AudioClip、42个TextAsset，数字包含同一图像的纹理与Sprite视图，不能当作独立插画数量。

从同版本Windows包导出Texture2D、AudioClip、Sprite、SpriteAtlas的类型树，保存为可审计JSON并限定2019.4.20f1启用。普通TextAsset按有边界检查的名称、正文长度读取，二进制正文保留二进制提示。MonoBehaviour类型树来自各包自身，不把一种脚本布局套给全部脚本；未知对象仍保留原始字节。

UnityFS v7数据区按0x200标志对齐，不能只根据版本强制对齐；增加同时覆盖未对齐/已对齐XOR容器的单位样本。SerializedFile外部引用表现已读取，Sprite跨文件图集/纹理按明确的FileID和PathID定位，不能误拿同ID本地对象。

图库以bg为背景、cg/plus_cg等为CG、四角色资源束为立绘；收藏图片、诗歌、界面、缩略图与未知来源保留其他分组。每个Sprite/纹理分别展示，不把CG切片或表情自动全部叠加，不宣称还原了完整剧情镜头。外层解码逻辑与用户提供的Helper相符，资源查看/导出由项目自身Rust实现。

实际音效需要额外FSB Vorbis setup 0xA4F666FC，已从项目此前保存的固定vgmstream码表源码提取，SHA256为b008a4e42868daeb357e17a73e00bb11f98161ae009ef3abda2b02566090a901；来源版本、许可证沿用共享Unity库现有说明。媒体按不同setup抽样解码，TextAsset正文逐项验证。

## 最终验收

- Windows137个包、148份SerializedFile解析通过；图库4477个有效图像视图逐项渲染通过（55.57秒），其中包括纹理和Sprite的重复视图，不能理解成4477张独立CG。59个零尺寸纹理占位保留原始对象入口与告警，不列为可出图项。
- 图库立绘/CG/其他各实际导出一张PNG，3个导出通过（1.28秒）。未知素材仍在其他分组中，不丢弃收藏图、诗歌或界面图。
- 普通文件及全部Windows包的音频遍历，实际16种Vorbis setup分别抽样解码成功；42个TextAsset载荷逐项读取通过。并非105段音频逐段听感验证，也不宣称解释全部剧情脚本。新增码表与原有码表共用分发表，新增16份公共setup（包含Cat’sKiss所需项）逐项SHA256验证通过，支持脚本`scripts/generate-unity-extra-setup.py <固定版本header> --check`重建校验，不包含游戏音频。
- 普通回归NVLUnity 8项、共享Unity 13项通过；DDLC Plus安装样本单独运行。共享解析器普通库检查覆盖NVLUnity/NekoConne调用方；Cat’sKiss 515份序列化资源再次解析通过，防止外部引用表/对齐修正破坏上一轮适配。

已支持Sprite跨文件图集和纹理查找、图集的水平/垂直翻转和90/180度方向还原；本游戏实测遇到poem-glitch2的垂直翻转，单位样本验证该方向还原。未知packing值仍报错。未与原游戏逐帧截图对照；当前图库提供独立素材/差分，未执行Ren’Py兼容运行时，也未把CG碎片自动拼成完整剧情镜头。

大型普通assets目前仍保留对象数据供预览，逐项验证过程中内存峰值约1GB；减少这部分常驻内存可进一步以文件范围读取替换整块载入。本轮未把此项性能优化冒称已完成。

复现时设置`VNAB_DDLCPLUS_GAME`为游戏根目录，`VNAB_DDLCPLUS_TREES`为临时研究JSON路径：

```text
cargo test --release -p vnab-nvlunity -p vnab-unity --lib --offline --locked
cargo test --release -p vnab-nvlunity --lib --offline --locked ddlcplus_containers -- --ignored --nocapture
cargo test --release -p vnab-nvlunity --lib --offline --locked ddlcplus_media -- --ignored --nocapture
cargo test --release -p vnab-nvlunity --lib --offline --locked ddlcplus_gallery -- --ignored --nocapture
cargo test --release -p vnab-nvlunity --lib --offline --locked ddlcplus_export -- --ignored --nocapture
```

逐项图库像素测试需要`VNAB_DDLCPLUS_ALL_PIXELS=1`，否则每组只取首个样本。尚待用户构建后验证GUI操作与播放体验。
