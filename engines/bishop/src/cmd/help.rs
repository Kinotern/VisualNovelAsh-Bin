//! BISHOP 命令行的英文帮助对照表（由 `vnab_kit::cli::check` 校验无遗漏）。

pub const ENGLISH: &[(&str, &str)] = &[
    // 顶层说明
    (
        "vnab bishop —— BISHOP 引擎资源工具（BSArc 封包 / BSG 图像 / BSXScript 3.3 脚本与译文 / CG 鉴赏 / 存档 / 数据表）",
        "vnab bishop — BISHOP engine asset tool (BSArc archives / BSG images / BSXScript 3.3 scripts & text / CG gallery / saves / data tables)",
    ),
    // 子命令概要
    (
        "游戏概览：主程序特征、标题、分辨率、脚本 MD5、VFS 槽与封包统计",
        "Game overview: executable info, title, resolution, script MD5, VFS slots and archive summary",
    ),
    ("封包（.bsa / .mod）：列成员、解包、回封、新建封包", "Archives (.bsa / .mod): list members, extract, repack, build new archive"),
    ("脚本（bsxx.dat）：反汇编导出与校验回写", "Script (bsxx.dat): export disassembly and validated import"),
    ("翻译文本（◇◆ 双行）：导出、保持字节码 MD5 不变回注", "Translation text (◇◆ two-line): export, MD5-preserving import"),
    (
        "图片（BSS-Graphics / BSS-Composition）：导出 PNG、转回、回封、图库、查看器",
        "Images (BSS-Graphics / BSS-Composition): export PNG, convert back, repack, gallery, viewer",
    ),
    ("音频（Ogg Vorbis）：导出标准 OGG", "Audio (Ogg Vorbis): export standard OGG"),
    ("存档（save/no* 与 common.dat）：导出元数据 TOML、回写存档与缩略图", "Saves (save/no* and common.dat): export metadata TOML, import saves and thumbnails"),
    (
        "配置与鉴赏数据表（bsxx.ini / bsxx.cfg / cg.dat / scene.dat）：导出 TOML",
        "Config and gallery tables (bsxx.ini / bsxx.cfg / cg.dat / scene.dat): export TOML",
    ),
    // pak
    ("列成员", "List members"),
    (
        "封包名（如 Graphics 或 Graphics.bsa）或 .bsa/.mod 路径，可多个；默认全部",
        "Archive names (e.g. Graphics or Graphics.bsa) or .bsa/.mod paths, several allowed; default: all",
    ),
    ("解包（保留原始目录树）到 <工作目录>\\archive\\unpack\\<封包>\\", "Extract (preserving directory tree) to <work dir>\\archive\\unpack\\<archive>\\"),
    (
        "只处理这个成员（相对路径，不分大小写），可写多次；默认全部",
        "Only process this member (relative path, case-insensitive); may be given several times; default: all",
    ),
    ("回封：解包目录里改动的文件替换回封包，写到 <工作目录>\\archive\\out\\", "Repack: replace modified files from unpack dir into <work dir>\\archive\\out\\"),
    ("封包名或 .bsa/.mod 路径，可多个；默认解包目录里有的全部", "Archive names or .bsa/.mod paths, several allowed; default: everything in unpack dir"),
    ("同步成员列表：允许新增解包目录多出的文件并删除缺少的成员", "Sync member list: add new files from unpack dir and remove missing members"),
    ("从目录从零新建一个 BSArc 封包（.bsa / .mod）", "Build a brand-new BSArc archive (.bsa / .mod) from a directory"),
    ("包含成员文件的源目录", "Source directory containing member files"),
    ("输出 .bsa 或 .mod 文件路径", "Output .bsa or .mod file path"),
    ("封包格式版本（1 / 2 / 3，默认 3）", "Archive format version (1 / 2 / 3, default 3)"),
    // scr
    ("反汇编 bsxx.dat 到 <工作目录>\\scr\\txt\\bsxx.txt（覆盖）", "Disassemble bsxx.dat to <work dir>\\scr\\txt\\bsxx.txt (overwritten)"),
    (
        "校验 <工作目录>\\scr\\wk\\bsxx.txt（或重建字符串池）并写出 <工作目录>\\archive\\out\\bsxx.dat（保持字节码 MD5 不变）",
        "Validate <work dir>\\scr\\wk\\bsxx.txt (rebuilding string tables) and write <work dir>\\archive\\out\\bsxx.dat (bytecode MD5 preserved)",
    ),
    // msg
    (
        "从 bsxx.dat 导出 ◇◆ 双行译文到 <工作目录>\\msg\\txt\\bsxx\\bsxx.txt（覆盖）",
        "Export ◇◆ two-line text from bsxx.dat to <work dir>\\msg\\txt\\bsxx\\bsxx.txt (overwritten)",
    ),
    (
        "读取 <工作目录>\\msg\\wk\\bsxx\\bsxx.txt（缺失时从 msg\\txt 复制）回注到 <工作目录>\\archive\\out\\bsxx.dat（保持字节码 MD5 不变）",
        "Import <work dir>\\msg\\wk\\bsxx\\bsxx.txt (copied from msg\\txt if missing) into <work dir>\\archive\\out\\bsxx.dat (bytecode MD5 preserved)",
    ),
    // pic
    (
        "导出 PNG 到 <工作目录>\\pic\\png\\<封包>\\<成员>.png（覆盖），并建好 fix_pre、fix_do、fix_finish、new",
        "Export PNGs to <work dir>\\pic\\png\\<archive>\\<member>.png (overwritten), and create fix_pre, fix_do, fix_finish and new",
    ),
    ("封包名或 .bsa/.mod 路径，可多个；默认全部含图封包", "Archive names or .bsa/.mod paths, several allowed; default: all image archives"),
    (
        "将 <工作目录>\\pic\\fix_finish\\ 里的 PNG 按原 BSG 格式转回写到 pic\\new\\<封包>\\<成员>",
        "Convert PNGs in <work dir>\\pic\\fix_finish\\ back to original BSG format in pic\\new\\<archive>\\<member>",
    ),
    ("封包名或 .bsa/.mod 路径，可多个；默认 fix_finish 里的全部", "Archive names or .bsa/.mod paths, several allowed; default: everything in fix_finish"),
    (
        "只转这个成员（写成 <封包>/<成员>，不分大小写），可写多次；默认全部",
        "Only convert this member (<archive>/<member>, case-insensitive); may be given several times; default: all",
    ),
    (
        "用 <工作目录>\\pic\\new 里的图替换原成员，回封到 <工作目录>\\archive\\out\\",
        "Replace original members with pictures in <work dir>\\pic\\new and repack to <work dir>\\archive\\out\\",
    ),
    ("封包名或 .bsa/.mod 路径，可多个；默认 pic\\new 里的全部", "Archive names or .bsa/.mod paths, several allowed; default: everything in pic\\new"),
    ("图库：列出 cg.dat 官方 CG 鉴赏与立绘分组", "Gallery: list official cg.dat CG gallery and sprite groups"),
    ("把图库全部条目导出 PNG 到 <工作目录>\\gallery\\{sprite,cg,other}\\", "Export all gallery items as PNG to <work dir>\\gallery\\{sprite,cg,other}\\"),
    ("打开图形界面的图库查看器；pic\\new 里有的图优先显示汉化图", "Launch the graphical gallery viewer; localized pictures in pic\\new are shown first"),
    ("只看原图（忽略 pic\\new 里的图）", "Originals only (ignore pictures in pic\\new)"),
    // audio
    ("导出 OGG 音频到 <工作目录>\\audio\\raw\\<封包>\\（覆盖）", "Export OGG audio to <work dir>\\audio\\raw\\<archive>\\ (overwritten)"),
    ("封包名或 .bsa/.mod 路径，可多个；默认全部含音频封包", "Archive names or .bsa/.mod paths, several allowed; default: all audio archives"),
    // save
    ("导出 save/ 存档元数据 TOML 到 <工作目录>\\save\\txt\\（覆盖）", "Export save/ metadata TOML to <work dir>\\save\\txt\\ (overwritten)"),
    ("只处理这个存档（文件名，不分大小写），可写多次；默认全部", "Only this save (file name, case-insensitive); may be given several times; default: all"),
    ("同时导出存档 128×96 缩略图 PNG", "Also export 128×96 save thumbnail PNGs"),
    (
        "读取 <工作目录>\\save\\wk\\ 里的 TOML（缺失时从 save\\txt 复制）及可选缩略图回写到 <工作目录>\\save\\out\\",
        "Import TOMLs from <work dir>\\save\\wk\\ (copied from save\\txt if missing) and optional thumbnails to <work dir>\\save\\out\\",
    ),
    // data
    (
        "导出 bsxx.ini / bsxx.cfg / cg.dat / scene.dat 为 TOML 到 <工作目录>\\data\\txt\\（覆盖）",
        "Export bsxx.ini / bsxx.cfg / cg.dat / scene.dat as TOML to <work dir>\\data\\txt\\ (overwritten)",
    ),
    // 值占位名
    ("路径", "PATH"),
    ("版本", "VER"),
];
