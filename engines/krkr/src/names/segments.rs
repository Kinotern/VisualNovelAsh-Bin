//! 分段重组：同一个目录里已认出的文件名按 `_`（另外按 `-`）切成几段，同一分隔符、同样段数的放在一起，每个位置收集出现过的写法
//! （数字段补全同宽的全部编号），各位置的写法和这个目录用过的扩展名做笛卡尔积，文件名哈希（256 位）对上这个目录里
//! 还没认出的才认。按几个维度成套放着、脚本里拼不出全名的素材（`se_h_<动作>_<速度>_<编号>.ogg`）靠它。
//!
//! 组合数有上限（[`LIMIT`]），超了这一组不做，记进 [`Skipped`]，由命令报出来。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use rayon::prelude::*;
use vnab_core::task::{Cancelled, Task};

use crate::hxv4::{DOMAIN, FileHasher};
use crate::io::utf16_bytes;

/// 一组（一个目录里同一分隔符、同样段数的名字）最多尝试的组合上限。
pub const LIMIT: u128 = 30_000_000;

/// 段之间的分隔符，分别做一轮。
pub const SEPARATORS: [char; 2] = ['_', '-'];

/// 补全编号的数字段最多位数（2 位：`00..99`）。
pub const DIGITS: usize = 2;

/// 组合太多、没有做的一组。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    /// 目录（认出来的名字，没认出的是哈希）。
    pub dir: String,
    /// 分隔符。
    pub sep: char,
    /// 段数。
    pub parts: usize,
    /// 组合数。
    pub combos: u128,
}

/// 一个目录：认出的文件名，和还没认出的文件名哈希。
pub struct Dir<'a> {
    pub name: String,
    pub known: Vec<&'a str>,
    pub left: &'a HashSet<[u8; 32]>,
}

/// 名字的主干和扩展名：从第一个 `.` 分开（`a.ogg.sli` → `a`、`.ogg.sli`）。
fn split_ext(name: &str) -> (&str, &str) {
    name.find('.').map_or((name, ""), |i| (name.get(..i).unwrap_or(name), name.get(i..).unwrap_or_default()))
}

/// 一个目录里分段重组出来、哈希匹配 `left` 的名字。`tried` 累加试过的组合数，`skipped` 收超过上限没做的组。
pub fn run(dir: &Dir<'_>, limit: u128, tried: &mut u128, skipped: &mut Vec<Skipped>) -> Vec<String> {
    run_with_domain(dir, limit, DOMAIN, tried, skipped, &Task::silent())
}

