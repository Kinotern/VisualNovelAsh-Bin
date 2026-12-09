//! FES 界面脚本：zlib 压缩的纯文本（CP932，CRLF 换行），引擎按文本解释执行。
//!
//! ```text
//! 偏移  类型      内容
//! 0     [u8; 4]   "FES\0"
//! 4     u32       压缩长度（0 = 未压缩，正文直接跟在头后）
//! 8     u32       解压长度
//! 12    u32       保留（实测为 0，原样保留）
//! 16    …         zlib 数据 → 脚本文本
//! ```
//!
//! 这里只负责外壳：解出全文供编辑，改完再包回去。文本里的命令由引擎解释，工具不做语法检查。

use std::io::Write as _;

use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, Decompress, FlushDecompress, Status, write::ZlibEncoder};

mod layout;

use crate::io::{Reader, Writer};
use crate::text::{self, Codepage};

const MAGIC: &[u8; 4] = b"FES\0";

pub fn is_fes(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

#[derive(Debug, Clone)]
pub struct Fes {
    /// 脚本全文（保留原换行）。
    pub text: String,
    pub codepage: Codepage,
    reserved: u32,
    compressed: bool,
    /// 原文件与解出的原文；文本没变时 `build` 直接交回原文件。
    original: Option<(Vec<u8>, Vec<u8>)>,
}

impl Fes {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::parse_with(bytes, Codepage::Cp932)
    }

    pub fn parse_with(bytes: &[u8], codepage: Codepage) -> Result<Self> {
        Self::parse_read(bytes, text::Read::Given(codepage))
    }

    /// 单次解压，按 `read` 探测或指定编码解码。
    pub fn parse_read(bytes: &[u8], read: text::Read<'_>) -> Result<Self> {
        let mut r = Reader::new(bytes);
        ensure!(r.take(4).ok() == Some(MAGIC.as_slice()), "{}", tr!("不是 FES 文件（缺少 FES 签名）", "not a FES file (missing FES signature)"));
        let packed = r.u32()? as usize;
        let size = r.u32()? as usize;
        let reserved = r.u32()?;
        let raw = unpack(r.rest(), packed, size).context(tr!("FES 正文", "FES body"))?;
        let codepage = read.script(&[raw.as_slice()])?;
        Ok(Self { text: text::decode(&raw, codepage), codepage, reserved, compressed: packed != 0, original: Some((bytes.to_vec(), raw)) })
    }

    /// 打包。文本编码后与原文相同时返回原文件（连压缩数据一起逐字节相同）。
    pub fn build(&self) -> Result<Vec<u8>> {
        let raw = text::encode(&self.text, self.codepage)?;
        if let Some((file, old)) = &self.original
            && *old == raw
        {
            return Ok(file.clone());
        }
        let body = if self.compressed { deflate(&raw) } else { raw.clone() };
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.len_u32(if self.compressed { body.len() } else { 0 }, tr!("压缩长度", "compressed size"))?;
        w.len_u32(raw.len(), tr!("解压长度", "uncompressed size"))?;
        w.u32(self.reserved);
        w.bytes(&body);
        Ok(w.finish())
    }

    /// 反汇编：原文加上缩进、块间空行、对象表对齐（`name` 写进开头注释），回编时去掉，内容不变。
    /// 写出后编回去核对过，编不回原文就报错。
    pub fn disasm(&self, name: &str) -> Result<String> {
        self::layout::disasm(&self.text, name, self.codepage)
    }

    /// 反汇编文本（要有完整的 `.fes` 行）→ 文件：去掉排版还原成原文，按 `.fes` 行写的编码、换行写回。
    /// 文件头的其余部分（压缩与否、保留字段）照原文件 `original`。
    pub fn asm(original: &[u8], text: &str) -> Result<Vec<u8>> {
        let mut fes = Self::parse(original)?;
        (fes.text, fes.codepage) = self::layout::asm(text)?;
        text::check_decodable(&fes.text, fes.codepage)?;
        fes.build()
    }
}

