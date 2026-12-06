//! 旧版 `message.dat`：ver2 / ver3（以 Start.exe 的读取逻辑为准）。
//!
//! ```text
//! "[SCR-MESSAGE]ver"
//! ver3：u8 03  u8 加密标志  u8 密钥
//! ver2：       u8 加密标志  u8 密钥          （标志字节不是 03 就是 ver2）
//! 直到文件末尾：i32 字节数, 块（加密时与密钥逐字节异或）；块里、文件末尾有多余的字节都报错（引擎怎么处理没有核实过）
//!
//! 块：cstring 格式名（说话人；没有正文时是选项 / 标签文字）  u8 正文数
//!     每条正文  ver2：cstring 语音（空 = 没有）
//!               ver3：u8 语音数, cstring 语音 × n
//!               cstring 正文
//! ```
//!
//! 脚本 text 指令的消息编号就是块编号。YaneKit 把 ver2 的标志字节当成“版本号 2”，
//! 只认得标志恰好是 2 的文件；这里按引擎的写法读。
//!
//! 映射到 [`MessageFile`]：每块一个 Command（编号 = 块编号），说话人去重后进名字表，
//! 没有正文的块的格式名进选项表，正文进正文表。语音名原样保留，不导出。

use anyhow::{Context, Result, bail};

use super::{Body, Command, MessageFile};
use crate::io::{Reader, Writer};

const MAGIC: &[u8] = b"[SCR-MESSAGE]ver";

