//! 脚本的排版：把引擎那种挤在一起的写法排成好读的样子，并且能一字不差地排回去。
//!
//! 原脚本一行里常常连着好几条语句，赋值和条件是逆波兰式，块用编号配对：
//!
//! ```text
//! 52("_GRPName","bg15")42("DrawBG","00Draw.dat")
//! &8434"昼休み……"_CharUP=0,
//! 120,5(_ChangeFlag,0,=,){_Target[1]=_Target,1,+,
//! }5;121,6{
//! 124()}6;
//! ```
//!
//! 排版后一行一条语句，块里缩进：
//!
//! ```text
//! 52("_GRPName", "bg15") \
//! 42("DrawBG", "00Draw.dat")
//! text(8434, "昼休み……") \
//! _CharUP = 0
//! if (_ChangeFlag == 0) { \
//!     _Target[1] = _Target + 1
//! } \
//! else {
//!     break \
//! }
//! ```
//!
//! | 排版后 | 原来的写法 |
//! |---|---|
//! | 行尾的 ` \` | 原脚本里下一条语句接在同一行（没有换行） |
//! | `命令号(a, b, c)` | `命令号(a,b,c)` |
//! | `变量 = a + 1` | `变量=a,1,+,`（逆波兰式 ↔ 中缀；`==` 是 `=`，`!=` 是 `!`） |
//! | `if (条件) {` / `else if (条件) {` / `else {` / `until (条件) {` | `120,N(…){` / `122,N(…){` / `121,N{` / `123,N(…){` |
//! | `}` | `}N;` |
//! | `break`、`continue` | `124()`、`125()` |
//! | `text("正文")` / `text(编号, "正文")` | `&编号"正文"`（编号是上一句加一时不写；单引号括的照样用单引号） |
//! | `` `……` `` | 原样的一条语句或一整行（不合上面任何一种写法的） |
//!
//! - 块的编号 N 在一个脚本里从 0 起依次加一，所以不写；不按这个规律的写成 `if#7 (…) {`。
//! - 中缀式里嵌套的运算都加括号（`(a == 0) | (b == 1)`），同一个运算符连着从左到右的不加（`a + b + c`）；
//!   引擎的运算没有优先级之分（逆波兰式本来就不需要），所以这里也不引入优先级。
//! - 写不成中缀的式子（项数对不上等）保持原样：`变量=a,b,` 这种以逗号结尾的就是原样的逆波兰式。
//! - `$标签`、`~回想注释`、`/` 和 `;` 开头的注释、`%`、`\` 不变；说话人 `#名字,图条=语音` 写成 `name("名字", plate=…, voice=…)`。
//! - `until` 是“循环，直到条件成立”：条件成立就跳过这一块，不成立就执行、到 `}` 再回来判断。
//!
//! 排版是纯文本变换：[`format`] 之后一定能用 [`unformat`] 还原（排版时就验证过，还原不了的脚本整个不排版）。

use anyhow::{Context, Result, bail, ensure};

/// 逆波兰式里的运算符 ↔ 中缀里的写法。
const OPS: [(&str, &str); 12] =
    [("+", "+"), ("-", "-"), ("*", "*"), ("/", "/"), ("%", "%"), ("&", "&"), ("|", "|"), ("^", "^"), ("=", "=="), ("!", "!="), (">", ">"), ("<", "<")];

/// 块命令 ↔ 关键字（按关键字长度降序预排，`else if` 在 `else` 前面）。
const BLOCKS: [(u32, &str, bool); 4] = [(122, "else if", true), (123, "until", true), (121, "else", false), (120, "if", true)];

const BREAK: &str = "124()";
const CONTINUE: &str = "125()";
const CONTINUE_MARK: &str = " \\";
/// 一句正文：`text("……")`。
const TEXT: &str = "text";
const INDENT: &str = "    ";

