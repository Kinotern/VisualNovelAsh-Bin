//! 结构化文本：按内容认（不看扩展名）——
//! 1. 括号成对（`{}`、`[]`、`()`，跳过双引号、同行单引号与 `//` / `#` / 行首 `;` 注释）且块内按视觉列宽缩进更深；
//! 2. XML 多行标签块（`<tag>...</tag>`）；
//! 3. TOML 节头块（`[section]` / `[[array]]`）。
//!
//! 对不上就照普通文本显示，不猜。
//!
//! 认出来的文本在预览里（`preview::text`）：每级一条很淡的缩进辅助线（画在块开头那一行的缩进处，光标所在的块那一条稍亮）、
//! 行号旁的三角折叠 / 展开块（折叠后那一行后面写 `… N 项`）、光标所在块的一对括号高亮。

use std::collections::HashMap;

/// 制表符视觉列宽。
pub const TAB_COLS: usize = 4;

/// 一个跨行的块。行号从 0 起，位置是字节偏移。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub open: usize,
    pub open_at: usize,
    pub close: usize,
    pub close_at: usize,
    /// 块开头那一行的缩进（视觉列宽）：辅助线按此对齐。
    pub indent: usize,
    /// 是否有可高亮的成对单字符括号（TOML 节头与 XML 标签为 false）。
    pub pair: bool,
    /// 直接在这一块里的项（行）数：不算空行、不算以收尾括号开头的行、不算更里层块里的行。
    pub items: usize,
}

/// 一段文本的结构。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Structure {
    /// 按开头的行排。
    pub blocks: Vec<Block>,
    /// 每个块的直接外层父块（与 `blocks` 一一对应），供按需 O(depth) 还原辅助线链。
    parent: Vec<Option<usize>>,
    /// 从这一行开头的块（一行开了几个跨行的块时取最外层的）。
    pub opens: HashMap<usize, usize>,
    /// 每一行外面套着的最里层块（不含从这一行开头或在这一行收尾的；TOML 含收尾行）。
    enclosing: Vec<Option<usize>>,
    /// 每一行所在的最里层的块（含开头、收尾的那一行）。
    pub inner: Vec<Option<usize>>,
}

/// 一行前导空白的视觉列宽（空格 = 1，Tab 对齐到下一个 4 列倍位）。
#[must_use]
pub fn indent_cols(line: &str) -> usize {
    let mut cols = 0usize;
    for c in line.chars() {
        match c {
            ' ' => cols += 1,
            '\t' => cols = (cols / TAB_COLS + 1) * TAB_COLS,
            _ => break,
        }
    }
    cols
}

/// 将目标视觉列宽换算为该行前导空白内的字节偏移（超过前导空白返回前导空白末尾）。
#[cfg(test)]
#[must_use]
pub fn byte_at_cols(line: &str, target: usize) -> usize {
    let mut cols = 0usize;
    for (i, c) in line.char_indices() {
        if cols >= target {
            return i;
        }
        match c {
            ' ' => cols += 1,
            '\t' => cols = (cols / TAB_COLS + 1) * TAB_COLS,
            _ => return i,
        }
    }
    line.len()
}

fn closer(c: char) -> Option<char> {
    match c {
        '{' => Some('}'),
        '[' => Some(']'),
        '(' => Some(')'),
        _ => None,
    }
}

/// 在 `line[start..]` 中找同行闭合的单引号位置（支持 `\` 转义）；找不到返回 None（英文撇号不误判）。
fn find_single_quote_end(line: &str, start: usize) -> Option<usize> {
    let rest = line.get(start..)?;
    let mut escaped = false;
    for (off, c) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' {
            escaped = true;
        } else if c == '\'' {
            return Some(start + off);
        }
    }
    None
}

