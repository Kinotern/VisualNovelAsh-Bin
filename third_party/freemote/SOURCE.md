# FreeMote参考来源

项目：https://github.com/UlyssesWu/FreeMote
作者：Ulysses Wu及上游贡献者
本地参考提交：d87be1f3b8458c81822825fd6d56123d4df860b4
许可：CC BY-NC-SA 4.0，原文通知见LICENSE及FreeMote.LICENSE.txt。

参考范围：PSB/PSZ格式、平台纹理结构、E-mote层类型枚举及RL可变分组和BGRA调色板读取（FreeMote/RleCompress.cs、FreeMote/RL.cs），当前类型7参考FreeMote.PsBuild/MmoTypes.cs的ClipLayerItem定义。当前裁剪尺寸、变换、父裁剪求交依据目标游戏motionplayer.dll静态分析；Rust几何及UV裁剪由本项目实现，未复制FreeMote的C#渲染代码或捆绑其二进制。
原样保留上游综合许可通知；其中列出的第三方组件不代表本项目全部采用。完整通知同时收入THIRD_PARTY_NOTICES.md，随现有发布收集流程携带。
