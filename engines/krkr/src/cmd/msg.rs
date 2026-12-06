//! `msg`：翻译文本（◇◆ 双行格式，见 [`crate::msg`]）的导出与回注。

use std::sync::atomic::{AtomicUsize, Ordering};

use anyhow::Result;
use clap::Subcommand;
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::encoding::Codepage;
use vnab_core::log::{Cat, Line, count};
use vnab_core::workplace::Text;

use crate::fsx;
use crate::game::{Game, ext_of};
use crate::msg::Source;
use crate::ops::{Kind, detect_member};
use crate::xp3::Archive;

#[derive(Subcommand)]
pub enum MsgCmd {
    /// 导出翻译文本（◇◆ 双行），写到 <工作目录>\msg\txt\<封包>\<成员>.txt
    Export {
        /// 封包名或封包文件，可多个；默认全部封包里的剧本
        arcs: Vec<String>,
        /// 读取编码（auto 或任一编码名，如 cp932、gbk、utf-8、windows-1252、936），auto 为自动判断
        #[arg(long, value_name = "编码", default_value = "auto")]
        encoding: String,
        /// 只处理这个成员（成员名，不分大小写；以 / 结尾的是文件夹，它下面的全部成员），可写多次；默认全部
        #[arg(long, value_name = "成员")]
        only: Vec<String>,
    },
    /// 工作稿 <工作目录>\msg\wk 里的译文回注进剧本并回封到 <工作目录>\archive\out\（wk 里没有的先从 msg\txt 复制）
    Import {
        /// 封包名或封包文件，可多个；默认全部
        arcs: Vec<String>,
        /// 原剧本的读取编码，auto 为自动判断
        #[arg(long, value_name = "编码", default_value = "auto")]
        read: String,
        /// 写回编码，只用于本来不是 Unicode 的剧本（默认和原来相同）；译成中文一般用 gbk
        #[arg(long, value_name = "编码")]
        encoding: Option<String>,
    },
}

pub fn run(game: &Game, cmd: MsgCmd, task: &Task) -> Result<()> {
    match cmd {
        MsgCmd::Export { arcs, encoding, only } => export(game, &arcs, vnab_kit::cli::read_encoding(&encoding)?, &only, task),
        MsgCmd::Import { arcs, read, encoding } => {
            import(game, &arcs, vnab_kit::cli::read_encoding(&read)?, encoding.as_deref().map(Codepage::parse).transpose()?, task)
        }
    }
}

/// 明确不属于剧本的扩展名（非剧本 PSB / 图像 / 音视频 / 字体 / 配置与清单），无需读取或解压成员内容。
/// `.scn`、`.psb`、`.ks` 与无扩展名成员（如未还原的 64 位 Hxv4 哈希）仍按内容头判定。
fn skip_ext(ext: &str) -> bool {
    matches!(
        ext,
        "pimg"
            | "dpak"
            | "pbd"
            | "mtn"
            | "png"
            | "apng"
            | "jpg"
            | "jpeg"
            | "bmp"
            | "gif"
            | "webp"
            | "tlg"
            | "tif"
            | "tiff"
            | "tga"
            | "dds"
            | "qoi"
            | "psd"
            | "ktx"
            | "ico"
            | "cur"
            | "ani"
            | "ogg"
            | "opus"
            | "wav"
            | "mp3"
            | "flac"
            | "wma"
            | "m4a"
            | "aac"
            | "mpg"
            | "mpeg"
            | "wmv"
            | "mp4"
            | "avi"
            | "mkv"
            | "webm"
            | "ogv"
            | "amv"
            | "otf"
            | "ttf"
            | "ttc"
            | "woff"
            | "woff2"
            | "tft"
            | "tjs"
            | "sli"
            | "dref"
            | "sinfo"
            | "stand"
            | "stage"
            | "ini"
            | "csv"
            | "func"
            | "asd"
            | "sig"
            | "cf"
            | "cfu"
    )
}

/// 可能是剧本（看扩展名和开头）。
fn candidate(arc: &Archive, i: usize, name: &str) -> Result<bool> {
    let ext = ext_of(name);
    if skip_ext(&ext) {
        return Ok(false);
    }
    Ok(match detect_member(name, &arc.head(i, 64)?) {
        Kind::Psb => true,
        Kind::Text => ext == "ks",
        _ => false,
    })
}