/// 按最外层的逗号切开（引号、方括号、圆括号里面的不算）。
fn split_commas(s: &str) -> Vec<&str> {
    let (mut out, mut start, mut depth, mut quoted) = (Vec::new(), 0, 0i32, false);
    for (i, c) in s.char_indices() {
        match c {
            '"' => quoted = !quoted,
            '[' | '(' if !quoted => depth += 1,
            ']' | ')' if !quoted => depth -= 1,
            ',' if !quoted && depth <= 0 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

/// 一项是不是可以放进中缀式的操作数：数、字符串、变量（可带下标），里面没有空格和会混淆的符号。
fn is_operand(t: &str) -> bool {
    if t.is_empty() {
        return false;
    }
    if t.starts_with('"') {
        return t.len() >= 2 && t.ends_with('"') && !t[1..t.len() - 1].contains('"');
    }
    if t.parse::<i64>().is_ok() {
        return !t.starts_with('+');
    }
    let name_end = t.find('[').unwrap_or(t.len());
    let name_ok = t[..name_end].chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '@' | ':'))
        && !t[..name_end].chars().next().is_some_and(|c| c.is_ascii_digit())
        && name_end > 0;
    let index_ok =
        name_end == t.len() || (t.ends_with(']') && !t[name_end..].contains([' ', '"', '(', ')']) && t.matches('[').count() == t.matches(']').count());
    name_ok && index_ok
}

enum Node {
    Leaf(String),
    Op(&'static str, Box<Node>, Box<Node>),
}

fn print(n: &Node, out: &mut String) {
    match n {
        Node::Leaf(t) => out.push_str(t),
        Node::Op(op, a, b) => {
            // 左边是同一个运算符的不加括号，其余嵌套的都加。
            match &**a {
                Node::Op(inner, ..) if inner != op => {
                    out.push('(');
                    print(a, out);
                    out.push(')');
                }
                _ => print(a, out),
            }
            out.push(' ');
            out.push_str(op);
            out.push(' ');
            match &**b {
                Node::Op(..) => {
                    out.push('(');
                    print(b, out);
                    out.push(')');
                }
                Node::Leaf(_) => print(b, out),
            }
        }
    }
}

/// 逆波兰式（`a,b,+,`）→ 中缀；写不成就 `None`。
fn infix(rpn: &str) -> Option<String> {
    let body = rpn.strip_suffix(',')?;
    let mut stack: Vec<Node> = Vec::new();
    for t in split_commas(body) {
        match OPS.iter().find(|o| o.0 == t) {
            Some(&(_, shown)) => {
                let (b, a) = (stack.pop()?, stack.pop()?);
                stack.push(Node::Op(shown, Box::new(a), Box::new(b)));
            }
            None if is_operand(t) => stack.push(Node::Leaf(t.to_owned())),
            None => return None,
        }
    }
    let root = stack.pop()?;
    if !stack.is_empty() {
        return None;
    }
    let mut out = String::new();
    print(&root, &mut out);
    Some(out)
}

/// 中缀 → 逆波兰式。
fn rpn(expr: &str) -> Result<String> {
    struct P<'a> {
        s: &'a str,
        at: usize,
        out: String,
    }
    impl P<'_> {
        fn space(&mut self) {
            while self.s[self.at..].starts_with(' ') {
                self.at += 1;
            }
        }

        fn operand(&mut self) -> Result<()> {
            self.space();
            let rest = &self.s[self.at..];
            if rest.starts_with('(') {
                self.at += 1;
                self.expr()?;
                self.space();
                ensure!(self.s[self.at..].starts_with(')'), "{}", tr!("式子里少了 )", "missing ) in the expression"));
                self.at += 1;
                return Ok(());
            }
            // 一项：到空格或 ) 为止（引号、方括号里面的不算）。
            let (mut end, mut depth, mut quoted) = (rest.len(), 0i32, false);
            for (i, c) in rest.char_indices() {
                match c {
                    '"' => quoted = !quoted,
                    '[' if !quoted => depth += 1,
                    ']' if !quoted => depth -= 1,
                    ' ' | ')' if !quoted && depth <= 0 => {
                        end = i;
                        break;
                    }
                    _ => {}
                }
            }
            ensure!(
                is_operand(&rest[..end]),
                "{}",
                trf!("式子里的 {} 不是数、字符串或变量", "{} in the expression is not a number, string or variable", &rest[..end])
            );
            self.out.push_str(&rest[..end]);
            self.out.push(',');
            self.at += end;
            Ok(())
        }

        fn expr(&mut self) -> Result<()> {
            self.operand()?;
            loop {
                self.space();
                let rest = &self.s[self.at..];
                if rest.is_empty() || rest.starts_with(')') {
                    return Ok(());
                }
                let end = rest.find(' ').unwrap_or(rest.len());
                let op = OPS
                    .iter()
                    .find(|o| o.1 == &rest[..end])
                    .with_context(|| trf!("式子里的 {} 不是运算符", "{} in the expression is not an operator", &rest[..end]))?;
                self.at += end;
                self.operand()?;
                self.out.push_str(op.0);
                self.out.push(',');
            }
        }
    }
    let mut p = P { s: expr, at: 0, out: String::new() };
    p.expr()?;
    ensure!(p.at == expr.len(), "{}", trf!("式子多出了：{}", "unexpected text in the expression: {}", &expr[p.at..]));
    Ok(p.out)
}