/// 解出压缩段：`packed == 0` 时数据未压缩。CST 也用这个外壳。
pub(crate) fn unpack(data: &[u8], packed: usize, size: usize) -> Result<Vec<u8>> {
    if packed == 0 {
        ensure!(
            data.len() == size,
            "{}",
            tr!(
                format!("未压缩数据应为 {size} 字节，实际 {}", data.len()),
                format!("uncompressed data should be {size} {}, got {}", vnab_core::log::noun(size, "bytes"), data.len())
            )
        );
        return Ok(data.to_vec());
    }
    ensure!(
        data.len() == packed,
        "{}",
        tr!(
            format!("压缩数据应为 {packed} 字节，实际 {}", data.len()),
            format!("compressed data should be {packed} {}, got {}", vnab_core::log::noun(packed, "bytes"), data.len())
        )
    );
    // 解压长度来自文件头，先限一下，免得损坏文件申请巨量内存。
    ensure!(size <= 256 << 20, "{}", trf!("解压长度 {size} 过大", "uncompressed size {size} is too large"));
    let mut out = vec![0; size + 1];
    let mut z = Decompress::new(true);
    let status = z.decompress(data, &mut out, FlushDecompress::Finish).context(tr!("zlib 数据损坏", "corrupt zlib data"))?;
    if status != Status::StreamEnd || z.total_out() != size as u64 {
        bail!(
            "{}",
            tr!(
                format!("zlib 解出 {} 字节，与文件头的 {size} 不符", z.total_out()),
                format!("zlib produced {} {}, header says {size}", z.total_out(), vnab_core::log::noun(z.total_out(), "bytes"))
            )
        );
    }
    out.truncate(size);
    Ok(out)
}

/// zlib 最高压缩（与原文件的 `78 DA` 同级）。
pub(crate) fn deflate(data: &[u8]) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::with_capacity(data.len() / 2), Compression::best());
    // 写进内存不会失败。
    let _ = z.write_all(data);
    z.finish().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(text: &str) -> Vec<u8> {
        let raw = text::encode(text, Codepage::Cp932).unwrap();
        let z = deflate(&raw);
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.u32(z.len() as u32);
        w.u32(raw.len() as u32);
        w.u32(0);
        w.bytes(&z);
        w.finish()
    }

    #[test]
    fn roundtrip() {
        let file = sample("#MACRO\r\nSELCNT 300\r\n; メニュー\r\n");
        assert!(is_fes(&file));
        let fes = Fes::parse(&file).unwrap();
        assert_eq!(fes.text, "#MACRO\r\nSELCNT 300\r\n; メニュー\r\n");
        assert_eq!(fes.build().unwrap(), file);
        // 编辑后换行照 `.fes` 行还原。
        let text = fes.disasm("x").unwrap();
        assert_eq!(Fes::asm(&file, &text).unwrap(), file);
        let out = Fes::asm(&file, &text.replace("SELCNT 300", "SELCNT 400").replace('\n', "\r\n")).unwrap();
        assert_eq!(Fes::parse(&out).unwrap().text, "#MACRO\r\nSELCNT 400\r\n; メニュー\r\n");
        // 不是反汇编文本的不认。
        assert!(Fes::asm(&file, &fes.text).is_err());
        // `.fes` 行缺哪一项都报错，不照原文件补。
        for key in [" layout=block", " newline=crlf", " end=newline", " encoding=cp932"] {
            assert!(Fes::asm(&file, &text.replace(key, "")).is_err(), "{key}");
        }
    }

    #[test]
    fn auto_encoding_uses_fes_text_when_game_has_no_voice_table() {
        let sjis = sample("dbgstr システムボイスID\r\n");
        let parsed = Fes::parse_read(&sjis, text::Read::Auto(None)).unwrap();
        assert_eq!(parsed.codepage, Codepage::Cp932);
        assert!(parsed.text.contains("システムボイスID"));
        let utf8 = "dbgstr 保存ボリューム\r\n".as_bytes();
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.u32(0);
        w.u32(utf8.len() as u32);
        w.u32(0);
        w.bytes(utf8);
        let parsed = Fes::parse_read(&w.finish(), text::Read::Auto(None)).unwrap();
        assert_eq!(parsed.codepage, Codepage::Utf8);
        assert!(parsed.text.contains("保存ボリューム"));
    }

    /// 样本全部 FES：解析 → 打包逐字节相同；改一行后能读回。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_all_fes() {
        let mut n = 0;
        for (name, file) in crate::samples::members("fes.int") {
            let fes = Fes::parse(&file).unwrap();
            assert_eq!(fes.build().unwrap(), file, "{name}");
            // 反汇编文本（缩进、对齐、注释）回编逐字节相同，且没有退回逐行原样的写法。
            let pretty = fes.disasm(&name).unwrap();
            assert_eq!(Fes::asm(&file, &pretty).unwrap(), file, "{name}");
            assert!(pretty.lines().any(|l| l.starts_with(".fes ") && l.ends_with("layout=block")), "{name} 退回了原样写法");
            let edited = Fes { text: format!("{}; 追加\r\n", fes.text), ..fes.clone() };
            assert_eq!(Fes::parse(&Fes::asm(&file, &edited.disasm(&name).unwrap()).unwrap()).unwrap().text, edited.text);
            n += 1;
        }
        println!("FES: {n} files ok");
        assert!(n > 0);
    }
}
