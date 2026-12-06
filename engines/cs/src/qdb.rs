//! QDB：定宽表数据库（`qdb.int/wlib.qdb`）。
//!
//! ```text
//! 0x00 "KCDB"   0x04 u32 压缩长度   0x08 u32 解压长度   0x0C 起 zlib 流
//! 解压后：
//!   u32 列数
//!   列数 × { 名字[16]（NUL 填充）, u32 类型（0 整数、2 字符串）, u32 宽度 }
//!   u32 行数   u32 行宽（= 各列宽度之和）
//!   行数 × 行宽：每行按列顺序紧排，字符串列是 NUL 填充的定长字段
//! ```
//! cs2.exe 0x4BD770 加载：检查 0x4244434B，解压后按 16 + 4 + 4 读列，按行宽逐行复制。
//!
//! 导出成制表符分隔文本，可增删行、列，改列名、类型、宽度和值。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use crate::io::{Reader, Writer};
use crate::text::{self, Codepage};

const MAGIC: &[u8; 4] = b"KCDB";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    /// 名字字段原样 16 字节。
    pub name: [u8; 16],
    pub kind: u32,
    pub width: u32,
}

impl Column {
    /// 4 字节整数列。
    fn is_int(&self) -> bool {
        self.kind == 0 && self.width == 4
    }
}

#[derive(Debug, Clone)]
pub struct Qdb {
    pub columns: Vec<Column>,
    /// 每行原样的定宽字节。
    pub rows: Vec<Vec<u8>>,
    /// 原文件的解压数据与压缩流：内容没变时沿用，回写逐字节相同。
    original: Option<(Vec<u8>, Vec<u8>)>,
}