/// 单趟 O(N + B) 扫描已按 `(open, open_at)` 排序的嵌套块，构建 `parent` / `enclosing` / `inner` / `opens` 并统计直接子项数。
/// 当 `check_indent` 为 true 时同步校验每条非空块内行的缩进严格大于最内层外包块（由归纳法等价于大于所有外包块）。
fn build_nested(lines: &[String], mut blocks: Vec<Block>, check_indent: bool, close_prefix: Option<&str>) -> Option<Structure> {
    let mut parent = vec![None; blocks.len()];
    let mut enclosing = vec![None; lines.len()];
    let mut inner = vec![None; lines.len()];
    let mut opens = HashMap::with_capacity(blocks.len());
    let mut active: Vec<usize> = Vec::new();
    let mut bi = 0usize;
    for (l, line) in lines.iter().enumerate() {
        let mut closed_inner = None;
        while let Some(&top) = active.last() {
            if blocks[top].close == l {
                active.pop();
                if closed_inner.is_none() {
                    closed_inner = Some(top);
                }
            } else {
                break;
            }
        }
        let enc = active.last().copied();
        enclosing[l] = enc;
        if let Some(k) = enc {
            let trimmed = line.trim_start();
            if !trimmed.is_empty() {
                let is_switch_label = trimmed.starts_with("case ") || trimmed.starts_with("case\t") || trimmed.starts_with("default:");
                if check_indent && indent_cols(line) <= blocks[k].indent && !(is_switch_label && indent_cols(line) == blocks[k].indent) {
                    return None;
                }
                let is_closing = match close_prefix {
                    Some(pref) => trimmed.starts_with(pref),
                    None => trimmed.starts_with(['}', ']', ')']),
                };
                if !is_closing {
                    blocks[k].items += 1;
                }
            }
        }
        let mut opened_inner = None;
        while bi < blocks.len() && blocks[bi].open == l {
            let k = bi;
            bi += 1;
            opens.entry(l).or_insert(k);
            parent[k] = active.last().copied();
            active.push(k);
            opened_inner = Some(k);
        }
        inner[l] = opened_inner.or(closed_inner).or(enc);
    }
    Some(Structure { blocks, parent, opens, enclosing, inner })
}

/// 括号 + 视觉缩进结构识别。
fn analyze_brackets(lines: &[String]) -> Option<Structure> {
    let mut stack: Vec<(usize, usize, char)> = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    let mut block_comment_depth = 0usize;
    for (n, line) in lines.iter().enumerate() {
        // 整行 `;` 注释直接跳过（非块注释内）。
        if block_comment_depth == 0 && line.trim_start().starts_with(';') {
            continue;
        }
        let mut quoted = false;
        let mut escaped = false;
        let mut skip_until = 0usize;
        let bytes = line.as_bytes();
        for (i, c) in line.char_indices() {
            if i < skip_until {
                continue;
            }
            if block_comment_depth > 0 {
                if c == '/' && bytes.get(i + 1) == Some(&b'*') {
                    block_comment_depth += 1;
                    skip_until = i + 2;
                } else if c == '*' && bytes.get(i + 1) == Some(&b'/') {
                    block_comment_depth -= 1;
                    skip_until = i + 2;
                }
                continue;
            }
            if quoted {
                match (escaped, c) {
                    (true, _) => escaped = false,
                    (false, '\\') => escaped = true,
                    (false, '"') => quoted = false,
                    _ => {}
                }
                continue;
            }
            if c == '"' {
                quoted = true;
            } else if c == '\'' {
                if let Some(end) = find_single_quote_end(line, i + 1) {
                    skip_until = end + 1;
                }
            } else if c == '/' && bytes.get(i + 1) == Some(&b'*') {
                block_comment_depth += 1;
                skip_until = i + 2;
            } else if c == '#' || (c == '/' && bytes.get(i + 1) == Some(&b'/')) {
                break;
            } else if let Some(want) = closer(c) {
                stack.push((n, i, want));
            } else if matches!(c, '}' | ']' | ')') {
                let (ln, at, want) = stack.pop()?;
                if want != c {
                    return None;
                }
                if ln < n {
                    blocks.push(Block { open: ln, open_at: at, close: n, close_at: i, indent: indent_cols(&lines[ln]), pair: true, items: 0 });
                }
            }
        }
        // 引号不跨行：没收尾的双引号说明这不是按这种规矩写的文本。
        if quoted {
            return None;
        }
    }
    if !stack.is_empty() || blocks.is_empty() {
        return None;
    }
    blocks.sort_by_key(|b| (b.open, b.open_at));
    build_nested(lines, blocks, true, None)
}

