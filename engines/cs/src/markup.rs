//! CS2 正文、说话人名、选项文字里的控制码 → 移植包的文字写法。
//!
//! 依据是原版 cs2.exe（2.6.1.29）的文字排版：0x4DF270 逐字读，遇到 `[` 进注音（`[` 之后是底字，`/` 之后是读音，`]` 结束）；
//! 0x4DF400 读 `\` 开头的码，每个码在排版表里放一项（项的种类是 0x4DFB90 的 ax），数字由 0x4DFCB0 读（十进制，或 `0x` 十六进制，
//! 后面的 `;` 一起吃掉）。0x4DFEB0（排版）按项的种类断行、定位：
//!
//! | 原文 | 排版项 | 换成 |
//! | --- | --- | --- |
//! | `\n`、`\N` | 种类 0：断行 | 换行字符 |
//! | `[底字/读音]` | 底字、读音两种字（0x4DF270） | `{r:底字|读音}`；读音是空的只剩底字 |
//! | `\\`、`\[` | 这个字本身 | `\`、`[` |
//! | `\@` | 种类 7：不占位置，排版（0x4DFEB0）、量宽（0x4E12E0）、显示都不看它 | 去掉（见下） |
//! | `\c…`（颜色）、`\f…`（字号）、`\p…`（对齐）、`\i`（缩进）、`\x` / `\y`（位置）、`\w…`（速度）、`\r`、`\s` 及别的 | 改排版状态或别的种类 | `{native:原文}` |
//!
//! `\@` 不影响显示：等点击只在剧本的 `input` / `page` 记录上（系统脚本 sscript 读记录的循环：正文只追加，命令照做，
//! 到 `02` / `03` 才进等待状态）。剧本里它只出现在一组里接着还有命令的正文末尾，
//! 是写剧本时“这里不等”的标记，引擎运行时不用它。
//!
//! 字面的 `{`、`}` 写成 `{{`、`}}`。`{native:…}` 里不能放花括号，原文里有时报错。

use anyhow::{Result, bail};

/// 换成 §6 的写法。
pub fn convert(s: &str) -> Result<String> {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '{' => out.push_str("{{"),
            '}' => out.push_str("}}"),
            '\\' => {
                let end = escape_end(&chars, i);
                let code: String = chars[i..end].iter().collect();
                match chars.get(i + 1) {
                    Some('n' | 'N') => out.push('\n'),
                    Some('@') => {}
                    Some(c @ ('\\' | '[')) => out.push(*c),
                    _ => native(&mut out, &code, s)?,
                }
                i = end;
                continue;
            }
            '[' => {
                // 0x4DF270：底字到 `/` 或 `]`，读音到 `]`。里面有控制码、花括号、`|` 的整段照抄。
                let close = chars[i..].iter().position(|c| *c == ']').map(|p| i + p);
                let Some(close) = close else {
                    let rest: String = chars[i..].iter().collect();
                    native(&mut out, &rest, s)?;
                    break;
                };
                let inner: String = chars[i + 1..close].iter().collect();
                let (base, ruby) = inner.split_once('/').unwrap_or((&inner, ""));
                let plain = |x: &str| !x.contains(['\\', '[', '{', '}', '|', '/']);
                if !base.is_empty() && plain(base) && plain(ruby) {
                    if ruby.is_empty() {
                        out.push_str(base);
                    } else {
                        out.push_str(&format!("{{r:{base}|{ruby}}}"));
                    }
                } else {
                    native(&mut out, &format!("[{inner}]"), s)?;
                }
                i = close + 1;
                continue;
            }
            c => out.push(c),
        }
        i += 1;
    }
    Ok(out)
}

fn native(out: &mut String, code: &str, whole: &str) -> Result<()> {
    if code.contains(['{', '}']) {
        bail!(
            "{}",
            trf!("控制码 {code} 里有花括号，{{native:…}} 写不下：{whole}", "the control code {code} contains braces, which {{native:…}} cannot hold: {whole}")
        );
    }
    out.push_str(&format!("{{native:{code}}}"));
    Ok(())
}