pub fn is_qdb(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

impl Qdb {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(is_qdb(bytes), "{}", tr!("不是 QDB 文件（缺少 KCDB 签名）", "not a QDB file (missing the KCDB signature)"));
        let mut r = Reader::new(bytes);
        r.seek(4)?;
        let packed_len = r.u32()? as usize;
        let size = r.u32()? as usize;
        let packed = r.take(packed_len)?.to_vec();
        ensure!(r.is_end(), "{}", tr!("QDB 压缩流后面还有多余数据", "the QDB has extra data after the compressed stream"));
        let payload = crate::kcs::inflate(&packed, size)?;
        let mut r = Reader::new(&payload);
        let n = r.count_u32(24)?;
        let mut columns = Vec::with_capacity(n);
        for _ in 0..n {
            columns.push(Column { name: r.take(16)?.try_into()?, kind: r.u32()?, width: r.u32()? });
        }
        let rows_n = r.u32()? as usize;
        let row_size = r.u32()? as usize;
        let sum: usize = columns.iter().map(|c| c.width as usize).sum();
        ensure!(sum == row_size, "{}", trf!("各列宽度之和 {sum} 与行宽 {row_size} 不符", "the column widths add up to {sum}, but the row size is {row_size}"));
        ensure!(
            row_size.checked_mul(rows_n) == Some(r.remaining()),
            "{}",
            tr!(
                format!("行数 {rows_n} × 行宽 {row_size} 与数据长度 {} 不符", r.remaining()),
                format!(
                    "{rows_n} {} × {row_size} {} does not match the data length {}",
                    vnab_core::log::noun(rows_n, "rows"),
                    vnab_core::log::noun(row_size, "bytes"),
                    r.remaining()
                )
            )
        );
        let rows = (0..rows_n).map(|_| r.take(row_size).map(<[u8]>::to_vec)).collect::<Result<_>>()?;
        Ok(Self { columns, rows, original: Some((payload, packed)) })
    }

    /// 供 `auto` 编码探测用的原始字符串切片（列名 + 全部字符串列单元）。
    pub fn raw_strings(&self) -> Vec<&[u8]> {
        let mut out = Vec::new();
        for c in &self.columns {
            let n = trim(&c.name);
            if !n.is_empty() {
                out.push(n);
            }
        }
        let mut offsets = Vec::new();
        let mut off = 0usize;
        for c in &self.columns {
            let w = c.width as usize;
            if c.kind == 2 {
                offsets.push((off, off + w));
            }
            off += w;
        }
        if !offsets.is_empty() {
            for row in &self.rows {
                for &(a, b) in &offsets {
                    if let Some(cell) = row.get(a..b) {
                        let s = trim(cell);
                        if !s.is_empty() {
                            out.push(s);
                        }
                    }
                }
            }
        }
        out
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let row_size: usize = self.columns.iter().map(|c| c.width as usize).sum();
        let mut w = Writer::new();
        w.len_u32(self.columns.len(), tr!("列数", "column count"))?;
        for c in &self.columns {
            w.bytes(&c.name);
            w.u32(c.kind);
            w.u32(c.width);
        }
        w.len_u32(self.rows.len(), tr!("行数", "row count"))?;
        w.len_u32(row_size, tr!("行宽", "row size"))?;
        for (i, row) in self.rows.iter().enumerate() {
            ensure!(
                row.len() == row_size,
                "{}",
                tr!(
                    format!("第 {i} 行有 {} 字节，行宽是 {row_size}", row.len()),
                    format!("row {i} has {} {}, but the row size is {row_size}", row.len(), vnab_core::log::noun(row.len(), "bytes"))
                )
            );
            w.bytes(row);
        }
        let payload = w.finish();
        let packed = match &self.original {
            Some((p, z)) if *p == payload => z.clone(),
            _ => crate::kcs::deflate(&payload),
        };
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.len_u32(packed.len(), tr!("压缩长度", "packed length"))?;
        w.len_u32(payload.len(), tr!("解压长度", "unpacked length"))?;
        w.bytes(&packed);
        Ok(w.finish())
    }

    /// 导出成制表符分隔文本：第一行是列定义，之后每行一条记录。
    pub fn to_text(&self, cp: Codepage) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            ";! {}",
            tr!(
                "vnab QDB 表（制表符分隔）：首行是列定义 名字:类型:宽度（类型 int / str / t编号），之后一行一条记录；字符串里的 \\t \\n \\\\ \\0 是转义",
                "vnab QDB table (tab-separated): the first line defines columns as name:type:width (type int / str / tN), then one record per line; \\t \\n \\\\ \\0 are escapes in strings"
            )
        );
        let _ = writeln!(out, ".encoding {}", cp.name());
        let head: Vec<String> = self
            .columns
            .iter()
            .map(|c| {
                let kind = match c.kind {
                    0 => "int".to_owned(),
                    2 => "str".to_owned(),
                    k => format!("t{k}"),
                };
                format!("{}:{kind}:{}", escape(&text::decode(trim(&c.name), cp)), c.width)
            })
            .collect();
        out.push_str(&head.join("\t"));
        out.push('\n');
        for row in &self.rows {
            let mut at = 0;
            for (i, c) in self.columns.iter().enumerate() {
                let cell = &row[at..at + c.width as usize];
                at += c.width as usize;
                if i > 0 {
                    out.push('\t');
                }
                if c.is_int() {
                    let _ = write!(out, "{}", cell.try_into().map_or(0, i32::from_le_bytes));
                } else if c.kind == 2 {
                    out.push_str(&escape(&text::decode(trim(cell), cp)));
                } else {
                    out.push_str(&crate::io::hex(cell));
                }
            }
            out.push('\n');
        }
        out
    }

    /// 读回 `to_text` 的文本；`original` 是原 `.qdb`（内容没变时沿用它的压缩流）。
    pub fn from_text(original: &[u8], src: &str) -> Result<Self> {
        let mut qdb = Self::parse(original)?;
        let mut cp = None;
        // 列定义行之前可以有注释、空行和 `.encoding`；之后每一行都是记录（空行是单列空字符串，`;` 开头的也是数据）。
        let mut lines = src.lines().enumerate();
        let (no, head) = loop {
            let (no, l) = lines.next().context(tr!("缺少列定义行", "the column definition line is missing"))?;
            if let Some(name) = l.strip_prefix(".encoding ") {
                cp = Some(Codepage::parse(name)?);
            } else if !l.is_empty() && !l.starts_with(';') {
                break (no, l);
            }
        };
        let cp = cp.context(tr!("缺少 .encoding 行（重新导出）", "the .encoding line is missing (export again)"))?;
        qdb.columns = head
            .split('\t')
            .map(|def| parse_column(def, cp).with_context(|| trf!("第 {} 行的列定义“{def}”", "column definition \"{def}\" on line {}", no + 1)))
            .collect::<Result<_>>()?;
        let parsed_rows: Vec<(usize, Vec<&str>)> = lines.map(|(no, l)| (no, l.split('\t').collect())).collect();
        // 字符串可以随便改长：放不下的列自动加宽（宽度写在文件头的列定义里，引擎按它读）。
        // 新宽度 = 最长的字符串 + 1 个 NUL，补齐到 4 的倍数。每行只切分一次，字符串列只编码一次并复用。
        let mut encoded_strs: Vec<Option<Vec<Vec<u8>>>> = vec![None; qdb.columns.len()];
        for (k, c) in qdb.columns.iter_mut().enumerate().filter(|(_, c)| c.kind == 2) {
            let mut need = 0;
            let mut col_bytes = Vec::with_capacity(parsed_rows.len());
            for (no, cells) in &parsed_rows {
                if let Some(&cell) = cells.get(k) {
                    let b = unescape(cell).and_then(|s| text::to_bytes(&s, cp)).with_context(|| trf!("第 {} 行", "line {}", no + 1))?;
                    need = need.max(b.len());
                    col_bytes.push(b);
                } else {
                    col_bytes.push(Vec::new());
                }
            }
            if need > c.width as usize {
                c.width = u32::try_from((need + 1).div_ceil(4) * 4).context(tr!("字符串过长", "string too long"))?;
            }
            encoded_strs[k] = Some(col_bytes);
        }
        let row_bytes: usize = qdb.columns.iter().map(|c| c.width as usize).sum();
        qdb.rows = parsed_rows
            .into_iter()
            .enumerate()
            .map(|(ri, (no, cells))| {
                parse_row_cells(&cells, &qdb.columns, &mut encoded_strs, ri, row_bytes, cp).with_context(|| trf!("第 {} 行", "line {}", no + 1))
            })
            .collect::<Result<_>>()?;
        Ok(qdb)
    }
}

