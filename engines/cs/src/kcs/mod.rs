//! KCS：CatSystem2 的虚拟机脚本（`kcs.int`、`mot.int`、`ptcl.int` 里的 `.kcs`）。
//!
//! ```text
//! 文件头 0x34 字节（13 个 u32）：
//!   0x00 "KCS\0"          0x04 版本（只支持 2）    0x08 程序版本（低 16 位主版本、高 16 位次版本；选宿主接口表用）
//!   0x0C 头长 0x34        0x10 代码长度            0x14 字符串区偏移（= 头长 + 代码长度）
//!   0x18 字符串个数       0x1C 字符串区长度        0x20 存储区大小（VM 的全局区）
//!   0x24 栈大小           0x28 解压后总长（含头）   0x2C 未知（实测为 0）
//!   0x30 解压目标容量：引擎按它分配解压缓冲、限制解压长度（cs2.exe 0x521A10），所以不能小于 代码 + 字符串区
//! 0x34 起：zlib 流，解压得到 代码 + 字符串区
//! 字符串区：字符串个数 × { u32 池内偏移（相对字符串区开头）, u32 VM 地址 }，然后是 字符串池（每个字符串后跟两个 NUL）
//! ```
//! 引擎（cs2.exe 0x521A10 加载、0x522C60 拷字符串）把每个字符串复制到 VM 存储区的对应地址，
//! 字节码用这个地址引用字符串。
//!
//! 指令：1 字节 opcode（0x00–0x44，0x3F/0x40 在分派表里是空指针）+ 若干 5 字节操作数
//! （1 字节标志 + 4 字节值，见 [`Operand`]）。

mod asm;
mod disasm;
mod expr;
pub mod natives;
mod syntax;

use std::io::{Read, Write};

use anyhow::{Context, Result, ensure};

use crate::io::{Reader, Writer};
use crate::text::Codepage;

const MAGIC: &[u8; 4] = b"KCS\0";
const HEADER_LEN: usize = 0x34;

pub fn is_kcs(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// 文件头里不能由内容推出的字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// 程序版本：低 16 位主版本、高 16 位次版本（0.0 / 1.0 / 2.0；粒子脚本按它选宿主接口表）。
    pub version: u32,
    /// VM 存储区大小；字符串复制到这块区域里，新增字符串时会按需增大。
    pub storage: u32,
    pub stack: u32,
    pub unknown_2c: u32,
    /// 解压目标容量（引擎分配解压缓冲用，不小于 代码 + 字符串区）。
    pub capacity: u32,
}

/// 字符串池里的一个字符串：VM 地址 + 原始字节（CP932，不含 NUL）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Str {
    pub address: u32,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Script {
    pub header: Header,
    pub code: Vec<u8>,
    pub strings: Vec<Str>,
    original: Option<Original>,
}

/// 原文件解压前后的数据：内容没变时沿用原压缩流，回写逐字节相同（重新压缩不一定得到同样的字节）。
#[derive(Debug, Clone)]
struct Original {
    payload: Vec<u8>,
    packed: Vec<u8>,
}

/// 操作数：标志 + 4 字节值。
///
/// 标志低 4 位是值类型（0 word、1 u8、2 u16、3 u32、4 f32、6 未知类型 6），0x20 有符号，
/// 0x10 值是存储区地址（取内存），0x40 从栈上弹出（4 字节值不用，但照样占位），0x80 宽标志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Operand {
    pub flag: u8,
    pub value: u32,
}

impl Operand {
    pub const IMM: u8 = 0x03;
    pub const MEM: u8 = 0x10;
    pub const POP: u8 = 0x40;

    /// 直接给出的值（不取内存、不弹栈）：只有这种才可能是跳转目标或字符串地址。
    pub fn is_direct(self) -> bool {
        self.flag & (Self::MEM | Self::POP) == 0
    }
}

/// 一条指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Insn {
    pub offset: usize,
    pub op: u8,
    pub args: Vec<Operand>,
}