/// 从 `start`（`\`）起一个码的结尾（不含）：照 0x4DF400 读掉的字。
fn escape_end(c: &[char], start: usize) -> usize {
    let mut i = start + 1;
    let at = |i: usize| c.get(i).copied();
    let is = |i: usize, set: &str| at(i).is_some_and(|x| set.contains(x));
    let semi = |i: usize| if at(i) == Some(';') { i + 1 } else { i };
    let Some(first) = at(i) else { return i };
    i += 1;
    match first.to_ascii_lowercase() {
        'c' => {
            if is(i, "dDrRsS") {
                i += 1;
            }
            number(c, i).unwrap_or_else(|| semi(i))
        }
        'f' => match at(i).map(|x| x.to_ascii_lowercase()) {
            Some('+' | '-') => number(c, i + 1).unwrap_or(i + 1),
            Some('l') => {
                i += 1;
                if is(i, "lL") {
                    i += 1;
                }
                semi(i)
            }
            Some('s') => {
                i += 1;
                if is(i, "sS") {
                    i += 1;
                }
                semi(i)
            }
            Some('n') => i + 1,
            Some('r') => number(c, i + 1).unwrap_or_else(|| semi(i + 1)),
            _ => number(c, i).unwrap_or_else(|| semi(i)),
        },
        'p' => {
            if is(i, "cClLrR") {
                i += 1;
            }
            i
        }
        'w' => {
            if is(i, "fF") {
                i += 1;
            }
            number(c, i).unwrap_or(i)
        }
        'x' | 'y' => number(c, i).unwrap_or(i),
        _ => i,
    }
}

/// 0x4DFCB0：十进制或 `0x` 十六进制，后面的 `;` 一起；没有数字是 None。
fn number(c: &[char], start: usize) -> Option<usize> {
    let mut i = start;
    if c.get(i) == Some(&'0') && matches!(c.get(i + 1), Some('x' | 'X')) {
        i += 2;
        while c.get(i).is_some_and(char::is_ascii_hexdigit) {
            i += 1;
        }
    } else {
        if !c.get(i).is_some_and(char::is_ascii_digit) {
            return None;
        }
        while c.get(i).is_some_and(char::is_ascii_digit) {
            i += 1;
        }
    }
    if c.get(i) == Some(&';') {
        i += 1;
    }
    Some(i)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes() {
        let ok = |s: &str| convert(s).unwrap();
        assert_eq!(ok("「[能力/ギフト]だ」\\@"), "「{r:能力|ギフト}だ」");
        assert_eq!(ok("前\\n後\\N"), "前\n後\n");
        assert_eq!(ok("「これが、\\fllツンデレ\\fnですのね！」"), "「これが、{native:\\fll}ツンデレ{native:\\fn}ですのね！」");
        assert_eq!(ok("\\fs「行け」\\fl;x"), "{native:\\fs}「行け」{native:\\fl;}x");
        assert_eq!(ok("\\n\\x0;『世界長』"), "\n{native:\\x0;}『世界長』");
        assert_eq!(ok("\\c0xffff0000;赤\\c;"), "{native:\\c0xffff0000;}赤{native:\\c;}");
        assert_eq!(ok("\\f+2大\\f12;\\pc\\i\\w5"), "{native:\\f+2}大{native:\\f12;}{native:\\pc}{native:\\i}{native:\\w5}");
        assert_eq!(ok("\\\\と\\[と{x}と/と]"), "\\と[と{{x}}と/と]");
        assert_eq!(ok("[底字]と[底字/]"), "底字と底字");
        assert_eq!(ok("[/よみ][未閉"), "{native:[/よみ]}{native:[未閉}");
        assert_eq!(ok("[a\\nb/c]末\\"), "{native:[a\\nb/c]}末{native:\\}");
        assert_eq!(ok("\\q"), "{native:\\q}");
        for s in ["「[能力/ギフト]」\\fl", "{a}", "[a/b]\\n"] {
            vnab_core::port::check_text(&ok(s)).unwrap();
        }
    }

    #[test]
    fn braces_in_a_native_code_are_an_error() {
        assert!(convert("[{a}/b]").is_err());
        assert!(convert("[a{").is_err());
    }
}