/// 去掉定长字段末尾的 NUL。
fn trim(field: &[u8]) -> &[u8] {
    &field[..field.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1)]
}

/// 文字写进定长字段：编码后补 NUL；放不下就报错。
fn fixed(s: &str, width: usize, cp: Codepage) -> Result<Vec<u8>> {
    let mut b = text::to_bytes(&unescape(s)?, cp)?;
    ensure!(
        b.len() <= width,
        "{}",
        tr!(
            format!("“{s}”编码后 {} 字节，超出宽度 {width}", b.len()),
            format!("\"{s}\" is {} {} when encoded, exceeding the width {width}", b.len(), vnab_core::log::noun(b.len(), "bytes"))
        )
    );
    b.resize(width, 0);
    Ok(b)
}

fn parse_column(def: &str, cp: Codepage) -> Result<Column> {
    let mut it = def.rsplitn(3, ':');
    let (Some(width), Some(kind), Some(name)) = (it.next(), it.next(), it.next()) else {
        bail!("{}", tr!("要写成 名字:类型:宽度", "must be name:type:width"))
    };
    let kind = match kind {
        "int" => 0,
        "str" => 2,
        k => k.strip_prefix('t').and_then(|n| n.parse().ok()).with_context(|| trf!("未知类型 {k}", "unknown type {k}"))?,
    };
    let width = width.parse().with_context(|| trf!("宽度“{width}”不是整数", "width \"{width}\" is not an integer"))?;
    let name = fixed(name, 16, cp)?.try_into().map_err(|_| anyhow::anyhow!("{}", tr!("列名不是 16 字节", "column name is not 16 bytes")))?;
    Ok(Column { name, kind, width })
}

