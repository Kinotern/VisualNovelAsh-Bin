//! 命令和参数说明的英文（中文写在 clap 的 `///` 注释里）。缺了哪一条，测试 `command_line` 会报出来。

/// 中文说明 → 英文。
pub const ENGLISH: &[(&str, &str)] = &[
    ("名字", "NAME"),
    // 值名、分组标题
    ("路径", "PATH"),
    ("输入", "INPUT"),
    ("文件", "FILE"),
    ("编码", "ENCODING"),
    ("封包", "ARCHIVE"),
    ("密钥", "KEY"),
    ("版本", "VERSION"),
    ("级别", "LEVEL"),
    ("原图", "ORIG"),
    ("输出目录", "OUT_DIR"),
    // 顶层
    (
        "vnab params —— アトリエかぐや「params 系」引擎资源工具（params.dat / LINK / scr / message.dat / 图片）",
        "vnab params — resource tool for Atelier Kaguya \"params\"-family engines (params.dat / LINK / scr / message.dat / images)",
    ),
    // info
    ("显示游戏信息：各文件版本、封包、脚本与文本数量", "Show game info: file versions, archives, script and text counts"),
    // params
    ("params.dat：导出 TOML、回封", "params.dat: export to TOML, repack"),
    ("导出为 TOML（另存一份 .key.bin 密钥）", "Export to TOML (the key is also saved as .key.bin)"),
    ("params.dat，默认用游戏目录里的", "params.dat, default: the one in the game directory"),
    ("输出 TOML，默认 <工作目录>\\data\\txt\\params.toml", "Output TOML, default <work dir>\\data\\txt\\params.toml"),
    (
        "显示文字（标题、副标题、品牌、版权、默认人名）的编码：任何编码名或代码页号（如 cp932、gbk、utf-8、936）；auto = 逐个试 cp932、gbk、utf-8，解得开的唯一才认。导出默认 auto；回封默认用 TOML 里记下的编码",
        "Encoding of display text (title, subtitle, brand, copyright, default names): any encoding name or code page number (e.g. cp932, gbk, utf-8, 936); auto = try cp932, gbk, utf-8 and take the only one that decodes. Export default auto; repack default is the encoding recorded in the TOML",
    ),
    (
        "文件名、资源名、场景标签等标识符的编码；要和封包、脚本里的名字匹配，一般不改。默认同上",
        "Encoding of identifiers such as file names, resource names and scene labels; must match the names in archives and scripts, usually left alone. Default as above",
    ),
    ("把 TOML 回封成 params.dat", "Repack TOML into params.dat"),
    (
        "TOML，默认 <工作目录>\\data\\wk\\params.toml（工作稿里没有时先从 data\\txt 复制）",
        "TOML, default <work dir>\\data\\wk\\params.toml (copied from data\\txt first when the working copy has none)",
    ),
    ("输出，默认 <工作目录>\\archive\\out\\params.dat", "Output, default <work dir>\\archive\\out\\params.dat"),
    ("显示概要：版本、尺寸、资源数等", "Show a summary: version, size, resource counts, etc."),
    // link
    ("LINK 封包（.arc）：列表、解包、回封", "LINK archives (.arc): list, extract, repack"),
    ("列出封包里的文件", "List the files in an archive"),
    (
        ".arc 的路径；不带目录的名字（如 bgd、bgd.arc）是游戏目录里的封包，当前目录的文件写成 .\\bgd.arc",
        "Path of an .arc; a name without a directory (e.g. bgd, bgd.arc) is the archive in the game directory, a file in the current directory is written .\\bgd.arc",
    ),
    (
        "解包：加密条目用游戏 params.dat 的密钥解密，压缩条目解压，旁边写 _link.toml 清单",
        "Extract: encrypted entries are decrypted with the key from the game's params.dat, compressed entries are decompressed, and a _link.toml manifest is written alongside",
    ),
    (
        ".arc 的路径，可多个；不带目录的名字（如 bgd、bgd.arc）是游戏目录里的封包，当前目录的文件写成 .\\bgd.arc；默认解包游戏目录里全部 .arc",
        "Paths of .arc files, several allowed; a name without a directory (e.g. bgd, bgd.arc) is the archive in the game directory, a file in the current directory is written .\\bgd.arc; default: every .arc in the game directory",
    ),
    ("输出目录，默认 <工作目录>\\archive\\unpack\\<封包名>", "Output directory, default <work dir>\\archive\\unpack\\<archive name>"),
    ("不解密、不解压，原样导出载荷（用于逐字节回封测试）", "Don't decrypt or decompress; export payloads as-is (for byte-exact repack tests)"),
    (
        "跳过音频包（成员全是 OGG / WAV 的封包），它们最大最慢，汉化用不到",
        "Skip audio archives (those whose members are all OGG / WAV): they are the largest and slowest and not needed for translation",
    ),
    (
        "按 _link.toml 回封：没改的压缩条目沿用原数据，改过的重新压缩，加密条目重新加密；清单、文件、原封包不匹配就报错",
        "Repack per _link.toml: unchanged compressed entries reuse the original data, changed ones are recompressed, encrypted entries are re-encrypted; a mismatch between manifest, files and original archive is an error",
    ),
    (
        "解包目录（里面有 _link.toml），可多个；不带目录的名字（如 bgd）是 <工作目录>\\archive\\unpack 里的，当前目录的写成 .\\bgd；默认那里的全部目录",
        "Extracted directories (containing _link.toml), several allowed; a name without a directory (e.g. bgd) is the one in <work dir>\\archive\\unpack, one in the current directory is written .\\bgd; default: every folder there",
    ),
    (
        "输出 .arc（只回封一个目录时可用），默认 <工作目录>\\archive\\out\\<目录名>.arc",
        "Output .arc (only when repacking a single directory), default <work dir>\\archive\\out\\<dir name>.arc",
    ),
    (
        "不压缩：原来压缩的条目改为不压缩存储（封包变大，游戏读得更快）",
        "Don't compress: originally compressed entries are stored raw (bigger archive, faster loading in game)",
    ),
    ("不加密：原来加密的图片改为不加密存放", "Don't encrypt: originally encrypted images are stored unencrypted"),
    (
        "封包不完整（被截断）时，也解出前面完整的成员；这样解出的目录不能回封",
        "For an incomplete (truncated) archive, extract the complete members before the break; such a directory cannot be repacked",
    ),
    (
        "不沿用原封包里的压缩数据，压缩条目全部重新压缩（原封包没有了或换过时用）",
        "Do not reuse compressed data of the original archive; recompress every compressed entry (when the original is gone or was replaced)",
    ),
    (
        "把目录里清单没有的文件追加进封包，flags 用这个值（1 LZSS、2 BMR、4 图片加密，相加）；不给时有这样的文件就报错",
        "Append files that the manifest does not list, with these flags (1 LZSS, 2 BMR, 4 image encryption, added up); without it such files are an error",
    ),
    (
        "目录里没有 _link.toml 时打成新的封包：LINK 版本（3～6）；要同时给 --arc-name、--arc-flags、--add-flags",
        "Build a new archive from a directory without _link.toml: LINK version (3-6); needs --arc-name, --arc-flags and --add-flags",
    ),
    (
        "新封包头里的名字（ASCII；LINK3～5 正好 3 字节；LINK6 为封包名）",
        "Name in the new archive's header (ASCII; exactly 3 bytes for LINK3-5; archive name for LINK6)",
    ),
    ("新封包头里的 flags", "Flags in the new archive's header"),
    // scr
    ("脚本（.scr）：反汇编、回编", "Scripts (.scr): disassemble, assemble"),
    (
        "反汇编：每个脚本一个 .txt（指令带语义名，资源/变量写名字，文本指令上方有原文注释）",
        "Disassemble: one .txt per script (instructions with semantic names, resources / variables by name, original text as a comment above text instructions)",
    ),
    ("scr.arc、.scr 文件或装 .scr 的目录；默认游戏目录的 scr.arc", "scr.arc, .scr files or a directory of .scr; default: scr.arc in the game directory"),
    ("输出目录，默认 <工作目录>\\scr\\txt\\scr", "Output directory, default <work dir>\\scr\\txt\\scr"),
    (
        "标题文本（title 指令）的编码；默认 auto：每个脚本试 cp932、gbk、utf-8，几种都解得开时取和 message.dat 一样的",
        "Encoding of title text (title instruction); default auto: tried per script (cp932, gbk, utf-8); when several decode, the one message.dat uses",
    ),
    (
        "只反汇编这些脚本（条目名，如 a01.scr，可多个；不分大小写，可不带扩展名）",
        "Only disassemble these scripts (entry names such as a01.scr, several allowed; case-insensitive, extension optional)",
    ),
    (
        "注释里原文的来源 message.dat，默认游戏目录的；写 none 不加注释",
        "message.dat for the original-text comments, default: the game directory's; none = no comments",
    ),
    (
        "注释里 message.dat 的编码；auto = 试出来的（用 params.dat 核对）",
        "Encoding of message.dat used in comments; auto = probed (checked against params.dat)",
    ),
    ("回编：.txt → .scr；加 --pack 直接生成新的 scr.arc", "Assemble: .txt → .scr; with --pack, build a new scr.arc directly"),
    (
        ".txt 文件或目录，默认 <工作目录>\\scr\\wk\\scr（工作稿里没有的先从 scr\\txt\\scr 复制）",
        ".txt file or directory, default <work dir>\\scr\\wk\\scr (files missing from the working copy are copied from scr\\txt\\scr first)",
    ),
    ("输出目录，默认 <工作目录>\\scr\\out\\scr", "Output directory, default <work dir>\\scr\\out\\scr"),
    (
        "以游戏目录的 scr.arc 为模板，把回编结果替换进去，输出新的封包（默认 <工作目录>\\archive\\out\\scr.arc）",
        "Use the game directory's scr.arc as a template, replace the assembled scripts in it and write a new archive (default <work dir>\\archive\\out\\scr.arc)",
    ),
    (
        "强制按这个编码回编 title 等文本（任何编码名或代码页号，如 cp932、gbk、utf-8、936），忽略 txt 里的 .encoding 行",
        "Force this encoding for title and other text (any encoding name or code page number, e.g. cp932, gbk, utf-8, 936), ignoring the .encoding line in the txt",
    ),
    // msg
    ("文本（message.dat）：导出 ◇◆ 文本、导入译文、按脚本拆分 / 合并", "Text (message.dat): export ◇◆ text, import translations, split / merge by script"),
    ("导出 ◇◆ 文本", "Export ◇◆ text"),
    ("message.dat，默认游戏目录的", "message.dat, default: the game directory's"),
    ("输出，默认 <工作目录>\\msg\\txt\\message.txt", "Output, default <work dir>\\msg\\txt\\message.txt"),
    (
        "message.dat 的编码（任何编码名或代码页号，如 cp932、gbk、utf-8、936；auto = 试出来的）；不写时用 ini 配置段的，再没有就试：cp932、gbk、utf-8 里解得开的，几种都解得开时用 params.dat 里的名字核对",
        "Encoding of message.dat (any encoding name or code page number, e.g. cp932, gbk, utf-8, 936; auto = probed); if omitted, the ini config section's, otherwise probed: the one of cp932, gbk, utf-8 that decodes, checked against the names in params.dat when several do",
    ),
    (
        "文本配置 ini（检查、占位符、编码、加密），默认 <工作目录>\\cfg\\wk\\message_config.ini（工作稿里没有时从 cfg\\txt 复制，那里也没有就先在 cfg\\txt 写出内置默认）",
        "Text config ini (checks, placeholders, encodings, encryption), default <work dir>\\cfg\\wk\\message_config.ini (copied from cfg\\txt when the working copy has none; when that has none either, the built-in defaults are written to cfg\\txt first)",
    ),
    ("不按脚本标注（不读 scr.arc）", "Do not annotate by script (scr.arc is not read)"),
    ("不做分支交换和检查，只做纯文本往返", "Skip branch swapping and checks; plain text round trip only"),
    ("导入译文，生成新的 message.dat（附带检查报告）", "Import translations and build a new message.dat (with a check report)"),
    (
        "译文，默认 <工作目录>\\msg\\wk\\message.txt（工作稿里没有时先从 msg\\txt 复制）",
        "Translation, default <work dir>\\msg\\wk\\message.txt (copied from msg\\txt first when the working copy has none)",
    ),
    ("原版 message.dat，默认游戏目录的", "Original message.dat, default: the game directory's"),
    ("输出，默认 <工作目录>\\archive\\out\\message.dat", "Output, default <work dir>\\archive\\out\\message.dat"),
    (
        "原版的编码（auto = 试出来的）；不写时用 ini 配置段的，再没有就试：cp932、gbk、utf-8 里解得开的，几种都解得开时用 params.dat 里的名字核对",
        "Encoding of the original (auto = probed); if omitted, the ini config section's, otherwise probed: the one of cp932, gbk, utf-8 that decodes, checked against the names in params.dat when several do",
    ),
    (
        "写入的编码；不写时用 ini 配置段的，再没有就和读取编码一样",
        "Output encoding; if omitted, the ini config section's, otherwise the same as the input encoding",
    ),
    ("不加密（不写时按 ini，ini 没写就照原文件）", "Don't encrypt (if omitted, per ini; if the ini does not say, as in the original file)"),
    ("加密密钥（十六进制，如 FF）", "Encryption key (hex, e.g. FF)"),
    (
        "按脚本拆分：每个脚本一个文件，共用的放 _shared.txt（需要游戏目录的 scr.arc）",
        "Split by script: one file per script, shared lines go to _shared.txt (needs scr.arc in the game directory)",
    ),
    ("输出目录，默认 <工作目录>\\msg\\txt", "Output directory, default <work dir>\\msg\\txt"),
    ("输出，默认 <工作目录>\\msg\\wk\\message.txt", "Output, default <work dir>\\msg\\wk\\message.txt"),
    ("把拆分目录里的译文合并回整份文本", "Merge the translations in the split directory back into one text"),
    (
        "拆分目录，默认 <工作目录>\\msg\\wk（工作稿里没有的先从 msg\\txt 复制）",
        "Split directory, default <work dir>\\msg\\wk (files missing from the working copy are copied from msg\\txt first)",
    ),
    ("底本，默认 <拆分目录>\\_base_message.txt", "Base text, default <split dir>\\_base_message.txt"),
    // pic
    ("图片：导出 PNG、转回引擎格式、回封，图库、合成、查看器", "Images: export PNG, convert back to the engine format, repack, gallery, compose, viewer"),
    (
        "从游戏封包导出图片（看成员的文件头），转成 PNG 写到 pic\\png\\<封包>\\<成员>.png（动画是 <成员>\\ 目录，每帧一张）",
        "Export images from the game archives (recognised by file header) as PNG to pic\\png\\<archive>\\<member>.png (an animation is a <member>\\ folder, one PNG per frame)",
    ),
    (
        "只导出这些封包（游戏目录里的名字，或带目录的路径），默认全部",
        "Only export these archives (names in the game directory, or paths with a directory), default: all",
    ),
    ("PNG 压缩：fast（快，默认）或 best（文件小）", "PNG compression: fast (default) or best (smaller files)"),
    (
        "只导出这些成员（条目名，如 bg01a.bmp，可多个；不分大小写，可不带扩展名）；要和单个封包一起用",
        "Only export these members (entry names such as bg01a.bmp, several allowed; case-insensitive, extension optional); needs a single archive",
    ),
    (
        "转回引擎格式：pic\\fix_finish 里修好的 PNG 按原成员的格式写到 pic\\new（不匹配任何成员的报错）",
        "Convert back to the engine format: the finished PNGs in pic\\fix_finish are written to pic\\new in the format of their original members (PNGs that match no member are an error)",
    ),
    ("只转这些封包，默认 pic\\fix_finish 里有图的全部", "Only convert these archives, default: every one with pictures in pic\\fix_finish"),
    (
        "只转这些图（`封包/成员`，如 bgd/bg01a.bmp，可多个；不分大小写）",
        "Only convert these pictures (`archive/member` such as bgd/bg01a.bmp, several allowed; case-insensitive)",
    ),
    (
        "回封：以游戏原封包为模板，把 pic\\new 里的图换进去，写到 archive\\out",
        "Repack: using the game's original archives as templates, replace the pictures from pic\\new and write to archive\\out",
    ),
    ("只打这些封包，默认 pic\\new 里有图的全部", "Only pack these archives, default: every one with pictures in pic\\new"),
    (
        "CG / 立绘合成：按 params.dat 的 Pattern 叠图层，输出到 <工作目录>\\gallery\\{sprite,cg,other}（不用先导出图片）",
        "CG / sprite composition: stack layers per the params.dat Pattern, output to <work dir>\\gallery\\{sprite,cg,other} (no image export needed)",
    ),
    (
        "输出目录（全部写在这里），默认按种类分到 <工作目录>\\gallery\\{sprite,cg,other}",
        "Output directory (everything goes there), default: by kind into <work dir>\\gallery\\{sprite,cg,other}",
    ),
    ("只用原图（默认 pic\\new 里有汉化图时用它）", "Use original images only (by default the translated pictures in pic\\new are used)"),
    (
        "立绘查看器：在 vnab 的图形界面里浏览立绘与 CG 合成结果、换背景、看动画、导出 PNG（不用先导出图片；命令不等窗口关闭）",
        "Character viewer: browse composed sprites and CGs in the vnab GUI, change the background, play animations, export PNG (no image export needed; the command does not wait for the window)",
    ),
    // save
    (
        "存档与系统数据（Save / Save_chs）：概要、导出 TOML、写回、全解锁",
        "Saves and system data (Save / Save_chs): summary, export TOML, write back, unlock all",
    ),
    // exe
    ("主程序（Start.exe）里写死的数据：静态提取、导出 TOML", "Data built into the main program (Start.exe): static extraction, export to TOML"),
    (
        "从主程序（Start.exe 等，原版和汉化版都读，内容必须一样）静态提取写死的数据，导出 TOML",
        "Statically extract the data built into the main program (Start.exe etc.; the original and translated programs are both read and must agree) and export it to TOML",
    ),
    ("输出 TOML，默认 <工作目录>\\analysis\\exe.toml", "Output TOML, default <work dir>\\analysis\\exe.toml"),
    ("概要：每个存档文件的内容一行（解锁数、已读数、存档的台词与位置…）", "Summary: one line per save file (unlocks, read count, saved lines and locations…)"),
    ("文件或目录，可多个；默认游戏目录的 Save 和 Save_chs", "Files or directories, several allowed; default: Save and Save_chs in the game directory"),
    (
        "存档里字符串的编码（任何编码名或代码页号）；不写或 auto = 每个文件试 cp932、gbk、utf-8，几种都解得开时看字符串是不是原样出现在 message.dat 里",
        "Encoding of strings in the saves (any encoding name or code page number); if omitted or auto, probed per file (cp932, gbk, utf-8); when several decode, the strings must appear as-is in message.dat",
    ),
    ("导出成可读 TOML，默认到 <工作目录>\\save\\txt\\<存档目录名>\\", "Export to readable TOML, default into <work dir>\\save\\txt\\<save dir name>\\"),
    (
        "输出目录；来源不止一个文件夹时在其下按存档目录名分子目录",
        "Output directory; with more than one source folder, one subdirectory per save directory name",
    ),
    (
        "把改好的 TOML 写回存档，默认到 <工作目录>\\save\\out\\<存档目录名>\\（不动游戏目录）",
        "Write edited TOML back to save files, default into <work dir>\\save\\out\\<save dir name>\\ (the game directory is not touched)",
    ),
    (
        "TOML 文件或目录，可多个；默认 <工作目录>\\save\\wk 下全部（工作稿里没有的先从 save\\txt 复制）",
        "TOML files or directories, several allowed; default: everything under <work dir>\\save\\wk (files missing from the working copy are copied from save\\txt first)",
    ),
    (
        "强制按这个编码写字符串（任何编码名或代码页号，如 cp932、gbk、utf-8、936），默认按 TOML 里 [file] encoding（即导出时的编码）",
        "Force this encoding for strings (any encoding name or code page number, e.g. cp932, gbk, utf-8, 936); default: [file] encoding in the TOML (the encoding at export)",
    ),
    (
        "secret.ini 全部解锁（CG 鉴赏、回想），默认写到 <工作目录>\\save\\out\\<存档目录名>\\",
        "Unlock everything in secret.ini (CG gallery, recollections), written by default to <work dir>\\save\\out\\<save dir name>\\",
    ),
    (
        "secret.ini（或所在目录），可多个；默认游戏目录 Save、Save_chs 里的",
        "secret.ini (or its directory), several allowed; default: the ones in Save, Save_chs of the game directory",
    ),
    ("同时把 unread.ini 全部标成已读（跳过时不再停在“未读”）", "Also mark everything in unread.ini as read (skipping no longer stops at \"unread\")"),
    (
        "图库：列出立绘 / CG；--render 全部导出到 <工作目录>\\gallery\\{sprite,cg,other}",
        "Gallery: list sprites and CG; --render exports all of them to <work dir>\\gallery\\{sprite,cg,other}",
    ),
    ("把每张图写成 PNG", "Write every picture as PNG"),
];
