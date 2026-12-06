//! `message.dat` 文本表（`[SCR-MESSAGE]ver4.0`）。
//!
//! ```text
//! "[SCR-MESSAGE]ver4.0"  u8 加密  u8 密钥
//! i32 n, n × (u16 字节数, 文本)              说话人名
//! i32 n, n × (u16 字节数, 文本)              选项
//! i32 n, n × (i32 字节数, 正文块)            正文块：i32 文本字节数, 文本, u8 语音数, 语音名（UTF-16，NUL 结尾）
//! i32 n, n × (i32 名字下标, u8 k, i32[k])    Commands：脚本 text 指令的 msg 编号指向这里，k > 1 是分支
//! 尾随字节（原样保留）
//! ```
//!
//! 加密时名字、选项和整个正文块与密钥逐字节异或。这里保存的是解密后的原始字节，
//! 文本按哪种编码解读由导出层决定，因此二进制往返总是精确的。
//!
//! 旧版 ver2 / ver3（见 [`legacy`]）读进来后也映射成同样的名字 / 选项 / 正文表，
//! 导出、导入、检查、拆分都走同一套流程；`legacy` 字段记着原来的块结构，写回时按它还原。

pub mod config;
pub mod legacy;
pub mod textfmt;
pub mod workflow;

use anyhow::{Context, Result, bail};

use crate::io::{Reader, Writer, utf16, utf16_bytes};

const MAGIC: &[u8] = b"[SCR-MESSAGE]ver";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Body {
    pub text: Vec<u8>,
    pub voices: Vec<String>,
    /// 语音名之后多余的字节（原版读取时忽略）。
    pub extra: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    /// 说话人（names 下标），-1 表示旁白。
    pub name: i32,
    /// 正文块下标；多于一个时按分支（如默认人名 / 自定义人名）选择。
    pub bodies: Vec<i32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageFile {
    /// 版本号文本，如 `4.0`。
    pub version: Vec<u8>,
    pub encrypted: u8,
    pub key: u8,
    pub names: Vec<Vec<u8>>,
    pub choices: Vec<Vec<u8>>,
    pub bodies: Vec<Body>,
    pub commands: Vec<Command>,
    pub trailing: Vec<u8>,
    /// 旧版 ver2 / ver3 的块结构；ver4 为 None。
    pub legacy: Option<legacy::Layout>,
}

impl MessageFile {
    pub fn xor(&self) -> Option<u8> {
        (self.encrypted != 0).then_some(self.key)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        if r.take(MAGIC.len()).ok() != Some(MAGIC) {
            bail!("{}", trf!("不是 message.dat（文件头不是 [SCR-MESSAGE]）", "Not a message.dat (header is not [SCR-MESSAGE])"));
        }
        if !legacy::is_ver4(bytes) {
            return legacy::parse(bytes);
        }
        let version = r.take(3)?.to_vec();
        if version[0] != b'4' {
            bail!(
                "{}",
                trf!(
                    "只支持 message.dat ver4.x，这个文件是 ver{}",
                    "Only message.dat ver4.x is supported; this file is ver{}",
                    String::from_utf8_lossy(&version)
                )
            );
        }
        let (encrypted, key) = (r.u8()?, r.u8()?);
        let xor = (encrypted != 0).then_some(key);
        let unxor = |b: &[u8]| -> Vec<u8> { b.iter().map(|x| x ^ xor.unwrap_or(0)).collect() };
        let strings = |r: &mut Reader<'_>| -> Result<Vec<Vec<u8>>> {
            let n = r.count_u32(2)?;
            (0..n)
                .map(|_| {
                    let len = usize::from(r.u16()?);
                    Ok(unxor(r.take(len)?))
                })
                .collect()
        };
        let names = strings(&mut r).context(tr!("说话人名表", "speaker name table"))?;
        let choices = strings(&mut r).context(tr!("选项表", "choice table"))?;
        let n = r.count_u32(4)?;
        let mut bodies = Vec::with_capacity(n);
        for i in 0..n {
            let size = r.u32()? as usize;
            let block = unxor(r.take(size).with_context(|| trf!("第 {i} 个正文块越界", "Body block {i} is out of bounds"))?);
            bodies.push(parse_body(&block).with_context(|| trf!("第 {i} 个正文块", "body block {i}"))?);
        }
        let n = r.count_u32(5)?;
        let mut commands = Vec::with_capacity(n);
        for _ in 0..n {
            let name = r.i32()?;
            let k = usize::from(r.u8()?);
            commands.push(Command { name, bodies: (0..k).map(|_| r.i32()).collect::<Result<_>>()? });
        }
        Ok(Self { version, encrypted, key, names, choices, bodies, commands, trailing: r.rest().to_vec(), legacy: None })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        if let Some(l) = &self.legacy {
            return legacy::build(self, l);
        }
        let xor = self.xor().unwrap_or(0);
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.bytes(&self.version);
        w.u8(self.encrypted);
        w.u8(self.key);
        for (list, what) in [(&self.names, tr!("说话人名", "speaker name")), (&self.choices, tr!("选项", "Choice"))] {
            w.len_u32(list.len(), what)?;
            for s in list {
                w.len_u16(s.len(), &trf!("{what}字节数", "{what} byte count"))?;
                w.buf.extend(s.iter().map(|b| b ^ xor));
            }
        }
        w.len_u32(self.bodies.len(), tr!("正文块数", "body block count"))?;
        for (i, body) in self.bodies.iter().enumerate() {
            let block = build_body(body).with_context(|| trf!("第 {i} 个正文块", "body block {i}"))?;
            w.len_u32(block.len(), tr!("正文块大小", "body block size"))?;
            w.buf.extend(block.iter().map(|b| b ^ xor));
        }
        w.len_u32(self.commands.len(), tr!("Commands 数", "Commands count"))?;
        for c in &self.commands {
            w.i32(c.name);
            w.len_u8(c.bodies.len(), tr!("分支数", "branch count"))?;
            c.bodies.iter().for_each(|&b| w.i32(b));
        }
        w.bytes(&self.trailing);
        Ok(w.finish())
    }
}

