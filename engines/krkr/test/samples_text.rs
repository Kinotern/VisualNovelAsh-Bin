//! 样本：全部封包里的 TJS2 字节码反汇编、汇编回逐字节相同；全部文本解、编回相同。

use std::collections::BTreeMap;

use rayon::prelude::*;

use crate::game::Game;
use crate::text::Kind;
use crate::tjs::{decompile, parser, print};
use crate::xp3::Archive;
use crate::{samples, text, tjs2};

/// 按扩展名就是文本的。
const TEXT: [&str; 19] =
    ["ks", "tjs", "txt", "csv", "asd", "ini", "func", "sli", "stand", "ma", "mtn", "xml", "js", "json", "html", "conf", "dic", "pos", "anm"];

/// 比这大的不看（没有这么大的脚本，多是影片、语音）。
const LARGEST: u64 = 32 << 20;

/// 看开头多少字节。
const HEAD: usize = 512;

#[derive(Debug, Default)]
struct Count {
    /// 字节码个数；其中写出了 `.pool`、`.data`、`.source`、`.word` 的。
    code: [usize; 5],
    /// 文本：种类 → 个数。
    text: BTreeMap<String, usize>,
    bad: Vec<String>,
    /// 扩展名是文本、内容不是的。
    other: Vec<String>,
}

impl Count {
    fn add(mut self, o: Self) -> Self {
        self.code.iter_mut().zip(o.code).for_each(|(a, b)| *a += b);
        o.text.into_iter().for_each(|(k, n)| *self.text.entry(k).or_default() += n);
        self.bad.extend(o.bad);
        self.other.extend(o.other);
        self
    }
}

/// 封包里可能有脚本、文本的成员。没有扩展名的大封包（Hxv4 的图片、语音）：均匀看一些，一个都不是就不再看。
fn members(a: &Archive) -> Vec<usize> {
    let ext = |i: usize| a.entries[i].name.rsplit_once('.').map_or(String::new(), |x| x.1.to_lowercase());
    let (mut bare, mut out): (Vec<usize>, Vec<usize>) = (0..a.entries.len()).partition(|&i| ext(i).is_empty());
    out.retain(|&i| TEXT.contains(&ext(i).as_str()));
    if bare.len() > 2000 {
        let script = |i: usize| a.head(i, HEAD).is_ok_and(|h| tjs2::is_tjs2(&h) || text::is_text(&h));
        if !bare.iter().step_by(bare.len() / 40).any(|&i| !a.entries[i].notice && script(i)) {
            bare.clear();
        }
    }
    out.extend(bare);
    out
}

fn text_round_trip(b: &[u8]) -> Result<String, String> {
    let t = text::decode(b, None).map_err(|e| format!("{e:#}"))?;
    let back = text::encode(&t.text, t.kind, None).map_err(|e| format!("{e:#}"))?;
    let same = match t.kind {
        Kind::Zlib { .. } => text::decode(&back, None).is_ok_and(|x| x == t),
        _ => back == b,
    };
    if same { Ok(format!("{:?}{}", t.kind, if t.text.contains("{\\x") { " 有转义" } else { "" })) } else { Err(format!("{:?} 写回不同", t.kind)) }
}

fn member(a: &Archive, i: usize, seen: &mut Count) -> anyhow::Result<()> {
    let e = a.entry(i)?;
    if e.notice || e.size == 0 || e.size > LARGEST {
        return Ok(());
    }
    let ext = e.name.rsplit_once('.').map_or(String::new(), |x| x.1.to_lowercase());
    let head = a.head(i, HEAD)?;
    let sniff = text::is_text(&head);
    if tjs2::is_tjs2(&head) {
        let b = a.read(i)?;
        seen.code[0] += 1;
        // 反编译（编回去核对在里面），源码再读回来不变。
        match decompile::source(&b).and_then(|s| Ok((print::script(&parser::script(&s)?) == s).then_some(()))) {
            Ok(Some(())) => {}
            Ok(None) => seen.bad.push(format!("{}: 源码再读不一样", e.name)),
            Err(x) => seen.bad.push(format!("{}: 反编译 {x:#}", e.name)),
        }
        match tjs2::disassemble(&b) {
            Ok(t) => {
                let n = tjs2::strings(&b)?.len();
                // 改一个字串：汇编出的文件照样读得回来。
                if let Some(at) = t.find('"') {
                    let edited = tjs2::assemble(&format!("{}译文{}", &t[..=at], &t[at + 1..]))?;
                    let again = tjs2::disassemble(&edited)?;
                    anyhow::ensure!(again.contains("\"译文") && tjs2::strings(&edited)?.len() >= n, "{} 改字串", e.name);
                }
                for (n, mark) in ["\n.pool", "\n    .data", "\n    .source", " .word"].iter().enumerate() {
                    seen.code[n + 1] += usize::from(t.contains(mark));
                }
            }
            Err(x) => seen.bad.push(format!("{}: {x:#}", e.name)),
        }
    } else if sniff {
        match text_round_trip(&a.read(i)?) {
            Ok(k) => *seen.text.entry(k).or_default() += 1,
            Err(x) => seen.bad.push(format!("{}: {x}", e.name)),
        }
    } else if !ext.is_empty() {
        seen.other.push(format!("{} {}", e.name, String::from_utf8_lossy(&head[..head.len().min(8)]).escape_debug()));
    }
    Ok(())
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn scripts_and_texts_round_trip() {
    let mut failed = 0;
    for g in samples::games() {
        let start = std::time::Instant::now();
        // 封包按游戏打开（过滤器的候选和游戏一样：静态找到的、靠踩定的）。
        let t = samples::TempDir::new("texts");
        let game = Game::open_with(Some(g.clone()), Some(t.0.clone()), false).unwrap();
        let mut total = Count::default();
        for a in &game.archives {
            if a.scheme.is_none() {
                println!("   {}: {:?}", a.name(), a.problems);
                continue;
            }
            let one = |i: usize| {
                let mut c = Count::default();
                if let Err(x) = member(a, i, &mut c) {
                    c.bad.push(format!("{}: {x:#}", a.entries[i].name));
                }
                c
            };
            let c = members(a).into_par_iter().map(one).reduce(Count::default, Count::add);
            total = total.add(c);
        }
        println!("{} {:.0?}", g.display(), start.elapsed());
        println!(
            "   字节码 {}（.pool {} .data {} .source {} .word {}）文本 {:?}",
            total.code[0], total.code[1], total.code[2], total.code[3], total.code[4], total.text
        );
        println!("   不是文本 {} {:?}", total.other.len(), total.other.iter().take(5).collect::<Vec<_>>());
        println!("   失败 {} {:?}", total.bad.len(), total.bad.iter().take(5).collect::<Vec<_>>());
        failed += total.bad.len();
    }
    assert_eq!(failed, 0);
}