fn parse_row_cells(
    cells: &[&str], columns: &[Column], encoded_strs: &mut [Option<Vec<Vec<u8>>>], row_idx: usize, row_bytes: usize, cp: Codepage,
) -> Result<Vec<u8>> {
    ensure!(
        cells.len() == columns.len(),
        "{}",
        tr!(
            format!("有 {} 个单元格，应为 {} 列", cells.len(), columns.len()),
            format!(
                "has {} {}, expected {} {}",
                cells.len(),
                vnab_core::log::noun(cells.len(), "cells"),
                columns.len(),
                vnab_core::log::noun(columns.len(), "columns")
            )
        )
    );
    let mut row = Vec::with_capacity(row_bytes);
    for (k, (&cell, c)) in cells.iter().zip(columns).enumerate() {
        if c.kind == 2 {
            let width = c.width as usize;
            let b = if let Some(col) = encoded_strs[k].as_mut() { std::mem::take(&mut col[row_idx]) } else { text::to_bytes(&unescape(cell)?, cp)? };
            ensure!(
                b.len() <= width,
                "{}",
                tr!(
                    format!("“{cell}”编码后 {} 字节，超出宽度 {width}", b.len()),
                    format!("\"{cell}\" is {} {} when encoded, exceeding the width {width}", b.len(), vnab_core::log::noun(b.len(), "bytes"))
                )
            );
            row.extend_from_slice(&b);
            row.resize(row.len() + (width - b.len()), 0);
        } else {
            row.extend(parse_cell(cell, c, cp).with_context(|| trf!("“{}”列", "column \"{}\"", text::decode(trim(&c.name), cp)))?);
        }
    }
    Ok(row)
}

fn parse_cell(cell: &str, c: &Column, cp: Codepage) -> Result<Vec<u8>> {
    let width = c.width as usize;
    if c.is_int() {
        let v: i32 = cell.trim().parse().with_context(|| trf!("“{cell}”不是整数", "\"{cell}\" is not an integer"))?;
        return Ok(v.to_le_bytes().to_vec());
    }
    if c.kind == 2 {
        return fixed(cell, width, cp);
    }
    let b = crate::io::unhex(cell)?;
    ensure!(b.len() == width, "{}", tr!(format!("应为 {width} 字节的十六进制"), format!("expected {width} {} of hex", vnab_core::log::noun(width, "bytes"))));
    Ok(b)
}

/// 制表符分隔文本里的转义：`\\` `\t` `\n` `\r` `\0`，其他控制字符写 `\u{X}`。
fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\0' => out.push_str("\\0"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{{{:X}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out
}