/// 逆波兰式能写成中缀就写（并确认能原样写回去），否则原样。
fn show_expr(raw: &str) -> String {
    match infix(raw) {
        Some(text) if rpn(&text).is_ok_and(|back| back == raw) => text,
        _ => raw.to_owned(),
    }
}

/// 排版后的式子 → 原来的写法：以逗号结尾（或是空的）就是原样的逆波兰式。
fn read_expr(text: &str) -> Result<String> {
    if text.is_empty() || text.ends_with(',') { Ok(text.to_owned()) } else { rpn(text) }
}

/// 逗号后面加 / 去一个空格（引号外面的）。
fn space_commas(s: &str, add: bool) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut quoted = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        out.push(c);
        match c {
            '"' => quoted = !quoted,
            ',' if !quoted => {
                if add {
                    out.push(' ');
                } else if chars.peek() == Some(&' ') {
                    chars.next();
                }
            }
            _ => {}
        }
    }
    out
}

/// 从 `(` 之后找配对的 `)`（引号里的不算）。
fn close_paren(s: &str, from: usize) -> Option<usize> {
    let mut quoted = false;
    for (i, c) in s.char_indices().skip_while(|(i, _)| *i < from) {
        match c {
            '"' => quoted = !quoted,
            ')' if !quoted => return Some(i),
            _ => {}
        }
    }
    None
}

fn digits(s: &str) -> usize {
    s.bytes().take_while(u8::is_ascii_digit).count()
}

/// 一行切成语句（原文的片段）。切不干净返回 `None`。
fn statements(line: &str) -> Option<Vec<&str>> {
    let mut out = Vec::new();
    let mut at = 0;
    while at < line.len() {
        let rest = &line[at..];
        let c = rest.chars().next()?;
        let len = match c {
            // 到行尾的：标签、说话人（# 或 !）、回想里的注释文、注释。
            '$' | '#' | '!' | '~' | '/' | ';' => rest.len(),
            // 单个字符的：结束脚本、下一句不等点击。
            '%' | '\\' => 1,
            '&' => {
                // 正文两端的引号可以是 " 也可以是 '。
                let d = digits(&rest[1..]);
                let open = 1 + d;
                let quote = rest[open..].chars().next().filter(|q| matches!(q, '"' | '\''))?;
                open + 1 + rest[open + 1..].find(quote)? + 1
            }
            '}' => {
                let d = digits(&rest[1..]);
                1 + d + usize::from(rest[1 + d..].starts_with(';'))
            }
            '0'..='9' => {
                let d = digits(rest);
                if rest[d..].starts_with('(') {
                    close_paren(rest, d + 1)? + 1
                } else if rest[d..].starts_with(',') {
                    let id = digits(&rest[d + 1..]);
                    let mut k = d + 1 + id;
                    if id == 0 {
                        return None;
                    }
                    if rest[k..].starts_with('(') {
                        k = close_paren(rest, k + 1)? + 1;
                    }
                    if !rest[k..].starts_with('{') {
                        return None;
                    }
                    k + 1
                } else {
                    return None;
                }
            }
            // 赋值：到行尾。
            _ if c.is_alphabetic() || matches!(c, '_' | '@' | ':') => rest.len(),
            _ => return None,
        };
        out.push(&rest[..len]);
        at += len;
    }
    Some(out)
}

