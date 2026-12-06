//! KiriKiri 音频循环与标签定义（`.sli` — Sound Loop Information，`WaveLoopManager.cpp`）。
//!
//! 典型语法：
//! ```text
//! #2.00
//! Link { From=96000; To=12000; Smooth=True; }
//! Loop { From=12000; To=96000; }
//! Label { Position=12000; Name='intro'; }
//! ```

use vnab_core::browse::Table;
use vnab_core::inspect::{InspectReport, MarkerKind, MetaSection, TimelineMarker};
use vnab_core::tree::{Node, Tree, Value as TreeValue};

/// `.sli` 中的单条循环 / 跳转记录（`Loop` 或 `Link`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliLoop {
    /// 原始块名（`"Loop"` / `"Link"`）。
    pub kind: String,
    pub from: Option<u64>,
    pub to: Option<u64>,
    pub smooth: Option<bool>,
    /// 其余键值（如 `Condition`、`RefVar`、`CondVar` 等）。
    pub extras: Vec<(String, String)>,
    /// 0-based 行号（供表格跳转）。
    pub line: usize,
}

impl SliLoop {
    /// 归一化后的采样帧循环区间 `(start, end)`（满足 `start < end`）。
    /// KiriKiri `Link` 通常写 `From > To`（从末尾跳回起点），而 `Loop` 可能写 `From < To` 或 `From > To`。
    #[must_use]
    pub fn normalized_range(&self) -> Option<(u64, u64)> {
        let (a, b) = (self.from?, self.to?);
        if a == b {
            return None;
        }
        Some((a.min(b), a.max(b)))
    }
}

/// `.sli` 中的单条位置标签（`Label`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliLabel {
    pub position: Option<u64>,
    pub name: String,
    pub extras: Vec<(String, String)>,
    /// 0-based 行号（供表格跳转）。
    pub line: usize,
}

/// 未归类的扩展块记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SliBlock {
    pub kind: String,
    pub fields: Vec<(String, String)>,
    pub line: usize,
}

/// 解析后的 `.sli` 文档。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sli {
    /// 头部版本注释（如 `#2.00` 中的 `"2.00"`）。
    pub version: Option<String>,
    pub loops: Vec<SliLoop>,
    pub labels: Vec<SliLabel>,
    /// 其余未归类的块。
    pub extra_blocks: Vec<SliBlock>,
}

/// 剥离行内 `#` 注释（避开单/双引号内部）。
fn strip_comment(line: &str) -> (&str, Option<&str>) {
    let bytes = line.as_bytes();
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b'#' => return (&line[..i], Some(&line[i + 1..])),
            _ => {}
        }
    }
    (line, None)
}

