//! BGI 命令行中文 → 英文帮助对照表（由 `vnab_kit::cli::check` 逐条校验）。

pub const ENGLISH: &[(&str, &str)] = &[
    // 值名
    ("编码", "ENCODING"),
    ("成员", "MEMBER"),
    ("封包", "ARCHIVE"),
    ("封包/成员", "ARCHIVE/MEMBER"),
    ("存档", "SAVE"),
    ("目录", "DIR"),
    ("输出", "OUT"),
    ("版本", "VERSION"),
    // 顶层
    (
        "vnab bgi —— BGI / Ethornell 引擎资源工具（ARC 封包 / 脚本 / 翻译文本 / CBG 图片 / 动画 / 音频 / 存档 / 数据表）",
        "vnab bgi — BGI / Ethornell engine resource tool (ARC archives / scripts / translation text / CBG images / animations / audio / saves / data tables)",
    ),
    // info
    ("游戏概览：主程序架构、分辨率、标题、封包格式与成员统计", "Game overview: executable architecture, resolution, title, archive formats and member counts"),
    // pak
    ("封包（.arc）：列成员、解包、回封、新建封包", "Archives (.arc): list, extract, repack, build"),
    ("列成员", "List members"),
    (
        "封包名（如 Archive/data01000 或 data01000）或 .arc 路径，可多个；默认全部",
        "Archive names (e.g. Archive/data01000 or data01000) or .arc paths, several allowed; default: all",
    ),
    ("解包（成员原样）到 <工作目录>\\archive\\unpack\\<封包>\\", "Extract (members as they are) into <work dir>\\archive\\unpack\\<archive>\\"),
    ("解包时剥离 DSC / BSE / SDC 外层封装并记录 _unwrap.toml 清单", "Unwrap outer DSC / BSE / SDC layers on extraction and record _unwrap.toml manifest"),
    ("只处理这个成员（成员名，不分大小写），可写多次；默认全部", "Only this member (member name, case-insensitive); may be given several times; default: all"),
    (
        "回封：解包目录里与原成员不同的文件换进去，写到 <工作目录>\\archive\\out\\",
        "Repack: files in the extracted directory that differ from the original members replace them; written to <work dir>\\archive\\out\\",
    ),
    ("封包名或 .arc 路径，可多个；默认解包目录里有的全部", "Archive names or .arc paths, several allowed; default: all present in the extracted directory"),
    ("同步成员列表：允许新增解包目录里多出的文件并删除缺少的成员", "Sync member list: add extra files from the extracted directory and remove missing members"),
    ("从目录从零新建一个 BGI .arc 封包", "Build a new BGI .arc archive from a directory"),
    ("包含成员文件的源目录", "Source directory containing member files"),
    ("输出 .arc 封包路径", "Output .arc archive path"),
    ("封包版本（1 = PackFile ARC1，2 = BURIKO ARC20，默认 2）", "Archive version (1 = PackFile ARC1, 2 = BURIKO ARC20, default: 2)"),
    // scr
    (
        "脚本（v1 编译脚本 / _bp 紧凑脚本）：反汇编导出、写回、双虚拟机分析",
        "Scripts (v1 compiled / _bp compact): disassemble export, rebuild import, dual-VM analysis",
    ),
    (
        "分析双虚拟机（v1 / ._bp）与扩展操作码（0x400+ / 0xFFxx）注册表与实名",
        "Analyze dual VMs (v1 / ._bp) and custom opcode (0x400+ / 0xFFxx) registrations and names",
    ),
    ("显示全部已注册的 v1 扩展操作码（含未调用项）", "Show all registered v1 custom opcodes including unused ones"),
    (
        "脚本反汇编导出，写到 <工作目录>\\scr\\txt\\<封包>\\<成员>.txt（覆盖）",
        "Disassemble scripts to <work dir>\\scr\\txt\\<archive>\\<member>.txt (overwritten)",
    ),
    ("封包名或 .arc 路径，可多个；默认全部封包里的脚本", "Archive names or .arc paths, several allowed; default: the scripts in all archives"),
    ("读取编码（auto 默认 cp932，或任一编码名如 gbk、utf-8）", "Read encoding (auto defaults to cp932, or any encoding name such as gbk, utf-8)"),
    (
        "读 <工作目录>\\scr\\wk\\<封包>\\ 里的反汇编文本（没有的先从 scr\\txt 复制）回编并回封到 <工作目录>\\archive\\out\\",
        "Assemble scripts from <work dir>\\scr\\wk\\<archive>\\ (missing files copied from scr\\txt) and repack to <work dir>\\archive\\out\\",
    ),
    ("封包名或 .arc 路径，可多个；默认全部", "Archive names or .arc paths, several allowed; default: all"),
    ("写回编码（默认按文本里 #encoding 标明的编码）", "Write encoding (default: the one declared in #encoding)"),
    // msg
    ("翻译文本（◇◆ 双行）：导出、零漂移回注", "Translation text (◇◆ two-line): export, zero-drift inject"),
    (
        "提取剧本对话、角色名、选项与标题，写到 <工作目录>\\msg\\txt\\<封包>\\<成员>.txt（覆盖）",
        "Extract dialogue, speaker names, choices and titles to <work dir>\\msg\\txt\\<archive>\\<member>.txt (overwritten)",
    ),
    (
        "读 <工作目录>\\msg\\wk\\<封包>\\ 里的双行译文（没有的先从 msg\\txt 复制）零漂移回注并回封到 <工作目录>\\archive\\out\\",
        "Inject two-line translations from <work dir>\\msg\\wk\\<archive>\\ (missing files copied from msg\\txt) with zero offset drift and repack to <work dir>\\archive\\out\\",
    ),
    ("原脚本的读取编码，默认 cp932", "Read encoding of original scripts; default: cp932"),
    ("写回编码（默认和读取编码相同）；中文译文常用 gbk 或 utf-8", "Write encoding (default: same as read encoding); usually gbk or utf-8 for Chinese"),
    // pic
    (
        "图片（CBG v1 / v2 / MT、原始图、BF_Movie）：导出 PNG、转回、回封、图库、查看器",
        "Images (CBG v1 / v2 / MT, raw, BF_Movie): export PNG, convert back, repack, gallery, viewer",
    ),
    (
        "导出 PNG 到 <工作目录>\\pic\\png\\<封包>\\<成员>.png（覆盖），并建好 fix_pre、fix_do、fix_finish、new",
        "Export PNGs to <work dir>\\pic\\png\\<archive>\\<member>.png (overwritten), and create fix_pre, fix_do, fix_finish and new",
    ),
    ("封包名或 .arc 路径，可多个；默认全部封包里的图片", "Archive names or .arc paths, several allowed; default: the images in all archives"),
    (
        "将 <工作目录>\\pic\\fix_finish\\ 里的 PNG 按原格式转回写到 pic\\new\\<封包>\\<成员>",
        "Convert PNGs in <work dir>\\pic\\fix_finish\\ back to their original engine format in pic\\new\\<archive>\\<member>",
    ),
    ("封包名或 .arc 路径，可多个；默认 fix_finish 里的全部", "Archive names or .arc paths, several allowed; default: everything in fix_finish"),
    (
        "只转这个成员（写成 <封包>/<成员>，不分大小写），可写多次；默认全部",
        "Only convert this member (<archive>/<member>, case-insensitive); may be given several times; default: all",
    ),
    (
        "用 <工作目录>\\pic\\new 里的图替换原成员，回封到 <工作目录>\\archive\\out\\",
        "Replace original members with pictures from <work dir>\\pic\\new and repack to <work dir>\\archive\\out\\",
    ),
    ("图库：列出官方 CG 鉴赏、角色立绘与背景分组", "Gallery: list official CG gallery, character sprite and background groups"),
    ("把图库全部条目导出 PNG 到 <工作目录>\\gallery\\{sprite,cg,other}\\", "Export all gallery items as PNG to <work dir>\\gallery\\{sprite,cg,other}\\"),
    ("打开图形界面的图库查看器；pic\\new 里有的图优先显示汉化图", "Launch the graphical gallery viewer; localized pictures in pic\\new are shown first"),
    ("只看原图（忽略 pic\\new 里的图）", "Originals only (ignore pictures in pic\\new)"),
    // audio
    ("音频（BW / HW / OGG / WAV）：导出标准音频、回封", "Audio (BW / HW / OGG / WAV): export standard audio, repack"),
    (
        "导出标准 OGG / WAV 音频到 <工作目录>\\audio\\raw\\<封包>\\（覆盖）",
        "Export standard OGG / WAV audio to <work dir>\\audio\\raw\\<archive>\\ (overwritten)",
    ),
    ("封包名或 .arc 路径，可多个；默认全部封包里的音频", "Archive names or .arc paths, several allowed; default: the audio in all archives"),
    (
        "将 <工作目录>\\audio\\new\\<封包>\\ 里的 OGG / WAV 按原格式封装并回封到 <工作目录>\\archive\\out\\",
        "Wrap OGG / WAV files in <work dir>\\audio\\new\\<archive>\\ back to their original format and repack to <work dir>\\archive\\out\\",
    ),
    ("封包名或 .arc 路径，可多个；默认 audio\\new 里的全部", "Archive names or .arc paths, several allowed; default: everything in audio\\new"),
    // save
    ("全局存档（BGI.gdb）：导出 TOML、回写", "Global saves (BGI.gdb): export TOML, import"),
    ("解开 BGI.gdb 到 <工作目录>\\save\\txt\\<存档>.toml（覆盖）", "Decode BGI.gdb to <work dir>\\save\\txt\\<save>.toml (overwritten)"),
    ("只处理这个存档（文件名，不分大小写），可写多次；默认全部", "Only this save (file name, case-insensitive); may be given several times; default: all"),
    (
        "读 <工作目录>\\save\\wk\\<存档>.toml（没有的先从 save\\txt 复制）压回 <工作目录>\\save\\out\\<存档>",
        "Encode <work dir>\\save\\wk\\<save>.toml (missing files copied from save\\txt) back to <work dir>\\save\\out\\<save>",
    ),
    ("写回编码（默认按 TOML 里 encoding 字段标明的编码，缺省为 cp932）", "Write encoding (default: the encoding field in TOML, fallback cp932)"),
    // data
    (
        "数据表（BSI / ANMDEF / ScenarioDB / StringsDB / BWEF）：导出 TOML、回写",
        "Data tables (BSI / ANMDEF / ScenarioDB / StringsDB / BWEF): export TOML, import",
    ),
    (
        "将数据表导出为 TOML 到 <工作目录>\\data\\txt\\<封包>\\<成员>.toml（覆盖）",
        "Export data tables as TOML to <work dir>\\data\\txt\\<archive>\\<member>.toml (overwritten)",
    ),
    (
        "读 <工作目录>\\data\\wk\\<封包>\\ 里的 TOML（没有的先从 data\\txt 复制）回编并回封到 <工作目录>\\archive\\out\\",
        "Rebuild TOML data tables from <work dir>\\data\\wk\\<archive>\\ (missing files copied from data\\txt) and repack to <work dir>\\archive\\out\\",
    ),
];