/// 块的编号和嵌套（排版、还原两边用同一套规则）。
#[derive(Default)]
struct Blocks {
    next: u32,
    open: Vec<u32>,
    /// 上一句正文的编号：下一句是它加一时不写编号。
    text: Option<u64>,
}

/// `&编号"正文"` 的编号（没有编号、前面带 0 的不算）。
fn text_number(stmt: &str) -> Option<u64> {
    let d = digits(&stmt[1..]);
    let n: u64 = stmt[1..1 + d].parse().ok()?;
    (n.to_string() == stmt[1..1 + d]).then_some(n)
}

/// `&编号"正文"` → `text("正文")`；编号不是上一句加一时写成 `text(编号, "正文")`。
fn show_text(stmt: &str, blocks: &mut Blocks) -> String {
    let Some(n) = text_number(stmt) else { return stmt.to_owned() };
    let quoted = &stmt[1 + digits(&stmt[1..])..];
    let implicit = blocks.text.is_some_and(|last| last.checked_add(1) == Some(n));
    blocks.text = Some(n);
    if implicit { format!("{TEXT}({quoted})") } else { format!("{TEXT}({n}, {quoted})") }
}

/// `text(…)` → `&编号"正文"`。
fn read_text(text: &str, blocks: &mut Blocks) -> Result<String> {
    let bad = || trf!("应该是 text(\"正文\") 或 text(编号, \"正文\")：{text}", "expected text(\"…\") or text(number, \"…\"): {text}");
    let inner = text.strip_prefix(TEXT).and_then(|t| t.strip_prefix('(')).and_then(|t| t.strip_suffix(')')).with_context(bad)?;
    let d = digits(inner);
    let (n, quoted) = if d > 0 {
        let n: u64 = inner[..d].parse().with_context(bad)?;
        (n, inner[d..].strip_prefix(", ").with_context(bad)?)
    } else {
        (
            blocks.text.and_then(|last| last.checked_add(1)).with_context(|| {
                trf!("文件里第一句正文要写编号：text(编号, \"正文\")：{text}", "the first text in a file needs its number: text(number, \"…\"): {text}")
            })?,
            inner,
        )
    };
    let q = quoted.chars().next().filter(|q| matches!(q, '"' | '\'')).with_context(bad)?;
    ensure!(
        quoted.len() >= 2 && quoted.ends_with(q) && !quoted[1..quoted.len() - 1].contains(q),
        "{}",
        trf!("正文里不能有括它的引号 {q}：{text}", "the text must not contain its own quote {q}: {text}")
    );
    blocks.text = Some(n);
    Ok(format!("&{n}{quoted}"))
}

