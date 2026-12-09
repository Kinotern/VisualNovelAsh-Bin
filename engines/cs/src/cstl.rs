//! CatSystem2 CSTL: UTF-8 multilingual dialogue with FF-encoded lengths.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Localized {
    pub speaker: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cstl {
    pub reserved: u32,
    pub languages: Vec<String>,
    pub messages: Vec<Vec<Localized>>,
}

#[derive(Serialize, Deserialize)]
struct TextDoc {
    languages: Vec<String>,
    #[serde(rename = "entry")]
    entries: Vec<TextEntry>,
}

#[derive(Serialize, Deserialize)]
struct TextEntry {
    index: usize,
    language: String,
    speaker: String,
    text: String,
}

struct Reader<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl Reader<'_> {
    fn number(&mut self) -> Result<usize> {
        let mut value = 0usize;
        loop {
            let byte = *self.bytes.get(self.pos).context(tr!("CSTL 整数被截断", "truncated CSTL integer"))?;
            self.pos += 1;
            value = value.checked_add(byte as usize).context(tr!("CSTL 整数溢出", "CSTL integer overflow"))?;
            if byte != 0xFF {
                return Ok(value);
            }
        }
    }

    fn string(&mut self) -> Result<String> {
        let len = self.number()?;
        let end = self.pos.checked_add(len).context(tr!("CSTL 字符串长度溢出", "CSTL string length overflow"))?;
        let raw = self.bytes.get(self.pos..end).context(tr!("CSTL 字符串被截断", "truncated CSTL string"))?;
        self.pos = end;
        Ok(std::str::from_utf8(raw).context(tr!("CSTL 字符串不是 UTF-8", "CSTL string is not UTF-8"))?.to_owned())
    }
}

fn number(out: &mut Vec<u8>, mut value: usize) {
    while value >= 255 {
        out.push(255);
        value -= 255;
    }
    out.push(value as u8);
}

fn string(out: &mut Vec<u8>, value: &str) {
    number(out, value.len());
    out.extend_from_slice(value.as_bytes());
}

impl Cstl {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.starts_with(b"CSTL") && bytes.len() >= 9, "{}", tr!("不是 CSTL 文件", "not a CSTL file"));
        let reserved = u32::from_le_bytes(bytes[4..8].try_into()?);
        let mut r = Reader { bytes, pos: 8 };
        let lang_count = r.number()?;
        ensure!(lang_count > 0 && lang_count <= 64 && lang_count <= bytes.len(), "{}", tr!("CSTL 语言数量无效", "invalid CSTL language count"));
        let mut languages = Vec::with_capacity(lang_count);
        for _ in 0..lang_count {
            languages.push(r.string()?);
        }
        ensure!(languages.iter().all(|s| !s.is_empty()), "{}", tr!("CSTL 语言名为空", "empty CSTL language name"));
        let count = r.number()?;
        ensure!(count <= bytes.len() / (2 * lang_count), "{}", tr!("CSTL 消息数量无效", "invalid CSTL message count"));
        let mut messages = Vec::with_capacity(count);
        for _ in 0..count {
            let mut row = Vec::with_capacity(lang_count);
            for _ in 0..lang_count {
                row.push(Localized { speaker: r.string()?, text: r.string()? });
            }
            messages.push(row);
        }
        ensure!(r.pos == bytes.len(), "{}", tr!("CSTL 消息后还有未知数据", "unexpected data after CSTL messages"));
        Ok(Self { reserved, languages, messages })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        ensure!(!self.languages.is_empty() && self.languages.len() <= 64, "{}", tr!("CSTL 语言数量无效", "invalid CSTL language count"));
        ensure!(self.messages.iter().all(|row| row.len() == self.languages.len()), "{}", tr!("CSTL 消息缺少语言", "CSTL message is missing a language"));
        let mut out = Vec::new();
        out.extend_from_slice(b"CSTL");
        out.extend_from_slice(&self.reserved.to_le_bytes());
        number(&mut out, self.languages.len());
        for language in &self.languages {
            string(&mut out, language);
        }
        number(&mut out, self.messages.len());
        for row in &self.messages {
            for entry in row {
                string(&mut out, &entry.speaker);
                string(&mut out, &entry.text);
            }
        }
        Ok(out)
    }

    pub fn to_toml(&self) -> Result<String> {
        let mut entries = Vec::new();
        for (index, row) in self.messages.iter().enumerate() {
            for (language, entry) in self.languages.iter().zip(row) {
                entries.push(TextEntry { index, language: language.clone(), speaker: entry.speaker.clone(), text: entry.text.clone() });
            }
        }
        Ok(toml::to_string_pretty(&TextDoc { languages: self.languages.clone(), entries })?)
    }

    pub fn from_toml(orig: &[u8], text: &str) -> Result<Vec<u8>> {
        let mut scene = Self::parse(orig)?;
        let doc: TextDoc = toml::from_str(text).context(tr!("CSTL TOML 语法错误", "CSTL TOML syntax error"))?;
        ensure!(doc.languages == scene.languages, "{}", tr!("CSTL 语言顺序不能改变", "CSTL language order cannot change"));
        let slots = scene.messages.len().checked_mul(scene.languages.len()).context("CSTL entry count overflow")?;
        ensure!(doc.entries.len() == slots, "{}", tr!("CSTL 台词数量与原文件不同", "CSTL entry count differs from the original"));
        let mut seen = vec![false; slots];
        for entry in doc.entries {
            let lang = scene
                .languages
                .iter()
                .position(|s| s == &entry.language)
                .with_context(|| trf!("CSTL 未知语言 {}", "unknown CSTL language {}", entry.language))?;
            let slot = entry
                .index
                .checked_mul(scene.languages.len())
                .and_then(|n| n.checked_add(lang))
                .filter(|&n| n < slots)
                .context(tr!("CSTL 消息索引越界", "CSTL message index out of range"))?;
            ensure!(!seen[slot], "{}", tr!("CSTL 台词索引重复", "duplicate CSTL entry index"));
            seen[slot] = true;
            scene.messages[entry.index][lang] = Localized { speaker: entry.speaker, text: entry.text };
        }
        if seen.iter().any(|&filled| !filled) {
            bail!("{}", tr!("CSTL 台词索引不完整", "missing CSTL entry index"));
        }
        scene.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ff_lengths_and_multilingual_roundtrip() {
        let source = Cstl {
            reserved: 7,
            languages: vec!["cn".into(), "en".into()],
            messages: vec![vec![Localized { speaker: "巧克力".into(), text: "好".repeat(260) }, Localized { speaker: "Chocola".into(), text: "Hello".into() }]],
        };
        let raw = source.build().unwrap();
        assert_eq!(Cstl::parse(&raw).unwrap(), source);
        let text = source.to_toml().unwrap();
        assert_eq!(Cstl::parse(&Cstl::from_toml(&raw, &text).unwrap()).unwrap(), source);
        let mut bad = raw;
        bad.push(0);
        assert!(Cstl::parse(&bad).is_err());
    }
}