/// TOML 节头解析：`[section]` / `[[array]]`（节头内不含 `=`，且全文存在键值对行 `=`）。
fn is_toml_header(line: &str) -> bool {
    let trimmed = line.trim();
    if !trimmed.starts_with('[') {
        return false;
    }
    // 去掉行尾注释（简单处理，不在引号内的 `#`）。
    let core = trimmed.split('#').next().unwrap_or("").trim();
    let inner = if let Some(s) = core.strip_prefix("[[").and_then(|s| s.strip_suffix("]]")) {
        s
    } else if let Some(s) = core.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
        s
    } else {
        return false;
    };
    let inner = inner.trim();
    !inner.is_empty() && !inner.contains(['=', '[', ']']) && inner.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '"' | '\'' | ' '))
}

fn analyze_toml(lines: &[String]) -> Option<Structure> {
    let headers: Vec<usize> = lines.iter().enumerate().filter(|(_, l)| is_toml_header(l)).map(|(i, _)| i).collect();
    if headers.is_empty() {
        return None;
    }
    let has_kv = lines.iter().any(|l| {
        let t = l.trim();
        !t.is_empty() && !t.starts_with('#') && !is_toml_header(l) && t.contains('=')
    });
    if !has_kv {
        return None;
    }
    let mut blocks = Vec::new();
    for (idx, &start) in headers.iter().enumerate() {
        let limit = headers.get(idx + 1).copied().unwrap_or(lines.len());
        let mut end = limit;
        while end > start + 1 && lines[end - 1].trim().is_empty() {
            end -= 1;
        }
        if end > start + 1 {
            let close = end - 1;
            let items = lines[start + 1..=close]
                .iter()
                .filter(|l| {
                    let t = l.trim();
                    !t.is_empty() && !t.starts_with('#')
                })
                .count();
            blocks.push(Block { open: start, open_at: 0, close, close_at: 0, indent: indent_cols(&lines[start]), pair: false, items });
        }
    }
    if blocks.is_empty() {
        return None;
    }
    let parent = vec![None; blocks.len()];
    let mut enclosing = vec![None; lines.len()];
    let mut inner: Vec<Option<usize>> = vec![None; lines.len()];
    let mut opens = HashMap::with_capacity(blocks.len());
    for (k, b) in blocks.iter().enumerate() {
        opens.entry(b.open).or_insert(k);
        for l in b.open..=b.close {
            inner[l] = Some(k);
            if l > b.open {
                enclosing[l] = Some(k);
            }
        }
    }
    Some(Structure { blocks, parent, opens, enclosing, inner })
}

/// 提取 XML 行上的开/闭标签（只处理以 `<` 开头、成对跨行的标签）。
enum XmlLine<'a> {
    Open(&'a str),
    Close(&'a str),
    Other,
}

fn parse_xml_line(line: &str) -> XmlLine<'_> {
    let t = line.trim();
    if !t.starts_with('<') || !t.ends_with('>') || t.starts_with("<?") || t.starts_with("<!") {
        return XmlLine::Other;
    }
    if let Some(rest) = t.strip_prefix("</") {
        let name = rest.trim_end_matches('>').trim();
        if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')) {
            return XmlLine::Close(name);
        }
        return XmlLine::Other;
    }
    if t.ends_with("/>") {
        return XmlLine::Other;
    }
    let after = &t[1..];
    let name_end = after.find(|c: char| c.is_whitespace() || c == '>' || c == '/').unwrap_or(after.len());
    let name = &after[..name_end];
    if name.is_empty() || !name.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | ':' | '.')) {
        return XmlLine::Other;
    }
    // 同行已闭合 `<tag>...</tag>` 不算跨行块。
    if t.ends_with(&format!("</{name}>")) {
        return XmlLine::Other;
    }
    XmlLine::Open(name)
}

