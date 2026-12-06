//! 样本：每个封包按内容抽图片，全部能解码；TLG 再编码、解码像素不变。

use std::collections::BTreeMap;
use std::time::Instant;

use rayon::prelude::*;

use crate::images::{self, Format};
use crate::xp3::Archive;
use crate::{keys, samples, tlg};

/// 每个封包最多解多少张、最多看多少个成员的开头。
const PICTURES: usize = 40;
const HEADS: usize = 400;

/// 按扩展名一看就不是图片的（只为了少读一些；没有扩展名的都看）。
fn skip(name: &str) -> bool {
    let ext = name.rsplit_once('.').map_or(String::new(), |x| x.1.to_lowercase());
    ["ogg", "opus", "wav", "sli", "mp4", "wmv", "mpg", "mtn", "psb", "pimg", "scn", "ks", "tjs", "txt", "csv", "stand", "asd", "ttf", "tft", "dll"]
        .contains(&ext.as_str())
}

/// 一张图：格式，原来多长、写回多长（TLG），各用多久。
struct Done {
    kind: String,
    old: usize,
    new: usize,
    decode: f64,
    encode: f64,
}

fn check(b: &[u8]) -> Result<Done, String> {
    let f = images::detect(b).ok_or("无法识别")?;
    let t = Instant::now();
    let p = images::decode(b).map_err(|e| format!("{e:#}"))?;
    let decode = t.elapsed().as_secs_f64();
    if images::size(b) != Some((p.width, p.height)) {
        return Err("尺寸不一致".into());
    }
    let mut done = Done { kind: f.name().into(), old: b.len(), new: b.len(), decode, encode: 0.0 };
    if f == Format::Tlg {
        let h = tlg::header(b).map_err(|e| format!("{e:#}"))?;
        done.kind = format!("TLG{}{}{} {} 通道", h.version, if h.masked { "（改了记号）" } else { "" }, if h.container { "（TLG0）" } else { "" }, h.colors);
        let t = Instant::now();
        let new = images::encode_like(&p, b).map_err(|e| format!("编码：{e:#}"))?;
        done.encode = t.elapsed().as_secs_f64();
        done.new = new.len();
        let again = tlg::decode(&new).map_err(|e| format!("再解码：{e:#}"))?;
        if again.image != p || tlg::tags(b).ok().as_ref() != Some(&again.tags) {
            return Err("再编码后不一致".into());
        }
    }
    Ok(done)
}

#[test]
#[ignore = "需要样本游戏（VNAB_KRKR_SAMPLES）"]
fn pictures_decode() {
    let mut failed = Vec::new();
    let start = Instant::now();
    for g in samples::games() {
        let (found, _) = keys::recover(&g);
        let mut kinds: BTreeMap<String, (usize, usize, usize, f64, f64)> = BTreeMap::new();
        let mut unknown: BTreeMap<String, usize> = BTreeMap::new();
        let mut total = 0;
        println!("{:.0} 秒 {}", start.elapsed().as_secs_f64(), g.display());
        for path in samples::archives(&g) {
            let Ok(a) = Archive::open(&path, &found) else { continue };
            // 不认得的过滤器：成员都是密文，没有图可解。
            if a.scheme.is_none() {
                println!("   跳过 {}：{:?}", a.name(), a.problems);
                continue;
            }
            let wanted = |i: &usize| a.entries[*i].size > 16 && !a.entries[*i].notice && !skip(&a.entries[*i].name);
            let live: Vec<usize> = (0..a.entries.len()).filter(wanted).collect();
            let heads: Vec<(usize, Vec<u8>)> = live.iter().step_by(live.len() / HEADS + 1).filter_map(|&i| Some((i, a.head(i, 32).ok()?))).collect();
            for (_, h) in heads.iter().filter(|(_, h)| h.starts_with(b"TLG") && images::detect(h).is_none()) {
                *unknown.entry(String::from_utf8_lossy(&h[..11]).into_owned()).or_default() += 1;
            }
            let pictures: Vec<usize> = heads.iter().filter(|(_, h)| images::detect(h).is_some()).map(|x| x.0).collect();
            let some: Vec<usize> = pictures.iter().copied().step_by(pictures.len().div_ceil(PICTURES).max(1)).collect();
            let one = |&i: &usize| {
                let at = || format!("{} {}", path.display(), a.entries[i].name);
                let b = a.read(i).map_err(|e| format!("{}：{e:#}", at()))?;
                check(&b).map_err(|e| format!("{}：{e}", at()))
            };
            let done: Vec<Result<Done, String>> = some.par_iter().map(one).collect();
            for d in done {
                match d {
                    Ok(d) => {
                        total += 1;
                        let k = kinds.entry(d.kind).or_default();
                        *k = (k.0 + 1, k.1 + d.old, k.2 + d.new, k.3 + d.decode, k.4 + d.encode);
                    }
                    Err(e) => {
                        println!("   ! {e}");
                        failed.push(e);
                    }
                }
            }
        }
        println!("   共 {total} 张，{:.0} 秒", start.elapsed().as_secs_f64());
        for (k, (n, old, new, d, e)) in kinds {
            println!("   {k}：{n} 张 {} KB → {} KB 解 {d:.1}s 编 {e:.1}s", old >> 10, new >> 10);
        }
        if !unknown.is_empty() {
            println!("   不认得的 TLG {unknown:?}");
        }
    }
    assert!(failed.is_empty(), "{failed:#?}");
}
