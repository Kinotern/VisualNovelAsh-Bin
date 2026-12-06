//! 行级文本差异（给补丁 / `update` 覆盖的脚本文本用）：紧凑存储变更块，原样未改的行不重复传。
//!
//! 算法：
//! 1. 先按行内容建唯一整数编号，做线性前后缀裁剪（完全相同的几十万行脚本毫秒级返回空差异）；
//! 2. 对较大区间按低频公共行（Histogram 锚点）递归切分，把大脚本拆成小块；
//! 3. 小块用有界 Myers 最短编辑路径求精确增删，超出预算时安全退化为整块替换，绝不卡顿或爆内存。

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

/// 文本 / 脚本 update 相对被替换原版的差异（只存变更块，原样未改的行不重复传）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextDiff {
    /// 被替换的原版来源（如 `scn.xp3` 或 `data.xp3`）。
    pub base: String,
    /// 按行号递增、互不重叠的变更块；空表示文本内容与原版完全一致。
    pub hunks: Vec<DiffHunk>,
}

/// 一处连续的删 / 增（同时有 `old_lines` 和 `new_len > 0` 表示替换）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiffHunk {
    /// 在旧版文本中的起始行（0-based）。
    pub old_start: usize,
    /// 在新版文本中的起始行（0-based）。
    pub new_start: usize,
    /// 新版文本中新增 / 修改的行数（对应 `new_lines[new_start .. new_start + new_len]`）。
    pub new_len: usize,
    /// 旧版文本中被删除 / 替换掉的行原文。
    pub old_lines: Vec<String>,
}

impl TextDiff {
    /// 文本是否与原版完全一致。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.hunks.is_empty()
    }

    /// 统计 `(新增/修改行数, 删除行数)`（剔除旧侧纯程序注释行）。
    #[must_use]
    pub fn stats(&self) -> (usize, usize) {
        self.hunks.iter().fold((0, 0), |(add, del), h| {
            let d = h.old_lines.iter().filter(|l| !crate::text::is_tool_comment(l)).count();
            (add + h.new_len, del + d)
        })
    }

    /// 结合新版文本行统计 `(新增/修改行数, 删除行数)`，两端均排除程序注释（`#!`/`//!`/`;!`）。
    #[must_use]
    pub fn stats_for(&self, new_lines: &[String]) -> (usize, usize) {
        self.hunks.iter().fold((0, 0), |(add, del), h| {
            let end = h.new_start.saturating_add(h.new_len).min(new_lines.len());
            let a = new_lines.get(h.new_start..end).map_or(h.new_len, |s| s.iter().filter(|l| !crate::text::is_tool_comment(l)).count());
            let d = h.old_lines.iter().filter(|l| !crate::text::is_tool_comment(l)).count();
            (add + a, del + d)
        })
    }
}

/// Myers 步数上限与递归切分深度上限（保证极端大差异文件也在数十毫秒内完成）。
const MYERS_MAX_D: usize = 512;
const HIST_MAX_OCCUR: usize = 64;
const MAX_DEPTH: usize = 64;

/// 计算 `old_lines` → `new_lines` 的行级差异。
#[must_use]
pub fn diff_lines(old_lines: &[String], new_lines: &[String], base: impl Into<String>) -> TextDiff {
    let base = base.into();
    let (a, b) = intern(old_lines, new_lines);
    let mut raw: Vec<(usize, usize, usize, usize)> = Vec::new();
    diff_range(&a, &b, (0, a.len()), (0, b.len()), 0, &mut raw);
    // 合并相邻或连续的变更块。
    let mut merged: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(raw.len());
    for h in raw {
        if h.0 == h.1 && h.2 == h.3 {
            continue;
        }
        if let Some(last) = merged.last_mut()
            && last.1 == h.0
            && last.3 == h.2
        {
            last.1 = h.1;
            last.3 = h.3;
        } else {
            merged.push(h);
        }
    }
    let hunks = merged
        .into_iter()
        .filter_map(|(mut o0, mut o1, mut n0, mut n1)| {
            // 剥离头尾一一对应的纯程序注释变更（如 `;! ... 100 instructions` → `;! ... 101 instructions`），
            // 保持行号偏移同步且避免程序注释污染差异块与统计。
            while o0 < o1
                && n0 < n1
                && old_lines.get(o0).is_some_and(|s| crate::text::is_tool_comment(s))
                && new_lines.get(n0).is_some_and(|s| crate::text::is_tool_comment(s))
            {
                o0 += 1;
                n0 += 1;
            }
            while o0 < o1
                && n0 < n1
                && old_lines.get(o1 - 1).is_some_and(|s| crate::text::is_tool_comment(s))
                && new_lines.get(n1 - 1).is_some_and(|s| crate::text::is_tool_comment(s))
            {
                o1 -= 1;
                n1 -= 1;
            }
            if o0 == o1 && n0 == n1 {
                return None;
            }
            Some(DiffHunk { old_start: o0, new_start: n0, new_len: n1 - n0, old_lines: old_lines.get(o0..o1).unwrap_or_default().to_vec() })
        })
        .collect();
    TextDiff { base, hunks }
}