/// 指令表：助记符与操作数个数（按 cs2.exe 0x687EC8 分派表的处理函数核对）。空名字是无效编号。
pub const OPS: [(&str, usize); 0x45] = [
    ("nop", 0),
    ("add", 2),
    ("sub", 2),
    ("mul", 2),
    ("div", 2),
    ("mod", 2),
    ("and", 2),
    ("or", 2),
    ("not", 1),
    ("xor", 2),
    ("shl", 2),
    ("shr", 2),
    ("lnot", 1),
    ("land", 2),
    ("lor", 2),
    ("gt", 2),
    ("lt", 2),
    ("ge", 2),
    ("le", 2),
    ("eq", 2),
    ("ne", 2),
    ("store", 2),
    ("pre_inc", 1),
    ("pre_dec", 1),
    ("post_inc", 1),
    ("post_dec", 1),
    ("neg", 1),
    ("mod_store", 2),
    ("and_store", 2),
    ("mul_store", 2),
    ("add_store", 2),
    ("sub_store", 2),
    ("div_store", 2),
    ("shl_store", 2),
    ("shr_store", 2),
    ("xor_store", 2),
    ("or_store", 2),
    ("push", 1),
    ("pop_store", 1),
    ("jz", 1),
    ("jnz", 1),
    ("jump", 1),
    ("call", 2),
    ("native", 2),
    ("return", 2),
    ("drop", 0),
    ("push_addr", 1),
    ("push_ind", 1),
    ("store_block", 2),
    ("reserve", 1),
    ("release", 1),
    ("switch_pop", 0),
    ("case", 2),
    ("case_range", 3),
    ("u32_to_f32", 1),
    ("i32_to_f32", 1),
    ("f32_to_u32", 1),
    ("f32_to_i32", 1),
    ("dup", 0),
    ("halt", 0),
    ("reset_stack", 0),
    ("local_addr", 1),
    ("index_addr", 2),
    ("", 0),
    ("", 0),
    ("debug_line", 2),
    ("debug_addr", 1),
    ("debug_push", 2),
    ("debug_pop", 1),
];

/// 哪个操作数是直接跳转目标：27–2A 是第一个，34 / 35 是最后一个。
pub fn branch_arg(op: u8) -> Option<usize> {
    match op {
        0x27..=0x2A => Some(0),
        0x34 => Some(1),
        0x35 => Some(2),
        _ => None,
    }
}

/// 反汇编里第 `index` 个操作数的名字（`args`、`id`、`ret`……），没有就是 None。
pub fn disasm_role(op: u8, index: usize) -> Option<&'static str> {
    disasm::role(op, index)
}

pub fn op_info(op: u8) -> Option<(&'static str, usize)> {
    OPS.get(usize::from(op)).copied().filter(|(name, _)| !name.is_empty())
}

/// 按顺序解码字节码，返回指令和第一个无法解码的位置（无效编号或操作数不全；全部解完则为代码长度）。
pub fn decode(code: &[u8]) -> (Vec<Insn>, usize) {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(&op) = code.get(at) {
        let Some((_, n)) = op_info(op) else { break };
        let Some(bytes) = code.get(at + 1..at + 1 + n * 5) else { break };
        let args = bytes.as_chunks::<5>().0.iter().map(|a| Operand { flag: a[0], value: u32::from_le_bytes([a[1], a[2], a[3], a[4]]) }).collect();
        out.push(Insn { offset: at, op, args });
        at += 1 + n * 5;
    }
    (out, at)
}

/// 解码全部字节码。有解不出的就报错：引擎遇到无效编号会去调用空指针，合法的脚本不会有；解不全就不知道后面的跳转、字符串在哪。
pub fn decode_all(code: &[u8]) -> Result<Vec<Insn>> {
    let (insns, tail) = decode(code);
    ensure!(
        tail == code.len(),
        "{}",
        trf!(
            "KCS 代码 0x{tail:X} 处无法解码指令（opcode 0x{:02X}，代码长 0x{:X}）",
            "KCS code at 0x{tail:X} cannot be decoded (opcode 0x{:02X}, code length 0x{:X})",
            code.get(tail).copied().unwrap_or_default(),
            code.len()
        )
    );
    Ok(insns)
}

pub(crate) fn inflate(packed: &[u8], size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(size);
    flate2::read::ZlibDecoder::new(packed).read_to_end(&mut out).context(tr!("zlib 解压失败", "zlib decompression failed"))?;
    ensure!(
        out.len() == size,
        "{}",
        tr!(
            format!("解压得到 {} 字节，文件头写的是 {size}", out.len()),
            format!("decompressed {} {}, but the header says {size}", out.len(), vnab_core::log::noun(out.len(), "bytes"))
        )
    );
    Ok(out)
}

pub(crate) fn deflate(raw: &[u8]) -> Vec<u8> {
    let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
    // 写进内存不会失败。
    let _ = z.write_all(raw);
    z.finish().unwrap_or_default()
}