impl MessageFile {
    /// 试出 message.dat 的编码（[`crate::text::probe`]）：名字、选项、正文全部严格解码。几种都解得开时用 params.dat
    /// 核对——v05 起它的字符串是 UTF-16（不受编码影响），立绘、分组的名字里有角色名：某个说话人名（解出来不全是 ASCII 的）
    /// 是 params.dat 里某个名字的一部分，这种编码才算匹配。
    pub fn probe(&self, params: Option<&crate::params::Params>, ph: &crate::text::Placeholders) -> Result<crate::text::Codepage> {
        let samples: Vec<&[u8]> = self.names.iter().chain(&self.choices).chain(self.bodies.iter().map(|b| &b.text)).map(Vec::as_slice).collect();
        let known: Vec<&str> = match params {
            Some(p) if !crate::params::Version::from_header(&p.header).is_ok_and(|v| v.legacy()) => {
                p.pattern.items.iter().map(|i| i.name.as_str()).chain(p.pattern.groups.iter().map(|g| g.name.as_str())).filter(|n| !n.is_ascii()).collect()
            }
            _ => Vec::new(),
        };
        let check = |cp: crate::text::Codepage| {
            self.names
                .iter()
                .map(|n| crate::text::decode(&ph.blank(n), cp))
                .map(|n| n.trim().to_owned())
                .filter(|n| !n.is_ascii())
                .any(|n| known.iter().any(|k| k.contains(n.as_str())))
        };
        crate::text::probe(&samples, ph, check).context(tr!("message.dat 的编码（用 --encoding 指定）", "encoding of message.dat (give it with --encoding)"))
    }