/// 格式名放在哪张表里。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Slot {
    /// 空字符串。
    Empty,
    Name(usize),
    Choice(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// 原始语音名（窄字符串）。ver2 固定 1 个（可能是空串）。
    pub voices: Vec<Vec<u8>>,
    /// 正文表下标。
    pub body: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Block {
    pub format: Slot,
    pub items: Vec<Item>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    /// 2 或 3。
    pub version: u8,
    pub blocks: Vec<Block>,
}

/// `[SCR-MESSAGE]ver` 后面是 `4.0` 这样的版本文字时是 ver4。
pub fn is_ver4(bytes: &[u8]) -> bool {
    matches!(bytes.get(MAGIC.len()..MAGIC.len() + 2), Some([d, b'.']) if d.is_ascii_digit())
}

fn cstring(r: &mut Reader<'_>, what: &str) -> Result<Vec<u8>> {
    let rest = r.rest();
    let Some(n) = rest.iter().position(|&b| b == 0) else { bail!("{}", trf!("{what}没有结尾的 NUL", "{what} has no terminating NUL")) };
    let s = rest[..n].to_vec();
    r.take(n + 1)?;
    Ok(s)
}

pub fn parse(bytes: &[u8]) -> Result<MessageFile> {
    let mut r = Reader::new(bytes);
    if r.take(MAGIC.len()).ok() != Some(MAGIC) {
        bail!("{}", trf!("不是 message.dat（文件头不是 [SCR-MESSAGE]）", "Not a message.dat (header is not [SCR-MESSAGE])"));
    }
    let mut flag = r.u8().context(tr!("文件头被截断", "Header is truncated"))?;
    let version = if flag == 3 {
        flag = r.u8().context(tr!("文件头被截断", "Header is truncated"))?;
        3
    } else {
        2
    };
    let key = r.u8().context(tr!("文件头被截断", "Header is truncated"))?;
    let xor = if flag != 0 { key } else { 0 };
    let mut msg = MessageFile {
        version: vec![b'0' + version],
        encrypted: flag,
        key,
        names: Vec::new(),
        choices: Vec::new(),
        bodies: Vec::new(),
        commands: Vec::new(),
        trailing: Vec::new(),
        legacy: None,
    };
    let mut blocks = Vec::new();
    let mut name_index = std::collections::HashMap::new();
    while !r.is_end() {
        let i = blocks.len();
        let len = r.u32().with_context(|| trf!("第 {i} 块的长度被截断", "the length of block {i} is truncated"))? as usize;
        let block: Vec<u8> = r.take(len).with_context(|| trf!("第 {i} 块越界", "Block {i} is out of bounds"))?.iter().map(|b| b ^ xor).collect();
        let mut b = Reader::new(&block);
        let format = cstring(&mut b, &trf!("第 {i} 块的格式名", "format name of block {i}"))?;
        let count = b.u8().with_context(|| trf!("第 {i} 块缺少正文数", "Block {i} is missing its entry count"))?;
        let mut items = Vec::with_capacity(usize::from(count));
        for j in 0..count {
            let voices = if version == 2 {
                vec![cstring(&mut b, &trf!("第 {i} 块第 {j} 条的语音", "voice of block {i} entry {j}"))?]
            } else {
                let n = b.u8().with_context(|| trf!("第 {i} 块第 {j} 条被截断", "Block {i} entry {j} is truncated"))?;
                (0..n).map(|_| cstring(&mut b, &trf!("第 {i} 块第 {j} 条的语音", "voice of block {i} entry {j}"))).collect::<Result<_>>()?
            };
            let text = cstring(&mut b, &trf!("第 {i} 块第 {j} 条的正文", "text of block {i} entry {j}"))?;
            items.push(Item { voices, body: msg.bodies.len() });
            msg.bodies.push(Body { text, voices: Vec::new(), extra: Vec::new() });
        }
        let slot = match (format.is_empty(), items.is_empty()) {
            (true, _) => Slot::Empty,
            (false, true) => {
                msg.choices.push(format);
                Slot::Choice(msg.choices.len() - 1)
            }
            (false, false) => Slot::Name(*name_index.entry(format.clone()).or_insert_with(|| {
                msg.names.push(format);
                msg.names.len() - 1
            })),
        };
        msg.commands.push(Command { name: if let Slot::Name(n) = slot { n as i32 } else { -1 }, bodies: items.iter().map(|it| it.body as i32).collect() });
        if !b.is_end() {
            bail!(
                "{}",
                tr!(
                    format!("第 {i} 块末尾多出 {} 字节", b.remaining()),
                    format!("block {i} has {} extra {} at the end", b.remaining(), vnab_core::log::noun(b.remaining(), "bytes"))
                )
            );
        }
        blocks.push(Block { format: slot, items });
    }
    msg.legacy = Some(Layout { version, blocks });
    Ok(msg)
}

pub fn build(msg: &MessageFile, l: &Layout) -> Result<Vec<u8>> {
    let xor = if msg.encrypted != 0 { msg.key } else { 0 };
    let mut w = Writer::new();
    w.bytes(MAGIC);
    if l.version == 3 {
        w.u8(3);
    } else if msg.encrypted == 3 {
        bail!("{}", trf!("ver2 的加密标志不能是 03（会被认成 ver3）", "ver2 encryption flag cannot be 03 (it would be read as ver3)"));
    }
    w.u8(msg.encrypted);
    w.u8(msg.key);
    let get = |list: &[Vec<u8>], i: usize, what: &str| -> Result<Vec<u8>> {
        list.get(i).cloned().with_context(|| trf!("{what}编号 {i} 越界", "{what} index {i} is out of bounds"))
    };
    for (i, b) in l.blocks.iter().enumerate() {
        let mut out = Writer::new();
        let format = match b.format {
            Slot::Empty => Vec::new(),
            Slot::Name(n) => get(&msg.names, n, tr!("名字", "Name"))?,
            Slot::Choice(c) => get(&msg.choices, c, tr!("选项", "Choice"))?,
        };
        let cstr = |out: &mut Writer, s: &[u8], what: &str| -> Result<()> {
            if s.contains(&0) {
                bail!("{}", trf!("第 {i} 块的{what}里有 NUL 字节", "Block {i} {what} contains a NUL byte"));
            }
            out.bytes(s);
            out.u8(0);
            Ok(())
        };
        cstr(&mut out, &format, tr!("格式名", "format name"))?;
        out.len_u8(b.items.len(), tr!("正文数", "entry count"))?;
        for it in &b.items {
            if l.version == 2 {
                cstr(&mut out, it.voices.first().map_or(&[][..], Vec::as_slice), tr!("语音", "voice"))?;
            } else {
                out.len_u8(it.voices.len(), tr!("语音数", "voice count"))?;
                for v in &it.voices {
                    cstr(&mut out, v, tr!("语音", "voice"))?;
                }
            }
            let text = &msg.bodies.get(it.body).with_context(|| trf!("正文编号 {} 越界", "Body index {} is out of bounds", it.body))?.text;
            cstr(&mut out, text, tr!("正文", "text"))?;
        }
        let block = out.finish();
        w.len_u32(block.len(), tr!("块大小", "block size"))?;
        w.buf.extend(block.iter().map(|x| x ^ xor));
    }
    w.bytes(&msg.trailing);
    Ok(w.finish())
}

#[cfg(test)]
pub(crate) mod tests_support {
    use super::MAGIC;

    pub fn sample(version: u8, flag: u8) -> Vec<u8> {
        let key = 0x5Au8;
        let mut b = MAGIC.to_vec();
        if version == 3 {
            b.push(3);
        }
        b.extend([flag, key]);
        let blocks: Vec<Vec<u8>> = vec![
            // 说话人 + 两条正文
            [
                &b"\x8f\x74\x89\xc4\0\x02"[..],
                if version == 3 { b"\x01v001\0" } else { b"v001\0" },
                b"line one\0",
                // ver3：语音数 0；ver2：空语音名。恰好都是一个 0 字节。
                b"\0",
                b"line two\0",
            ]
            .concat(),
            // 选项
            b"choice A\0\x00".to_vec(),
            // 同一说话人
            [&b"\x8f\x74\x89\xc4\0\x01"[..], b"\0", b"three\0"].concat(),
        ];
        let x = if flag != 0 { key } else { 0 };
        for blk in blocks {
            b.extend((blk.len() as u32).to_le_bytes());
            b.extend(blk.iter().map(|v| v ^ x));
        }
        b
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::sample;
    use super::*;

    #[test]
    fn round_trip() {
        for (v, flag) in [(3u8, 1u8), (3, 0), (2, 2), (2, 0), (2, 0xFF)] {
            let b = sample(v, flag);
            assert!(!is_ver4(&b));
            let m = MessageFile::parse(&b).unwrap();
            assert_eq!(m.legacy.as_ref().unwrap().version, v);
            assert_eq!(m.names.len(), 1, "说话人应去重");
            assert_eq!(m.choices, vec![b"choice A".to_vec()]);
            assert_eq!(m.bodies.len(), 3);
            assert_eq!(m.commands[2].bodies, vec![2]);
            assert_eq!(m.build().unwrap(), b);
            let mut changed = m.clone();
            changed.bodies[1].text = b"changed".to_vec();
            changed.names[0] = b"N".to_vec();
            let again = MessageFile::parse(&changed.build().unwrap()).unwrap();
            assert_eq!(again.bodies[1].text, b"changed");
            assert_eq!(again.names, vec![b"N".to_vec()]);
        }
    }
}

#[cfg(test)]
mod leftover_tests {
    use super::tests_support::sample;
    use crate::msg::MessageFile;

    /// 文件末尾不够一个长度、块里有多余的字节：报错，不当成尾随字节留着。
    #[test]
    fn leftovers_are_errors() {
        let mut b = sample(3, 0);
        b.extend([0, 0]);
        assert!(MessageFile::parse(&b).is_err());
        let mut b = sample(2, 0);
        // 最后加一个块：空格式名、0 条正文、多 1 字节。
        b.extend(3u32.to_le_bytes());
        b.extend([0, 0, 9]);
        assert!(MessageFile::parse(&b).is_err());
    }
}

#[cfg(test)]
mod text_tests {
    use super::tests_support::sample;
    use crate::msg::MessageFile;
    use crate::msg::textfmt::{self, Texts};
    use crate::text::{Codepage, Placeholders};

    /// 导出 ◇◆ 文本再导入，必须得到原文件。
    #[test]
    fn text_round_trip() {
        for (v, flag) in [(3u8, 1u8), (2, 0)] {
            let b = sample(v, flag);
            let msg = MessageFile::parse(&b).unwrap();
            let ph = Placeholders::default();
            let texts = Texts::decode(&msg, Codepage::Cp932, &ph);
            let out = textfmt::export(&msg, &texts);
            assert!(out.contains("◆C00000001◆msg◆line two"));
            let mut back = Texts {
                names: vec![String::new(); texts.names.len()],
                choices: vec![String::new(); texts.choices.len()],
                bodies: vec![String::new(); texts.bodies.len()],
            };
            textfmt::apply(&mut back, &msg, &out).unwrap();
            let mut rebuilt = msg.clone();
            back.encode_into(&mut rebuilt, Codepage::Cp932, &ph).unwrap();
            assert_eq!(rebuilt.build().unwrap(), b);
        }
    }
}

#[cfg(test)]
mod annotated_tests {
    use super::tests_support::sample;
    use crate::msg::MessageFile;
    use crate::msg::textfmt::{self, ScriptUse, Texts};
    use crate::text::{Codepage, Placeholders};

    /// 按脚本标注的导出：注释写出脚本和范围、共用条目，导入时注释被忽略，结果与原文件相同。
    #[test]
    fn annotated_round_trip() {
        let b = sample(3, 1);
        let msg = MessageFile::parse(&b).unwrap();
        let ph = Placeholders::default();
        let texts = Texts::decode(&msg, Codepage::Cp932, &ph);
        let uses = vec![ScriptUse { file: "A.scr".into(), items: vec![Ok(0), Ok(1), Err(vec![0])] }, ScriptUse { file: "B.scr".into(), items: vec![Ok(1)] }];
        let out = vnab_core::i18n::with_zh(false, || textfmt::export_annotated(&msg, &texts, &uses));
        assert!(out.contains(";! ── A.scr  C00000000–C00000001 (2 entries)"));
        assert!(out.contains(";! used by: A.scr, B.scr"));
        assert!(out.contains(";! ── (not referenced by any script)  C00000002–C00000002 (1 entry)"));
        assert!(out.contains(";! ── A.scr  B00000000–B00000000 (1 entry)"));
        let out_zh = vnab_core::i18n::with_zh(true, || textfmt::export_annotated(&msg, &texts, &uses));
        assert!(out_zh.contains(";! ── A.scr  C00000000–C00000001 (2 条)"));
        assert!(out_zh.contains(";! 共用于：A.scr, B.scr"));
        let mut back = Texts {
            names: vec![String::new(); texts.names.len()],
            choices: vec![String::new(); texts.choices.len()],
            bodies: vec![String::new(); texts.bodies.len()],
        };
        textfmt::apply(&mut back, &msg, &out).unwrap();
        let mut rebuilt = msg.clone();
        back.encode_into(&mut rebuilt, Codepage::Cp932, &ph).unwrap();
        assert_eq!(rebuilt.build().unwrap(), b);
    }
}
