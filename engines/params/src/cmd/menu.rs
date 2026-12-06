//! 交互菜单的条目。终端里的提问、编号选择由 vnab-cli 负责；
//! 这里给分组、标题、说明、对应的命令行写法，以及二级选择提问（[`Ask`]）。提问的答案都变成命令行参数，
//! 所以“这一项等于”显示的命令可以照抄；编号后面已经带了参数时不提问。

use vnab_core::engine::{Ask, MenuEntry};
use vnab_core::workplace::{ANALYSIS_EXE, ARCHIVE_OUT, ARCHIVE_UNPACK, Dir, GALLERY, PIC_NEW, PIC_PNG, SAVE_OUT, SCR_OUT, Text};

/// 输出位置（相对工作目录）：`<目录>\<rest>`。
fn at(d: Dir, rest: &str) -> String {
    if rest.is_empty() { d.rel() } else { format!("{}\\{rest}", d.rel()) }
}

/// 菜单提问的列表名（`ParamsGame::menu_choices` 给出）：游戏目录里的 LINK 封包（参数是文件名）。
pub const ARCHIVES: &str = "archives";
/// 菜单提问的列表名：`<工作目录>\archive\unpack` 下的解包目录（参数是目录名）。
pub const UNPACKED: &str = "unpacked";
/// 菜单提问的列表名：游戏目录里的音频包（有才问要不要跳过）。
pub const AUDIO: &str = "audio";

fn pick(prompt: &str, source: &str, multi: bool) -> Ask {
    Ask::Pick { prompt: prompt.to_owned(), source: source.to_owned(), multi, flag: None }
}

/// 是 / 否，默认是；选否时加 `if_no`。
fn yes_no(prompt: &str, if_no: &str) -> Ask {
    Ask::YesNo { prompt: prompt.to_owned(), default: true, if_yes: Vec::new(), if_no: vec![if_no.to_owned()], only_when_all: false, when_any: None }
}

/// 回封时的两项确认：重新压缩、重新加密，默认均为是。
fn pack_asks(e: MenuEntry) -> MenuEntry {
    e.ask(yes_no(
        tr!(
            "原来压缩的条目重新压缩吗？选否则不压缩存储，封包变大但读得快",
            "Recompress originally compressed entries? No = store raw: bigger archive but faster to read"
        ),
        "--no-compress",
    ))
    .ask(yes_no(tr!("原来加密的图片重新加密吗？", "Re-encrypt originally encrypted images?"), "--no-encrypt"))
}

fn item(group: &str, title: &str, out: &str, note: &str, args: &[&str]) -> MenuEntry {
    // 说明：输出位置（相对工作目录）+ 补充说明。
    let mut tail = String::new();
    if !out.is_empty() {
        tail.push_str(&format!("→ {out}"));
    }
    if !note.is_empty() {
        if !tail.is_empty() {
            tail.push_str("  ");
        }
        tail.push_str(&trf!("（{}）", "({})", note));
    }
    MenuEntry { group: group.to_owned(), title: title.to_owned(), note: tail, args: args.iter().map(|s| (*s).to_owned()).collect(), asks: Vec::new() }
}

