//! 正文、名字的写法换成移植包的写法。
//!
//! 按引擎排正文的函数逐字节读（g3 0x40A300、old 0x40B740，IDA 9.5 反编译核对过；逆向笔记 §5.1、§9.7）：
//!
//! | 正文里 | 引擎 | 写成 |
//! |---|---|---|
//! | 双字节首字节（exe 的首字节表）+ 后一字节 | 一个字 | 这个字 |
//! | TAB | 跳过（`case 9`） | 不写 |
//! | CR、LF | 报错，后面不显示 | `{native:…}`（到结尾） |
//! | `(` … `)`（最多 128 字节） | 句中代码，只看第一个字母 | 见下 |
//! | `(e)` `(E)`（第一个字母 e） | 换行（存成 0x0A） | 换行 |
//! | `(y=注音)`（第一个字母 y，注音从第 3 个字节起） | 注音记在“字的序号”那一格，序号是代码前面已经排好的字数：g2 以后不算换行（`v22 - v139`），old 连换行一起算（`v22`）。排完以后换行从字的数组里删掉、注音数组不动，所以注音落在**代码后面的那一个字**上（old 在前面有换行时往后错开换行的个数） | `{r:字|注音}` |
//! | 其它代码（`(c=…)` `(s=…)` `(f=…)` `(r)` g1 的 `(h)`，不认识的字母整段吞掉） | 字色、影色、字体、恢复、占位…… | `{native:(…)}` |
//! | `<…>`（g2 以后）、`"…"`（old） | 原样段：里面的字照排，不解释代码 | 里面的字 |
//! | `:名` `@名` `_名`（到双字节首字节、结尾为止，g2 以后遇 `(` 也停，最多 64 字节） | 变量展开 | `:NamePrefix` / `:NameSuffix`（玩家的姓 / 名，逆向笔记 §2.3）是 `{player:0}` / `{player:1}`；别的变量 `{var:小写名}`（引擎的变量名不分大小写）；不是变量名的写法 `{native:…}` |
//! | 别的单字节 | 一个字 | 这个字（`{` `}` 写成 `{{` `}}`） |
//!
//! 注音一格 10 字节（3 个字 + 字数 + 宽度），超过 3 个字的注音引擎会显示错（字数、宽度盖住第 4、5 个字）；这里照写全部注音。
//! 注音后面没有字、后面先遇到变量展开（字数不定）、几个注音落在同一个字上（后一个盖掉前一个）的，没落到字上的注音写 `{native:…}`。
//! `{native:…}` 里照抄原文；花括号、控制字符、解不出的字节写成 `\xHH`。

use anyhow::{Result, bail};

use crate::text::Codepage;

/// 正文的写法分两代（exe 里排正文的函数按 `(` 之后的那个字节分派，见 [`crate::exe::Exe::text_form`]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Form {
    /// old：原样段是 `"…"`，注音的序号连换行一起算，变量名不在 `(` 停。
    Old,
    /// g2 以后：原样段是 `<…>`。
    New,
}

/// 转换的结果。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Converted {
    pub text: String,
    /// 写成 `{native:…}` 的个数。
    pub natives: usize,
    /// 展开的变量（`{var:…}` 里的 id）。
    pub vars: Vec<String>,
}

/// 按引擎读正文：编码、exe 的首字节表、正文的写法（不知道时只在用得到的地方报错）。
pub struct Markup<'a> {
    pub cp: Codepage,
    pub lead: &'a dyn Fn(u8) -> bool,
    pub form: Option<Form>,
}

enum Item {
    Char(char),
    Newline,
    Native(String),
    Var(String),
    Ruby(Vec<u8>),
}