    /// 名字、选项、正文里按 `cp` 解不出的字节数。
    pub fn undecodable(&self, cp: crate::text::Codepage) -> usize {
        let all = self.names.iter().chain(&self.choices).chain(self.bodies.iter().map(|b| &b.text));
        all.map(|b| crate::text::undecodable(b, cp)).sum()
    }

    /// Commands 里的编号都在表里：名字 -1（旁白）或名字表里的，正文都是正文表里的。别的值引擎没有意义，报错。
    pub fn check_commands(&self) -> Result<()> {
        for (i, c) in self.commands.iter().enumerate() {
            if c.name < -1 || usize::try_from(c.name).is_ok_and(|n| n >= self.names.len()) {
                bail!(
                    "{}",
                    tr!(
                        format!("Commands {i} 的名字编号 {} 越界（共 {} 个名字）", c.name, self.names.len()),
                        format!(
                            "Commands {i}: name index {} is out of range ({} {})",
                            c.name,
                            self.names.len(),
                            vnab_core::log::noun(self.names.len(), "names")
                        )
                    )
                );
            }
            if let Some(b) = c.bodies.iter().find(|&&b| usize::try_from(b).map_or(true, |b| b >= self.bodies.len())) {
                bail!(
                    "{}",
                    tr!(
                        format!("Commands {i} 的正文编号 {b} 越界（共 {} 条正文）", self.bodies.len()),
                        format!("Commands {i}: body index {b} is out of range ({} {})", self.bodies.len(), vnab_core::log::noun(self.bodies.len(), "bodies"))
                    )
                );
            }
        }
        Ok(())
    }

    /// 脚本 text / menu 指令的消息编号 → 用到的正文。-1 = 没有消息；越界报错。
    pub fn bodies_of(&self, message: i32) -> Result<Vec<usize>> {
        if message == -1 {
            return Ok(Vec::new());
        }
        let c = usize::try_from(message).ok().and_then(|m| self.commands.get(m)).with_context(|| {
            tr!(
                format!("消息编号 {message} 越界（message.dat 有 {} 个 Commands）", self.commands.len()),
                format!(
                    "message index {message} is out of range (message.dat has {} {})",
                    self.commands.len(),
                    vnab_core::log::noun(self.commands.len(), "Commands")
                )
            )
        })?;
        Ok(c.bodies.iter().filter_map(|&b| usize::try_from(b).ok()).collect())
    }

    /// 脚本 menu 指令的选项编号 → 选项表下标（旧版的选项是没有正文的块，编号是块编号）。越界、不是选项都报错。
    pub fn choice_of(&self, choice: i32) -> Result<usize> {
        let found = usize::try_from(choice).ok().and_then(|c| match &self.legacy {
            None => (c < self.choices.len()).then_some(c),
            Some(l) => match l.blocks.get(c)?.format {
                legacy::Slot::Choice(k) => Some(k),
                _ => None,
            },
        });
        found.with_context(|| trf!("选项编号 {choice} 越界或不是选项", "choice index {choice} is out of range or not a choice"))
    }
}

fn parse_body(block: &[u8]) -> Result<Body> {
    let mut r = Reader::new(block);
    let n = r.u32()? as usize;
    let text = r.take(n)?.to_vec();
    let k = r.u8()?;
    let mut voices = Vec::with_capacity(usize::from(k));
    for _ in 0..k {
        let start = r.pos();
        while r.u16()? != 0 {}
        voices.push(utf16(&block[start..r.pos() - 2])?);
    }
    Ok(Body { text, voices, extra: r.rest().to_vec() })
}

fn build_body(body: &Body) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    w.len_u32(body.text.len(), tr!("正文字节数", "body byte count"))?;
    w.bytes(&body.text);
    w.len_u8(body.voices.len(), tr!("语音数", "voice count"))?;
    for v in &body.voices {
        w.bytes(&utf16_bytes(v));
        w.u16(0);
    }
    w.bytes(&body.extra);
    Ok(w.finish())
}