fn unescape(s: &str) -> Result<String> {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('\\') => out.push('\\'),
            Some('t') => out.push('\t'),
            Some('n') => out.push('\n'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('u') => {
                let hex: String = chars.by_ref().take_while(|&c| c != '}').collect();
                let hex = hex.trim_start_matches('{');
                out.push(
                    u32::from_str_radix(hex, 16)
                        .ok()
                        .and_then(char::from_u32)
                        .with_context(|| trf!("转义 \\u{{{hex}}} 无效", "invalid escape \\u{{{hex}}}"))?,
                );
            }
            other => bail!("{}", trf!("无法识别的转义 \\{}", "unrecognized escape \\{}", other.map(String::from).unwrap_or_default())),
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let col = |name: &[u8], kind, width| {
            let mut n = [0u8; 16];
            n[..name.len()].copy_from_slice(name);
            Column { name: n, kind, width }
        };
        let row = |id: i32, s: &[u8], extra: [u8; 3]| {
            let mut r = id.to_le_bytes().to_vec();
            let mut f = s.to_vec();
            f.resize(8, 0);
            r.extend(f);
            r.extend(extra);
            r
        };
        let rows = vec![row(1, b"a\tb", [1, 2, 3]), row(-2, b"x\0junk", [0; 3]), row(3, "表".as_bytes(), [9; 3])];
        Qdb { columns: vec![col(b"ID", 0, 4), col(b"NAME", 2, 8), col(b"RAW", 7, 3)], rows, original: None }.build().unwrap()
    }

    #[test]
    fn round_trip() {
        let bytes = sample();
        let q = Qdb::parse(&bytes).unwrap();
        assert_eq!(q.build().unwrap(), bytes);
        let text = q.to_text(Codepage::Cp932);
        assert!(text.contains("ID:int:4\tNAME:str:8\tRAW:t7:3") && text.contains("-2\tx\\0junk\t000000"), "{text}");
        assert_eq!(Qdb::from_text(&bytes, &text).unwrap().build().unwrap(), bytes);
        // 加一列、删一行、改一个值。
        let edited = text
            .replace("RAW:t7:3", "RAW:t7:3\tNEW:int:4")
            .replace("\t010203", "\t010203\t5")
            .replace("\t000000", "\t000000\t6")
            .replace("\t090909", "\t090909\t7");
        let edited = edited.replace("1\ta\\tb", "1\t新しい");
        let edited: String = edited.lines().filter(|l| !l.starts_with("-2")).map(|l| format!("{l}\n")).collect();
        let q = Qdb::parse(&Qdb::from_text(&bytes, &edited).unwrap().build().unwrap()).unwrap();
        assert_eq!(q.columns.len(), 4);
        assert_eq!(q.rows.len(), 2);
        assert_eq!(&q.rows[0][..10], b"\x01\x00\x00\x00\x90\x56\x82\xb5\x82\xa2");
        assert_eq!(q.rows[1][15..], 7i32.to_le_bytes());
        // 编码要写；单元格坏了报错，不当成空的。
        assert!(Qdb::from_text(&bytes, &text.replace(".encoding cp932\n", "")).is_err());
        assert!(Qdb::from_text(&bytes, &text.replace("\ta\\tb", "\ta\\qb")).is_err());
        // 超出列宽：列自动加宽（9 字节 + NUL → 12），不再报错。
        assert_eq!(Qdb::from_text(&bytes, &text.replace("\ta\\tb", "\t123456789")).unwrap().columns[1].width, 12);
    }

    /// 实际样本测试（不在默认测试里跑）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn real_samples() {
        let bytes = crate::samples::member("qdb.int", "wlib.qdb");
        let q = Qdb::parse(&bytes).unwrap();
        assert_eq!(q.build().unwrap(), bytes);
        let text = q.to_text(Codepage::Cp932);
        assert_eq!(Qdb::from_text(&bytes, &text).unwrap().build().unwrap(), bytes);
        // 改一个值后重新压缩，再读回来解压内容一致。
        let edited = text.replacen("\t", "\t*", 2);
        let again = Qdb::from_text(&bytes, &edited).unwrap();
        assert_eq!(Qdb::parse(&again.build().unwrap()).unwrap().rows, again.rows);
        println!(
            "{} columns, {} rows\n{}",
            q.columns.len(),
            q.rows.len(),
            text.lines().take(3).map(|l| l.chars().take(160).collect::<String>()).collect::<Vec<_>>().join("\n")
        );
    }
}

#[cfg(test)]
mod widen_tests {
    use super::*;

    /// 字符串改得比列宽还长：那一列自动加宽（+1 个 NUL，补到 4 的倍数），其他列不变。
    #[test]
    fn long_string_widens_column() {
        let mut n = [0u8; 16];
        n[..4].copy_from_slice(b"NAME");
        let q = Qdb { columns: vec![Column { name: n, kind: 2, width: 8 }], rows: vec![b"short\0\0\0".to_vec()], original: None };
        let bytes = q.build().unwrap();
        let text = Qdb::parse(&bytes).unwrap().to_text(Codepage::Cp932);
        let long = "とても長い名前の項目";
        let edited = text.replace("short", long);
        let back = Qdb::parse(&Qdb::from_text(&bytes, &edited).unwrap().build().unwrap()).unwrap();
        let need = text::encode(long, Codepage::Cp932).unwrap().len();
        assert_eq!(back.columns[0].width as usize, (need + 1).div_ceil(4) * 4);
        assert!(back.to_text(Codepage::Cp932).contains(long));
    }
}