/// 将每一行映射为紧凑 `u32` 编号，后续所有比较均为整数相等。
fn intern<'a>(old_lines: &'a [String], new_lines: &'a [String]) -> (Vec<u32>, Vec<u32>) {
    let mut map: HashMap<&'a str, u32> = HashMap::with_capacity(old_lines.len().max(new_lines.len()).min(65536));
    let mut next: u32 = 0;
    let mut id_of = |s: &'a str| -> u32 {
        *map.entry(s).or_insert_with(|| {
            let id = next;
            next = next.wrapping_add(1);
            id
        })
    };
    let a = old_lines.iter().map(|s| id_of(s.as_str())).collect();
    let b = new_lines.iter().map(|s| id_of(s.as_str())).collect();
    (a, b)
}

/// 递归计算 `a[a0..a1]` 与 `b[b0..b1]` 的变更区间 `(o0, o1, n0, n1)`。
fn diff_range(
    a: &[u32], b: &[u32], (mut a0, mut a1): (usize, usize), (mut b0, mut b1): (usize, usize), depth: usize, out: &mut Vec<(usize, usize, usize, usize)>,
) {
    // 1. 线性裁剪公共前缀与后缀。
    while a0 < a1 && b0 < b1 && a[a0] == b[b0] {
        a0 += 1;
        b0 += 1;
    }
    while a0 < a1 && b0 < b1 && a[a1 - 1] == b[b1 - 1] {
        a1 -= 1;
        b1 -= 1;
    }
    if a0 == a1 && b0 == b1 {
        return;
    }
    if a0 == a1 || b0 == b1 {
        out.push((a0, a1, b0, b1));
        return;
    }
    let (na, nb) = (a1 - a0, b1 - b0);
    // 2. 小区间直接跑精确 Myers（快且最优）。
    if na + nb <= 2048 && myers(&a[a0..a1], &b[b0..b1], a0, b0, out) {
        return;
    }
    // 3. 大区间用低频锚点（Histogram）切分，拆成更小的左右子问题。
    if depth < MAX_DEPTH
        && let Some((ma0, ma1, mb0, mb1)) = histogram_anchor(a, b, (a0, a1), (b0, b1))
    {
        diff_range(a, b, (a0, ma0), (b0, mb0), depth + 1, out);
        diff_range(a, b, (ma1, a1), (mb1, b1), depth + 1, out);
        return;
    }
    // 4. 再试一次有界 Myers（应对少量改动但未找到低频锚点的重复文本）。
    if myers(&a[a0..a1], &b[b0..b1], a0, b0, out) {
        return;
    }
    // 5. 超出预算（整块大改）：退化为单块替换，确保不卡顿。
    out.push((a0, a1, b0, b1));
}