fn analyze_xml(lines: &[String]) -> Option<Structure> {
    let mut stack: Vec<(usize, &str)> = Vec::new();
    let mut blocks: Vec<Block> = Vec::new();
    for (n, line) in lines.iter().enumerate() {
        match parse_xml_line(line) {
            XmlLine::Open(tag) => stack.push((n, tag)),
            XmlLine::Close(tag) => {
                let (ln, open_tag) = stack.pop()?;
                if open_tag != tag {
                    return None;
                }
                if ln < n {
                    blocks.push(Block { open: ln, open_at: 0, close: n, close_at: 0, indent: indent_cols(&lines[ln]), pair: false, items: 0 });
                }
            }
            XmlLine::Other => {}
        }
    }
    if !stack.is_empty() || blocks.is_empty() {
        return None;
    }
    blocks.sort_by_key(|b| b.open);
    build_nested(lines, blocks, false, Some("</"))
}

/// 认结构；先尝试括号+视觉缩进，再尝试 XML 标签块与 TOML 节头；都不是给 None。
#[must_use]
pub fn analyze(lines: &[String]) -> Option<Structure> {
    analyze_brackets(lines).or_else(|| analyze_xml(lines)).or_else(|| analyze_toml(lines))
}

impl Structure {
    /// 折叠了 `folded`（块的开头行）之后看得见的行。
    #[must_use]
    pub fn visible(&self, folded: &std::collections::HashSet<usize>, n: usize) -> Vec<usize> {
        let mut v = Vec::with_capacity(n);
        let mut l = 0;
        while l < n {
            v.push(l);
            match self.opens.get(&l).filter(|_| folded.contains(&l)).and_then(|&k| self.blocks.get(k)) {
                Some(b) => l = b.close + 1,
                None => l += 1,
            }
        }
        v
    }

    /// 让第 `line` 行看得见：把套着它的、折叠着的块都展开。
    pub fn reveal(&self, folded: &mut std::collections::HashSet<usize>, line: usize) {
        folded.retain(|&o| self.opens.get(&o).and_then(|&k| self.blocks.get(k)).is_none_or(|b| !(b.open < line && line <= b.close)));
    }

    /// 从第 `line` 行开头的块（能折叠的）。
    #[must_use]
    pub fn block_at(&self, line: usize) -> Option<&Block> {
        self.opens.get(&line).and_then(|&k| self.blocks.get(k))
    }

    fn push_chain(&self, mut cur: Option<usize>, out: &mut Vec<usize>) {
        let start = out.len();
        while let Some(k) = cur {
            out.push(k);
            cur = self.parent.get(k).copied().flatten();
        }
        out[start..].reverse();
    }

    /// 第 `line` 行的辅助线：外面套着的各块（开头的视觉缩进列宽，块的编号），从外到里。
    #[must_use]
    pub fn guides(&self, line: usize) -> Vec<(usize, usize)> {
        let Some(enc) = self.enclosing.get(line).copied().flatten() else {
            return Vec::new();
        };
        let mut keys = Vec::new();
        self.push_chain(Some(enc), &mut keys);
        keys.into_iter().filter_map(|k| self.blocks.get(k).map(|b| (b.indent, k))).collect()
    }

