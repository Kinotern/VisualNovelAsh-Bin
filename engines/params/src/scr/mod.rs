//! 编译后的脚本（`scr.arc` 里的 `*.scr`）。
//!
//! ```text
//! "[SCR-Ver5]" | "[SCR-Ver5.1]" | "[SCR-Ver5.2]" | "[SCR-Ver5.3]"
//! u32 代码长度, 代码（指令序列：u16 opcode, u16 长度（含这 4 字节）, 操作数）
//! "[SAVE]"  u32 n, u32[n]   存档点（指令的文件偏移）
//! "[LAYER]" u32 n, u32[n]   图层组在图层数据里的偏移
//! 图层数据（直到文件末尾）
//! ```
//!
//! 程序计数器是相对 `.scr` 文件开头的字节偏移；跳转目标为负表示“不跳转”。

pub mod asm;
pub mod disasm;
pub mod ir;
mod layers;
mod ops;
pub mod syntax;

use anyhow::{Context, Result, bail};

pub use layers::{LayerData, LayerGroup, LayerRecord};
pub use ops::{Op, Text, UpdateTail};

use crate::io::{Reader, Writer};

pub const HEADERS: [&str; 4] = ["[SCR-Ver5.3]", "[SCR-Ver5.2]", "[SCR-Ver5.1]", "[SCR-Ver5]"];

/// 文本/选单指令里两组音效的长度（来自 params.dat 的 slots[3] 和 slots[1]）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SoundLayout {
    pub first: usize,
    pub second: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Instruction {
    /// 原文件偏移（解码时得到；编码时重新计算）。
    pub offset: u32,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub header: String,
    pub code: Vec<Instruction>,
    /// 存档点：指令偏移。
    pub saves: Vec<u32>,
    pub layer_offsets: Vec<u32>,
    pub layer_data: Vec<u8>,
}

impl Script {
    pub fn parse(bytes: &[u8], sounds: SoundLayout) -> Result<Self> {
        let header = HEADERS.iter().find(|h| bytes.starts_with(h.as_bytes())).context(tr!("不是 [SCR-Ver5.x] 脚本", "Not a [SCR-Ver5.x] script"))?;
        let mut r = Reader::new(bytes);
        r.seek(header.len())?;
        let size = r.u32()? as usize;
        let code_start = r.pos();
        let code = r.take(size).context(tr!("代码长度超出文件", "Code length exceeds the file"))?;
        let mut instructions = Vec::new();
        let mut pc = 0;
        while pc < code.len() {
            let at = code_start + pc;
            if code.len() - pc < 4 {
                bail!("{}", trf!("0x{at:X}：指令头被截断", "0x{at:X}: instruction header is truncated"));
            }
            let opcode = u16::from_le_bytes([code[pc], code[pc + 1]]);
            let len = usize::from(u16::from_le_bytes([code[pc + 2], code[pc + 3]]));
            if len < 4 || len > code.len() - pc {
                bail!("{}", trf!("0x{at:X}：指令长度 {len} 越界", "0x{at:X}: instruction length {len} is out of bounds"));
            }
            let op = ops::decode(opcode, &code[pc + 4..pc + len], sounds).with_context(|| trf!("0x{at:X}：opcode {opcode}", "0x{at:X}: opcode {opcode}"))?;
            instructions.push(Instruction { offset: at as u32, op });
            pc += len;
        }
        let saves = table(&mut r, "[SAVE]")?;
        let layer_offsets = table(&mut r, "[LAYER]")?;
        Ok(Self { header: (*header).to_owned(), code: instructions, saves, layer_offsets, layer_data: r.rest().to_vec() })
    }