/// 带取消检查和媒体名的分段重组：预先把各段、分隔符及带域后缀的扩展名编码为 UTF-16LE，
/// 并在热循环中克隆已吸收前缀的 [`FileHasher`]，避免数千万次临时字符串堆分配。
pub(crate) fn run_with_domain(dir: &Dir<'_>, limit: u128, domain: &str, tried: &mut u128, skipped: &mut Vec<Skipped>, task: &Task) -> Vec<String> {
    if dir.left.is_empty() || dir.known.is_empty() || task.is_cancelled() {
        return Vec::new();
    }
    let domain_u16 = utf16_bytes(domain);
    let exts: Vec<&str> = dir.known.iter().map(|n| split_ext(n).1).collect::<BTreeSet<_>>().into_iter().collect();
    let exts_u16: Vec<Vec<u8>> = exts
        .iter()
        .map(|ext| {
            let mut b = utf16_bytes(ext);
            b.extend_from_slice(&domain_u16);
            b
        })
        .collect();
    // (分隔符, 段数) → 每个位置的写法。
    let mut groups: BTreeMap<(char, usize), Vec<BTreeSet<String>>> = BTreeMap::new();
    for sep in SEPARATORS {
        for n in &dir.known {
            let parts: Vec<&str> = split_ext(n).0.split(sep).collect();
            if parts.len() < 2 {
                continue;
            }
            let slots = groups.entry((sep, parts.len())).or_insert_with(|| vec![BTreeSet::new(); parts.len()]);
            for (slot, p) in slots.iter_mut().zip(&parts) {
                slot.insert((*p).to_owned());
            }
        }
    }
    let mut out = Vec::new();
    for ((sep, parts), mut slots) in groups {
        if task.is_cancelled() {
            break;
        }
        for slot in &mut slots {
            let widths: BTreeSet<usize> =
                slot.iter().filter(|p| !p.is_empty() && p.len() <= DIGITS && p.bytes().all(|b| b.is_ascii_digit())).map(String::len).collect();
            for w in widths {
                slot.extend((0..10usize.pow(u32::try_from(w).unwrap_or(1))).map(|v| format!("{v:0w$}")));
            }
        }
        let slots: Vec<Vec<String>> = slots.into_iter().map(|s| s.into_iter().collect()).collect();
        let combos = slots.iter().fold(exts.len() as u128, |n, s| n.saturating_mul(s.len() as u128));
        if combos > limit {
            skipped.push(Skipped { dir: dir.name.clone(), sep, parts, combos });
            continue;
        }
        *tried += combos;
        let sep_u16 = (sep as u16).to_le_bytes();
        let slots_u16: Vec<Vec<Vec<u8>>> = slots.iter().map(|s| s.iter().map(|v| utf16_bytes(v)).collect()).collect();
        let prefix_slots = &slots[..slots.len() - 1];
        let prefix_u16 = &slots_u16[..slots_u16.len() - 1];
        let last_slot = &slots[slots.len() - 1];
        let last_u16 = &slots_u16[slots_u16.len() - 1];
        let prefix_total = prefix_slots.iter().fold(1usize, |n, s| n.saturating_mul(s.len()));

        let build_prefix = |mut p: usize| -> (Vec<usize>, FileHasher) {
            let mut idx = Vec::with_capacity(prefix_slots.len());
            let mut h = FileHasher::new();
            for (i, s) in prefix_u16.iter().enumerate() {
                let k = p % s.len();
                p /= s.len();
                if i > 0 {
                    h.update_utf16(&sep_u16);
                }
                h.update_utf16(&s[k]);
                idx.push(k);
            }
            h.update_utf16(&sep_u16);
            (idx, h)
        };

        let format_hit = |idx: &[usize], j: usize, e: usize| -> String {
            let mut name = String::with_capacity(64);
            for (i, &k) in idx.iter().enumerate() {
                if i > 0 {
                    name.push(sep);
                }
                name.push_str(&prefix_slots[i][k]);
            }
            name.push(sep);
            name.push_str(&last_slot[j]);
            name.push_str(exts[e]);
            name
        };

        let found: Vec<String> = if prefix_total >= 64 {
            (0..prefix_total)
                .into_par_iter()
                .flat_map_iter(|p| {
                    let mut hits = Vec::new();
                    if task.is_cancelled() {
                        return hits;
                    }
                    let (idx, prefix_h) = build_prefix(p);
                    for (j, lu) in last_u16.iter().enumerate() {
                        if j & 255 == 0 && task.is_cancelled() {
                            break;
                        }
                        let mut hl = prefix_h.clone();
                        hl.update_utf16(lu);
                        for (e, eu) in exts_u16.iter().enumerate() {
                            let mut h = hl.clone();
                            h.update_utf16(eu);
                            if dir.left.contains(&h.finish_raw()) {
                                hits.push(format_hit(&idx, j, e));
                            }
                        }
                    }
                    hits
                })
                .collect()
        } else {
            let mut group_hits = Vec::new();
            for p in 0..prefix_total {
                if task.is_cancelled() {
                    break;
                }
                let (idx, prefix_h) = build_prefix(p);
                let hits: Vec<String> = last_u16
                    .par_iter()
                    .enumerate()
                    .flat_map_iter(|(j, lu)| {
                        let mut hits = Vec::new();
                        if task.is_cancelled() {
                            return hits;
                        }
                        let mut hl = prefix_h.clone();
                        hl.update_utf16(lu);
                        for (e, eu) in exts_u16.iter().enumerate() {
                            let mut h = hl.clone();
                            h.update_utf16(eu);
                            if dir.left.contains(&h.finish_raw()) {
                                hits.push(format_hit(&idx, j, e));
                            }
                        }
                        hits
                    })
                    .collect();
                group_hits.extend(hits);
            }
            group_hits
        };
        out.extend(found);
    }
    out.sort();
    out.dedup();
    out
}