    /// 第 `line` 行之前边界处（例如 diff 红块删除行插在 `line` 之前）套着的各块（视觉缩进列宽，块编号），从外到里。
    /// 包含所有满足 `b.open < line && line <= b.close` 的块，使红绿差异块中的缩进辅助线不断裂。
    #[must_use]
    pub fn guides_before(&self, line: usize) -> Vec<(usize, usize)> {
        let mut keys = Vec::new();
        if let Some(enc) = self.enclosing.get(line).copied().flatten() {
            self.push_chain(Some(enc), &mut keys);
        }
        if let Some(prev) = line.checked_sub(1) {
            let mut add_if_spans = |start: Option<usize>| {
                let mut cur = start;
                while let Some(k) = cur {
                    if let Some(b) = self.blocks.get(k)
                        && b.open < line
                        && line <= b.close
                        && !keys.contains(&k)
                    {
                        keys.push(k);
                    }
                    cur = self.parent.get(k).copied().flatten();
                }
            };
            add_if_spans(self.enclosing.get(prev).copied().flatten());
            add_if_spans(self.inner.get(prev).copied().flatten());
            add_if_spans(self.opens.get(&prev).copied());
        }
        keys.sort_unstable();
        keys.into_iter().filter_map(|k| self.blocks.get(k).map(|b| (b.indent, k))).collect()
    }

    /// 估算该结构化文档的缩进台阶（视觉列宽，如 2 或 4），用于编辑过程中括号暂未闭合时的不闪烁回退辅助线。
    #[must_use]
    pub fn indent_step(&self, lines: &[String]) -> usize {
        let mut min_step = usize::MAX;
        for b in self.blocks.iter().take(256) {
            for l in (b.open + 1)..b.close {
                if let Some(txt) = lines.get(l)
                    && !txt.trim().is_empty()
                {
                    let c = indent_cols(txt);
                    if c > b.indent {
                        min_step = min_step.min(c - b.indent);
                        break;
                    }
                }
            }
            if min_step == 1 {
                break;
            }
        }
        if min_step == usize::MAX || min_step == 0 { 2 } else { min_step }
    }

    /// 光标在第 `line` 行时“当前块”：它所在的最里层的块（编号）。
    #[must_use]
    pub fn current(&self, line: usize) -> Option<usize> {
        self.inner.get(line).copied().flatten()
    }
}

