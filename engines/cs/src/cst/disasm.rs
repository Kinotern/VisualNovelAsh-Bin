//! CST ⇄ 可编辑的脚本文本。
//!
//! 一条记录一行：助记符 + 文本。`;` 开头的行是注释，`.encoding` 指定编码。
//! 文本原样写在助记符后面一个空格之后；首尾有空格或以 `"` 开头的写成 `"…"`（里面的 `"` 写两遍），
//! 控制字符写成 `{\xHH}`。CS2 自己的 `\n`、`\@`、`[漢字/かな]` 等行内码就是普通字符，原样显示。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{DEBUG_FILE, DEBUG_LINE, Record, Scene};
use crate::text::Codepage;

impl Scene {
    pub fn disasm(&self) -> String {
        self.disasm_named("")
    }

    /// 带名字的反汇编（`name` 写进开头注释）。
    pub fn disasm_named(&self, name: &str) -> String {
        let mut out = String::with_capacity(self.records.len() * 32);
        let title = if name.is_empty() { String::new() } else { trf!("：{name}", ": {name}") };
        let _ = writeln!(out, ";! {}{title}", tr!("vnab 反汇编", "vnab disassembly"));
        let _ = writeln!(
            out,
            ";! {}",
            tr!(
                format!(
                    "CST 剧本：{} 条记录，{} 个输入组。cmd 命令、name 说话人、msg 正文、input 等待输入（空行分组），一行一条",
                    self.records.len(),
                    self.groups().len()
                ),
                format!(
                    "CST scene: {} {}, {} {}. cmd = command, name = speaker, msg = text, input = wait for input (blank line between groups), one record per line",
                    self.records.len(),
                    vnab_core::log::noun(self.records.len(), "records"),
                    self.groups().len(),
                    vnab_core::log::noun(self.groups().len(), "input groups")
                )
            )
        );
        let _ = writeln!(out, ".encoding {}\n", self.codepage.name());
        for rec in &self.records {
            let line = match rec {
                Record::Input => "input".to_owned(),
                Record::Page => "page".to_owned(),
                Record::Message(t) => operand("msg", t),
                Record::Name(t) => operand("name", t),
                Record::Command(t) => operand("cmd", t),
                Record::Debug { kind: DEBUG_FILE, text } => operand("file", text),
                Record::Debug { kind: DEBUG_LINE, text } => operand("line", text),
                Record::Debug { kind, text } | Record::Other { kind, text } => operand(&format!("raw 0x{kind:02X}"), text),
            };
            let _ = writeln!(out, "    {line}");
            if Record::ends_group(rec.kind()) {
                out.push('\n');
            }
        }
        out
    }

    /// 把编辑后的文本回编成 CST：可以改字、增删、重排记录，输入组自动重建。
    /// 编码取文本里的 `.encoding`（没有就报错）：文本里的转义字节也是这种编码的，按它写回。记录全没变时得到原文件。
    /// 要换成别的编码写回，用 `kinds::from_text_with` 的写回编码（先把转义换回字符、改掉 `.encoding` 行）。
    pub fn asm(original: &[u8], text: &str) -> Result<Vec<u8>> {
        let (records, cp) = parse_text(text)?;
        let mut scene = Scene::parse(original)?;
        scene.records = records;
        scene.codepage = cp.context(tr!("缺少 .encoding 行（重新反汇编）", "the .encoding line is missing (disassemble again)"))?;
        if let Some(t) = scene.undecodable() {
            crate::text::check_decodable(&t, scene.codepage)?;
        }
        scene.build()
    }
}

fn operand(mnemonic: &str, text: &str) -> String {
    let mut t = String::with_capacity(text.len());
    for c in text.chars() {
        if c.is_ascii_control() {
            let mut b = [0; 4];
            let _ = write!(t, "{{\\x{}}}", crate::io::hex(c.encode_utf8(&mut b).as_bytes()));
        } else {
            t.push(c);
        }
    }
    if t.is_empty() {
        mnemonic.to_owned()
    } else if t.starts_with([' ', '"']) || t.ends_with(' ') {
        format!("{mnemonic} \"{}\"", t.replace('"', "\"\""))
    } else {
        format!("{mnemonic} {t}")
    }
}