/// 一条语句 → 排版后的写法。不合规矩的用反引号原样括起来。
fn show(stmt: &str, blocks: &mut Blocks) -> String {
    let raw = || format!("`{stmt}`");
    let first = stmt.chars().next().unwrap_or(' ');
    match first {
        '#' | '!' => crate::speaker::format(stmt).unwrap_or_else(|| stmt.to_owned()),
        '&' => show_text(stmt, blocks),
        '$' | '~' | '/' | ';' | '%' | '\\' => stmt.to_owned(),
        '}' => match blocks.open.last() {
            Some(&id) if stmt == format!("}}{id};") => {
                blocks.open.pop();
                "}".to_owned()
            }
            _ => raw(),
        },
        '0'..='9' => {
            if stmt == BREAK {
                return "break".to_owned();
            }
            if stmt == CONTINUE {
                return "continue".to_owned();
            }
            let d = digits(stmt);
            let num: u32 = stmt[..d].parse().unwrap_or(u32::MAX);
            if stmt[d..].starts_with('(') {
                // 命令：逗号后面加空格（原来就有空格的只能原样）。
                let spaced = space_commas(stmt, true);
                return if space_commas(stmt, false) == stmt { spaced } else { raw() };
            }
            let Some(&(_, word, has_cond)) = BLOCKS.iter().find(|b| b.0 == num) else { return raw() };
            let id_len = digits(&stmt[d + 1..]);
            let Ok(id) = stmt[d + 1..d + 1 + id_len].parse::<u32>() else { return raw() };
            let tail = &stmt[d + 1 + id_len..];
            let cond = match (has_cond, tail.strip_prefix('(').and_then(|t| t.strip_suffix("){"))) {
                (true, Some(c)) => Some(c),
                (false, None) if tail == "{" => None,
                _ => return raw(),
            };
            let tag = if id == blocks.next { String::new() } else { format!("#{id}") };
            blocks.next = id + 1;
            blocks.open.push(id);
            match cond {
                Some(c) => format!("{word}{tag} ({}) {{", show_expr(c)),
                None => format!("{word}{tag} {{"),
            }
        }
        _ => match stmt.split_once('=') {
            Some((lhs, rhs)) if is_operand(lhs) && !lhs.starts_with('"') && lhs.parse::<i64>().is_err() => {
                let shown = show_expr(rhs);
                if shown == rhs { stmt.to_owned() } else { format!("{lhs} = {shown}") }
            }
            _ => raw(),
        },
    }
}

/// 排版后的一条 → 原来的写法。
fn read(text: &str, blocks: &mut Blocks) -> Result<String> {
    if let Some(inner) = text.strip_prefix('`') {
        return Ok(inner
            .strip_suffix('`')
            .with_context(|| trf!("原样语句少了结尾的反引号：{text}", "a raw statement is missing its closing backtick: {text}"))?
            .to_owned());
    }
    if text.starts_with("name(") || text.starts_with("speaker(") {
        return Ok(crate::speaker::parse_named(text)?.raw());
    }
    if text.starts_with(TEXT) && text[TEXT.len()..].starts_with('(') {
        return read_text(text, blocks);
    }
    if text.starts_with('&') {
        if let Some(n) = text_number(text) {
            blocks.text = Some(n);
        }
        return Ok(text.to_owned());
    }
    if text.starts_with(['$', '#', '!', '~', '/', ';', '%', '\\']) {
        return Ok(text.to_owned());
    }
    if text == "}" {
        let id = blocks.open.pop().context(tr!("多了一个 }", "unmatched }"))?;
        return Ok(format!("}}{id};"));
    }
    if text == "break" {
        return Ok(BREAK.to_owned());
    }
    if text == "continue" {
        return Ok(CONTINUE.to_owned());
    }
    // BLOCKS 已按关键字长度降序预排（else if 在 else 前面）。
    for &(num, word, has_cond) in &BLOCKS {
        let Some(rest) = text.strip_prefix(word) else { continue };
        if !rest.starts_with([' ', '#']) {
            continue;
        }
        let (id, rest) = match rest.strip_prefix('#') {
            Some(r) => {
                let d = digits(r);
                (r[..d].parse::<u32>().with_context(|| trf!("块的编号不对：{text}", "bad block id: {text}"))?, &r[d..])
            }
            None => (blocks.next, rest),
        };
        blocks.next = id + 1;
        blocks.open.push(id);
        return if has_cond {
            let cond = rest
                .strip_prefix(" (")
                .and_then(|r| r.strip_suffix(") {"))
                .with_context(|| trf!("应该是 {word} (条件) {{：{text}", "expected {word} (condition) {{: {text}"))?;
            Ok(format!("{num},{id}({}){{", read_expr(cond)?))
        } else {
            ensure!(rest == " {", "{}", trf!("应该是 {word} {{：{text}", "expected {word} {{: {text}"));
            Ok(format!("{num},{id}{{"))
        };
    }
    if text.starts_with(|c: char| c.is_ascii_digit()) {
        return Ok(space_commas(text, false));
    }
    match text.split_once(" = ") {
        Some((lhs, rhs)) if is_operand(lhs) => Ok(format!("{lhs}={}", read_expr(rhs)?)),
        _ if text.contains('=') => Ok(text.to_owned()),
        _ => bail!("{}", trf!("无法解析这一行：{text}", "cannot read this line: {text}")),
    }
}

