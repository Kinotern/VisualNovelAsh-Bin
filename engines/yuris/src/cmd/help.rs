//! 命令和参数说明的英文（中文写在 clap 的 `///` 注释里）。缺了哪一条，测试 `command_line` 会报出来。

/// 中文说明 → 英文。
pub const ENGLISH: &[(&str, &str)] = &[
    // 值名、分组标题
    ("编码", "ENCODING"),
    ("成员", "MEMBER"),
    ("产品名", "PRODUCT"),
    (
        "产品名（脚本密钥是它的 CRC32）；默认从引擎 exe 里读，无法读取或不匹配时才要写",
        "Product name (the script key is its CRC32); read from the engine executable by default, needed only when that fails or does not fit",
    ),
    (
        "只处理这个成员（成员名，脚本也可以写源文件路径，不分大小写），可写多次；默认全部",
        "Only this member (member name, or the source path for scripts; case-insensitive); may be given several times; default: all",
    ),
    ("封包", "ARCHIVE"),
    ("目录", "FOLDER"),
    (
        "只处理这个目录里的成员（封包里的目录或虚拟路径，脚本按源文件路径，不分大小写），可写多次；默认全部",
        "Only the members inside this folder (a folder of the archive or of the virtual paths; scripts by their source paths; case-insensitive); may be given several times; default: all",
    ),
    // 顶层
    (
        "vnab yuris —— YU-RIS 引擎资源工具（YPF 封包 / 脚本与数据表 / 翻译文本 / 图片 / 存档 / 图库）",
        "vnab yuris — YU-RIS engine resource tool (YPF archives / scripts and tables / translation text / images / saves / gallery)",
    ),
    // info
    ("游戏概览：版本、密钥、虚拟路径规则、各封包", "Game overview: version, key, virtual path rules and every archive"),
    // pak
    ("封包（.ypf）：列成员、解包、回封", "Archives (.ypf): list, extract, repack"),
    ("列成员", "List members"),
    ("封包名（如 ysbin）或 .ypf 文件，可多个；默认全部", "Archive names (e.g. ysbin) or .ypf files; default: all"),
    ("解包到 <工作目录>\\archive\\unpack\\<封包>\\", "Extract to <work dir>\\archive\\unpack\\<archive>\\"),
    ("封包名或 .ypf 文件，可多个；默认全部", "Archive names or .ypf files; default: all"),
    ("不解声音（OGG / WAV）", "Skip audio (OGG / WAV)"),
    (
        "回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\\archive\\out\\",
        "Repack: files in the extraction directory that differ from the originals are replaced, written to <work dir>\\archive\\out\\",
    ),
    ("封包名或 .ypf 文件，可多个；默认解包目录里有的全部", "Archive names or .ypf files; default: every extracted one"),
    // scr
    ("脚本和数据表：导出成可编辑文本、写回", "Scripts and data tables: export as editable text, import"),
    (
        "脚本、数据表导出成可编辑文本，写到 <工作目录>\\scr\\txt\\<封包>\\<成员>.txt（脚本按源文件路径命名），数据表写到 data\\txt\\<封包>\\<成员>.txt",
        "Export scripts and data tables as editable text to <work dir>\\scr\\txt\\<archive>\\<member>.txt (scripts are named by their source paths); data tables go to data\\txt\\<archive>\\<member>.txt",
    ),
    (
        "读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为试出来的（全部正文都能解开、和引擎 exe 的双字节字符表匹配的唯一一种）",
        "Read encoding (auto or any encoding name, e.g. cp932, gbk, utf-8, windows-1252, 936); auto is found by trying (the only one under which all message text decodes and that matches the double-byte table of the engine executable)",
    ),
    ("不写资源出处的注释", "Do not write resource location comments"),
    (
        "scr\\wk、data\\wk 里改过的文本写回并回封到 <工作目录>\\archive\\out\\（wk 里没有的先从 txt 复制）",
        "Import the edited text in scr\\wk and data\\wk and repack to <work dir>\\archive\\out\\ (files missing from wk are copied from txt first)",
    ),
    ("写回编码（默认按文本里 .encoding 写的）", "Write encoding (default: the .encoding line of the text)"),
    // msg
    ("翻译文本（◇◆ 双行）：导出、回注", "Translation text (◇◆ two-line): export, import"),
    (
        "导出翻译文本（◇◆ 双行），写到 <工作目录>\\msg\\txt\\<封包>\\<成员>.txt（脚本按源文件路径命名）",
        "Export translation text (◇◆ two-line) to <work dir>\\msg\\txt\\<archive>\\<member>.txt (scripts are named by their source paths)",
    ),
    ("封包名或 .ypf 文件，可多个；默认全部封包里的脚本", "Archive names or .ypf files; default: the scripts of every archive"),
    (
        "msg\\wk 里的译文回注进脚本并回封到 <工作目录>\\archive\\out\\（wk 里没有的先从 txt 复制）",
        "Inject the translations in msg\\wk into the scripts and repack to <work dir>\\archive\\out\\ (files missing from wk are copied from txt first)",
    ),
    (
        "原脚本的读取编码，auto 为文本开头写的（导出时用的）",
        "Read encoding of the original scripts; auto is the one written at the top of the text (used for the export)",
    ),
    ("写回编码（默认和读取编码相同）；译成中文一般用 gbk", "Write encoding (default: same as read); usually gbk for Chinese"),
    // sav
    ("存档（.sd）：解开成变量、图片和内存存档，改完压回去", "Saves (.sd): decode into variables, pictures and memory saves, encode back after editing"),
    (
        "存档解开，写到 <工作目录>\\save\\txt\\<存档名>\\（变量 save.toml、图片 编号.png、内存存档 mem\\）",
        "Decode saves to <work dir>\\save\\txt\\<save>\\ (variables save.toml, pictures <number>.png, memory saves mem\\)",
    ),
    (
        "存档文件或放存档的目录，可多个；默认照 yssfs.dat（没有它就是 <游戏目录>\\save）",
        "Save files or folders of saves; default: as yssfs.dat says (<game dir>\\save without it)",
    ),
    (
        "save\\wk 里改过的变量、图片压回存档，写到 <工作目录>\\save\\out\\<存档名>（wk 里没有的先从 txt 复制）",
        "Encode the edited variables and pictures in save\\wk back, written to <work dir>\\save\\out\\<save> (files missing from wk are copied from txt first)",
    ),
    // cfg
    ("游戏目录里的设置文件（yscfg.dat、yssfs.dat）：导出成文本、写回", "Configuration files in the game folder (yscfg.dat, yssfs.dat): export as text, import"),
    ("设置文件 yscfg.dat、yssfs.dat 导出成文本，写到 <工作目录>\\cfg\\txt\\", "Export yscfg.dat and yssfs.dat as text to <work dir>\\cfg\\txt\\"),
    (
        "cfg\\wk 里改过的设置写成文件，放到 <工作目录>\\cfg\\out\\（wk 里没有的先从 txt 复制）",
        "Write the edited configuration in cfg\\wk to files in <work dir>\\cfg\\out\\ (files missing from wk are copied from txt first)",
    ),
    // pic
    ("图片：导出 PNG、转回引擎格式、回封，图库清单，立绘查看器", "Images: export PNG, convert back, repack, gallery list, character viewer"),
    ("图片导出 PNG，写到 <工作目录>\\pic\\png\\<封包>\\<成员>.png", "Export images as PNG to <work dir>\\pic\\png\\<archive>\\<member>.png"),
    (
        "转回引擎格式：pic\\fix_finish\\<封包>\\<成员>.png 按原成员的格式转回，写到 <工作目录>\\pic\\new\\<封包>\\<成员>",
        "Convert back to the engine format: pic\\fix_finish\\<archive>\\<member>.png is converted to the format of the original member, written to <work dir>\\pic\\new\\<archive>\\<member>",
    ),
    ("名字", "NAME"),
    (
        "只转这些图（封包/成员，如 cg/cg\\bg\\room.png，不分大小写），可写多次；默认 fix_finish 里的全部",
        "Only these pictures (archive/member, e.g. cg/cg\\bg\\room.png, case-insensitive); may be given several times; default: everything in fix_finish",
    ),
    (
        "用 pic\\new 里的图替换原图，回封到 <工作目录>\\archive\\out\\",
        "Replace the originals with the pictures in pic\\new and repack to <work dir>\\archive\\out\\",
    ),
    ("只看原图（默认 pic\\new 里有汉化图时显示它）", "Originals only (by default a localized picture in pic\\new is shown)"),
    ("封包名或 .ypf 文件，可多个；默认全部封包里的图片", "Archive names or .ypf files; default: the images of every archive"),
    ("图库：按框架的定义列出立绘 / CG", "Gallery: list sprites / CG by the framework definitions"),
    (
        "把每张图写到 <工作目录>\\gallery\\{sprite,cg,other}\\（按查看器三页）",
        "Write every picture to <work dir>\\gallery\\{sprite,cg,other}\\ (by the three viewer pages)",
    ),
    ("立绘查看器：图形界面", "Character viewer: GUI"),
];