/// 全部菜单条目（按界面语言现生成）。
pub fn entries() -> Vec<MenuEntry> {
    let overview = tr!("概览", "Overview");
    let arcs = tr!("封包", "Archives");
    let scripts = tr!("脚本", "Scripts");
    let text = tr!("文本", "Text");
    let images = tr!("图片", "Images");
    let saves = tr!("存档", "Saves");
    let pack_note = tr!("可选是否压缩 / 加密", "optional compression / encryption");
    vec![
        item(overview, tr!("游戏信息", "Game info"), "", tr!("版本、封包、脚本与文本数量", "versions, archives, script and text counts"), &["info"]),
        item(overview, tr!("params.dat 概要", "params.dat summary"), "", tr!("版本、尺寸、资源数", "version, size, resource counts"), &["params", "info"]),
        item(arcs, tr!("查看封包内容", "List archive contents"), "", tr!("列出条目、大小、时间", "entries, sizes, times"), &["pak", "list"]).ask(pick(
            tr!("封包", "archive"),
            ARCHIVES,
            false,
        )),
        item(arcs, tr!("解包封包", "Extract archives"), &ARCHIVE_UNPACK.rel(), tr!("可选封包、跳过音频包", "pick archives, skip audio"), &["pak", "extract"])
            .ask(pick(tr!("封包", "archives"), ARCHIVES, true))
            .ask(Ask::YesNo {
                prompt: tr!(
                    "跳过音频包（成员全是 OGG / WAV 的）吗？它们最大最慢，汉化用不到",
                    "Skip the audio archives (all members OGG / WAV)? They are the largest and slowest and not needed for translation"
                )
                .to_owned(),
                default: true,
                if_yes: vec!["--no-audio".to_owned()],
                if_no: Vec::new(),
                only_when_all: true,
                when_any: Some(AUDIO.to_owned()),
            }),
        pack_asks(item(arcs, tr!("回封解包目录", "Repack extracted directories"), &ARCHIVE_OUT.rel(), pack_note, &["pak", "pack"]).ask(pick(
            tr!("解包目录", "extracted directories"),
            UNPACKED,
            true,
        ))),
        item("params", tr!("params.dat 导出 TOML", "Export params.dat to TOML"), &at(Text::Data.txt(), "params.toml"), "", &["params", "export"]),
        item("params", tr!("params.toml 回封", "Repack params.toml"), &at(ARCHIVE_OUT, "params.dat"), "", &["params", "import"]),
        item(
            "params",
            tr!("主程序里写死的数据导出 TOML", "Export data built into the main program to TOML"),
            &ANALYSIS_EXE.rel(),
            tr!("标题、音乐鉴赏按钮，文本窗设置，变量名", "title and music room buttons, text window settings, variable names"),
            &["exe", "export"],
        ),
        item(scripts, tr!("脚本反汇编", "Disassemble scripts"), &at(Text::Scr.txt(), "scr"), "", &["scr", "export"]),
        item(scripts, tr!("脚本回编（只生成 .scr）", "Assemble scripts (.scr only)"), &at(SCR_OUT, "scr"), "", &["scr", "import"]),
        item(scripts, tr!("脚本回编并打包", "Assemble and pack scripts"), &at(ARCHIVE_OUT, "scr.arc"), "", &["scr", "import", "--pack"]),
        item(text, tr!("导出文本", "Export text"), &at(Text::Msg.txt(), "message.txt"), "", &["msg", "export"]),
        item(
            text,
            tr!("回注并回封", "Inject translation and repack"),
            &at(ARCHIVE_OUT, "message.dat"),
            tr!("附带检查报告", "with check report"),
            &["msg", "import"],
        ),
        item(text, tr!("按脚本拆分文本", "Split text by script"), &at(Text::Msg.txt(), tr!("<脚本>.txt", "<script>.txt")), "", &["msg", "split"]),
        item(text, tr!("合并拆分文本", "Merge split text"), &at(Text::Msg.wk(), "message.txt"), "", &["msg", "merge"]),
        item(images, tr!("从游戏导出并转 PNG", "Export from the game and convert to PNG"), &PIC_PNG.rel(), "", &["pic", "export"]),
        item(
            images,
            tr!("fix_finish 里修好的 PNG 转回引擎格式", "Convert the finished PNGs in fix_finish back to the engine format"),
            &PIC_NEW.rel(),
            "",
            &["pic", "convert"],
        ),
        pack_asks(item(images, tr!("用 pic\\new 的图回封", "Repack with the pictures in pic\\new"), &ARCHIVE_OUT.rel(), pack_note, &["pic", "import"])),
        item(images, tr!("CG / 立绘合成", "Compose CGs / sprites"), &GALLERY.rel(), "", &["pic", "compose"]),
        item(
            images,
            tr!("立绘查看器", "Character viewer"),
            "",
            tr!("在新窗口里浏览、换背景、导出立绘与 CG", "browse, change backgrounds and export sprites and CGs in a new window"),
            &["pic", "viewer"],
        ),
        item(saves, tr!("存档概要", "Save summary"), "", tr!("Save、Save_chs 里每个文件一行", "one line per file in Save, Save_chs"), &["save", "info"]),
        item(
            saves,
            tr!("存档导出成 TOML", "Export saves to TOML"),
            &Text::Save.txt().rel(),
            tr!("设置、解锁、已读、存档…", "settings, unlocks, read flags, saves…"),
            &["save", "export"],
        ),
        item(
            saves,
            tr!("改好的 TOML 写回存档", "Write edited TOML back to saves"),
            &SAVE_OUT.rel(),
            tr!("不动游戏目录", "game directory untouched"),
            &["save", "import"],
        ),
        item(
            saves,
            tr!("CG / 回想全部解锁", "Unlock all CGs / recollections"),
            &SAVE_OUT.rel(),
            tr!("加 --read 同时全部标为已读", "add --read to also mark all as read"),
            &["save", "unlock"],
        ),
    ]
}

#[cfg(test)]
mod tests {
    use vnab_core::engine::Ask;

    /// 带提问的菜单项（每种回答都能解析，见 `vnab_kit::cli::check`）。
    #[test]
    fn asked_entries() {
        // 带二级选择提问的四项菜单条目。
        let asked: Vec<_> = super::entries().into_iter().filter(|e| !e.asks.is_empty()).map(|e| e.args.join(" ")).collect();
        assert_eq!(asked, ["pak list", "pak extract", "pak pack", "pic import"]);
        // 解包：只有选了全部时才问跳过音频；回封：两个是否都是选否时加参数。
        let extract = super::entries().into_iter().find(|e| e.args == ["pak", "extract"]).unwrap();
        assert!(
            matches!(&extract.asks[1], Ask::YesNo { only_when_all: true, when_any: Some(w), if_yes, .. } if if_yes == &["--no-audio"] && w == super::AUDIO)
        );
        let pack = super::entries().into_iter().find(|e| e.args == ["pic", "import"]).unwrap();
        let flags: Vec<_> = pack.asks.iter().filter_map(|a| if let Ask::YesNo { if_no, .. } = a { if_no.first().cloned() } else { None }).collect();
        assert_eq!(flags, ["--no-compress", "--no-encrypt"]);
    }
}