/// 排版。`body` 是脚本正文（一行对应原文一行，行与行之间是 `\n`）。还原不回去的返回 `None`。
pub fn format(body: &str) -> Option<String> {
    let mut out = String::with_capacity(body.len() * 2);
    let mut blocks = Blocks::default();
    let lines: Vec<&str> = body.split('\n').collect();
    for (n, line) in lines.iter().enumerate() {
        let last_line = n + 1 == lines.len();
        // 空行原样；切不开的、带空格开头结尾的整行原样括起来。
        let parts = if line.is_empty() { Some(Vec::new()) } else { statements(line).filter(|_| !line.starts_with(' ') && !line.ends_with(' ')) };
        match parts {
            Some(parts) if !parts.is_empty() => {
                for (i, stmt) in parts.iter().enumerate() {
                    let closing = stmt.starts_with('}');
                    let text = show(stmt, &mut blocks);
                    // 这一条关掉了一个块：先退一层缩进。`show` 里已经出栈，所以现在的深度就是它该在的位置。
                    let depth = if closing && text == "}" {
                        blocks.open.len()
                    } else {
                        blocks.open.len().saturating_sub(usize::from(text.ends_with('{') && !text.starts_with('`')))
                    };
                    for _ in 0..depth {
                        out.push_str(INDENT);
                    }
                    out.push_str(&text);
                    if i + 1 < parts.len() {
                        out.push_str(CONTINUE_MARK);
                    }
                    if i + 1 < parts.len() || !last_line {
                        out.push('\n');
                    }
                }
            }
            Some(_) => {
                if !last_line {
                    out.push('\n');
                }
            }
            None => {
                out.push('`');
                out.push_str(line);
                out.push('`');
                if !last_line {
                    out.push('\n');
                }
            }
        }
    }
    (unformat(&out).ok().as_deref() == Some(body)).then_some(out)
}