    /// 编码。`offset` 字段被忽略，按指令长度重新排布；跳转与存档点已经是新偏移。
    pub fn build(&self, sounds: SoundLayout) -> Result<Vec<u8>> {
        if !HEADERS.contains(&self.header.as_str()) {
            bail!("{}", trf!("未知脚本头 {}（仅支持 {}）", "unknown script header {} (only {})", self.header, HEADERS.join(" ")));
        }
        let mut w = Writer::new();
        w.bytes(self.header.as_bytes());
        let mut code = Writer::new();
        for (i, ins) in self.code.iter().enumerate() {
            let body = ops::encode(&ins.op, sounds).with_context(|| trf!("第 {} 条指令（{}）", "instruction {} ({})", i + 1, ins.op.name()))?;
            code.u16(ins.op.opcode());
            code.len_u16(body.len() + 4, tr!("指令长度", "instruction length"))?;
            code.bytes(&body);
        }
        w.len_u32(code.len(), tr!("代码长度", "code length"))?;
        w.bytes(&code.buf);
        for (marker, list) in [("[SAVE]", &self.saves), ("[LAYER]", &self.layer_offsets)] {
            w.bytes(marker.as_bytes());
            w.len_u32(list.len(), marker)?;
            list.iter().for_each(|&v| w.u32(v));
        }
        w.bytes(&self.layer_data);
        Ok(w.finish())
    }
}

impl Script {
    /// `[LAYER]` 的图层组。
    pub fn layers(&self) -> Result<LayerData> {
        LayerData::parse(&self.layer_offsets, &self.layer_data).context(tr!("[LAYER] 图层数据", "[LAYER] data"))
    }

    /// 标题文本里按 `cp` 解不出的字节数。
    /// 试出 title 指令文字的编码（[`crate::text::probe`]）。几种都解得开时，和游戏文本（message.dat）的编码 `game`
    /// 一样的那种才算匹配（同一个游戏的文字是同一个程序写的）。
    pub fn title_codepage(&self, game: Option<crate::text::Codepage>) -> Result<crate::text::Codepage> {
        let titles: Vec<&[u8]> = self.code.iter().filter_map(|i| if let Op::Title(raw) = &i.op { Some(raw.as_slice()) } else { None }).collect();
        crate::text::probe(&titles, &crate::text::Placeholders::default(), |cp| Some(cp) == game)
            .context(tr!("title 文字的编码（用 --encoding 指定）", "encoding of the title text (give it with --encoding)"))
    }

    pub fn undecodable(&self, cp: crate::text::Codepage) -> usize {
        self.code.iter().map(|i| if let Op::Title(raw) = &i.op { crate::text::undecodable(raw, cp) } else { 0 }).sum()
    }
}

fn table(r: &mut Reader<'_>, marker: &str) -> Result<Vec<u32>> {
    let at = r.pos();
    if r.take(marker.len()).ok() != Some(marker.as_bytes()) {
        bail!("{}", trf!("0x{at:X}：缺少 {marker} 标记", "0x{at:X}: missing {marker} marker"));
    }
    let n = r.count_u32(4)?;
    (0..n).map(|_| r.u32()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SOUNDS: SoundLayout = SoundLayout { first: 1, second: 1 };

    fn script(code: &[u8]) -> Vec<u8> {
        let mut b = b"[SCR-Ver5.3]".to_vec();
        b.extend((code.len() as u32).to_le_bytes());
        b.extend(code);
        for m in ["[SAVE]", "[LAYER]"] {
            b.extend(m.as_bytes());
            b.extend(0u32.to_le_bytes());
        }
        b
    }

    /// 未知 opcode、操作数不匹配都报错（带位置），不当成原始字节放过去。
    #[test]
    fn unknown_instructions_are_errors() {
        assert!(Script::parse(&script(&[4, 0, 4, 0]), SOUNDS).is_ok());
        let e = format!("{:#}", Script::parse(&script(&[99, 0, 4, 0]), SOUNDS).unwrap_err());
        assert!(e.contains("99") && e.contains("0x10"), "{e}");
        // end 没有操作数，这里多出 1 字节。
        assert!(Script::parse(&script(&[4, 0, 5, 0, 0]), SOUNDS).is_err());
        // music 少 1 字节。
        assert!(Script::parse(&script(&[10, 0, 7, 0, 1, 0, 0]), SOUNDS).is_err());
    }

    #[test]
    fn unknown_header_is_not_built() {
        let mut s = Script::parse(&script(&[4, 0, 4, 0]), SOUNDS).unwrap();
        s.header = "[SCR-Ver6]".into();
        assert!(s.build(SOUNDS).is_err());
    }
}