/// 编辑态下括号暂未闭合时的轻量按缩进台阶辅助线（仅在文档本身已识别为结构化文本时使用，防止键入过程闪烁）。
#[must_use]
pub fn fallback_guides(line: &str, step: usize) -> Vec<(usize, bool)> {
    let step = step.max(1);
    let cols = indent_cols(line);
    if cols < step {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut c = 0usize;
    while c < cols {
        out.push((c, false));
        c += step;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn lines(s: &str) -> Vec<String> {
        s.lines().map(str::to_owned).collect()
    }

    /// PSB 值树那样的转储：块、辅助线、项数、折叠。
    #[test]
    fn value_tree() {
        let t = lines("root {\n  \"a\": 1,\n  \"list\": [\n    1,\n    2\n  ],\n  \"s\": \"x}\"\n}");
        let s = analyze(&t).unwrap();
        assert_eq!(s.blocks.len(), 2);
        assert_eq!(s.blocks[0].items, 3);
        assert_eq!(s.blocks[1].items, 2);
        assert_eq!(s.guides(3), vec![(0, 0), (2, 1)]);
        assert_eq!(s.guides(1), vec![(0, 0)]);
        assert!(s.guides(0).is_empty() && s.guides(7).is_empty());
        assert_eq!(s.current(3).map(|k| s.blocks[k].open), Some(2));
        assert_eq!(s.current(7).map(|k| s.blocks[k].open), Some(0));
        let mut folded = HashSet::from([2]);
        assert_eq!(s.visible(&folded, t.len()), vec![0, 1, 2, 6, 7]);
        folded.insert(0);
        assert_eq!(s.visible(&folded, t.len()), vec![0]);
        s.reveal(&mut folded, 4);
        assert!(folded.is_empty());
    }

    /// 制表符视觉列宽、单引号与行注释里的孤立括号不破坏结构识别。
    #[test]
    fn tabs_comments_and_single_quotes() {
        let t = lines("  root {\n\t// stray }\n\t; comment ]\n\t# hash )\n\tval = '{',\n  }");
        let s = analyze(&t).unwrap();
        assert_eq!(s.blocks.len(), 1);
        assert_eq!(indent_cols("  a"), 2);
        assert_eq!(indent_cols("\ta"), 4);
        assert_eq!(byte_at_cols("\ta", 4), 1);
    }

    /// TOML 节头与 XML 标签块折叠。
    #[test]
    fn toml_and_xml_folding() {
        let toml = lines("[meta]\nname = \"a\"\n\n[[items]]\nid = 1\nval = 2");
        let s = analyze(&toml).unwrap();
        assert_eq!(s.blocks.len(), 2);
        assert_eq!((s.blocks[0].open, s.blocks[0].close, s.blocks[0].items), (0, 1, 1));
        assert_eq!((s.blocks[1].open, s.blocks[1].close, s.blocks[1].items), (3, 5, 2));
        assert!(!s.blocks[0].pair);

        let xml = lines("<root>\n  <child id=\"1\">\n    <leaf>ok</leaf>\n  </child>\n</root>");
        let x = analyze(&xml).unwrap();
        assert_eq!(x.blocks.len(), 2);
        assert_eq!((x.blocks[0].open, x.blocks[0].close), (0, 4));
        assert_eq!((x.blocks[1].open, x.blocks[1].close), (1, 3));
    }

    /// 不是结构化文本：括号不配对、块里的行没缩进、只有一行里的括号、引号没收尾。
    #[test]
    fn not_structured() {
        assert!(analyze(&lines("a (笑\nb")).is_none());
        assert!(analyze(&lines("{\nx\n}")).is_none());
        assert!(analyze(&lines("[tag a=1]\ntext")).is_none());
        assert!(analyze(&lines("{\n  ]\n}")).is_none());
        assert!(analyze(&lines("{\n  \"x\n}")).is_none());
        // 空行不算没缩进。
        assert!(analyze(&lines("{\n\n  x\n}")).is_some());
    }

    /// 红绿差异块的删除行边界（`guides_before`）与编辑态临时不闭合时的回退辅助线（`fallback_guides`）。
    #[test]
    fn diff_boundary_and_edit_fallback_guides() {
        let t = lines("#psb v3\n{\n  hash: \"new\"\n  scenes: [\n    {\n      a: 1\n    }\n  ]\n}");
        let s = analyze(&t).unwrap();
        assert_eq!(s.indent_step(&t), 2);
        // 第 2 行（`  hash: "new"`）位于缩进 0 的 `{` 块内，其前的删除行应得到相同缩进辅助线。
        assert_eq!(s.guides_before(2), vec![(0, 0)]);
        // 紧邻第 6 行闭合 `    }` 之前的删除行仍处于 `{` / `[` / `{`（缩进 0、2、4）内部。
        assert_eq!(s.guides_before(6), vec![(0, 0), (2, 1), (4, 2)]);
        // 紧邻第 8 行顶层 `}` 之前的删除行仍处于块 0（缩进 0）内部。
        assert_eq!(s.guides_before(8), vec![(0, 0)]);
        // 编辑途中括号未闭合时，回退辅助线按 `indent_step` 保持对齐。
        assert_eq!(fallback_guides("      a: 1", 2), vec![(0, false), (2, false), (4, false)]);
        assert!(fallback_guides("{", 2).is_empty());
    }

    /// 块注释内孤立括号与 `switch` / `case` 标签不破坏结构折叠识别。
    #[test]
    fn block_comments_and_switch_case() {
        let t =
            lines("function demo(x) {\n\t/* stray ( { ]\n\t   still comment */\n\tswitch (x) {\n\tcase 1:\n\t\treturn 1;\n\tdefault:\n\t\treturn 0;\n\t}\n}");
        let s = analyze(&t).unwrap();
        assert_eq!(s.blocks.len(), 2);
        assert_eq!((s.blocks[0].open, s.blocks[0].close), (0, 9));
        assert_eq!((s.blocks[1].open, s.blocks[1].close), (3, 8));
    }
}