/// 解析脚本文本 → 记录与 `.encoding`。
pub fn parse_text(text: &str) -> Result<(Vec<Record>, Option<Codepage>)> {
    let mut records = Vec::new();
    let mut cp = None;
    for (n, line) in text.lines().enumerate() {
        let line = line.trim_start_matches([' ', '\t', '\u{FEFF}']);
        if line.is_empty() || line.starts_with(';') {
            continue;
        }
        let result = (|| -> Result<()> {
            let (word, rest) = line.split_once(' ').unwrap_or((line, ""));
            match word {
                ".encoding" => cp = Some(Codepage::parse(rest)?),
                "input" | "page" if !rest.trim().is_empty() => {
                    bail!("{}", tr!("input / page 不带文本（带文本的写成 raw 0x02 …）", "input / page take no text (write raw 0x02 … for one with text)"))
                }
                "input" => records.push(Record::Input),
                "page" => records.push(Record::Page),
                "msg" => records.push(Record::Message(unquote(rest)?)),
                "name" => records.push(Record::Name(unquote(rest)?)),
                "cmd" => records.push(Record::Command(unquote(rest)?)),
                "file" => records.push(Record::Debug { kind: DEBUG_FILE, text: unquote(rest)? }),
                "line" => records.push(Record::Debug { kind: DEBUG_LINE, text: unquote(rest)? }),
                "raw" => {
                    let (kind, rest) = rest.split_once(' ').unwrap_or((rest, ""));
                    let kind = kind.strip_prefix("0x").and_then(|h| u8::from_str_radix(h, 16).ok());
                    let Some(kind) = kind else { bail!("{}", tr!("raw 后面要写类型，如 raw 0x41", "raw needs a type, e.g. raw 0x41")) };
                    // 按类型归类：`raw 0x20 …` 与 `msg …` 等价。
                    records.push(Record::new(kind, unquote(rest)?));
                }
                _ => bail!("{}", trf!("未知助记符“{word}”", "unknown mnemonic \"{word}\"")),
            }
            Ok(())
        })();
        result.with_context(|| trf!("第 {} 行", "line {}", n + 1))?;
    }
    Ok((records, cp))
}

fn unquote(s: &str) -> Result<String> {
    let Some(inner) = s.strip_prefix('"') else {
        return Ok(s.to_owned());
    };
    let Some(inner) = inner.trim_end_matches([' ', '\t']).strip_suffix('"') else { bail!("{}", tr!("引号没有闭合", "unterminated quote")) };
    if inner.replace("\"\"", "").contains('"') {
        bail!("{}", tr!("引号里的 \" 要写成 \"\"", "a \" inside quotes must be written as \"\""));
    }
    Ok(inner.replace("\"\"", "\""))
}

#[cfg(test)]
mod tests {
    use super::super::tests::sample;
    use super::*;

    #[test]
    fn disasm_asm() {
        let file = sample();
        let scene = Scene::parse(&file).unwrap();
        let text = scene.disasm();
        assert!(text.contains("    cmd \"#100 = 4 \"\n"));
        assert!(text.contains("    msg 「[能力/ギフト]だ」\\@\n    input\n\n"));
        assert!(text.contains("    raw 0x02 x\n"));
        assert_eq!(Scene::asm(&file, &text).unwrap(), file);
        assert_eq!(Scene::asm(&file, &text.replace('\n', "\r\n")).unwrap(), file);
        // 编码要写；有解不出的字节不写回。
        assert!(Scene::asm(&file, &text.replace(".encoding cp932\n", "")).is_err());
        assert!(Scene::asm(&file, &text.replace("    msg ", "    msg {\\xFD}")).is_err());
        // 插入一条命令、改一个选项、删一个输入。
        let edited = text
            .replacen("    cmd bg 0 bg10a_19\n", "    cmd bg 0 bg10a_19\n    ; 注释\n    cmd wait 30\n", 1)
            .replace("光理にかけたい", "射在光理身上")
            .replacen("    input\n", "", 1);
        let back = Scene::parse(&Scene::asm(&file, &edited).unwrap()).unwrap();
        assert_eq!(back.records.len(), scene.records.len());
        assert_eq!(back.records[2], Record::Command("wait 30".into()));
        assert!(back.records.iter().any(|r| r.text() == "1 HD_06Ha 射在光理身上"));
        assert_eq!(back.disasm(), Scene::parse(&Scene::asm(&file, &back.disasm()).unwrap()).unwrap().disasm());
        // 引号与控制字符。
        let (recs, _) = parse_text("msg \"\"\"引用\"\" \"\ncmd a{\\x0A}b\nraw 0x41 x").unwrap();
        assert_eq!(recs[0], Record::Message("\"引用\" ".into()));
        assert_eq!(recs[2], Record::Other { kind: 0x41, text: "x".into() });
        assert_eq!(operand("msg", "\"引用\" "), "msg \"\"\"引用\"\" \"");
        assert_eq!(operand("cmd", "a\nb"), "cmd a{\\x0A}b");
        assert!(parse_text("bogus 1").is_err());
    }
}