impl Script {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(bytes.starts_with(MAGIC), "{}", tr!("不是 KCS 文件（缺少 KCS 签名）", "not a KCS file (missing the KCS signature)"));
        let mut r = Reader::new(bytes);
        r.seek(4)?;
        let version = r.u32()?;
        ensure!(version == 2, "{}", trf!("不支持 KCS 版本 {version}（只支持 2）", "unsupported KCS version {version} (only 2)"));
        let program = r.u32()?;
        let mut fields = [0usize; 10];
        for f in &mut fields {
            *f = r.u32().context(tr!("KCS 文件头不完整", "KCS header is truncated"))? as usize;
        }
        let [header_len, code_len, table_at, count, table_len, storage, stack, total, unknown_2c, capacity] = fields;
        ensure!(
            header_len == HEADER_LEN && header_len + code_len == table_at && table_at + table_len == total,
            "{}",
            tr!("KCS 文件头的段边界不匹配", "KCS header section bounds are inconsistent")
        );
        let packed = bytes[HEADER_LEN..].to_vec();
        let payload = inflate(&packed, total - HEADER_LEN)?;
        let (code, table) = payload.split_at(code_len);
        let strings = parse_strings(table, count).context(tr!("KCS 字符串区损坏", "KCS string table is corrupt"))?;
        let header = Header { version: program, storage: storage as u32, stack: stack as u32, unknown_2c: unknown_2c as u32, capacity: capacity as u32 };
        let script = Self { header, code: code.to_vec(), strings, original: None };
        // 字符串区必须能按规范布局重建，否则编辑后会丢数据。
        ensure!(
            script.table()? == table,
            "{}",
            tr!("KCS 字符串区不是顺序紧排的布局，暂不支持", "the KCS string table is not laid out sequentially; not supported yet")
        );
        Ok(Self { original: Some(Original { payload, packed }), ..script })
    }

    /// 字符串区：索引 + 按顺序紧排的字符串池，每个字符串后面是两个 NUL（引擎的存储区里也占 长度 + 2 字节）。
    pub(crate) fn table(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        let mut at = self.strings.len() * 8;
        for s in &self.strings {
            w.len_u32(at, tr!("字符串池偏移", "string pool offset"))?;
            w.u32(s.address);
            at += s.bytes.len() + 2;
        }
        for s in &self.strings {
            w.bytes(&s.bytes);
            w.u16(0);
        }
        Ok(w.finish())
    }

    pub(crate) fn header_bytes(&self, table_len: usize) -> Result<Vec<u8>> {
        let h = &self.header;
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.u32(2);
        w.u32(h.version);
        w.u32(HEADER_LEN as u32);
        w.len_u32(self.code.len(), tr!("代码长度", "code length"))?;
        w.len_u32(HEADER_LEN + self.code.len(), tr!("字符串区偏移", "string table offset"))?;
        w.len_u32(self.strings.len(), tr!("字符串个数", "string count"))?;
        w.len_u32(table_len, tr!("字符串区长度", "string table length"))?;
        w.u32(h.storage);
        w.u32(h.stack);
        w.len_u32(HEADER_LEN + self.code.len() + table_len, tr!("解压后总长", "unpacked length"))?;
        w.u32(h.unknown_2c);
        w.u32(h.capacity);
        Ok(w.finish())
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let table = self.table()?;
        let mut payload = self.code.clone();
        payload.extend_from_slice(&table);
        let packed = match &self.original {
            Some(o) if o.payload == payload => o.packed.clone(),
            _ => deflate(&payload),
        };
        let mut out = self.header_bytes(table.len())?;
        out.extend_from_slice(&packed);
        Ok(out)
    }

    /// 反汇编成可编辑文本，字符串按 CP932 显示。
    pub fn disasm(&self) -> Result<String> {
        disasm::disasm(self, Codepage::Cp932, "", None)
    }

    /// 带名字的反汇编：`name` 写进开头的注释；`table` 是这个脚本用哪张宿主函数表（按所在的类别认，见 [`natives::Table::for_category`]），
    /// 有的话 native 调用后面注明作用。
    pub fn disasm_named(&self, name: &str, table: Option<natives::Table>) -> Result<String> {
        disasm::disasm(self, Codepage::Cp932, name, table)
    }

    /// 带名字、指定字符串编码的反汇编。
    pub fn disasm_full(&self, cp: Codepage, name: &str, table: Option<natives::Table>) -> Result<String> {
        disasm::disasm(self, cp, name, table)
    }

    /// 回编：`original` 是原 `.kcs` 文件（提供文件头里没写进文本的部分和原压缩流），`text` 是反汇编文本。
    pub fn asm(original: &[u8], text: &str) -> Result<Vec<u8>> {
        let mut script = Self::parse(original)?;
        asm::asm(&mut script, text)?;
        script.build()
    }
}

fn parse_strings(table: &[u8], count: usize) -> Result<Vec<Str>> {
    let mut r = Reader::new(table);
    let mut out = Vec::with_capacity(count.min(table.len() / 8));
    for i in 0..count {
        let at = r.u32()? as usize;
        let address = r.u32()?;
        let tail = table.get(at..).with_context(|| trf!("第 {i} 个字符串的偏移越界", "string #{i} offset is out of range"))?;
        let len = tail.iter().position(|&b| b == 0).with_context(|| trf!("第 {i} 个字符串缺少结尾 NUL", "string #{i} has no terminating NUL"))?;
        out.push(Str { address, bytes: tail[..len].to_vec() });
    }
    Ok(out)
}

#[cfg(test)]
mod tests;