/// 一个字的文字：按引擎的编码解（同一个字有两种编码的也解成那个字，引擎画字用的是 Shift-JIS 字体，GDI 按代码页取字形）；解不出是 `None`。
fn one_char(cp: Codepage, raw: &[u8]) -> Option<char> {
    if let &[b] = raw
        && b < 0x80
        && !matches!(cp, Codepage::Utf16Le | Codepage::Utf16Be | Codepage::Iso2022Jp)
    {
        return Some(char::from(b));
    }
    let enc = match cp {
        Codepage::Cp932 => Some(encoding_rs::SHIFT_JIS),
        Codepage::Cp949 => Some(encoding_rs::EUC_KR),
        other => encoding_rs::Encoding::for_label(other.name().as_bytes()),
    };
    if let Some(enc) = enc {
        let mut buf = [0u8; 8];
        let mut dec = enc.new_decoder_without_bom_handling();
        let (res, _, written) = dec.decode_to_utf8_without_replacement(raw, &mut buf, true);
        if matches!(res, encoding_rs::DecoderResult::InputEmpty)
            && let Ok(s) = std::str::from_utf8(&buf[..written])
        {
            let mut chars = s.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                return Some(c);
            }
        }
        return None;
    }
    let s = crate::text::decode(raw, cp);
    if !s.contains("{\\x") {
        let mut chars = s.chars();
        if let (Some(c), None) = (chars.next(), chars.next()) {
            return Some(c);
        }
    }
    None
}

/// 把正文里的一个字写进 `out`（`{` `}` 写成 `{{` `}}`）。
fn push_literal(out: &mut String, c: char) {
    match c {
        '{' => out.push_str("{{"),
        '}' => out.push_str("}}"),
        _ => out.push(c),
    }
}

