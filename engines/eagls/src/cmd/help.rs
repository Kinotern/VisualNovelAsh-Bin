//! 命令和参数说明的英文（中文写在 clap 的 `///` 注释里）。缺了哪一条，测试 `command_line` 会报出来。

/// 中文说明 → 英文。
pub const ENGLISH: &[(&str, &str)] = &[
    // 值名、分组标题
    ("编码", "ENCODING"),
    ("成员", "MEMBER"),
    ("只处理这个成员（成员名，不分大小写），可写多次；默认全部", "Only this member (member name, case-insensitive); may be given several times; default: all"),
    ("封包", "ARCHIVE"),
    ("存档", "SAVE"),
    ("只处理这个存档（文件名，不分大小写），可写多次；默认全部", "Only this save (file name, case-insensitive); may be given several times; default: all"),
    ("路径", "PATH"),
    ("[位置:]宽x高", "[OFFSET:]WxH"),
    // 顶层
    (
        "vnab eagls —— EAGLS 引擎资源工具（PAK 封包 / 脚本 / 翻译文本 / GR 图片 / 存档 / 立绘）",
        "vnab eagls — EAGLS engine resource tool (PAK archives / scripts / translation text / GR images / saves / sprites)",
    ),
    // info
    (
        "游戏概览：密钥与来源、各封包的布局、容量、种子、成员种类",
        "Game overview: keys and where they come from, layout, capacity, seed and member kinds of each archive",
    ),
    // pak
    ("封包（.idx + .pak）：列成员、解包、回封", "Archives (.idx + .pak): list, extract, repack"),
    ("列成员", "List members"),
    ("封包名（如 SCPACK）或 .idx 文件，可多个；默认全部", "Archive names (e.g. SCPACK) or .idx files, several allowed; default: all"),
    ("解包（成员原样）到 <工作目录>\\archive\\unpack\\<封包>\\", "Extract (members as they are) into <work dir>\\archive\\unpack\\<archive>\\"),
    ("封包名或 .idx 文件，可多个；默认全部", "Archive names or .idx files, several allowed; default: all"),
    (
        "回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\\archive\\out\\",
        "Repack: files in the extracted directory that differ from the original members replace them; written to <work dir>\\archive\\out\\",
    ),
    ("封包名或 .idx 文件，可多个；默认解包目录里有的全部", "Archive names or .idx files, several allowed; default: all present in the extracted directory"),
    (
        "同步新增与删除：解包目录里多出的文件作为新成员加入，缺失的成员从封包删除（受索引上限约束）",
        "Sync additions and deletions: extra files in the extracted folder are added as new members, and missing members are deleted (within the index limit)",
    ),
    // scr
    ("脚本：导出成可编辑文本、写回", "Scripts: export to editable text, import"),
    (
        "脚本导出成可编辑文本，写到 <工作目录>\\scr\\txt\\<封包>\\<成员>.txt（覆盖）",
        "Export scripts to editable text, written to <work dir>\\scr\\txt\\<archive>\\<member>.txt (overwritten)",
    ),
    (
        "读 <工作目录>\\scr\\wk\\<封包>\\ 里的文本（没有的先从 scr\\txt 复制）写回，回封到 <工作目录>\\archive\\out\\",
        "Write back the text in <work dir>\\scr\\wk\\<archive>\\ (files missing there are first copied from scr\\txt), repacked into <work dir>\\archive\\out\\",
    ),
    ("封包名或 .idx 文件，可多个；默认全部封包里的脚本", "Archive names or .idx files, several allowed; default: the scripts in all archives"),
    (
        "读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为自动判断",
        "Read encoding (auto or any encoding name, e.g. cp932, gbk, utf-8, windows-1252, 936); auto detects it",
    ),
    (
        "正文不排版：一行对应原文一行，语句和逆波兰式都是引擎原来的写法",
        "Don't format the body: one line per original line, statements and RPN expressions as the engine writes them",
    ),
    ("写回编码（默认按文本里 .encoding 写的）", "Write encoding (default: the one in the .encoding line of the text)"),
    // msg
    ("翻译文本（◇◆ 双行）：导出、回注", "Translation text (◇◆ two-line): export, inject"),
    ("原脚本的读取编码，auto 为自动判断", "Read encoding of the original scripts; auto detects it"),
    ("写回编码（默认和读取编码相同）；译成中文一般用 gbk", "Write encoding (default: same as the read encoding); usually gbk for a Chinese translation"),
    // sav
    ("存档：解开成状态块、变量和缩略图，改完压回去", "Saves: decode into state blocks, variables and thumbnail, encode back after editing"),
    (
        "存档解密、解压，写到 <工作目录>\\save\\txt\\<存档名>\\（覆盖；状态块 state.bin、state2.bin；其中的变量、设置、姓名、已读 state.toml、state2.toml；缩略图 thumb.png）",
        "Decrypt and decompress saves into <work dir>\\save\\txt\\<save name>\\ (overwritten; state blocks state.bin, state2.bin; their variables, settings, names and read flags state.toml, state2.toml; thumbnail thumb.png)",
    ),
    (
        "读 <工作目录>\\save\\wk\\<存档名>\\（没有的先从 save\\txt 复制）里改过的状态块、变量、缩略图压回存档，写到 <工作目录>\\save\\out\\<存档名>",
        "Encode the changed state blocks, variables and thumbnail in <work dir>\\save\\wk\\<save name>\\ (files missing there are first copied from save\\txt) back into the save, written to <work dir>\\save\\out\\<save name>",
    ),
    (
        "存档槽缩略图的大小、位置：宽x高（位置自动找）或 位置:宽x高（如 0x23E648:128x72）；不写时宽 128、高按 EAGLS.INI 的画面比例，位置自动找",
        "Size and position of the save slot thumbnail: WxH (position found automatically) or OFFSET:WxH (e.g. 0x23E648:128x72); default width 128, height from the screen ratio in EAGLS.INI, position found automatically",
    ),
    // pic
    ("图片：GR 导出 PNG、写回，图库清单，立绘查看器", "Images: export GR to PNG, import, gallery list, character viewer"),
    (
        "立绘查看器：两页（立绘、CG）的图形界面；pic\\new 里有的图显示汉化后的",
        "Character viewer: GUI with two pages (sprites, CG); pictures that are in pic\\new are shown localized",
    ),
    ("只看原图（不用 pic\\new 里的图）", "Originals only (do not use the pictures in pic\\new)"),
    (
        "GR 图片导出 PNG，写到 <工作目录>\\pic\\png\\<封包>\\<成员>.png（覆盖），并建好 pic 下的 fix_pre、fix_do、fix_finish、new",
        "Export GR images to PNG, written to <work dir>\\pic\\png\\<archive>\\<member>.png (overwritten); also creates fix_pre, fix_do, fix_finish and new under pic",
    ),
    ("封包名或 .idx 文件，可多个；默认全部封包里的图片", "Archive names or .idx files, several allowed; default: the images in all archives"),
    (
        "转回引擎格式：<工作目录>\\pic\\fix_finish\\<封包>\\<成员>.png 按原成员的格式（GR、BMP、PNG）转回，写到 pic\\new\\<封包>\\<成员>；不匹配任何成员的报错",
        "Convert back to the engine format: <work dir>\\pic\\fix_finish\\<archive>\\<member>.png becomes the original member's format (GR, BMP, PNG), written to pic\\new\\<archive>\\<member>; files that match no member are an error",
    ),
    ("封包名或 .idx 文件，可多个；默认 fix_finish 里的全部", "Archive names or .idx files, several allowed; default: everything in fix_finish"),
    (
        "只转这个成员（成员名，不分大小写），可写多次；默认全部",
        "Only convert this member (member name, case-insensitive); may be given several times; default: all",
    ),
    (
        "用 <工作目录>\\pic\\new 里的图替换原成员，回封到 <工作目录>\\archive\\out\\",
        "Replace the original members with the pictures in <work dir>\\pic\\new, repacked into <work dir>\\archive\\out\\",
    ),
    ("图库：从脚本算出立绘 / CG 的分类清单并列出来", "Gallery: derive the sprite / CG categories from the scripts and list them"),
    (
        "把每张图（立绘按身体 + 表情合成好）按查看器的三页写到 <工作目录>\\gallery\\{sprite,cg,other}\\",
        "Write every picture (sprites composed from body + expression) by the viewer's three pages to <work dir>\\gallery\\{sprite,cg,other}\\",
    ),
    // 编码、密钥
    (
        "读取编码（auto 从游戏里试出来，或任一编码名，如 gbk、utf-8、windows-1252、936）",
        "Read encoding (auto finds it from the game, or any encoding name, e.g. gbk, utf-8, windows-1252, 936)",
    ),
    ("脚本的读取编码（auto 从游戏里试出来）", "Read encoding of the scripts (auto finds it from the game)"),
    ("原脚本的读取编码，auto 从游戏里试出来", "Read encoding of the original scripts; auto finds it from the game"),
    (
        "写回编码（默认和读取编码相同）；译成中文一般用 gbk（要配改过首字节范围的 exe）",
        "Write encoding (default: same as the read encoding); usually gbk for Chinese (needs an exe with a patched lead-byte range)",
    ),
    ("密钥", "KEY"),
    (
        "索引密钥（exe 里没有引擎的密钥串、也踩不出唯一的一对时给出，和 --data-key 一起）",
        "Index key (give it when the exe lacks the engine's key strings and no unique pair can be found among its strings; together with --data-key)",
    ),
    ("数据密钥（脚本、GR 用的，和 --index-key 一起）", "Data key (for scripts and GR; together with --index-key)"),
    // msg（只处理脚本封包）
    (
        "导出翻译文本（◇◆ 双行），写到 <工作目录>\\msg\\txt\\<封包>\\<成员>.txt（覆盖）",
        "Export translation text (◇◆ two-line) to <work dir>\\msg\\txt\\<archive>\\<member>.txt (overwritten)",
    ),
    ("封包名或 .idx 文件；只能是脚本封包，默认就是它", "Archive name or .idx file; only the script archive, which is the default"),
    (
        "读 <工作目录>\\msg\\wk\\<封包>\\ 的译文（没有的先从 msg\\txt 复制）回注进脚本，回封到 <工作目录>\\archive\\out\\（有一个脚本失败就什么都不写）",
        "Inject the translation in <work dir>\\msg\\wk\\<archive>\\ (files missing there are first copied from msg\\txt) into the scripts, repacked into <work dir>\\archive\\out\\ (nothing is written if any script fails)",
    ),
    // save
    ("位置:宽x高", "OFFSET:WxH"),
    (
        "存档槽缩略图在状态块里的位置和大小：位置:宽x高（如 0x23E648:128x72）；不写时按状态块的大小查核实过的几版 exe，查不到就不导出缩略图并报错",
        "Position and size of the save slot thumbnail in the state block: OFFSET:WxH (e.g. 0x23E648:128x72); by default it is looked up by the block size among the verified exe builds, and an unknown size is reported as an error without a thumbnail",
    ),
    (
        "字符串的读取编码（auto 从游戏里试出来），记进 state.toml 的 encoding，写回也按它",
        "Read encoding of strings (auto finds it from the game); recorded as encoding in state.toml and used to write back",
    ),
    ("字符串的写回编码（默认按 state.toml 里的 encoding）", "Write encoding of strings (default: the encoding recorded in state.toml)"),
];
