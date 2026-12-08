//! 命令和参数说明的英文（中文写在 clap 的 `///` 注释里）。缺了哪一条，测试 `command_line` 会报出来。

/// 中文说明 → 英文。
pub const ENGLISH: &[(&str, &str)] = &[
    // 值名、分组标题
    ("编码", "ENCODING"),
    ("成员", "MEMBER"),
    ("封包", "ARCHIVE"),
    // 顶层
    (
        "vnab krkr —— KiriKiri 引擎资源工具（XP3 封包 / 脚本与 PSB / 翻译文本 / 图片 / 图库）",
        "vnab krkr — KiriKiri engine resource tool (XP3 archives / scripts and PSB / translation text / images / gallery)",
    ),
    ("过滤器", "FILTER"),
    (
        "封包的过滤器（游戏里找不到、或几种都匹配时）：plain、nekopara1、byte:<右移位数>、pair、rolling:<十六进制种子>:<周期>",
        "Archive filter (when none is found in the game, or several match): plain, nekopara1, byte:<shift>, pair, rolling:<hex seed>:<period>",
    ),
    ("密钥", "KEY"),
    ("加密 PSB 的 32 位十六进制密钥（如 0x12345678）", "32-bit hexadecimal key for encrypted PSB files (e.g. 0x12345678)"),
    ("向量", "IV"),
    ("DataPack（.dat / 存档）的 AES-CBC 初始向量（明文或 hex:<十六进制>）", "AES-CBC IV for DataPack (.dat / saves), plain text or hex:<hex bytes>"),
    ("目录", "DIR"),
    ("输出封包", "OUT_XP3"),
    ("同步解包目录中的新增与删除文件（仅非 Hxv4 封包支持）", "Sync added and deleted files in the extraction directory (non-Hxv4 archives only)"),
    ("从目录从零打包一个新的非 Hxv4 XP3 封包", "Build a new non-Hxv4 XP3 archive from a directory"),
    ("待打包的源目录", "Source directory to pack"),
    ("输出的 .xp3 封包路径", "Output .xp3 archive path"),
    (
        "将 <工作目录>\\scr\\src 里的 TJS 源码编译为 TJS2 字节码并回封到 <工作目录>\\archive\\out\\",
        "Compile TJS source files in <work dir>\\scr\\src to TJS2 bytecode and repack to <work dir>\\archive\\out\\",
    ),
    (
        "没有记号的文本的读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、936），auto 是引擎自己的读取编码",
        "Read encoding of text without a byte-order mark (auto or any encoding name, e.g. cp932, gbk, utf-8, 936); auto is the engine's own read encoding",
    ),
    (
        "没有记号的原文本的读取编码，auto 是引擎自己的读取编码",
        "Read encoding of original text without a byte-order mark; auto is the engine's own read encoding",
    ),
    // info
    ("游戏概览：过滤器和密钥、各封包", "Game overview: filters and keys, every archive"),
    // pak
    ("封包（.xp3）：列成员、解包、回封", "Archives (.xp3): list, extract, repack"),
    ("列成员", "List members"),
    ("封包名（如 scn）或封包文件，可多个；默认全部", "Archive names (e.g. scn) or archive files; default: all"),
    ("解包到 <工作目录>\\archive\\unpack\\<封包>\\", "Extract to <work dir>\\archive\\unpack\\<archive>\\"),
    ("封包名或封包文件，可多个；默认全部", "Archive names or archive files; default: all"),
    ("不解声音（OGG / Opus / WAV）", "Skip audio (OGG / Opus / WAV)"),
    (
        "只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部",
        "Only this member (member name, case-insensitive; ending in / means a folder: every member under it); may be given several times; default: all",
    ),
    (
        "回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\\archive\\out\\",
        "Repack: files in the extraction directory that differ from the originals are replaced, written to <work dir>\\archive\\out\\",
    ),
    ("封包名或封包文件，可多个；默认解包目录里有的全部", "Archive names or archive files; default: every extracted one"),
    // scr
    ("脚本（TJS2、KAG）、PSB 和文本：导出成可编辑文本、写回", "Scripts (TJS2, KAG), PSB and text: export as editable text, import"),
    (
        "脚本（TJS2 反汇编、KAG）、PSB 和文本导出成可编辑文本，写到 <工作目录>\\scr\\txt\\<封包>\\<成员>.txt",
        "Export scripts (TJS2 disassembly, KAG), PSB and text as editable text to <work dir>\\scr\\txt\\<archive>\\<member>.txt",
    ),
    (
        "读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为自动判断",
        "Read encoding (auto or any encoding name, e.g. cp932, gbk, utf-8, windows-1252, 936); auto detects it",
    ),
    (
        "TJS2 字节码反编译成 TJS 源码，写到 <工作目录>\\scr\\src\\<封包>\\<成员>",
        "Decompile TJS2 bytecode to TJS source, written to <work dir>\\scr\\src\\<archive>\\<member>",
    ),
    (
        "工作稿 <工作目录>\\scr\\wk 里的文本编回并回封到 <工作目录>\\archive\\out\\（wk 里没有的先从 scr\\txt 复制）",
        "Build the working copies in <work dir>\\scr\\wk and repack to <work dir>\\archive\\out\\ (files missing from wk are copied from scr\\txt first)",
    ),
    ("原文本的读取编码，auto 为自动判断", "Read encoding of the original text; auto detects it"),
    (
        "写回编码，只用于本来不是 Unicode 的文本（默认和原来相同）",
        "Write encoding, only used for text that is not Unicode already (default: same as the original)",
    ),
    // msg
    ("翻译文本（◇◆ 双行）：导出、回注", "Translation text (◇◆ two-line): export, import"),
    (
        "导出翻译文本（◇◆ 双行），写到 <工作目录>\\msg\\txt\\<封包>\\<成员>.txt",
        "Export translation text (◇◆ two-line) to <work dir>\\msg\\txt\\<archive>\\<member>.txt",
    ),
    ("封包名或封包文件，可多个；默认全部封包里的剧本", "Archive names or archive files; default: the scenarios of every archive"),
    (
        "工作稿 <工作目录>\\msg\\wk 里的译文回注进剧本并回封到 <工作目录>\\archive\\out\\（wk 里没有的先从 msg\\txt 复制）",
        "Inject the translations in the working copies in <work dir>\\msg\\wk into the scenarios and repack to <work dir>\\archive\\out\\ (files missing from wk are copied from msg\\txt first)",
    ),
    ("原剧本的读取编码，auto 为自动判断", "Read encoding of the original scenarios; auto detects it"),
    (
        "写回编码，只用于本来不是 Unicode 的剧本（默认和原来相同）；译成中文一般用 gbk",
        "Write encoding, only used for scenarios that are not Unicode already (default: same as the original); usually gbk for Chinese",
    ),
    // pic
    ("图片：导出 PNG、转回引擎格式、回封，图库清单，立绘查看器", "Images: export PNG, convert back, repack, gallery list, character viewer"),
    (
        "图片导出 PNG，写到 <工作目录>\\pic\\png\\<封包>\\<成员>.png；PSB、Live2D 另出里面的图 <成员>\\<键>.png",
        "Export images as PNG to <work dir>\\pic\\png\\<archive>\\<member>.png; the images inside a PSB or Live2D package also go to <member>\\<key>.png",
    ),
    ("封包名或封包文件，可多个；默认全部封包里的图片", "Archive names or archive files; default: the images of every archive"),
    (
        "转回引擎格式：<工作目录>\\pic\\fix_finish 里修好的 PNG 按原成员的格式转回，写到 <工作目录>\\pic\\new\\<封包>\\<成员>",
        "Convert back to the engine format: the finished PNGs in <work dir>\\pic\\fix_finish are encoded like their original members, written to <work dir>\\pic\\new\\<archive>\\<member>",
    ),
    (
        "只转这些图（封包/成员，如 data/bgimage/room.tlg，可写多次；不分大小写）；默认 fix_finish 里的全部",
        "Only convert these pictures (archive/member, e.g. data/bgimage/room.tlg; may be given several times; case-insensitive); default: everything in fix_finish",
    ),
    (
        "用 <工作目录>\\pic\\new 里的图替换原成员，回封到 <工作目录>\\archive\\out\\",
        "Replace the members with the pictures in <work dir>\\pic\\new and repack to <work dir>\\archive\\out\\",
    ),
    ("图库：按资源目录列出立绘 / CG / 背景", "Gallery: list sprites / CG / backgrounds by resource folder"),
    (
        "把每张图写到 <工作目录>\\gallery\\sprite、cg、other（对应查看器三页）",
        "Write every picture to <work dir>\\gallery\\sprite, cg, other (the three pages of the viewer)",
    ),
    ("立绘查看器：图形界面（pic\\new 里有汉化后的图时显示它）", "Character viewer: GUI (shows the localized picture in pic\\new when there is one)"),
    ("只看原图，不用 pic\\new 里的图", "Original pictures only, not the ones in pic\\new"),
    ("图层", "LAYER"),
    ("文件", "FILE"),
    (
        "分层图（PIMG、图层表）列出图层：序号、层组缩进、名字、位置、大小、不透明度、混合模式、显示状态、属性",
        "List the layers of a layered picture (PIMG, layer table): number, group indent, name, position, size, opacity, blend mode, visibility, properties",
    ),
    ("成员名（虚拟路径或文件名，不分大小写）", "Member name (virtual path or file name, case-insensitive)"),
    ("在这个封包里找（默认是引擎实际用的那一份）", "Look in this archive (default: the copy the engine actually uses)"),
    (
        "分层图按显隐导出整图 PNG，或导出单层 PNG，写到 <工作目录>\\pic\\layers\\<成员>\\",
        "Export a layered picture as PNG with chosen layers shown or hidden, or single layers as PNG, to <work dir>\\pic\\layers\\<member>\\",
    ),
    (
        "只显示这一层：它和它的各级层组显示，别的隐藏（同 Photoshop 的 Alt + 点眼睛）；在 --show、--hide 之前做",
        "Show only this layer: it and its groups are shown, everything else hidden (like Alt + clicking the eye in Photoshop); applied before --show, --hide",
    ),
    (
        "显示这一层（序号、名字或 层组/名字），可写多次；层组隐藏时里面的层照样不画",
        "Show this layer (number, name or group/name); may be given several times; layers in a hidden group are still not drawn",
    ),
    ("隐藏这一层，可写多次", "Hide this layer; may be given several times"),
    (
        "导出这一层自己的图（图自己的大小）到 <序号>_<名字>.png，可写多次；写了就不导出整图",
        "Export this layer's own image (at its own size) to <number>_<name>.png; may be given several times; the whole picture is then not exported",
    ),
    ("整图写到这个文件（默认是上面文件夹里的 <成员名>.png）", "Write the whole picture to this file (default: <member name>.png in the folder above)"),
    // save
    ("存档：导出成文本、写回", "Saves: export as text, import"),
    (
        "存档导出成文本，写到 <工作目录>\\save\\txt\\<存档所在目录>\\<存档>.txt（缩略图 <存档>.png）",
        "Export saves as text to <work dir>\\save\\txt\\<save folder>\\<save>.txt (thumbnail: <save>.png)",
    ),
    (
        "存档文件或放存档的目录，可多个；默认 <游戏目录>\\savedata 和引擎设置（.cf）里写的目录",
        "Save files or folders, several allowed; default: <game dir>\\savedata and the folder named in the engine settings (.cf)",
    ),
    (
        "工作稿 <工作目录>\\save\\wk 压回存档，写到 <工作目录>\\save\\out\\<存档所在目录>\\<存档>（wk 里没有的先从 save\\txt 复制）",
        "Encode the working copies in <work dir>\\save\\wk back into saves, to <work dir>\\save\\out\\<save folder>\\<save> (files missing from wk are copied from save\\txt first)",
    ),
    // names
    ("Hxv4 封包的文件名（封包里只有哈希）：恢复、导出、导入名单", "File names of Hxv4 archives (which only store hashes): recover, export, import lists"),
    (
        "从游戏自己的脚本和文本里再找一遍文件名，再试编号变体、跨游戏名字池、同目录的分段重组",
        "Look for the file names in the game's own scripts and text again, then try numbered variants, the cross-game pool and recombined segments in each directory",
    ),
    (
        "认出来的文件名写成名单 <工作目录>\\analysis\\names.txt（每行 哈希:名字）",
        "Write the recovered names to <work dir>\\analysis\\names.txt (one hash:name per line)",
    ),
    ("导入名单（每行 哈希:名字；哈希不匹配的不要）", "Import name lists (one hash:name per line; names that do not match their hash are ignored)"),
    ("名单文件，可多个（省略时默认读取 <工作目录>\\analysis\\names.txt）", "Name list files (default: <work dir>\\analysis\\names.txt)"),
];