/// 还原成脚本正文。
pub fn unformat(text: &str) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let mut blocks = Blocks::default();
    let lines: Vec<&str> = text.split('\n').collect();
    for (n, line) in lines.iter().enumerate() {
        let line = line.strip_suffix('\r').unwrap_or(line);
        let trimmed = line.trim_start_matches(' ');
        let (content, joined) = match trimmed.strip_suffix(CONTINUE_MARK) {
            Some(c) if !trimmed.starts_with('`') || c.ends_with('`') => (c, true),
            _ => (trimmed, false),
        };
        if !content.is_empty() {
            out.push_str(&read(content, &mut blocks).with_context(|| trf!("正文第 {} 行", "body line {}", n + 1))?);
        }
        if !joined && n + 1 < lines.len() {
            out.push('\n');
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expressions() {
        for (raw, shown) in [
            ("0,", "0"),
            ("_Target,1,+,", "_Target + 1"),
            ("__i,:Skip,+,:Fast,+,", "__i + :Skip + :Fast"),
            ("_a,0,=,_b[_c[1]],-1279,<,|,", "(_a == 0) | (_b[_c[1]] < -1279)"),
            ("_a,_b,_c,*,+,", "_a + (_b * _c)"),
            ("_s,\"a, b\",!,", "_s != \"a, b\""),
            ("@Mode,1,+,2,*,3,-,", "((@Mode + 1) * 2) - 3"),
        ] {
            assert_eq!(infix(raw).as_deref(), Some(shown), "{raw}");
            assert_eq!(rpn(shown).unwrap(), raw);
        }
        // 写不成中缀的：项数不对、有别的符号。
        for raw in ["_a,_b,", "+,", "_a,\\,+,", "_a,_b,+", "", "_a b,1,+,"] {
            assert_eq!(show_expr(raw), raw);
        }
        assert!(rpn("_a +").is_err() && rpn("(_a + 1").is_err() && rpn("_a ? 1").is_err());
    }

    #[test]
    fn layout_roundtrip() {
        let body = "$Start\n52(\"_GRPName\",\"bg15\")42(\"DrawBG\",\"00Draw.dat\")\n&8434\"昼休み、(e)「a, b」\"_CharUP=0,\n\n120,0(_ChangeFlag,0,=,){_Target[1]=_Target,1,+,\n}0;121,1{\n124()}1;\n123,2(__i,13,>,){\n120,7(_x,){\n17(20,1,22,\\,\\,0)}7;122,8(_a,_b,){\n}8;\n}2;\n#絵夢,35=w0001\n_odd=1,2,\n  indented(1)\n}9;\n19(1, 2)\n$End{\\x0D}";
        let text = format(body).unwrap();
        let want = "$Start\n52(\"_GRPName\", \"bg15\") \\\n42(\"DrawBG\", \"00Draw.dat\")\ntext(8434, \"昼休み、(e)「a, b」\") \\\n_CharUP = 0\n\nif (_ChangeFlag == 0) { \\\n    _Target[1] = _Target + 1\n} \\\nelse {\n    break \\\n}\nuntil (__i > 13) {\n    if#7 (_x) {\n        17(20, 1, 22, \\, \\, 0) \\\n    } \\\n    else if (_a,_b,) {\n    }\n}\nname(\"絵夢\", plate=35, voice=\"w0001\")\n_odd=1,2,\n`  indented(1)`\n`}9;`\n`19(1, 2)`\n$End{\\x0D}";
        assert_eq!(text, want);
        assert_eq!(unformat(&text).unwrap(), body);
        // 手改过的：缩进随意、加一条语句。
        let edited = "if (_a != 1) {\n  _b = (_a + 2) * 3\n        break\n}\n";
        assert_eq!(unformat(edited).unwrap(), "120,0(_a,1,!,){\n_b=_a,2,+,3,*,\n124()\n}0;\n");
        assert!(unformat("}\n").is_err());
        // 正文：连号的不写编号，跳号的、带前导 0 的、单引号的照样还原。
        let texts = "&5\"a\"&6'b\"c'\n&9\"d\"&10\"e\"&07\"f\"&11\"g\"";
        let shown = format(texts).unwrap();
        assert_eq!(shown, "text(5, \"a\") \\\ntext('b\"c')\ntext(9, \"d\") \\\ntext(\"e\") \\\n&07\"f\" \\\ntext(\"g\")");
        assert_eq!(unformat(&shown).unwrap(), texts);
        assert!(unformat("text(\"a\")").is_err() && unformat("text(1, \"a\"b\")").is_err());
        assert!(unformat("what\n").is_err());
    }

    /// 四个样本：每个脚本都能排版，排回去和正文一样；统计原样保留的语句。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_roundtrip() {
        use crate::script;
        let (mut scripts, mut plain, mut lines, mut raw, mut rpn_left) = (0, 0, 0usize, 0usize, 0usize);
        for root in crate::samples::games() {
            let game = crate::game::Game::open(Some(root.clone()), None, None).unwrap();
            let keys = game.keys.clone();
            if let Some(idx) = game.archive_of(crate::ini::Category::Script) {
                let arc = game.open_archive(&idx).unwrap();
                for i in 0..arc.index.entries.len() {
                    let bytes = arc.read(i).unwrap();
                    let s = script::Script::parse(bytes, &keys.data).unwrap();
                    let body = s.body_text(crate::game::ENGINE_CODEPAGE);
                    scripts += 1;
                    match format(&body) {
                        Some(text) => {
                            assert_eq!(unformat(&text).unwrap(), body, "{}", arc.index.entries[i].name);
                            lines += text.lines().count();
                            raw += text.lines().filter(|l| l.trim_start().starts_with('`')).count();
                            rpn_left += text.lines().filter(|l| !l.contains('"') && l.trim_end_matches(" \\").ends_with(',')).count();
                        }
                        None => plain += 1,
                    }
                }
            }
        }
        println!("脚本 {scripts} 个，排不了版的 {plain} 个；排版后 {lines} 行，其中原样括起来的 {raw} 行、仍是逆波兰式的赋值约 {rpn_left} 行");
        assert!(scripts > 0 && plain == 0);
    }
}
