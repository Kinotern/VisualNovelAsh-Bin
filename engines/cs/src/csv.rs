//! CatSystem2 的 `.csv`（config.int 的 BGList.csv、nametable.csv 等）：纯文本，有的用逗号分隔，有的用制表符。
//!
//! 可编辑文本是第一行 `.csv encoding=cp932 newline=crlf` 加上原文本身（按这个编码无损解码，解不出的字节写成 `{\xHH}`）；
//! 写回时去掉第一行，按它写的编码和换行还原。换行不一致的（既有 CRLF 又有 LF）写 `newline=mixed`，CR 写成 `{\x0D}`。
//! 第一行缺了哪一项都报错。导出时编回去核对过，没改过的文本写回后与原文件逐字节相同。
//! 表格看法（拆列）只用于显示。

use anyhow::{Context, Result, bail, ensure};

use crate::text::{self, Codepage};

/// 换行：全部 CRLF、全部 LF（没有 CR），别的（混合、单独的 CR）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Newline {
    Crlf,
    Lf,
    Mixed,
}

impl Newline {
    pub fn of(text: &str) -> Self {
        let crlf = text.matches("\r\n").count();
        match (text.matches('\r').count(), text.matches('\n').count()) {
            (0, _) => Newline::Lf,
            (cr, lf) if cr == crlf && lf == crlf => Newline::Crlf,
            _ => Newline::Mixed,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Newline::Crlf => "crlf",
            Newline::Lf => "lf",
            Newline::Mixed => "mixed",
        }
    }

    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "crlf" => Newline::Crlf,
            "lf" => Newline::Lf,
            "mixed" => Newline::Mixed,
            _ => bail!("{}", trf!("无法识别 newline={s}（仅支持 crlf / lf / mixed）", "unknown newline={s} (crlf / lf / mixed)")),
        })
    }

    /// 原文 → 只用 `\n` 换行的文本。
    pub fn flatten(self, text: &str) -> String {
        match self {
            Newline::Crlf => text.replace("\r\n", "\n"),
            Newline::Lf => text.to_owned(),
            Newline::Mixed => text.replace('\r', "{\\x0D}"),
        }
    }

    /// [`Newline::flatten`] 的反操作（编辑器改成 CRLF 的也认）。
    pub fn restore(self, text: &str) -> String {
        let lf = text.replace("\r\n", "\n");
        match self {
            Newline::Crlf => lf.replace('\n', "\r\n"),
            Newline::Lf => lf,
            Newline::Mixed => lf.replace("{\\x0D}", "\r"),
        }
    }
}

/// `键=值` 的一项；没有报错。
pub fn field<'a>(line: &'a str, key: &str) -> Result<&'a str> {
    optional(line, key).with_context(|| trf!("“{line}”缺少 {key}=（重新导出）", "\"{line}\" has no {key}= (export again)"))
}

/// `键=值` 的一项；没有是 None。
pub fn optional<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split_whitespace().find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

/// 原文件 → 可编辑文本（第一行 `.csv encoding=… newline=…`，正文统一成 `\n` 换行）。编不回原文件时报错。
pub fn to_text(bytes: &[u8], cp: Codepage) -> Result<String> {
    let body = text::decode(bytes, cp);
    let nl = Newline::of(&body);
    let out = format!(".csv encoding={} newline={}\n{}", cp.name(), nl.name(), nl.flatten(&body));
    ensure!(restore(&out)?.1 == body, "{}", tr!("CSV 的文本编不回原文件", "the CSV text does not convert back to the original"));
    Ok(out)
}

/// 可编辑文本 → (编码, 原文)。第一行的 `encoding=`、`newline=` 都要写，缺了报错。
fn restore(edited: &str) -> Result<(Codepage, String)> {
    let (head, body) = edited.split_once('\n').unwrap_or((edited, ""));
    let head = head.trim_end_matches('\r');
    ensure!(
        head.starts_with(".csv "),
        "{}",
        tr!("缺少第一行 .csv encoding=… newline=…（重新导出）", "the first line .csv encoding=… newline=… is missing (export again)")
    );
    let cp = Codepage::parse(field(head, "encoding")?)?;
    let nl = Newline::parse(field(head, "newline")?)?;
    Ok((cp, nl.restore(body)))
}

/// 可编辑文本 → 文件字节：编码、换行按第一行写的。
pub fn from_text(edited: &str) -> Result<Vec<u8>> {
    let (cp, body) = restore(edited)?;
    text::to_bytes(&body, cp)
}

/// 分隔符（只供浏览时拆列）：哪一行有制表符就是制表符分隔，否则逗号。引擎按表的用途定：名称表是制表符，背景表是逗号。
pub fn separator<'a>(mut lines: impl Iterator<Item = &'a str>) -> char {
    if lines.any(|l| l.contains('\t')) { '\t' } else { ',' }
}

/// 拆一行。双引号括起的字段里可以有分隔符，`""` 是一个引号；没有引号的字段原样保留（不去空白）。
pub fn split(line: &str, sep: char) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' if quoted => quoted = false,
            '"' if cur.is_empty() => quoted = true,
            c if c == sep && !quoted => out.push(std::mem::take(&mut cur)),
            c => cur.push(c),
        }
    }
    out.push(cur);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_fields() {
        assert_eq!(split("○,校門,bg01a_191,,", ','), ["○", "校門", "bg01a_191", "", ""]);
        assert_eq!(split("0\t光理\tca\t%f%nS", '\t'), ["0", "光理", "ca", "%f%nS"]);
        assert_eq!(split(r#"a,"b,c","d""e""#, ','), ["a", "b,c", r#"d"e"#]);
        assert_eq!(separator(["a,b", "c\td"].into_iter()), '\t');
    }

    #[test]
    fn round_trip_keeps_newlines_and_bytes() {
        let cp = Codepage::Cp932;
        for orig in [&b"\x82\xa0,b\r\nc,\xd0\r\n"[..], b"x\ny\n", b"a\r\nb\nc", b"a\rb", b"", b"no end\r\nx", b"{\\x41}\r\n"] {
            let t = to_text(orig, cp).unwrap();
            assert!(!t.contains('\r'), "{t:?}");
            assert_eq!(from_text(&t).unwrap(), orig, "{t:?}");
            assert_eq!(from_text(&t.replace('\n', "\r\n")).unwrap(), orig, "编辑器改成 CRLF 也一样");
        }
        let t = to_text(b"a\r\n", cp).unwrap();
        assert_eq!(t, ".csv encoding=cp932 newline=crlf\na\n");
        assert_eq!(from_text(&t.replace("a\n", "a\nb\n")).unwrap(), b"a\r\nb\r\n");
        // 缺了哪一项、写错编码名、有解不出的字节都报错。
        for bad in ["a\n", ".csv encoding=cp932\na", ".csv newline=lf\na", ".csv encoding=nope newline=lf\na", ".csv encoding=cp932 newline=x\na"] {
            assert!(from_text(bad).is_err(), "{bad}");
        }
        assert!(from_text(&to_text(b"\xfd", cp).unwrap()).is_err());
    }
}
