//! `msg`：翻译文本（◇◆ 双行格式，见 [`crate::msg`]）的导出与回注。

use anyhow::Result;
use clap::Subcommand;
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::encoding::Codepage;
use vnab_core::log::{Cat, Line, count, items};
use vnab_core::workplace::Text;

use crate::game::{Game, stem};
use crate::ops::Rebuilt;
use crate::script::Script;
use crate::{assets, fsx, msg};

#[derive(Subcommand)]
pub enum MsgCmd {
    /// 导出翻译文本（◇◆ 双行），写到 <工作目录>\msg\txt\<封包>\<成员>.txt（脚本按源文件路径命名）
    Export {
        /// 封包名或 .ypf 文件，可多个；默认全部封包里的脚本
        arcs: Vec<String>,
        /// 读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为试出来的（全部正文都能解开、和引擎 exe 的双字节字符表匹配的唯一一种）
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，脚本也可以写源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
        /// 只处理这个目录里的成员（封包里的目录或虚拟路径，脚本按源文件路径，不分大小写），可写多次；默认全部
        #[arg(long, value_name = "目录")]
        under: Vec<String>,
    },
    /// msg\wk 里的译文回注进脚本并回封到 <工作目录>\archive\out\（wk 里没有的先从 txt 复制）
    Import {
        /// 封包名或 .ypf 文件，可多个；默认全部
        arcs: Vec<String>,
        /// 原脚本的读取编码，auto 为文本开头写的（导出时用的）
        #[arg(long, value_name = "编码", default_value = "auto")]
        read: String,
        /// 写回编码（默认和读取编码相同）；译成中文一般用 gbk
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

pub fn run(game: &Game, cmd: MsgCmd, task: &Task) -> Result<()> {
    match cmd {
        MsgCmd::Export { arcs, encoding, only, under } => export(game, &arcs, vnab_kit::cli::read_encoding(&encoding)?, &super::Pick { only, under }, task),
        MsgCmd::Import { arcs, read, encoding } => {
            import(game, &arcs, vnab_kit::cli::read_encoding(&read)?, encoding.as_deref().map(Codepage::parse).transpose()?, task)
        }
    }
}

fn export(game: &Game, arcs: &[String], read: Option<Codepage>, only: &super::Pick, task: &Task) -> Result<()> {
    let (mut archives, mut files, mut entries, mut matched) = (0, 0, 0, 0);
    let review = vnab_kit::pairs::Review::default();
    let undecoded = super::Undecoded::default();
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let mut list = super::script_members(game, a, arcs.is_empty(), only)?;
        list.retain(|&i| assets::script_id(&game.assets.member_path(a, i)).is_some());
        if list.is_empty() {
            continue;
        }
        matched += list.len();
        let (s, sources) = (game.scripts_of(a, read)?, game.sources(Some(a))?);
        let out = super::script_files(game, &game.at(Text::Msg.txt()), a, list.iter().copied())?;
        task.stage(&stem(&arc.path), list.len() as u64);
        let done: Vec<Option<usize>> = list
            .into_par_iter()
            .map(|i| {
                let name = game.assets.member_path(a, i);
                let r = task.each(sources.shown(&name), || -> Result<usize> {
                    let id = crate::ops::script_id(&name)?;
                    let script = Script::parse(&arc.read(i)?, s.key)?;
                    let points: Vec<u32> = s.labels_of(id).into_iter().map(|l| l.0).collect();
                    let title = format!("{}\\{name}  {}", arc.name(), s.source(id));
                    // 没有要翻译的东西：不出文件。
                    let Some(text) = msg::export(&script, &s.message(id), &points, title.trim_end())? else { return Ok(0) };
                    fsx::write(out.path(i)?, text.as_bytes())?;
                    undecoded.check(&sources.shown(&name), &text);
                    // 看不出用途的不是句子，不用核对括号。
                    let lines: String = text.lines().filter(|l| !l.contains("◇raw◇")).map(|l| format!("{l}\n")).collect();
                    review.check(&sources.shown(&name), &lines);
                    Ok(text.lines().filter(|l| l.starts_with('◇')).count())
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        let counts: Vec<usize> = done.into_iter().flatten().filter(|n| *n > 0).collect();
        if counts.is_empty() {
            task.end_quiet();
        } else {
            let n = counts.iter().sum::<usize>();
            let (name, scripts) = (stem(&arc.path), super::qty(counts.len(), "脚本", "scripts"));
            let text = trf!("{name}（{scripts}）", "{name} ({scripts})");
            task.end(Line::ok(Cat::Export, text).to(&out.dir, &super::bases(game)).value(if vnab_core::i18n::zh() {
                format!("{} 条", count(n))
            } else {
                items(n, "", "entries")
            }));
            archives += 1;
        }
        files += counts.len();
        entries += counts.iter().sum::<usize>();
    }
    only.ensure_matched(matched)?;
    task.total(Line::ok(
        Cat::Export,
        if vnab_core::i18n::zh() {
            format!("{} · {} · {} 条", super::qty(archives, "封包", "archives"), super::qty(files, "脚本", "scripts"), count(entries))
        } else {
            [super::qty(archives, "封包", "archives"), super::qty(files, "脚本", "scripts"), items(entries, "", "entries")].join(" · ")
        },
    ));
    undecoded.report(game.encoding(read)?, "msg export --encoding", task);
    review.report(task);
    task.summary()
}

fn import(game: &Game, arcs: &[String], read: Option<Codepage>, write: Option<Codepage>, task: &Task) -> Result<()> {
    super::prepare_for(game, &[Text::Msg], arcs, task)?;
    let mut plans = Vec::new();
    let mut notes = Vec::new();
    let mut total_failed = 0usize;
    for a in game.pick(arcs)? {
        task.check()?;
        let arc = game.archive(a)?;
        let mut members = super::script_members(game, a, false, &super::Pick::default())?;
        members.retain(|&i| assets::script_id(&game.assets.member_path(a, i)).is_some());
        let Some(list) = super::script_files(game, &game.at(Text::Msg.wk()), a, members)?.present()? else { continue };
        let sources = game.sources(Some(a))?;
        let mut r = Rebuilt::default();
        let (mut changed, mut failed) = (0, 0);
        let mut used_cp: Option<Codepage> = read;
        task.stage(&stem(&arc.path), list.len() as u64);
        for (i, file) in list {
            task.advance(1);
            let name = game.assets.member_path(a, i);
            let n = task.each(sources.text(&name), || -> Result<usize> {
                let text = fsx::read_text(&file)?;
                let cp = match read {
                    Some(cp) => cp,
                    None => msg::encoding_of(&text)?,
                };
                if let Some(prev) = used_cp {
                    anyhow::ensure!(
                        cp == prev,
                        "{}",
                        trf!("文本是 {} 的，别的文本是 {}，要一样", "the text is {} but the others are {}; they must agree", cp.name(), prev.name())
                    );
                } else {
                    used_cp = Some(cp);
                }
                r.message(&name, &arc.read(i)?, &text, &*game.scripts_of(a, Some(cp))?, write)
            })?;
            match n {
                Some(n) => changed += n,
                None => failed += 1,
            }
        }
        task.end_quiet();
        total_failed += failed;
        if failed == 0 {
            let cp = match used_cp {
                Some(cp) => cp,
                None => game.encoding(read)?,
            };
            let changes = super::finish(arc, r, cp)?;
            plans.push(super::out::plan(game, arc, "msg", changes)?);
            if changed > 0 {
                notes.push((stem(&arc.path), changed));
            }
        }
    }
    super::out::stop_on_failures(total_failed, Cat::Import, task)?;
    for (name, changed) in notes {
        task.put(Line::info(Cat::Import, name).value(if vnab_core::i18n::zh() {
            format!("写回 {} 条译文", count(changed))
        } else {
            format!("wrote {}", items(changed, "", "translated entries"))
        }));
    }
    let mut packs = super::Packs::default();
    for p in super::out::commit_all(game, plans, task)? {
        packs.add(Some(p));
    }
    packs.total(Cat::Import, task);
    task.summary()
}
