//! 译文文本与反汇编中统一使用的控制码记法，所有引擎一致。
//!
//! 若引擎脚本本身带有内联控制标记（如 `[r]`、`\@`、`(e)` 等），原样保留；仅对引擎文件中
//! 非纯文本形式的控制项（控制字节、字符表引用、独立指令）采用以下记法：
//!
//! | 记法 | 含义 |
//! |---|---|
//! | `\n` | 对话框内换行 |
//! | `\c` | 等待点击 |
//! | `\p` | 换页（清空对话框） |
//! | `\t` | 制表符 |
//! | `\xHH` | 字节值为 HH 的字符（仅允许该记法的引擎） |
//!
//! 文本自身的反斜杠若会与上述控制码混淆，则双写转义（`\\n` 表示反斜杠加字母 `n`）。
//! `{\xHH}` 属于编码层无损转义（见 [`crate::encoding`]），此处原样保留不作处理。

use std::fmt::Write as _;

/// 单个引擎的控制码表：各具名控制码对应的字节序列，以及是否启用 `\xHH` 记法。
#[derive(Debug, Clone, Copy)]
pub struct Codes {
    pub named: &'static [(&'static [u8], char)],
    pub hex: bool,
}

/// 拆分后的文本片段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Piece {
    Text(String),
    Code(Vec<u8>),
}

impl Codes {
    /// 判断单个反斜杠后的文本是否为控制码，返回 `(原始字节, 反斜杠后的消费长度)`。
    fn code(&self, after: &str) -> Option<(Vec<u8>, usize)> {
        let c = after.chars().next()?;
        if c == 'x' && self.hex {
            let h = after.get(1..3).filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))?;
            return Some((vec![u8::from_str_radix(h, 16).ok()?], 3));
        }
        self.named.iter().find(|(_, n)| *n == c).map(|(b, _)| (b.to_vec(), c.len_utf8()))
    }

    /// 字节序列 → 控制码记法。
    #[must_use]
    pub fn show(&self, mut bytes: &[u8]) -> String {
        let mut out = String::new();
        while let Some((&b, rest)) = bytes.split_first() {
            match self.named.iter().find(|(code, _)| bytes.starts_with(code)) {
                Some((code, name)) => {
                    let _ = write!(out, "\\{name}");
                    bytes = bytes.get(code.len()..).unwrap_or_default();
                }
                None => {
                    let _ = write!(out, "\\x{b:02X}");
                    bytes = rest;
                }
            }
        }
        out
    }

    /// 纯文本 → 控制码记法：会构成控制码（或紧邻控制码）的反斜杠做双写转义。
    #[must_use]
    pub fn escape(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(at) = rest.find('\\') {
            let (head, tail) = rest.split_at(at);
            out.push_str(head);
            let n = tail.len() - tail.trim_start_matches('\\').len();
            let (run, after) = tail.split_at(n);
            let raw = out.ends_with('{') && n == 1 && after.starts_with('x');
            let risky = !raw && (after.is_empty() || self.code(after).is_some());
            out.push_str(run);
            if risky {
                out.push_str(run);
            }
            rest = after;
        }
        out.push_str(rest);
        out
    }

    /// 控制码记法 → 文本与控制码序列（[`Codes::escape`] 与 [`Codes::show`] 的逆操作）。
    #[must_use]
    pub fn split(&self, notation: &str) -> Vec<Piece> {
        let mut out = Vec::new();
        let mut text = String::new();
        let mut rest = notation;
        while let Some(at) = rest.find('\\') {
            let (head, tail) = rest.split_at(at);
            text.push_str(head);
            let n = tail.len() - tail.trim_start_matches('\\').len();
            let (run, after) = tail.split_at(n);
            rest = after;
            let raw = text.ends_with('{') && n == 1 && after.starts_with('x');
            let code = self.code(after).filter(|_| !raw);
            // 位于末尾或紧邻控制码前的连续反斜杠均已双写；奇数个时多出的最后一个引导控制码。
            if code.is_none() && !after.is_empty() {
                text.push_str(run);
                continue;
            }
            text.push_str(run.get(..n / 2).unwrap_or_default());
            if n % 2 == 1 {
                match code {
                    Some((bytes, len)) => {
                        if !text.is_empty() {
                            out.push(Piece::Text(std::mem::take(&mut text)));
                        }
                        out.push(Piece::Code(bytes));
                        rest = after.get(len..).unwrap_or_default();
                    }
                    None => text.push('\\'),
                }
            }
        }
        text.push_str(rest);
        if !text.is_empty() {
            out.push(Piece::Text(text));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODES: Codes = Codes { named: &[(&[0xEF, 0xF0], 'n'), (&[0x09], 't')], hex: true };

    #[test]
    fn round_trips() {
        for text in ["a\\n", "\\", "\\\\", "a\\\\n", "c:\\dir\\x41", "{\\x41}", "{\\x7B}5", "\\ざ", "x\\q\\xZZ", "\\x", ""] {
            let shown = CODES.escape(text);
            let back: String = CODES.split(&shown).into_iter().map(|p| if let Piece::Text(t) = p { t } else { panic!("{text} → {shown}") }).collect();
            assert_eq!(back, text, "{shown}");
            // 控制码紧接在文本之后。
            let with = format!("{shown}{}", CODES.show(&[0xEF, 0xF0, 13, 9]));
            let pieces = CODES.split(&with);
            let codes: Vec<&Piece> = pieces.iter().filter(|p| matches!(p, Piece::Code(_))).collect();
            assert_eq!(codes, [&Piece::Code(vec![0xEF, 0xF0]), &Piece::Code(vec![13]), &Piece::Code(vec![9])], "{with}");
        }
        assert_eq!(CODES.escape("a\\ざ{\\x41}"), "a\\ざ{\\x41}");
        assert_eq!(CODES.split("あ\\nい"), [Piece::Text("あ".into()), Piece::Code(vec![0xEF, 0xF0]), Piece::Text("い".into())]);
    }
}