impl Markup<'_> {
    /// 从 `at` 起的一个字的长度（双字节首字节 + 后一字节，或一个字节）。
    fn char_len(&self, raw: &[u8], at: usize) -> usize {
        if (self.lead)(raw[at]) && at + 1 < raw.len() { 2 } else { 1 }
    }

    /// `{native:…}` 的里面：照抄，花括号、控制字符、解不出的字节写 `\xHH`。
    fn native_body(&self, raw: &[u8]) -> String {
        use std::fmt::Write as _;
        let mut out = String::new();
        let mut i = 0;
        while i < raw.len() {
            let n = self.char_len(raw, i);
            let bytes = &raw[i..i + n];
            match one_char(self.cp, bytes) {
                Some(c) if !matches!(c, '{' | '}' | '\\') && !c.is_control() => out.push(c),
                _ => {
                    for b in bytes {
                        let _ = write!(out, "\\x{b:02X}");
                    }
                }
            }
            i += n;
        }
        out
    }

    fn native(&self, raw: &[u8]) -> Item {
        Item::Native(format!("{{native:{}}}", self.native_body(raw)))
    }

    /// 一个字：解得出是这个字，解不出写 `{native:\xHH}`。
    fn char_item(&self, bytes: &[u8]) -> Item {
        match one_char(self.cp, bytes) {
            Some(c) if !c.is_control() => Item::Char(c),
            _ => self.native(bytes),
        }
    }

    fn need_form(&self, what: &str) -> Result<Form> {
        match self.form {
            Some(f) => Ok(f),
            None => bail!(
                "{}",
                trf!(
                    "{what}：引擎两代的读法不同，exe 里没认出是哪一代（排正文的函数）",
                    "{what}: the two engine generations read this differently and the exe's generation was not recognised (its text layout routine)"
                )
            ),
        }
    }

    /// 正文（`&编号"…"` 引号里面的字节）。
    pub fn message(&self, raw: &[u8]) -> Result<Converted> {
        let mut items = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            let b = raw[i];
            if b == 0 || b == b'\r' || b == b'\n' {
                // 引擎在 NUL 停下；遇到 CR、LF 报错返回：后面的都不显示。
                items.push(self.native(&raw[i..]));
                break;
            }
            if b == b'\t' {
                i += 1;
                continue;
            }
            if (self.lead)(b) {
                let n = self.char_len(raw, i);
                items.push(self.char_item(&raw[i..i + n]));
                i += n;
                continue;
            }
            match b {
                b'(' => {
                    // 读到 `)` 为止，最多 128 个字节。
                    let Some(close) = raw[i + 1..].iter().take(128).position(|&c| c == b')').map(|p| i + 1 + p) else {
                        items.push(self.native(&raw[i..]));
                        break;
                    };
                    let body = &raw[i + 1..close];
                    match body.first() {
                        Some(b'e' | b'E') => items.push(Item::Newline),
                        Some(b'y' | b'Y') if body.len() > 2 => items.push(Item::Ruby(raw[i..=close].to_vec())),
                        _ => items.push(self.native(&raw[i..=close])),
                    }
                    i = close + 1;
                }
                b'<' | b'"' if (b == b'<') == (self.need_form_if_raw(b)? == Form::New) => {
                    let end = if b == b'<' { b'>' } else { b'"' };
                    let Some(close) = raw[i + 1..].iter().take(128).position(|&c| c == end).map(|p| i + 1 + p) else {
                        items.push(self.native(&raw[i..]));
                        break;
                    };
                    let mut k = i + 1;
                    while k < close {
                        let n = self.char_len(raw, k).min(close - k);
                        items.push(self.char_item(&raw[k..k + n]));
                        k += n;
                    }
                    i = close + 1;
                }
                b':' | b'@' | b'_' => {
                    let mut k = i;
                    while k < raw.len() && k - i < 64 && raw[k] != 0 && !(self.lead)(raw[k]) {
                        if raw[k] == b'(' && self.need_form("变量名后面紧跟 (")? == Form::New {
                            break;
                        }
                        k += 1;
                    }
                    items.push(self.variable(&raw[i..k]));
                    i = k;
                }
                _ => {
                    items.push(self.char_item(&raw[i..=i]));
                    i += 1;
                }
            }
        }
        self.render(items)
    }

    /// `<`、`"` 是不是原样段要看是哪一代（只有正文里真有这两个字节时才要知道）。
    fn need_form_if_raw(&self, b: u8) -> Result<Form> {
        self.need_form(if b == b'<' { "正文里的 <" } else { "正文里的 \"" })
    }

    fn variable(&self, name: &[u8]) -> Item {
        let text = String::from_utf8_lossy(name).to_lowercase();
        match text.as_str() {
            ":nameprefix" => return Item::Var("{player:0}".to_owned()),
            ":namesuffix" => return Item::Var("{player:1}".to_owned()),
            _ => {}
        }
        match var_id(&text) {
            Some(id) => Item::Var(id),
            None => self.native(name),
        }
    }

    /// 排好的项 → 文字：注音落到它后面的那个字上（见模块说明）。
    fn render(&self, items: Vec<Item>) -> Result<Converted> {
        let mut out = Converted { text: String::with_capacity(items.len() * 3), ..Default::default() };
        if !items.iter().any(|it| matches!(it, Item::Ruby(_))) {
            for it in items {
                match it {
                    Item::Char(c) => push_literal(&mut out.text, c),
                    Item::Newline => out.text.push('\n'),
                    Item::Var(v) if v.starts_with('{') => out.text.push_str(&v),
                    Item::Var(v) => {
                        out.text.push_str("{var:");
                        out.text.push_str(&v);
                        out.text.push('}');
                        out.vars.push(v);
                    }
                    Item::Native(n) => {
                        out.text.push_str(&n);
                        out.natives += 1;
                    }
                    Item::Ruby(_) => {}
                }
            }
            return Ok(out);
        }
        // 每个字排好后的序号（换行删掉以后）；前面有变量展开时不知道（展开的字数不定）。
        let mut index: Vec<Option<usize>> = vec![None; items.len()];
        // 注音记在第几格。
        let mut slot: Vec<Option<usize>> = vec![None; items.len()];
        let (mut chars, mut newlines, mut known) = (0usize, 0usize, true);
        for (k, it) in items.iter().enumerate() {
            match it {
                Item::Char(_) => {
                    index[k] = known.then_some(chars);
                    chars += 1;
                }
                Item::Newline => newlines += 1,
                Item::Var(_) => known = false,
                Item::Ruby(_) if known => {
                    slot[k] = Some(if newlines > 0 && self.need_form("换行之后的注音")? == Form::Old { chars + newlines } else { chars });
                }
                Item::Ruby(_) | Item::Native(_) => {}
            }
        }
        // 每个字上的注音：同一格后写的盖掉先写的。
        let mut ruby_of: Vec<Option<usize>> = vec![None; items.len()];
        for (k, s) in slot.iter().enumerate() {
            if let Some(s) = s
                && let Some(target) = (k + 1..items.len()).find(|&t| index[t] == Some(*s))
            {
                ruby_of[target] = Some(k);
            }
        }
        // 写得成 `{r:…}` 的：字 → 写法；用掉的注音。
        let mut written: Vec<Option<String>> = vec![None; items.len()];
        let mut used = vec![false; items.len()];
        for (t, r) in ruby_of.iter().enumerate() {
            if let (Some(r), Item::Char(c)) = (r, &items[t])
                && let Some(w) = self.ruby(&items[*r], *c)
            {
                written[t] = Some(w);
                used[*r] = true;
            }
        }
        for (k, it) in items.iter().enumerate() {
            match it {
                Item::Char(c) => match &written[k] {
                    Some(r) => out.text.push_str(r),
                    None => push_literal(&mut out.text, *c),
                },
                Item::Newline => out.text.push('\n'),
                Item::Var(v) if v.starts_with('{') => out.text.push_str(v),
                Item::Var(v) => {
                    out.text.push_str("{var:");
                    out.text.push_str(v);
                    out.text.push('}');
                    out.vars.push(v.clone());
                }
                Item::Native(n) => {
                    out.text.push_str(n);
                    out.natives += 1;
                }
                Item::Ruby(_) if used[k] => {}
                Item::Ruby(raw) => {
                    out.text.push_str("{native:");
                    out.text.push_str(&self.native_body(raw));
                    out.text.push('}');
                    out.natives += 1;
                }
            }
        }
        Ok(out)
    }

    /// `{r:字|注音}`；字或注音里有写不进去的东西（花括号、`|`、解不出的字节）时是 `None`。
    fn ruby(&self, ruby: &Item, base: char) -> Option<String> {
        let Item::Ruby(raw) = ruby else { return None };
        // `(y=` 之后到 `)` 之前；引擎从第 3 个字节读起，逐字拷（双字节按首字节表）。
        let body = &raw[3..raw.len() - 1];
        let mut text = String::new();
        let mut i = 0;
        while i < body.len() {
            let n = self.char_len(body, i);
            text.push(one_char(self.cp, &body[i..i + n])?);
            i += n;
        }
        let bad = |c: char| matches!(c, '{' | '}' | '|') || c.is_control();
        (!text.is_empty() && !text.chars().any(bad) && !bad(base)).then(|| format!("{{r:{base}|{text}}}"))
    }

    /// 只显示、不解释代码的文字（选项、章节标题）：每个字照写，`{` `}` 写成 `{{` `}}`，解不出的字节写 `{native:\xHH}`。
    pub fn plain(&self, raw: &[u8]) -> Converted {
        let mut out = Converted::default();
        let mut i = 0;
        while i < raw.len() {
            let n = self.char_len(raw, i);
            match self.char_item(&raw[i..i + n]) {
                Item::Char(c) => push_literal(&mut out.text, c),
                Item::Native(s) => {
                    out.text.push_str(&s);
                    out.natives += 1;
                }
                _ => {}
            }
            i += n;
        }
        out
    }
}

/// 变量的 id：名字小写（引擎 `CharLowerA` 后再查）；`名[数]` 的下标不是 0 时带上 `[数]`（每个整型变量是 100 个格子）。
/// 不是 `:` `@` `_` 开头、后面是字母数字下划线的写法是 `None`。
pub fn var_id(text: &str) -> Option<String> {
    let lower = text.to_lowercase();
    let (name, index) = match lower.split_once('[') {
        Some((n, rest)) => (n, Some(rest.strip_suffix(']')?)),
        None => (lower.as_str(), None),
    };
    let mut cs = name.chars();
    let ok = matches!(cs.next(), Some(':' | '@' | '_')) && name.len() > 1 && cs.all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !ok {
        return None;
    }
    match index {
        None => Some(name.to_owned()),
        Some(i) => {
            let k: u32 = i.parse().ok().filter(|_| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))?;
            Some(if k == 0 { name.to_owned() } else { format!("{name}[{k}]") })
        }
    }
}

#[cfg(test)]
#[path = "../test/port_text.rs"]
mod tests;
