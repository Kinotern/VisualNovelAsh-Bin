//! WOFF 1.0（W3C WOFF File Format 1.0）：每张表单独 zlib 压缩。解成 sfnt，长度、校验和按规范严格核对。

use std::io::Read;

use anyhow::{Context, Result, bail, ensure};

use super::sfnt::{self, Rd, tag_text};
use super::{MAX_TABLE_BYTES, MAX_TOTAL_BYTES, PREALLOC_CAP};

/// WOFF 头里值得显示的东西。
#[derive(Debug, Clone)]
pub struct Header {
    pub flavor: [u8; 4],
    pub length: u32,
    pub total_sfnt_size: u32,
    pub major: u16,
    pub minor: u16,
    /// 扩展元数据（压缩后、解压后的长度）。
    pub meta: Option<(u32, u32)>,
    /// 解压后的扩展元数据 XML 正文（最多 16 KiB）。
    pub meta_xml: Option<String>,
    /// 私有数据的长度。
    pub private: Option<u32>,
    /// 各表：标签、压缩后、原长度。
    pub tables: Vec<([u8; 4], u32, u32)>,
}

/// 解成 sfnt。
pub fn decode(b: &[u8]) -> Result<(Header, Vec<u8>)> {
    let mut r = Rd::new(b, tr!("WOFF 头", "WOFF header"));
    ensure!(r.tag()? == *b"wOFF", tr!("开头不是 wOFF", "Does not start with wOFF"));
    let flavor = r.tag()?;
    let length = r.u32()?;
    ensure!(
        length as usize == b.len(),
        trf!("WOFF 头写的长度 {length} 和文件的 {} 字节不一致", "The WOFF header says {length} bytes, the file has {}", b.len())
    );
    let n = r.u16()?;
    ensure!(r.u16()? == 0, tr!("WOFF 头的保留字段不是 0", "The reserved field of the WOFF header is not 0"));
    let total_sfnt_size = r.u32()?;
    let major = r.u16()?;
    let minor = r.u16()?;
    let (meta_off, meta_len, meta_orig) = (r.u32()?, r.u32()?, r.u32()?);
    let (priv_off, priv_len) = (r.u32()?, r.u32()?);
    ensure!(sfnt::is_sfnt_version(flavor), trf!("WOFF 中的字体类型 {} 无法识别", "Unknown font flavor {} in the WOFF", tag_text(flavor)));
    ensure!(
        u64::from(total_sfnt_size) <= MAX_TOTAL_BYTES,
        trf!(
            "WOFF 解压后总大小 {total_sfnt_size} 字节超出上限（{MAX_TOTAL_BYTES} 字节）",
            "WOFF total sfnt size {total_sfnt_size} exceeds limit ({MAX_TOTAL_BYTES} bytes)"
        )
    );
    let mut tables = Vec::with_capacity(usize::from(n));
    let mut out: Vec<([u8; 4], Vec<u8>)> = Vec::with_capacity(usize::from(n));
    let mut total_orig = 0u64;
    for _ in 0..n {
        let tag = r.tag()?;
        let (off, comp, orig, sum) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
        let t = tag_text(tag);
        let end = (off as usize).checked_add(comp as usize).filter(|&e| e <= b.len());
        let src = end.and_then(|e| b.get(off as usize..e)).with_context(|| trf!("{t} 表越界", "Table {t} is out of bounds"))?;
        ensure!(
            u64::from(orig) <= MAX_TABLE_BYTES,
            trf!(
                "{t} 表声明的原长度 {orig} 字节超出上限（{MAX_TABLE_BYTES} 字节）",
                "Table {t}: original length {orig} exceeds limit ({MAX_TABLE_BYTES} bytes)"
            )
        );
        total_orig = total_orig.saturating_add(u64::from(orig));
        ensure!(
            total_orig <= MAX_TOTAL_BYTES,
            trf!("WOFF 各表原长度合计超出上限（{MAX_TOTAL_BYTES} 字节）", "WOFF total table length exceeds limit ({MAX_TOTAL_BYTES} bytes)")
        );
        let data = if comp < orig {
            let expected = u64::from(orig);
            let mut d = Vec::with_capacity((orig as usize).min(PREALLOC_CAP));
            flate2::read::ZlibDecoder::new(src)
                .take(expected + 1)
                .read_to_end(&mut d)
                .with_context(|| trf!("{t} 表无法解压 zlib 数据", "Table {t}: failed to decompress zlib"))?;
            ensure!(d.len() as u64 <= expected, trf!("{t} 表解压结果超出声明的 {orig} 字节", "Table {t}: decompressed data exceeds declared {orig} bytes"));
            d
        } else if comp == orig {
            src.to_vec()
        } else {
            bail!(trf!("{t} 表压缩后 {comp} 字节比原来的 {orig} 字节还大", "Table {t}: compressed {comp} bytes is larger than the original {orig}"));
        };
        ensure!(data.len() == orig as usize, trf!("{t} 表解压后 {} 字节，应为 {orig} 字节", "Table {t} decompresses to {} bytes, {orig} expected", data.len()));
        let got = if &tag == b"head" { sfnt::head_checksum(&data) } else { sfnt::checksum(&data) };
        ensure!(
            got == sum,
            trf!("{t} 表的校验和 {got:08X} 和 WOFF 记的 {sum:08X} 不一致", "Table {t}: checksum {got:08X} does not match {sum:08X} in the WOFF")
        );
        tables.push((tag, comp, orig));
        out.push((tag, data));
    }
    let meta = (meta_len > 0).then_some((meta_len, meta_orig));
    let mut meta_xml = None;
    if meta_len > 0 {
        ensure!(u64::from(meta_off) + u64::from(meta_len) <= b.len() as u64, tr!("扩展元数据越界", "The extended metadata is out of bounds"));
        if let Some(src) = b.get(meta_off as usize..(meta_off + meta_len) as usize) {
            let mut xml = Vec::new();
            if flate2::read::ZlibDecoder::new(src).take(16 << 10).read_to_end(&mut xml).is_ok() && !xml.is_empty() {
                meta_xml = Some(String::from_utf8_lossy(&xml).into_owned());
            }
        }
    }
    let private = (priv_len > 0).then_some(priv_len);
    if priv_len > 0 {
        ensure!(u64::from(priv_off) + u64::from(priv_len) <= b.len() as u64, tr!("私有数据越界", "The private data is out of bounds"));
    }
    let refs: Vec<([u8; 4], &[u8])> = out.iter().map(|(t, d)| (*t, d.as_slice())).collect();
    let font = sfnt::write(flavor, &refs);
    ensure!(
        font.len() == total_sfnt_size as usize,
        trf!("解出的 sfnt {} 字节，WOFF 头写的是 {total_sfnt_size} 字节", "The decoded sfnt has {} bytes, the WOFF header says {total_sfnt_size}", font.len())
    );
    Ok((Header { flavor, length, total_sfnt_size, major, minor, meta, meta_xml, private, tables }, font))
}