/// 寻找最稀有公共行及其向两侧延展出的最长连续相等段 `(ma0, ma1, mb0, mb1)`。
fn histogram_anchor(a: &[u32], b: &[u32], (a0, a1): (usize, usize), (b0, b1): (usize, usize)) -> Option<(usize, usize, usize, usize)> {
    let mut pos_a: HashMap<u32, Vec<usize>> = HashMap::new();
    for (off, &tok) in a[a0..a1].iter().enumerate() {
        let slot = pos_a.entry(tok).or_default();
        if slot.len() <= HIST_MAX_OCCUR {
            slot.push(a0 + off);
        }
    }
    let mut cnt_b: HashMap<u32, usize> = HashMap::new();
    for &tok in &b[b0..b1] {
        if pos_a.contains_key(&tok) {
            *cnt_b.entry(tok).or_default() += 1;
        }
    }
    let mut best_freq = usize::MAX;
    let mut best_len = 0usize;
    let mut best: Option<(usize, usize, usize, usize)> = None;
    let mut j = b0;
    while j < b1 {
        let tok = b[j];
        let Some(occ_a) = pos_a.get(&tok) else {
            j += 1;
            continue;
        };
        let cb = cnt_b.get(&tok).copied().unwrap_or(usize::MAX);
        if occ_a.len() > HIST_MAX_OCCUR || cb > HIST_MAX_OCCUR {
            j += 1;
            continue;
        }
        let freq = occ_a.len() + cb;
        if freq > best_freq {
            j += 1;
            continue;
        }
        let mut next_j = j + 1;
        for &i in occ_a {
            let (mut x0, mut y0) = (i, j);
            while x0 > a0 && y0 > b0 && a[x0 - 1] == b[y0 - 1] {
                x0 -= 1;
                y0 -= 1;
            }
            let (mut x1, mut y1) = (i + 1, j + 1);
            while x1 < a1 && y1 < b1 && a[x1] == b[y1] {
                x1 += 1;
                y1 += 1;
            }
            let len = x1 - x0;
            if freq < best_freq || len > best_len {
                best_freq = freq;
                best_len = len;
                best = Some((x0, x1, y0, y1));
            }
            next_j = next_j.max(y1);
        }
        j = next_j;
    }
    best
}

