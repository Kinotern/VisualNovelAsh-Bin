//! `global.ini`：全局参数（Start.exe 48B020）。
//!
//! 固定 32 个 u16，第 i 个与 `key[i] | key[half + i] << 8` 异或存放（key 为 params 密钥，0 当作 FF）。
//! 默认值：w2 = w3 = 0xFFFF，w6 = 1，其余 0。

use std::fmt::Write as _;

use anyhow::{Result, bail};

use super::{Doc, key_byte, ranged, tail_line};

pub const WORDS: usize = 32;

/// 引擎自己用到的：脚本 program 1 写第 0 个。其余的是“游戏参数”，含义由各作的主程序（设置页）和脚本决定，没有逐作核对过的不写：
/// 脚本用 program 12 读、program 13 写，导出时扫描本作脚本写进注释。
fn meaning(i: usize) -> &'static str {
    match i {
        0 => tr!(
            "看过开场：开场结束时 program 1 写 1，启动时复制到脚本变量 prologue_flag（用来跳过开场）",
            "prologue seen: program 1 writes 1 when the prologue ends; copied to script variable prologue_flag at startup (used to skip the prologue)"
        ),
        _ => "",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Global {
    pub words: [u16; WORDS],
    pub tail: Vec<u8>,
}

fn mask(key: &[u8], i: usize) -> u16 {
    u16::from(key_byte(key, i)) | (u16::from(key_byte(key, key.len() / 2 + i)) << 8)
}

impl Global {
    pub fn parse(bytes: &[u8], key: &[u8]) -> Result<Self> {
        if bytes.len() < WORDS * 2 {
            let (n, min) = (bytes.len(), WORDS * 2);
            bail!(
                "{}",
                tr!(
                    format!("global.ini 只有 {n} 字节，应至少 {min} 字节"),
                    format!("global.ini is only {n} {}, expected at least {min}", vnab_core::log::noun(n, "bytes"))
                )
            );
        }
        let mut words = [0u16; WORDS];
        for (i, w) in words.iter_mut().enumerate() {
            *w = u16::from_le_bytes([bytes[i * 2], bytes[i * 2 + 1]]) ^ mask(key, i);
        }
        Ok(Self { words, tail: bytes[WORDS * 2..].to_vec() })
    }

    pub fn build(&self, key: &[u8]) -> Vec<u8> {
        let mut out: Vec<u8> = self.words.iter().enumerate().flat_map(|(i, w)| (w ^ mask(key, i)).to_le_bytes()).collect();
        out.extend(&self.tail);
        out
    }

    /// `scripts`：本作脚本对第 i 个数的读写说明（没有的留空）。
    pub fn to_toml(&self, source: &str, scripts: &std::collections::BTreeMap<usize, String>) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}",
            trf!(
                "#! {source} —— 全局参数（vnab 导出，改完用 vnab params save import 写回）",
                "#! {source} — global parameters (exported by vnab; write back with vnab params save import after editing)"
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 32 个 16 位数，跨周目保存；文件里与 params 密钥异或存放，这里是解开后的值。默认 w2 = w3 = 65535、w6 = 1、其余 0。",
                "#! 32 16-bit values kept across playthroughs; stored XORed with the params key in the file, shown decoded here. Defaults: w2 = w3 = 65535, w6 = 1, others 0."
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 除了引擎自己用的几个，其余是“游戏参数”：脚本用 program 12 读、program 13 写，含义看注释里列出的脚本。\n",
                "#! Apart from the few the engine uses itself, the rest are \"game parameters\": scripts read them with program 12 and write with program 13; see the scripts listed in the comments for their meaning.\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"global\"  # {}", tr!("文件种类，回写时据此识别", "file kind, used to identify it on write-back"));
        out.push_str(&tail_line(&self.tail));
        if let Some(s) = scripts.get(&usize::MAX) {
            let s = super::comment(s);
            let _ = writeln!(
                out,
                "{}",
                trf!("#! 另外，用变量当下标（运行时才知道是第几个）的{s}", "#! Also, accessed with a variable index (only known at runtime): {s}")
            );
        }
        let _ = writeln!(out, "\n[values]");
        for (i, w) in self.words.iter().enumerate() {
            let mut notes: Vec<&str> = Vec::new();
            if !meaning(i).is_empty() {
                notes.push(meaning(i));
            }
            if let Some(s) = scripts.get(&i).filter(|s| !s.is_empty()) {
                notes.push(s);
            }
            let comment = if notes.is_empty() {
                tr!("脚本没用到（主程序的设置页可能用）", "not used by the scripts (the program's settings page may use it)").to_owned()
            } else {
                notes.join(tr!("；", "; "))
            };
            let _ = writeln!(out, "w{i} = {w}  # {}", super::comment(&comment));
        }
        out
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        let doc = Doc::parse(text)?;
        doc.check_sections(&["file", "values"])?;
        doc.check_keys("file", &["kind", "tail"])?;
        let allowed_keys: Vec<String> = (0..WORDS).map(|i| format!("w{i}")).collect();
        let allowed_refs: Vec<&str> = allowed_keys.iter().map(String::as_str).collect();
        doc.check_keys("values", &allowed_refs)?;
        let mut words = [0u16; WORDS];
        for (i, w) in words.iter_mut().enumerate() {
            let key = &allowed_keys[i];
            *w = ranged(doc.int("values", key)?, &format!("[values] {key}"))?;
        }
        Ok(Self { words, tail: doc.tail()? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let key = [1u8, 0, 3, 4, 5, 6];
        let mut words = [0u16; WORDS];
        words[2] = 0xFFFF;
        words[6] = 1;
        let g = Global { words, tail: vec![9] };
        let bytes = g.build(&key);
        // w0 的掩码：key[0]=1，key[3]=4 → 0x0401。
        assert_eq!(&bytes[..2], &[0x01, 0x04]);
        assert_eq!(Global::parse(&bytes, &key).unwrap(), g);
        assert_eq!(Global::from_toml(&g.to_toml("global.ini", &Default::default())).unwrap(), g);
    }
}
