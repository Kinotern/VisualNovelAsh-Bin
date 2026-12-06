//! 命令和参数说明的英文（中文写在 clap 的 `///` 注释里）。缺了哪一条，测试 `command_line` 会报出来。

/// 中文说明 → 英文。
pub const ENGLISH: &[(&str, &str)] = &[
    // 值名、分组标题
    ("路径", "PATH"),
    ("输入", "INPUT"),
    ("文件", "FILE"),
    ("封包", "ARCHIVE"),
    ("游戏目录", "GAME_DIR"),
    // 顶层
    (
        "vnab cs —— CatSystem2 引擎资源工具（INT 封包 / HG 图片 / CST 剧本 / KCS 脚本 / 文本 / 立绘）",
        "vnab cs — CatSystem2 engine resource tool (INT archives / HG images / CST scenes / KCS scripts / text / sprites)",
    ),
    (
        "资源浏览器（图形界面）：分栏浏览目录和封包，预览图片 / 动画、播放声音看频谱、看脚本与文本",
        "Resource browser (GUI): browse folders and archives in columns, preview images / animations, play sound with a spectrum, read scripts and text",
    ),
    (
        "起始位置（游戏目录或任意文件夹），可多个；默认 --game 指定的游戏目录",
        "Start locations (game directory or any folder), several allowed; default: the game directory given by --game",
    ),
    ("显示游戏信息：文件名密钥、各封包的成员数与种类", "Show game info: name key, member counts and kinds per archive"),
    ("KIF 封包（.int）：列表、解包、回封、新建、文件名密钥", "KIF archives (.int): list, extract, repack, build, name key"),
    (
        "图片（HG-3 / HG-2）：导出 PNG、修好的 PNG 转回 HG、回封、立绘查看器",
        "Images (HG-3 / HG-2): export PNG, convert finished PNGs back to HG, repack, character viewer",
    ),
    ("封包/成员", "ARCHIVE/MEMBER"),
    ("脚本（CST / KCS / ANM / FES）：反汇编、回编", "Scripts (CST / KCS / ANM / FES): disassemble, assemble"),
    ("剧本文本：导出 ◇◆ 翻译文本、导入译文", "Scene text: export ◇◆ translation text, import translations"),
    ("数据（QDB / SET / cglist / KX2）：导出 TOML、导入回封", "Data (QDB / SET / cglist / KX2): export TOML, import and repack"),
    // int
    ("列出封包成员：名字、大小、偏移", "List archive members: name, size, offset"),
    ("封包名（如 scene.int）或 .int 文件，可多个；默认全部", "Archive names (e.g. scene.int) or .int files, several allowed; default: all"),
    (
        "解包：成员原样解密写出，到 <工作目录>\\archive\\unpack\\<封包名>\\",
        "Extract: decrypt members and write them as is into <work dir>\\archive\\unpack\\<archive>\\",
    ),
    ("封包名或 .int 文件，可多个；默认全部", "Archive names or .int files, several allowed; default: all"),
    ("跳过语音、音效、BGM、影片封包（pcm_*、se、bgm、movie）", "Skip voice, SE, BGM and movie archives (pcm_*, se, bgm, movie)"),
    (
        "回封：用 <工作目录>\\archive\\unpack 里改过的文件替换成员，写到 <工作目录>\\archive\\out\\<封包名>（没改的成员原样保留）",
        "Repack: replace members with changed files from <work dir>\\archive\\unpack, written to <work dir>\\archive\\out\\<archive> (unchanged members are kept as is)",
    ),
    ("封包名，可多个；默认解包目录里有的全部", "Archive names, several allowed; default: all present in the extracted directory"),
    ("新建封包：把一个目录里的全部文件打成 .int", "Build an archive: pack every file of a directory into an .int"),
    ("源目录", "Source directory"),
    ("输出的 .int 文件", "Output .int file"),
    ("不加密（默认按游戏的文件名密钥加密，和原版一样）", "Do not encrypt (by default encrypted with the game's name key, like the original)"),
    (
        "文件名密钥：显示从 exe 取得（或反推出）的密钥；--find 不看 exe，只凭封包内容反推",
        "Name key: show the key taken from the exe (or recovered); --find ignores the exe and recovers it from the archive contents only",
    ),
    ("只凭封包内容签名反推（核对全部封包，唯一才认）", "Recover from the archive content signatures only (checked against every archive, unique match only)"),
    (
        "文件名密钥（十六进制）：游戏 exe 里没有 V_CODE2 资源、或几个 exe 的不同时指定",
        "Name key (hex): needed when the game exe has no V_CODE2 resource, or several executables disagree",
    ),
    ("密钥", "KEY"),
    // pic
    (
        "导出 PNG 到 <工作目录>\\pic\\png\\<封包>\\：单帧图是 <成员>.png，多帧图是 <成员>\\ 目录（每帧一张 + frames.toml）；同时建好 pic 下的 fix_pre、fix_do、fix_finish、new",
        "Export PNG into <work dir>\\pic\\png\\<archive>\\: single-frame images become <member>.png, multi-frame images a <member>\\ folder (one PNG per frame + frames.toml); also creates fix_pre, fix_do, fix_finish and new under pic",
    ),
    (
        "转回引擎格式：<工作目录>\\pic\\fix_finish 里修好的 PNG（名字和 pic\\png 里的一样）按原图无损编码回 HG，写到 pic\\new；不匹配任何成员的报错，一张都不写",
        "Convert back to the engine format: losslessly encode the finished PNGs in <work dir>\\pic\\fix_finish (named as in pic\\png) back to HG against the original, written to pic\\new; anything that matches no member is an error and nothing is written",
    ),
    (
        "只转这些：封包名或 封包/成员，可多个；默认 fix_finish 里的全部",
        "Only these: archive names or archive/member, several allowed; default: everything in fix_finish",
    ),
    (
        "回封：用 <工作目录>\\pic\\new 里的图替换原图，回封到 <工作目录>\\archive\\out\\（和原图一样的不算改动）",
        "Repack: replace the originals with the pictures in <work dir>\\pic\\new and repack into <work dir>\\archive\\out\\ (pictures identical to the original are no change)",
    ),
    (
        "只回封这些：封包名或 封包/成员，可多个；默认 pic\\new 里的全部",
        "Only these: archive names or archive/member, several allowed; default: everything in pic\\new",
    ),
    (
        "封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 HG 图片",
        "Archive names, member names, files or directories, several allowed; default: every HG image in the game's archives",
    ),
    ("立绘查看器（图形界面）；pic\\new 里有汉化图时显示它", "Character viewer (GUI); shows the picture in pic\\new when there is one"),
    ("只看原图（不用 pic\\new 里的汉化图）", "Originals only (ignore the pictures in pic\\new)"),
    // scr / data
    (
        "反汇编：CST 剧本、KCS 脚本、ANM 动画、FES 画面脚本 → 可编辑文本，写到 <工作目录>\\scr\\txt\\<封包名>\\（覆盖）",
        "Disassemble: CST scenes, KCS scripts, ANM animations, FES screen scripts → editable text, written to <work dir>\\scr\\txt\\<archive>\\ (overwritten)",
    ),
    (
        "封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .cst、.kcs、.fes、.anm",
        "Archive names, member names, files or directories, several allowed; default: every .cst, .kcs, .fes and .anm in the game's archives",
    ),
    (
        "回编：读 <工作目录>\\scr\\wk 里改过的文本（没有的先从 scr\\txt 复制），编回原格式，回封到 <工作目录>\\archive\\out\\（没改的原样保留）",
        "Assemble: read the edited text in <work dir>\\scr\\wk (missing files are first copied from scr\\txt), compile it back to the original format and repack into <work dir>\\archive\\out\\ (unchanged files are kept as is)",
    ),
    ("封包名、成员名、文件或目录，可多个；默认同 export", "Archive names, member names, files or directories, several allowed; default: same as export"),
    (
        "字符串的读取编码：auto（默认：逐个试 cp932、gbk、utf-8，几种都解得开时拿游戏自己的数据核对，唯一才认），或任意编码的名字、WHATWG 标签、Windows 代码页号（cp932、gbk、big5、windows-1252、936……）",
        "Read encoding of strings: auto (default: tries cp932, gbk, utf-8; when several decode, checks them against the game's own data; only a unique match is taken), or any encoding name, WHATWG label or Windows code page number (cp932, gbk, big5, windows-1252, 936...)",
    ),
    ("写回编码（默认按文本里写的编码，也就是读取时的编码）", "Write-back encoding (default: the encoding written in the text, i.e. the one used for reading)"),
    (
        "导出 exe 里的宿主函数表（KCS 的 native 编号）：地址、共用、本游戏的用法、作用名 → <工作目录>\\analysis\\natives.toml",
        "Dump the host function tables in the exe (KCS native numbers): address, sharing, use in this game, purpose → <work dir>\\analysis\\natives.toml",
    ),
    (
        "从这个 exe 导出；默认游戏目录里的引擎 exe（几个的表不同时要写明）",
        "Export from this exe; default: the engine exe in the game folder (required when several have different tables)",
    ),
    (
        "导出：QDB 数据库、SET 树、cglist.dat、KX2 网格、CSV → TOML / 表格文本，写到 <工作目录>\\data\\txt\\<封包名>\\（覆盖）",
        "Export: QDB databases, SET trees, cglist.dat, KX2 meshes, CSV → TOML / table text, written to <work dir>\\data\\txt\\<archive>\\ (overwritten)",
    ),
    (
        "封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .qdb、.set、.dat、.kx2、.csv",
        "Archive names, member names, files or directories, several allowed; default: every .qdb, .set, .dat, .kx2 and .csv in the game's archives",
    ),
    (
        "导入：读 <工作目录>\\data\\wk 里改好的文件（没有的先从 data\\txt 复制），转回原格式，回封到 <工作目录>\\archive\\out\\",
        "Import: read the edited files in <work dir>\\data\\wk (missing files are first copied from data\\txt), convert them back to the original format and repack into <work dir>\\archive\\out\\",
    ),
    ("封包名、成员名、文件或目录，可多个；默认同 export", "Archive names, member names, files or directories, several allowed; default: same as export"),
    // msg
    (
        "导出 ◇◆ 双行文本：每个剧本一个文件，写到 <工作目录>\\msg\\txt\\<剧本>.txt（覆盖；几个封包里同名的剧本放进 msg\\txt\\<封包>\\）；没有可翻译文字的剧本不出文件",
        "Export ◇◆ two-line text: one file per scene, written to <work dir>\\msg\\txt\\<scene>.txt (overwritten; scenes whose name occurs in several archives go into msg\\txt\\<archive>\\); scenes with nothing to translate get no file",
    ),
    (
        "封包名、成员名、文件或目录，可多个；默认游戏全部封包里的 .cst",
        "Archive names, member names, files or directories, several allowed; default: every .cst in the game's archives",
    ),
    (
        "剧本的读取编码：auto 是逐个试 cp932、gbk、utf-8，用游戏自己的数据核对，或任意编码的名字、WHATWG 标签、Windows 代码页号",
        "Read encoding of the scenes: auto tries cp932, gbk, utf-8 and checks them against the game's own data, or any encoding name, WHATWG label or Windows code page number",
    ),
    (
        "回注：读 <工作目录>\\msg\\wk 里的 ◆ 行（没有的先从 msg\\txt 复制）写回剧本，回封到 <工作目录>\\archive\\out（有一处不匹配就整个不写）",
        "Inject: write the ◆ lines in <work dir>\\msg\\wk (missing files are first copied from msg\\txt) back into the scenes and repack into <work dir>\\archive\\out (nothing is written if anything does not match)",
    ),
    (
        "剧本的读取编码（同 export），auto 是逐个试 cp932、gbk、utf-8，用游戏自己的数据核对",
        "Read encoding of the scenes (as for export); auto tries cp932, gbk, utf-8 and checks them against the game's own data",
    ),
    (
        "写回编码（任意编码的名字、WHATWG 标签或 Windows 代码页号），默认和读取编码相同；汉化版通常配合改过的 exe 用 gbk，这时回注的剧本都按它重新编码",
        "Write encoding (any encoding name, WHATWG label or Windows code page number), default: same as the read encoding; translations usually use gbk with a patched exe, and then the injected scenes are re-encoded with it",
    ),
    ("编码", "ENCODING"),
    ("存档：导出成可读 TOML、写回", "Saves: export as readable TOML, import"),
    ("存档导出成 TOML，写到 <工作目录>\\save\\txt\\（覆盖）", "Export saves as TOML to <work dir>\\save\\txt\\ (overwritten)"),
    (
        "存档文件或目录，可多个；默认 startup.xml 里写的存档目录里的全部",
        "Save files or folders, several allowed; default: everything in the save folder named in startup.xml",
    ),
    ("这条记录是字符串（编号，嵌套里的写 7/3），可多次", "This record is a string (id; 7/3 inside a nested one); may be repeated"),
    (
        "这条记录是数值变量区（编号=startup.xml <flag> 的区名，如 1024=local0），可多次",
        "This record is a numeric variable block (id=region name of startup.xml <flag>, e.g. 1024=local0); may be repeated",
    ),
    ("这条记录是嵌套容器（编号），可多次", "This record is a nested container (id); may be repeated"),
    ("编号", "ID"),
    ("编号=区名", "ID=REGION"),
    (
        "读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 是逐个试 cp932、gbk、utf-8，用游戏自己的数据核对",
        "Read encoding (auto or any encoding name such as cp932, gbk, utf-8, windows-1252, 936); auto tries cp932, gbk, utf-8 and checks them against the game's own data",
    ),
    (
        "读 <工作目录>\\save\\wk 里改过的 TOML（没有的先从 save\\txt 复制）写回存档，写到 <工作目录>\\save\\out\\",
        "Write the edited TOML in <work dir>\\save\\wk (missing files are first copied from save\\txt) back into saves, to <work dir>\\save\\out\\",
    ),
    (
        "图库：列出立绘 / CG；--render 全部导出到 <工作目录>\\gallery\\{sprite,cg,other}\\",
        "Gallery: list sprites and CG; --render exports all of them to <work dir>\\gallery\\{sprite,cg,other}\\",
    ),
    ("把每张图写成 PNG", "Write every picture as PNG"),
];
