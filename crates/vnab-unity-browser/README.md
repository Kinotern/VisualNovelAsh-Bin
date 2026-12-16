# Shared Unity browser

本库提供 UnityFS 节点浏览、SerializedFile 对象/外部引用、流式资源、Sprite 提取和原始图库；不注册引擎。

各游戏插件通过 `Adapter` 提供引擎身份、目录识别、封包解码参数、扫描范围、素材分类、编译文本读取与专用图库。`UnityGame` 和虚拟位置沿用适配器的引擎 ID；图库缓存也按该 ID 分隔。

- `engines/nvlunity`：NVL 数据封装、NVLMaker 脚本及三个 NVL 游戏的规则。
- `engines/catskiss`：Cat’sKiss 目录与素材布局。
- `engines/ddlcplus`：`.cy` 封装、Blocks/Prefab、角色和 CG 组合。
- `crates/vnab-unity`：Unity 容器、对象、纹理与 FSB 编码的基础解析。

新增游戏规则应放入对应插件，不在本库依据游戏名分支。插件不互相依赖，也不通过复用浏览代码继承其他引擎身份。