/// 去掉单/双引号并还原简单转义。
fn unquote(raw: &str) -> String {
    let s = raw.trim();
    let inner = s.strip_prefix('\'').and_then(|x| x.strip_suffix('\'')).or_else(|| s.strip_prefix('"').and_then(|x| x.strip_suffix('"')));
    let Some(inner) = inner else {
        return s.to_owned();
    };
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some(other) => out.push(other),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// 解析 `{ Key=Val; Key2='Val2'; }` 块内键值（支持跨行、引号内含 `;`/`=`、省略末尾分号）。
fn parse_kv_pairs(body: &str) -> Vec<(String, String)> {
    let mut pairs = Vec::new();
    let mut start = 0usize;
    let mut quote: Option<u8> = None;
    let mut escaped = false;
    let bytes = body.as_bytes();
    let mut flush = |segment: &str| {
        let seg = segment.trim();
        if seg.is_empty() {
            return;
        }
        if let Some((k, v)) = seg.split_once('=') {
            let key = k.trim();
            if !key.is_empty() {
                pairs.push((key.to_owned(), unquote(v)));
            }
        }
    };
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = quote {
            if b == b'\\' {
                escaped = true;
            } else if b == q {
                quote = None;
            }
            continue;
        }
        match b {
            b'\'' | b'"' => quote = Some(b),
            b';' | b'\n' => {
                if let Some(seg) = body.get(start..i) {
                    flush(seg);
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    if let Some(seg) = body.get(start..) {
        flush(seg);
    }
    pairs
}

fn parse_bool_val(s: &str) -> Option<bool> {
    match s.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

impl Sli {
    /// 解析 `.sli` 文本内容（容错解析，不因未知键或注释失败）。
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let clean = text.trim_start_matches('\u{FEFF}');
        let mut out = Self::default();
        // 先逐行剥离注释并拼成带行号映射的逻辑文本。
        let mut stripped_lines: Vec<(usize, String)> = Vec::new();
        for (line_idx, raw_line) in clean.lines().enumerate() {
            let (code, comment) = strip_comment(raw_line);
            if out.version.is_none()
                && code.trim().is_empty()
                && let Some(c) = comment
            {
                let ver = c.trim();
                if !ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
                    out.version = Some(ver.to_owned());
                }
            }
            let trimmed = code.trim();
            if !trimmed.is_empty() {
                stripped_lines.push((line_idx, trimmed.to_owned()));
            }
        }

        // 拼接扫描 `BlockName { ... }`（支持单行多块与跨行块）。
        let mut full = String::new();
        let mut line_offsets: Vec<(usize, usize)> = Vec::with_capacity(stripped_lines.len());
        for (ln, s) in &stripped_lines {
            line_offsets.push((full.len(), *ln));
            full.push_str(s);
            full.push('\n');
        }
        let line_at = |byte_pos: usize| -> usize {
            match line_offsets.binary_search_by_key(&byte_pos, |&(off, _)| off) {
                Ok(idx) => line_offsets[idx].1,
                Err(0) => 0,
                Err(idx) => line_offsets[idx - 1].1,
            }
        };

        let bytes = full.as_bytes();
        let mut pos = 0usize;
        while pos < bytes.len() {
            while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
                pos += 1;
            }
            if pos >= bytes.len() {
                break;
            }
            let head_start = pos;
            while pos < bytes.len() && bytes[pos] != b'{' && bytes[pos] != b'\n' {
                pos += 1;
            }
            if pos >= bytes.len() || bytes[pos] != b'{' {
                pos = pos.saturating_add(1);
                continue;
            }
            let block_name = full.get(head_start..pos).unwrap_or_default().trim();
            let block_line = line_at(head_start);
            pos += 1; // 跳过 '{'
            let body_start = pos;
            let mut quote: Option<u8> = None;
            let mut escaped = false;
            let mut depth = 1usize;
            while pos < bytes.len() && depth > 0 {
                let b = bytes[pos];
                if escaped {
                    escaped = false;
                    pos += 1;
                    continue;
                }
                if let Some(q) = quote {
                    if b == b'\\' {
                        escaped = true;
                    } else if b == q {
                        quote = None;
                    }
                    pos += 1;
                    continue;
                }
                match b {
                    b'\'' | b'"' => quote = Some(b),
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
                pos += 1;
            }
            let body_end = if depth == 0 { pos.saturating_sub(1) } else { pos };
            let body = full.get(body_start..body_end).unwrap_or_default();
            let pairs = parse_kv_pairs(body);
            if block_name.is_empty() {
                continue;
            }
            match block_name.to_ascii_lowercase().as_str() {
                "loop" | "link" => {
                    let mut from = None;
                    let mut to = None;
                    let mut smooth = None;
                    let mut extras = Vec::new();
                    for (k, v) in pairs {
                        match k.to_ascii_lowercase().as_str() {
                            "from" => from = v.trim().parse::<u64>().ok(),
                            "to" => to = v.trim().parse::<u64>().ok(),
                            "smooth" => smooth = parse_bool_val(&v),
                            _ => extras.push((k, v)),
                        }
                    }
                    out.loops.push(SliLoop { kind: block_name.to_owned(), from, to, smooth, extras, line: block_line });
                }
                "label" => {
                    let mut position = None;
                    let mut name = String::new();
                    let mut extras = Vec::new();
                    for (k, v) in pairs {
                        match k.to_ascii_lowercase().as_str() {
                            "position" => position = v.trim().parse::<u64>().ok(),
                            "name" => name = v,
                            _ => extras.push((k, v)),
                        }
                    }
                    out.labels.push(SliLabel { position, name, extras, line: block_line });
                }
                _ => {
                    out.extra_blocks.push(SliBlock { kind: block_name.to_owned(), fields: pairs, line: block_line });
                }
            }
        }
        out
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.loops.is_empty() && self.labels.is_empty() && self.extra_blocks.is_empty()
    }

    /// 取出第一条有效循环区间（若给定音频总帧数 `max_frames`，校验起止边界合法）。
    #[must_use]
    pub fn first_loop(&self, max_frames: Option<u64>) -> Option<(u64, u64)> {
        for lp in &self.loops {
            let Some((start, end)) = lp.normalized_range() else { continue };
            match max_frames {
                Some(limit) if limit > 0 => {
                    let clamped_end = end.min(limit);
                    if start < clamped_end {
                        return Some((start, clamped_end));
                    }
                }
                _ => return Some((start, end)),
            }
        }
        None
    }

    /// 构造供直接预览 `.sli` 文件使用的结构化表格。
    #[must_use]
    pub fn to_table(&self) -> Option<Table> {
        let mut rows: Vec<(usize, Vec<String>)> = Vec::new();
        for (i, lp) in self.loops.iter().enumerate() {
            let range = match (lp.from, lp.to) {
                (Some(f), Some(t)) => format!("{f} → {t}"),
                (Some(f), None) => format!("From={f}"),
                (None, Some(t)) => format!("To={t}"),
                (None, None) => String::new(),
            };
            let mut ext: Vec<String> = Vec::new();
            if let Some(sm) = lp.smooth {
                ext.push(format!("Smooth={sm}"));
            }
            for (k, v) in &lp.extras {
                ext.push(format!("{k}={v}"));
            }
            rows.push((lp.line, vec![lp.kind.clone(), format!("#{i}"), range, ext.join(", ")]));
        }
        for lb in &self.labels {
            let pos = lb.position.map_or_else(String::new, |p| p.to_string());
            let ext = lb.extras.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
            rows.push((lb.line, vec!["Label".to_owned(), lb.name.clone(), pos, ext]));
        }
        for blk in &self.extra_blocks {
            let ext = blk.fields.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
            rows.push((blk.line, vec![blk.kind.clone(), String::new(), String::new(), ext]));
        }
        rows.sort_by_key(|(ln, _)| *ln);
        (!rows.is_empty()).then(|| {
            Table::grid(
                vec![
                    tr!("类型", "Type").to_owned(),
                    tr!("名称", "Name").to_owned(),
                    tr!("采样位置 / 区间", "Sample / Range").to_owned(),
                    tr!("附加参数", "Extra").to_owned(),
                ],
                rows,
            )
        })
    }

    /// 构造供直接预览 `.sli` 文件使用的结构树（前序数组，`end` 为子树结束下标）。
    #[must_use]
    pub fn to_tree(&self) -> Option<Tree> {
        if self.is_empty() {
            return None;
        }
        let mut nodes: Vec<Node> = Vec::new();
        if !self.loops.is_empty() {
            let group_idx = nodes.len();
            nodes.push(Node {
                depth: 0,
                ty: "list".to_owned(),
                name: tr!("循环与跳转（Loop / Link）", "Loops & Links").to_owned(),
                value: TreeValue::Items(self.loops.len()),
                note: String::new(),
                end: 0,
                line: self.loops.first().map(|x| x.line),
            });
            for (i, lp) in self.loops.iter().enumerate() {
                let val = match (lp.from, lp.to) {
                    (Some(f), Some(t)) => format!("{f} → {t}"),
                    (Some(f), None) => format!("From={f}"),
                    (None, Some(t)) => format!("To={t}"),
                    (None, None) => String::new(),
                };
                let mut note_parts = Vec::new();
                if let Some(sm) = lp.smooth {
                    note_parts.push(format!("Smooth={sm}"));
                }
                for (k, v) in &lp.extras {
                    note_parts.push(format!("{k}={v}"));
                }
                let me = nodes.len();
                nodes.push(Node {
                    depth: 1,
                    ty: lp.kind.clone(),
                    name: format!("#{i}"),
                    value: TreeValue::Text(val),
                    note: note_parts.join(", "),
                    end: me + 1,
                    line: Some(lp.line),
                });
            }
            nodes[group_idx].end = nodes.len();
        }
        if !self.labels.is_empty() {
            let group_idx = nodes.len();
            nodes.push(Node {
                depth: 0,
                ty: "list".to_owned(),
                name: tr!("位置标签（Label）", "Labels").to_owned(),
                value: TreeValue::Items(self.labels.len()),
                note: String::new(),
                end: 0,
                line: self.labels.first().map(|x| x.line),
            });
            for lb in &self.labels {
                let me = nodes.len();
                nodes.push(Node {
                    depth: 1,
                    ty: "Label".to_owned(),
                    name: if lb.name.is_empty() { tr!("(未命名)", "(unnamed)").to_owned() } else { lb.name.clone() },
                    value: TreeValue::Text(lb.position.map_or_else(String::new, |p| p.to_string())),
                    note: lb.extras.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", "),
                    end: me + 1,
                    line: Some(lb.line),
                });
            }
            nodes[group_idx].end = nodes.len();
        }
        if !self.extra_blocks.is_empty() {
            let group_idx = nodes.len();
            nodes.push(Node {
                depth: 0,
                ty: "list".to_owned(),
                name: tr!("其他块", "Other Blocks").to_owned(),
                value: TreeValue::Items(self.extra_blocks.len()),
                note: String::new(),
                end: 0,
                line: self.extra_blocks.first().map(|x| x.line),
            });
            for blk in &self.extra_blocks {
                let me = nodes.len();
                nodes.push(Node {
                    depth: 1,
                    ty: blk.kind.clone(),
                    name: blk.kind.clone(),
                    value: TreeValue::Text(blk.fields.iter().map(|(a, b)| format!("{a}={b}")).collect::<Vec<_>>().join(", ")),
                    note: String::new(),
                    end: me + 1,
                    line: Some(blk.line),
                });
            }
            nodes[group_idx].end = nodes.len();
        }
        let has_note = nodes.iter().any(|n| !n.note.is_empty());
        Some(Tree { nodes, has_note })
    }

    /// 生成结构化检视报告与时间轴标记（循环为 [`MarkerKind::Loop`]，标签为 [`MarkerKind::Cue`]）。
    #[must_use]
    pub fn to_inspect(&self, sample_rate: Option<u32>, source_name: Option<&str>) -> InspectReport {
        let mut rep = InspectReport::default();
        let mut sec = MetaSection::new("sli", tr!("音频循环信息（.sli）", "Sound Loop Info (.sli)"));
        if let Some(src) = source_name {
            sec.push(tr!("关联文件", "Linked File"), src);
        }
        if let Some(ver) = &self.version {
            sec.push(tr!("版本", "Version"), ver.clone());
        }
        let to_sec = |sample: u64| -> f64 {
            match sample_rate {
                Some(r) if r > 0 => sample as f64 / f64::from(r),
                _ => 0.0,
            }
        };
        for (i, lp) in self.loops.iter().enumerate() {
            let label = format!("{} #{}", lp.kind, i + 1);
            let mut details = Vec::new();
            if let Some(sm) = lp.smooth {
                details.push(format!("Smooth={sm}"));
            }
            for (k, v) in &lp.extras {
                details.push(format!("{k}={v}"));
            }
            let val = match (lp.from, lp.to) {
                (Some(f), Some(t)) => {
                    if let Some(r) = sample_rate.filter(|&r| r > 0) {
                        format!("{f} → {t} ({:.3}s → {:.3}s)", f as f64 / f64::from(r), t as f64 / f64::from(r))
                    } else {
                        format!("{f} → {t}")
                    }
                }
                (Some(f), None) => format!("From={f}"),
                (None, Some(t)) => format!("To={t}"),
                (None, None) => String::new(),
            };
            if details.is_empty() {
                sec.push(label.clone(), val);
            } else {
                sec.push_detail(label.clone(), val, details.join(", "));
            }
            if let Some((start, end)) = lp.normalized_range() {
                rep.markers.push(TimelineMarker {
                    label: format!("SLI {label}"),
                    start_sec: to_sec(start),
                    end_sec: Some(to_sec(end)),
                    start_sample: Some(start),
                    end_sample: Some(end),
                    kind: MarkerKind::Loop,
                });
            }
        }
        for (i, lb) in self.labels.iter().enumerate() {
            let label = if lb.name.is_empty() { format!("Label #{}", i + 1) } else { lb.name.clone() };
            let val = match lb.position {
                Some(p) => {
                    if let Some(r) = sample_rate.filter(|&r| r > 0) {
                        format!("{p} ({:.3}s)", p as f64 / f64::from(r))
                    } else {
                        p.to_string()
                    }
                }
                None => String::new(),
            };
            if lb.extras.is_empty() {
                sec.push(format!("Label:{label}"), val);
            } else {
                let det = lb.extras.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
                sec.push_detail(format!("Label:{label}"), val, det);
            }
            if let Some(pos) = lb.position {
                rep.markers.push(TimelineMarker {
                    label,
                    start_sec: to_sec(pos),
                    end_sec: None,
                    start_sample: Some(pos),
                    end_sample: None,
                    kind: MarkerKind::Cue,
                });
            }
        }
        for blk in &self.extra_blocks {
            let val = blk.fields.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
            sec.push(blk.kind.clone(), val);
        }
        rep.push_section(sec);
        rep
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_loops_links_labels_and_inspect() {
        let src = "\u{FEFF}#2.00\r\n# comment line\r\nLink { From=441000; To=44100; Smooth=True; Condition=None; }\r\nLoop { From=1000; To=2000; }\r\nLabel { Position=44100; Name='intro_end'; }\r\nLabel { Position=220500; Name=\"chorus\"; }\r\n";
        let sli = Sli::parse(src);
        assert_eq!(sli.version.as_deref(), Some("2.00"));
        assert_eq!(sli.loops.len(), 2);
        assert_eq!(sli.loops[0].kind, "Link");
        assert_eq!((sli.loops[0].from, sli.loops[0].to, sli.loops[0].smooth), (Some(441_000), Some(44_100), Some(true)));
        assert_eq!(sli.loops[0].normalized_range(), Some((44_100, 441_000)));
        assert_eq!(sli.loops[1].normalized_range(), Some((1000, 2000)));
        assert_eq!(sli.first_loop(Some(500_000)), Some((44_100, 441_000)));
        assert_eq!(sli.labels.len(), 2);
        assert_eq!((sli.labels[0].position, sli.labels[0].name.as_str()), (Some(44_100), "intro_end"));
        assert_eq!((sli.labels[1].position, sli.labels[1].name.as_str()), (Some(220_500), "chorus"));

        let rep = sli.to_inspect(Some(44_100), Some("bgm01.ogg.sli"));
        assert_eq!(rep.markers.len(), 4);
        assert_eq!(rep.markers[0].kind, MarkerKind::Loop);
        assert!((rep.markers[0].start_sec - 1.0).abs() < 1e-6);
        assert!((rep.markers[0].end_sec.unwrap() - 10.0).abs() < 1e-6);
        assert_eq!(rep.markers[2].kind, MarkerKind::Cue);
        assert_eq!(rep.markers[2].label, "intro_end");
        assert!(sli.to_table().is_some());
        assert!(sli.to_tree().is_some());
    }
}