/// 有界 Myers 最短编辑脚本（最大编辑步数 [`MYERS_MAX_D`]）；超出上限返回 false。
fn myers(a: &[u32], b: &[u32], a_base: usize, b_base: usize, out: &mut Vec<(usize, usize, usize, usize)>) -> bool {
    let (n, m) = (a.len(), b.len());
    let max_d = (n + m).min(MYERS_MAX_D);
    let off = max_d as isize;
    let mut v = vec![0usize; 2 * max_d + 1];
    let mut trace: Vec<Vec<usize>> = Vec::with_capacity(max_d.min(64) + 1);
    let mut found = None;
    for d in 0..=max_d {
        // 保存本步前的窗口 v[off - d ..= off + d] 用于回溯。
        let lo = (off - d as isize) as usize;
        let hi = (off + d as isize) as usize;
        trace.push(v[lo..=hi].to_vec());
        let di = d as isize;
        let mut k = -di;
        while k <= di {
            let idx = (k + off) as usize;
            let mut x = if k == -di || (k != di && v[idx - 1] < v[idx + 1]) { v[idx + 1] } else { v[idx - 1] + 1 };
            let mut y = (x as isize - k) as usize;
            while x < n && y < m && a[x] == b[y] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                found = Some(d);
                break;
            }
            k += 2;
        }
        if found.is_some() {
            break;
        }
    }
    let Some(final_d) = found else { return false };
    // 回溯还原操作序列（仅收集删/增，忽略等长对角线）。
    let (mut x, mut y) = (n, m);
    let mut hunks: Vec<(usize, usize, usize, usize)> = Vec::new();
    for d in (1..=final_d).rev() {
        let prev = &trace[d];
        let di = d as isize;
        let k = x as isize - y as isize;
        let at = |kk: isize| -> usize { prev[(kk + di) as usize] };
        let prev_k = if k == -di || (k != di && at(k - 1) < at(k + 1)) { k + 1 } else { k - 1 };
        let prev_x = at(prev_k);
        let prev_y = (prev_x as isize - prev_k) as usize;
        while x > prev_x && y > prev_y {
            x -= 1;
            y -= 1;
        }
        if x == prev_x {
            // 插入 b[prev_y..y]
            hunks.push((a_base + prev_x, a_base + prev_x, b_base + prev_y, b_base + y));
        } else {
            // 删除 a[prev_x..x]
            hunks.push((a_base + prev_x, a_base + x, b_base + prev_y, b_base + prev_y));
        }
        x = prev_x;
        y = prev_y;
    }
    hunks.reverse();
    out.extend(hunks);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(list: &[&str]) -> Vec<String> {
        list.iter().map(|x| (*x).to_owned()).collect()
    }

    /// 反向校验：按 hunks 把 `new` 还原回 `old`，必须逐行完全一致。
    fn verify_roundtrip(old: &[String], new: &[String], diff: &TextDiff) {
        let mut rebuilt: Vec<String> = Vec::new();
        let mut new_pos = 0usize;
        let mut old_pos = 0usize;
        for h in &diff.hunks {
            assert!(h.new_start >= new_pos && h.old_start >= old_pos, "hunks out of order: {h:?}");
            assert_eq!(h.new_start - new_pos, h.old_start - old_pos, "gap mismatch: {h:?}");
            rebuilt.extend_from_slice(&new[new_pos..h.new_start]);
            rebuilt.extend_from_slice(&h.old_lines);
            new_pos = h.new_start + h.new_len;
            old_pos = h.old_start + h.old_lines.len();
        }
        rebuilt.extend_from_slice(&new[new_pos..]);
        assert_eq!(rebuilt, old);
    }

    #[test]
    fn identical_and_empty_inputs() {
        let a = s(&["a", "b", "c"]);
        let d = diff_lines(&a, &a, "base.xp3");
        assert!(d.is_empty());
        assert_eq!(d.stats(), (0, 0));
        verify_roundtrip(&a, &a, &d);

        let empty: Vec<String> = Vec::new();
        let d_ins = diff_lines(&empty, &a, "base.xp3");
        assert_eq!(d_ins.stats(), (3, 0));
        verify_roundtrip(&empty, &a, &d_ins);

        let d_del = diff_lines(&a, &empty, "base.xp3");
        assert_eq!(d_del.stats(), (0, 3));
        verify_roundtrip(&a, &empty, &d_del);
    }

    #[test]
    fn insert_delete_and_replace_hunks() {
        let old = s(&["1", "2", "旧行A", "旧行B", "5", "6", "删掉的行", "8"]);
        let new = s(&["1", "2", "新行A", "5", "插入行", "6", "8"]);
        let d = diff_lines(&old, &new, "scn.xp3");
        assert_eq!(d.base, "scn.xp3");
        assert_eq!(d.hunks.len(), 3, "{d:?}");
        assert_eq!(d.stats(), (2, 3));
        verify_roundtrip(&old, &new, &d);
    }

    #[test]
    fn large_repetitive_script_uses_histogram_fast() {
        // 模拟 60,000 行含大量重复括号的 PSB/SCN 文本，在两处各改 2 行。
        let mut old: Vec<String> = Vec::with_capacity(60_000);
        for i in 0..10_000 {
            old.push("{".into());
            old.push(format!("  label: \"L{i}\","));
            old.push("  lines: [".into());
            old.push("    null,".into());
            old.push("  ]".into());
            old.push("}".into());
        }
        let mut new = old.clone();
        new[12_001] = "  label: \"L2000_FIXED\",".into();
        new.remove(45_003);
        new.insert(45_003, "    \"新增台词\",".into());
        new.insert(45_004, "    \"再加一行\",".into());
        let d = diff_lines(&old, &new, "scn.xp3");
        assert_eq!(d.hunks.len(), 2, "{d:?}");
        assert_eq!(d.stats(), (3, 2));
        verify_roundtrip(&old, &new, &d);
    }

    #[test]
    fn tool_comments_excluded_from_diff_and_stats() {
        let old = s(&[";! BGI compact script (._bp), 100 instructions", "#bp", "ret();"]);
        let new = s(&[";! BGI compact script (._bp), 101 instructions", "#bp", "ret();"]);
        let d = diff_lines(&old, &new, "data01000.arc");
        assert!(d.is_empty(), "tool-comment-only change must not emit diff hunk: {d:?}");
        assert_eq!(d.stats_for(&new), (0, 0));

        // 混合变更：程序注释变动与真实指令变动相邻时，只统计真实行。
        let old2 = s(&["//! old header", "line1", "old_body"]);
        let new2 = s(&["//! new header", "//! extra note", "line1", "new_body"]);
        let d2 = diff_lines(&old2, &new2, "base.xp3");
        assert_eq!(d2.stats_for(&new2), (1, 1));
    }
}