fn export(game: &Game, arcs: &[String], read: Option<Codepage>, only: &[String], task: &Task) -> Result<()> {
    let (mut archives, mut files, mut entries) = (0, 0, 0);
    let review = vnab_kit::pairs::Review::default();
    // 解不出的字节：(文件, 处数, 编码)。
    let undecoded = std::sync::Mutex::new(Vec::<(String, usize, String)>::new());
    let picked = game.pick(arcs)?;
    let live = super::live(arcs, only);
    super::check_only(game, &picked, only, live)?;
    for a in picked {
        task.check()?;
        let arc = game.archive(a)?;
        let list = super::members(game, a, only, live)?;
        if list.is_empty() || !super::readable(arc, task)? {
            continue;
        }
        let dir = super::out_dir(game, Text::Msg.txt(), arc);
        let paths: Vec<(String, std::path::PathBuf)> =
            list.iter().map(|&i| Ok((arc.entry(i)?.name.clone(), super::text_path(&dir, &arc.entry(i)?.name)?))).collect::<Result<_>>()?;
        if let Err(e) = super::unique_paths(paths.iter().map(|(n, p)| (n.as_str(), p.as_path()))) {
            task.item_failed(arc.name(), &e)?;
            continue;
        }
        // 若本封包待导出成员含 `.ks` 候选，在进入 `into_par_iter()` 前预热一次 `world`，
        // 避免多线程冷缓存竞争同一缓存锁，并让构建过程及时响应 `task` 取消。
        if list.iter().any(|&i| arc.entry(i).is_ok_and(|e| ext_of(&e.name) == "ks" && candidate(arc, i, &e.name).unwrap_or(false))) {
            game.world_task(task)?;
        }
        task.stage(&arc.name(), list.len() as u64);
        let done: Vec<Option<usize>> = list
            .into_par_iter()
            .map(|i| {
                let name = arc.entry(i).map(|e| e.name.clone()).unwrap_or_default();
                let r = task.each(&name, || -> Result<usize> {
                    if !candidate(arc, i, &name)? {
                        return Ok(0);
                    }
                    let Some(source) = Source::open(&name, &arc.read(i)?, read, &|| game.world_task(task))? else { return Ok(0) };
                    if let Source::Ks { text: t, .. } = &source
                        && t.lossy
                    {
                        let cp = match t.kind {
                            crate::text::Kind::Plain(cp) => cp,
                            crate::text::Kind::Utf8 => Codepage::Utf8,
                            _ => Codepage::Utf16Le,
                        };
                        let n = vnab_core::encoding::undecodable(&t.text, cp).len().max(1);
                        undecoded.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((name.clone(), n, cp.name().to_owned()));
                    }
                    // 没有要翻译的东西：不出文件。
                    let Some(text) = source.export(&format!("{}\\{name}", arc.name())) else { return Ok(0) };
                    fsx::write(&super::text_path(&dir, &name)?, text.as_bytes())?;
                    review.check(&name, &text);
                    Ok(text.lines().filter(|l| l.starts_with('◇')).count())
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        let counts: Vec<usize> = done.into_iter().flatten().filter(|n| *n > 0).collect();
        let n: usize = counts.iter().sum();
        if counts.is_empty() {
            task.end_quiet();
        } else {
            let w = vnab_core::log::noun(n, "entries");
            let val = trf!("{} · {} 条", "{} · {} {w}", super::qty(counts.len(), "剧本", "scripts"), count(n));
            task.end(Line::ok(Cat::Export, super::label(game, arc)).to(&dir, &game.bases()).value(val));
            archives += 1;
        }
        files += counts.len();
        entries += n;
    }
    let w = vnab_core::log::noun(entries, "entries");
    let text = trf!("{} · {} 条", "{} · {} {w}", super::archives_and(archives, files, ("剧本", "scripts")), count(entries));
    review.report(task);
    report_undecoded(undecoded.into_inner().unwrap_or_else(std::sync::PoisonError::into_inner), task);
    super::put_total(task, Line::ok(Cat::Export, text));
    task.summary()
}

/// 编码警告。.ks 写回（`text::encode` → `vnab_core::encoding::encode`）时，写回编码不变就把 `{\xHH}` 还原成原字节；
/// 换写回编码时 `encoding::recode` 遇到它们报错：[`Back::SameEncoding`]。
fn report_undecoded(mut list: Vec<(String, usize, String)>, task: &Task) {
    list.sort();
    let mut kinds: Vec<String> = list.iter().map(|x| x.2.clone()).collect();
    kinds.dedup();
    for kind in kinds {
        let mine: Vec<&(String, usize, String)> = list.iter().filter(|x| x.2 == kind).collect();
        let n = mine.iter().map(|x| x.1).sum();
        let detail: Vec<String> = mine.iter().map(|(f, k, _)| trf!("{f} — {} 处", "{f} — {}", count(*k))).collect();
        vnab_kit::cli::undecodable(task, n, &kind, vnab_kit::cli::Back::SameEncoding, "msg export --encoding", &detail);
    }
}

fn import(game: &Game, arcs: &[String], read: Option<Codepage>, write: Option<Codepage>, task: &Task) -> Result<()> {
    let count = AtomicUsize::new(0);
    let files = |name: &str, dir: &std::path::Path| Ok(vec![super::text_path(dir, name)?]);
    let wk = super::prepare_wk(game, arcs, Text::Msg, task)?;
    let done = super::rebuild(game, arcs, &wk, task, files, |arc, i, name, dir| {
        let file = super::text_path(dir, name)?;
        let Some(raw) = super::read_changed(&file)? else { return Ok(None) };
        if !candidate(arc, i, name)? {
            return Ok(None);
        }
        let Some(source) = Source::open(name, &arc.read(i)?, read, &|| game.world_task(task))? else { return Ok(None) };
        let text = super::exact_text(&file, raw)?;
        // 没改的文件不动（哪怕写回编码不同：只有译了的剧本才换编码）。
        Ok(source.import(&text, write)?.map(|(b, n)| {
            count.fetch_add(n, Ordering::Relaxed);
            b
        }))
    })?;
    let n = count.into_inner();
    let w = vnab_core::log::noun(n, "entries");
    let text = trf!(
        "{}，更新 {}，回注 {} 条译文",
        "{}, {} updated, {} translated {w}",
        super::qty(done.archives, "封包", "archives"),
        super::qty(done.members, "成员", "members"),
        vnab_core::log::count(n)
    );
    super::put_total(task, Line::ok(Cat::Import, text));
    task.summary()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::Scheme;
    use crate::psb::{Psb, Value};
    use crate::xp3::tests::create;

    fn scn_bytes(line: &str) -> Vec<u8> {
        let raw = format!(r#"{{ scenes: [{{ label: "*a", version: 1.0d, texts: [["甲", [[null, "{line}", {}]]]] }}] }}"#, line.chars().count());
        Psb::new(3, Value::from_text(&raw).unwrap()).build().unwrap()
    }

    fn pimg_bytes() -> Vec<u8> {
        Psb::new(3, Value::from_text(r#"{ width: 10, height: 10, layers: [] }"#).unwrap()).build().unwrap()
    }

    #[test]
    fn candidate_skips_non_script_psb_and_keeps_extensionless_scn() {
        let t = crate::samples::TempDir::new("msg_candidate");
        let scn = scn_bytes("测试正文");
        let pimg = pimg_bytes();
        let hex = "56BC1945F386637D9FFFA64566A0720B77669DC5785730BB283656F9AECF629F";
        let ks = b"hello[p]\r\n";
        let path = t.0.join("data.xp3");
        create(
            &[
                ("ev/a.pimg", pimg.as_slice(), false),
                ("ev/b.dpak", pimg.as_slice(), false),
                ("ev/c.pbd", pimg.as_slice(), false),
                ("ev/d.mtn", pimg.as_slice(), false),
                ("voice/v.ogg", b"OggS".as_slice(), false),
                ("scn/a.txt.scn", scn.as_slice(), false),
                (hex, scn.as_slice(), false),
                ("scn/b.ks", ks.as_slice(), false),
            ],
            &Scheme::Plain,
            &path,
        );
        let arc = Archive::open(&path, &[crate::keys::Found { scheme: Scheme::Plain, from: String::new() }]).unwrap();
        let check = |name: &str| {
            let idx = arc.entries.iter().position(|e| e.name == name).unwrap();
            candidate(&arc, idx, name).unwrap()
        };
        assert!(!check("ev/a.pimg"));
        assert!(!check("ev/b.dpak"));
        assert!(!check("ev/c.pbd"));
        assert!(!check("ev/d.mtn"));
        assert!(!check("voice/v.ogg"));
        assert!(check("scn/a.txt.scn"));
        assert!(check(hex));
        assert!(check("scn/b.ks"));
    }

    #[test]
    fn cold_cache_msg_export_j1_never_deadlocks_and_exports_hex_scn() {
        let t = crate::samples::TempDir::new("msg_j1_cold");
        let wp_dir = crate::samples::TempDir::new("msg_j1_cold_wp");
        let wp = &wp_dir.0;
        let scn = scn_bytes("修学旅行测试");
        let pimg = pimg_bytes();
        let hex = "EB2D3FC5334308A94315DDC884C9D7E7DAFA880A184E773AE453FA8F4594D25C";
        let utf16 = |s: &str| [b"\xFF\xFE".to_vec(), crate::io::utf16_bytes(s)].concat();
        let macro_ks = utf16("@macro name=nm\r\n@current layer=message1\r\n@ch text=%t\r\n@current layer=message0\r\n@endmacro\r\n");
        let s1 = utf16("@nm t=\"綾\"\r\n「第一句」[p]\r\n");
        let s2 = utf16("@nm t=\"綾\"\r\n「第二句」[p]\r\n");
        create(
            &[
                ("macro.ks", &macro_ks, true),
                ("s1.ks", &s1, true),
                ("s2.ks", &s2, true),
                ("ev.pimg", &pimg, true),
                ("story.txt.scn", &scn, true),
                (hex, &scn, true),
            ],
            &Scheme::Plain,
            &t.0.join("data.xp3"),
        );
        let args: Vec<String> =
            ["-j", "1", "-g", &t.0.display().to_string(), "-w", &wp.display().to_string(), "msg", "export"].into_iter().map(str::to_owned).collect();
        crate::cmd::run(&args, &Task::silent()).unwrap();
        let out = Text::Msg.txt().under(wp).join("data");
        assert!(out.join("s1.ks.txt").is_file());
        assert!(out.join("s2.ks.txt").is_file());
        assert!(out.join("story.txt.scn.txt").is_file());
        assert!(out.join(format!("{hex}.txt")).is_file());
        assert!(!out.join("ev.pimg.txt").exists());
    }
}