/// 各目录（目录哈希 → 文件名哈希）里分段重组出来的名字。`known` 是认出的文件名；`done` 记着每个目录上次做的时候
/// 认出了几个（没变就不再做）。每个目录在 `task` 上进一格、细节写目录名；目录之间看取消。
pub fn all(
    by_dir: &HashMap<[u8; 8], HashSet<[u8; 32]>>, known: &HashMap<[u8; 32], String>, dir_name: impl Fn(&[u8; 8]) -> String, done: &mut HashMap<[u8; 8], usize>,
    tried: &mut u128, skipped: &mut Vec<Skipped>, task: &Task,
) -> Result<Vec<String>, Cancelled> {
    all_with_domain(by_dir, known, DOMAIN, dir_name, done, tried, skipped, task)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn all_with_domain(
    by_dir: &HashMap<[u8; 8], HashSet<[u8; 32]>>, known: &HashMap<[u8; 32], String>, domain: &str, dir_name: impl Fn(&[u8; 8]) -> String,
    done: &mut HashMap<[u8; 8], usize>, tried: &mut u128, skipped: &mut Vec<Skipped>, task: &Task,
) -> Result<Vec<String>, Cancelled> {
    let mut out = Vec::new();
    let mut keys: Vec<&[u8; 8]> = by_dir.keys().collect();
    keys.sort();
    for d in keys {
        task.check()?;
        task.advance(1);
        let files = &by_dir[d];
        let names: Vec<&str> = files.iter().filter_map(|f| known.get(f).map(String::as_str)).collect();
        if names.len() == files.len() || done.get(d) == Some(&names.len()) {
            continue;
        }
        let left: HashSet<[u8; 32]> = files.iter().filter(|f| !known.contains_key(*f)).copied().collect();
        let name = dir_name(d);
        task.detail(if name.is_empty() { "/".to_owned() } else { name.clone() });
        out.extend(run_with_domain(&Dir { name, known: names.clone(), left: &left }, LIMIT, domain, tried, skipped, task));
        task.check()?;
        done.insert(*d, names.len());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hxv4::file_hash;

    fn dir<'a>(known: &[&'a str], left: &'a HashSet<[u8; 32]>) -> Dir<'a> {
        Dir { name: "sound/hse/".to_owned(), known: known.to_vec(), left }
    }

    /// 各位置的写法交叉、数字段补全同宽的编号、配上这个目录的扩展名；只收哈希匹配没认出的。
    #[test]
    fn recombines_segments() {
        let left: HashSet<[u8; 32]> = ["se_b_fast_22.ogg", "se_a_slow_07_loop.ogg", "se_a_fast.ogg", "other.ogg"].into_iter().map(file_hash).collect();
        let known = ["se_a_fast_01.ogg", "se_b_slow_03.ogg", "se_b_slow_03_loop.ogg", "se_a_fast_01_loop.ogg", "se_b.ogg"];
        let (mut tried, mut skipped) = (0, Vec::new());
        let got = run(&dir(&known, &left), LIMIT, &mut tried, &mut skipped);
        assert_eq!(got, ["se_a_slow_07_loop.ogg", "se_b_fast_22.ogg"]);
        // 2 段：se × b × 1 种扩展名；4 段、5 段：se × {a, b} × {fast, slow} × 100（编号补全）各一份。
        assert_eq!(tried, 1 + 2 * (2 * 2 * 100));
        assert!(skipped.is_empty());
    }

    /// `-` 也是分隔符，和 `_` 分开做（不混在一个名字里）。
    #[test]
    fn dash_is_a_separator_too() {
        let left: HashSet<[u8; 32]> = ["a-y.png", "a_y-b_x.png"].into_iter().map(file_hash).collect();
        let (mut tried, mut skipped) = (0, Vec::new());
        assert_eq!(run(&dir(&["a-x.png", "b-y.png"], &left), LIMIT, &mut tried, &mut skipped), ["a-y.png"]);
        assert_eq!(tried, 4);
    }

    /// 超过上限的组不做，记下来；别的组照做。
    #[test]
    fn limit_skips_a_group() {
        let left: HashSet<[u8; 32]> = ["x_b.png", "a_b_c_00.png"].into_iter().map(file_hash).collect();
        let known = ["x_y.png", "a_b_c_d.png"];
        let (mut tried, mut skipped) = (0, Vec::new());
        // 4 段那组：1 × 1 × 1 × 1 = 1 个组合。2 段那组 1 × 1。上限 0 两组都跳过。
        assert!(run(&dir(&known, &left), 0, &mut tried, &mut skipped).is_empty());
        assert_eq!(
            skipped,
            [Skipped { dir: "sound/hse/".to_owned(), sep: '_', parts: 2, combos: 1 }, Skipped { dir: "sound/hse/".to_owned(), sep: '_', parts: 4, combos: 1 }]
        );
        let (mut tried, mut skipped) = (0, Vec::new());
        let known = ["x_y.png", "a_b_c_01.png"];
        // 4 段：1 × 1 × 1 × 100 = 100 个，上限 99 跳过；2 段照做（x_b 拼不出：b 只在 4 段的第二位出现过）。
        assert!(run(&dir(&known, &left), 99, &mut tried, &mut skipped).is_empty());
        assert_eq!(skipped.len(), 1);
        assert_eq!((skipped[0].parts, skipped[0].combos, tried), (4, 100, 1));
        assert_eq!(run(&dir(&known, &left), 100, &mut tried, &mut skipped), ["a_b_c_00.png"]);
    }

    /// 没认出的都认出来了、或者认出的个数没变的目录不再做。
    #[test]
    fn directories_are_not_redone() {
        let d = [1u8; 8];
        let by_dir: HashMap<[u8; 8], HashSet<[u8; 32]>> = [(d, ["a_1.png", "a_2.png"].into_iter().map(file_hash).collect())].into();
        let known: HashMap<[u8; 32], String> = [(file_hash("a_1.png"), "a_1.png".to_owned())].into();
        let (mut done, mut tried, mut skipped) = (HashMap::new(), 0, Vec::new());
        assert_eq!(all(&by_dir, &known, |_| String::new(), &mut done, &mut tried, &mut skipped, &Task::silent()).unwrap(), ["a_2.png"]);
        assert!(all(&by_dir, &known, |_| String::new(), &mut done, &mut tried, &mut skipped, &Task::silent()).unwrap().is_empty());
        assert_eq!(tried, 10);
    }
}
