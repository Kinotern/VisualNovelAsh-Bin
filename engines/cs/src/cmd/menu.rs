//! 交互菜单的条目。菜单本身由 vnab-cli 绘制，这里只提供条目：
//! 分组、标题、说明（输出位置与补充）、对应的命令参数。

use vnab_core::engine::{Ask, MenuEntry};
use vnab_core::workplace::{ANALYSIS_NATIVES, ARCHIVE_OUT, ARCHIVE_UNPACK, PIC_NEW, PIC_PNG, Text};

/// 菜单提问的列表名（[`crate::browse::CsGame`] 的 `menu_choices` 给出）：游戏目录里的 KIF 封包。
pub const ARCHIVES: &str = "archives";

fn pick_archives(multi: bool) -> Ask {
    Ask::Pick { prompt: tr!("封包", "archives").to_owned(), source: ARCHIVES.to_owned(), multi, flag: None }
}

fn entry(group: &str, title: &str, out: &str, note: &str, args: &[&str]) -> MenuEntry {
    let out = if out.is_empty() { String::new() } else { format!("workplace\\{out}") };
    let note = match (out.is_empty(), note.is_empty()) {
        (true, _) => note.to_owned(),
        (false, true) => format!("→ {out}"),
        (false, false) => format!("→ {out}  {}", trf!("（{}）", "({})", note)),
    };
    MenuEntry { group: group.to_owned(), title: title.to_owned(), note, args: args.iter().map(|s| (*s).to_owned()).collect(), asks: Vec::new() }
}

/// 全部菜单条目（按界面语言）。
pub fn entries() -> Vec<MenuEntry> {
    let overview = tr!("概览", "Overview");
    let arcs = tr!("封包", "Archives");
    let scripts = tr!("脚本与文本", "Scripts and text");
    let images = tr!("图片", "Images");
    let data = tr!("数据", "Data");
    vec![
        entry(overview, tr!("游戏信息", "Game info"), "", tr!("文件名密钥、各封包成员数", "name key, members per archive"), &["info"]),
        entry(arcs, tr!("查看封包内容", "List archive contents"), "", tr!("成员、大小、偏移", "members, sizes, offsets"), &["pak", "list"])
            .ask(pick_archives(false)),
        entry(
            arcs,
            tr!("解包封包", "Extract archives"),
            &ARCHIVE_UNPACK.rel(),
            tr!("可选封包，回车 = 全部", "pick archives, Enter = all"),
            &["pak", "extract"],
        )
        .ask(pick_archives(true)),
        entry(
            arcs,
            tr!("回封解包目录", "Repack extracted directories"),
            &ARCHIVE_OUT.rel(),
            tr!("只换改过的成员", "only changed members are replaced"),
            &["pak", "pack"],
        ),
        entry(scripts, tr!("脚本反汇编", "Disassemble scripts"), &Text::Scr.txt().rel(), "CST / KCS / ANM / FES", &["scr", "export"]),
        entry(scripts, tr!("脚本回编并回封", "Assemble and pack scripts"), &ARCHIVE_OUT.rel(), tr!("读 scr\\wk", "reads scr\\wk"), &["scr", "import"]),
        entry(
            scripts,
            tr!("导出双行文本", "Export two-line text"),
            tr!("msg\\txt\\<剧本>.txt", "msg\\txt\\<scene>.txt"),
            tr!("每个剧本一个", "one per scene"),
            &["msg", "export"],
        ),
        entry(scripts, tr!("译文回注并回封", "Inject translation and repack"), &ARCHIVE_OUT.rel(), tr!("读 msg\\wk", "reads msg\\wk"), &["msg", "import"]),
        entry(scripts, tr!("导出宿主函数表", "Export host function tables"), &ANALYSIS_NATIVES.rel(), "", &["scr", "natives"]),
        entry(
            images,
            tr!("图片导出 PNG", "Export images to PNG"),
            &PIC_PNG.rel(),
            tr!("多帧图带 frames.toml", "multi-frame images get frames.toml"),
            &["pic", "export"],
        ),
        entry(
            images,
            tr!("修好的 PNG 转回 HG", "Convert finished PNGs back to HG"),
            &PIC_NEW.rel(),
            tr!("读 pic\\fix_finish", "reads pic\\fix_finish"),
            &["pic", "convert"],
        ),
        entry(images, tr!("用 pic\\new 的图回封", "Repack with the pictures in pic\\new"), &ARCHIVE_OUT.rel(), "", &["pic", "import"]),
        entry(
            images,
            tr!("立绘查看器", "Character viewer"),
            "",
            tr!("在图形界面里打开（vnab gui --viewer），导出到 gallery", "opens in the GUI (vnab gui --viewer); exports go to gallery"),
            &["pic", "viewer"],
        ),
        entry(data, tr!("数据导出", "Export data"), &Text::Data.txt().rel(), "QDB / SET / cglist / KX2 / CSV", &["data", "export"]),
        entry(data, tr!("数据导入并回封", "Import data and pack"), &ARCHIVE_OUT.rel(), tr!("读 data\\wk", "reads data\\wk"), &["data", "import"]),
    ]
}

#[cfg(test)]
mod tests {
    /// 带提问的菜单项（每种回答都能解析，见 `vnab_kit::cli::check`）。
    #[test]
    fn asked_entries() {
        // 带提问的：查看封包内容（选一个）、解包（选几个）。
        let asked: Vec<_> = super::entries().into_iter().filter(|e| !e.asks.is_empty()).map(|e| e.args.join(" ")).collect();
        assert_eq!(asked, ["pak list", "pak extract"]);
    }
}
