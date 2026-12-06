//! BGI 结构化数据与存档的解析及 TOML 双向无损转换：
//! - `BGI.gdb`（`SDC FORMAT 1.00\0` 包裹的 `BURIKO GDB 3.00\0` 全局存档）
//! - `BSI`（`._bsi` / `.bsi` UTF-8 分块键值字符串表）
//! - `BurikoAnimationDefinition` / `BurikoAnimationDefinitionSet`（动画定义表）
//! - `ScenarioDB`（64 / 128 字节记录）与 `StringsDB`（32 字节记录）
//! - `BWEF`（`bwef    ` 语音口型包络帧序列，常外包 `DSC FORMAT 1.00\0` 并命名为 `%s+`）
//! - `SUD`（`UserData\*.sud` 槽位存档：`SYSTEMTIME` + 文本头 + 脚本校验表 + BGR24 缩略图 + `SDC` 封装的 `DCFS FORMAT 1.00` 快照与预加载图形表）

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use vnab_core::encoding::{self, Codepage};

use crate::codec::{SDC_MAGIC, decode_sdc, encode_sdc};

pub const GDB_MAGIC: &[u8; 16] = b"BURIKO GDB 3.00\0";
pub const ANMDEF_MAGIC: &[u8] = b"BurikoAnimationDefinition";
pub const ANMSET_MAGIC: &[u8] = b"BurikoAnimationDefinitionSet";
pub const BWEF_MAGIC: &[u8; 8] = b"bwef    ";
pub const BWEF_DEFAULT_HEADER_SIZE: usize = 0x120;
pub const DCFS_MAGIC: &[u8; 16] = b"DCFS FORMAT 1.00";
const SUD_VERSION_MAGIC: u32 = 0x0001_0001;
const SUD_HEADER_TAIL_BYTES: usize = 0x0B24;

/// 支持的结构化数据种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataKind {
    Gdb,
    Bsi,
    AnmDef,
    ScenarioDb,
    StringsDb,
    Bwef,
    Sud,
}

impl DataKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Gdb => "BURIKO GDB 3.00",
            Self::Bsi => "BSI",
            Self::AnmDef => "BurikoAnimationDefinition",
            Self::ScenarioDb => "ScenarioDB",
            Self::StringsDb => "StringsDB",
            Self::Bwef => "BWEF",
            Self::Sud => "BGI Save (.sud)",
        }
    }
}

/// 快速判断原始头部字节是否为合法的 `bwef    ` 口型包络文件。
#[must_use]
pub fn is_bwef_head(head: &[u8], full_size: usize) -> bool {
    if head.len() < 28 || !head.starts_with(BWEF_MAGIC) {
        return false;
    }
    let header_size = u32::from_le_bytes([head[16], head[17], head[18], head[19]]) as usize;
    let count = u32::from_le_bytes([head[20], head[21], head[22], head[23]]) as usize;
    (28..=0x1000).contains(&header_size) && count <= 0x0100_0000 && header_size.checked_add(count.saturating_mul(4)) == Some(full_size)
}

/// 快速判断文件头 16 字节是否为合法的 Win32 `SYSTEMTIME`（供 `.sud` 槽位存档惰性探测使用）。
#[must_use]
pub fn is_valid_sud_head(head: &[u8]) -> bool {
    if head.len() < 16 {
        return false;
    }
    let year = u16::from_le_bytes([head[0], head[1]]);
    let month = u16::from_le_bytes([head[2], head[3]]);
    let dow = u16::from_le_bytes([head[4], head[5]]);
    let day = u16::from_le_bytes([head[6], head[7]]);
    let hour = u16::from_le_bytes([head[8], head[9]]);
    let minute = u16::from_le_bytes([head[10], head[11]]);
    let second = u16::from_le_bytes([head[12], head[13]]);
    let millis = u16::from_le_bytes([head[14], head[15]]);
    (1980..=2100).contains(&year)
        && (1..=12).contains(&month)
        && dow <= 6
        && (1..=31).contains(&day)
        && hour < 24
        && minute < 60
        && second < 60
        && millis < 1000
}

/// 按名字和头字节识别是否为受支持的结构化数据或存档。
#[must_use]
pub fn detect(name: &str, data: &[u8]) -> Option<DataKind> {
    let low = name.to_ascii_lowercase();
    if data.starts_with(GDB_MAGIC) || (data.starts_with(SDC_MAGIC) && low.ends_with(".gdb")) {
        return Some(DataKind::Gdb);
    }
    if is_bwef_head(data, data.len()) {
        return Some(DataKind::Bwef);
    }
    if data.len() >= 64 && (data.starts_with(ANMSET_MAGIC) || data.starts_with(ANMDEF_MAGIC)) {
        return Some(DataKind::AnmDef);
    }
    if (low.ends_with("._bsi") || low.ends_with(".bsi")) && parse_bsi(data).is_ok() {
        return Some(DataKind::Bsi);
    }
    if low.ends_with(".sud") && find_sud_version_offset(data).is_some() {
        return Some(DataKind::Sud);
    }
    let stem = low.rsplit(['/', '\\']).next().unwrap_or(&low).split('.').next().unwrap_or("");
    if stem == "scenariodb" && parse_scenario_db(data, Codepage::Cp932).is_ok() {
        return Some(DataKind::ScenarioDb);
    }
    if stem == "stringsdb" && parse_strings_db(data, Codepage::Cp932).is_ok() {
        return Some(DataKind::StringsDb);
    }
    None
}

// ============================================================================
// 1. BURIKO GDB 3.00（通常外包 SDC FORMAT 1.00）
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GdbDoc {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    pub sdc_wrapped: bool,
    pub sdc_seed: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub sdc_trailing_hex: String,
    pub window_x: i32,
    pub window_y: i32,
    pub fixed_size: usize,
    #[serde(default)]
    pub fixed_nonzero: Vec<SparseChunk>,
    pub data_size: usize,
    #[serde(default)]
    pub data_nonzero: Vec<SparseChunk>,
    #[serde(default)]
    pub strings: Vec<String>,
    #[serde(default)]
    pub bit_arrays: Vec<NamedBitArray>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trailing_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SparseChunk {
    pub offset: usize,
    pub hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamedBitArray {
    pub name: String,
    pub bit_length: u32,
    #[serde(default)]
    pub set_ranges: Vec<[u32; 2]>,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub unused_tail_bits: u8,
}

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

fn to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn from_hex(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    ensure!(s.len().is_multiple_of(2), "{}", tr!("十六进制字符串长度必须为偶数", "hex string length must be even"));
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        let txt = std::str::from_utf8(pair).context("hex utf8")?;
        out.push(u8::from_str_radix(txt, 16).with_context(|| trf!("无效的十六进制字节：{txt}", "invalid hex byte: {txt}"))?);
    }
    Ok(out)
}

fn encode_sparse(data: &[u8]) -> Vec<SparseChunk> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < data.len() {
        if data[i] == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < data.len() && data[i] != 0 {
            i += 1;
        }
        out.push(SparseChunk { offset: start, hex: to_hex(&data[start..i]) });
    }
    out
}

fn decode_sparse(size: usize, chunks: &[SparseChunk]) -> Result<Vec<u8>> {
    let mut out = vec![0u8; size];
    for c in chunks {
        let bytes = from_hex(&c.hex)?;
        let end = c
            .offset
            .checked_add(bytes.len())
            .filter(|&e| e <= size)
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("稀疏区块超出声明大小", "sparse chunk extends past declared size")))?;
        out[c.offset..end].copy_from_slice(&bytes);
    }
    Ok(out)
}

fn read_cstr<'a>(data: &'a [u8], pos: &mut usize) -> Result<&'a [u8]> {
    let rest = data.get(*pos..).ok_or_else(|| anyhow::anyhow!("{}", tr!("字符串偏移越界", "string offset out of range")))?;
    let nul = rest.iter().position(|&b| b == 0).ok_or_else(|| anyhow::anyhow!("{}", tr!("字符串缺少 NUL 结尾", "unterminated C string")))?;
    let slice = &rest[..nul];
    *pos += nul + 1;
    Ok(slice)
}

fn resolve_doc_encoding(doc_enc: Option<&str>, override_cp: Option<Codepage>) -> Result<Codepage> {
    if let Some(cp) = override_cp {
        return Ok(cp);
    }
    match doc_enc {
        Some(name) if !name.trim().is_empty() => Codepage::parse(name.trim()),
        _ => Ok(Codepage::Cp932),
    }
}

fn decode_gdb_string(raw: &[u8], cp: Codepage) -> String {
    if raw.is_ascii()
        && let Ok(s) = std::str::from_utf8(raw)
    {
        return s.to_owned();
    }
    if cp == Codepage::Utf8
        && let Ok(s) = std::str::from_utf8(raw)
    {
        return s.to_owned();
    }
    let decoded = encoding::decode(raw, cp);
    if !decoded.contains('\u{FFFD}') && encoding::encode(&decoded, cp).ok().as_deref() == Some(raw) {
        return decoded;
    }
    format!("@hex:{}", to_hex(raw))
}

fn encode_gdb_string(s: &str, cp: Codepage) -> Result<Vec<u8>> {
    if let Some(hex) = s.strip_prefix("@hex:") {
        let b = from_hex(hex)?;
        ensure!(!b.contains(&0), "{}", tr!("字符串原始字节不能包含 NUL", "raw string bytes cannot contain NUL"));
        return Ok(b);
    }
    ensure!(!s.contains('\0'), "{}", tr!("字符串不能包含 NUL 字符", "string cannot contain NUL"));
    encoding::encode(s, cp).map_err(|e| anyhow::anyhow!("{}", trf!("字符串无法编码为 {}：{e}", "cannot encode string as {}: {e}", cp.name())))
}

pub fn decode_gdb_to_toml(raw: &[u8]) -> Result<String> {
    decode_gdb_to_toml_with(raw, Codepage::Cp932)
}

pub fn decode_gdb_to_toml_with(raw: &[u8], cp: Codepage) -> Result<String> {
    let (payload, sdc_wrapped, sdc_seed, sdc_trailing) = if raw.starts_with(SDC_MAGIC) {
        let (p, seed, trail) = decode_sdc(raw)?;
        (p, true, seed, trail)
    } else {
        (raw.to_vec(), false, 0, Vec::new())
    };
    ensure!(payload.len() >= 36 && payload.starts_with(GDB_MAGIC), "{}", tr!("不是 BURIKO GDB 3.00 存档", "not a BURIKO GDB 3.00 save"));
    let mut pos = 16usize;
    let read_u32 = |pos: &mut usize| -> Result<u32> {
        ensure!(*pos + 4 <= payload.len(), "{}", tr!("GDB 数据截断", "truncated GDB payload"));
        let v = u32::from_le_bytes([payload[*pos], payload[*pos + 1], payload[*pos + 2], payload[*pos + 3]]);
        *pos += 4;
        Ok(v)
    };
    let declared_size = read_u32(&mut pos)? as usize;
    ensure!(declared_size >= 36 && declared_size <= payload.len(), "{}", tr!("GDB 声明长度无效", "invalid GDB declared length"));
    let window_x = read_u32(&mut pos)? as i32;
    let window_y = read_u32(&mut pos)? as i32;
    let fixed_size = read_u32(&mut pos)? as usize;
    ensure!(pos + fixed_size <= payload.len(), "{}", tr!("GDB 固定区越界", "GDB fixed region out of range"));
    let fixed_nonzero = encode_sparse(&payload[pos..pos + fixed_size]);
    pos += fixed_size;
    let data_size = read_u32(&mut pos)? as usize;
    ensure!(pos + data_size <= payload.len(), "{}", tr!("GDB 数据区越界", "GDB data region out of range"));
    let data_nonzero = encode_sparse(&payload[pos..pos + data_size]);
    pos += data_size;
    let str_count = read_u32(&mut pos)? as usize;
    ensure!(str_count <= (1 << 20), "{}", tr!("GDB 字符串数量异常", "GDB string count out of range"));
    let mut strings = Vec::with_capacity(str_count);
    for _ in 0..str_count {
        strings.push(decode_gdb_string(read_cstr(&payload, &mut pos)?, cp));
    }
    let bit_count = read_u32(&mut pos)? as usize;
    ensure!(bit_count <= 4096, "{}", tr!("GDB 位数组数量异常", "GDB named bit array count out of range"));
    let mut bit_arrays = Vec::with_capacity(bit_count);
    for _ in 0..bit_count {
        let name = decode_gdb_string(read_cstr(&payload, &mut pos)?, cp);
        let bit_length = read_u32(&mut pos)?;
        let byte_len = (bit_length as usize).div_ceil(8);
        ensure!(pos + byte_len <= payload.len(), "{}", tr!("GDB 位数组越界", "GDB bit array out of range"));
        let bytes = &payload[pos..pos + byte_len];
        pos += byte_len;
        let rem = (bit_length & 7) as u8;
        let unused_tail_bits = if rem != 0 && !bytes.is_empty() { bytes[bytes.len() - 1] >> rem } else { 0 };
        let mut set_ranges = Vec::new();
        let mut b = 0u32;
        while b < bit_length {
            if (bytes[(b / 8) as usize] & (1 << (b & 7))) == 0 {
                b += 1;
                continue;
            }
            let start = b;
            b += 1;
            while b < bit_length && (bytes[(b / 8) as usize] & (1 << (b & 7))) != 0 {
                b += 1;
            }
            set_ranges.push([start, b]);
        }
        bit_arrays.push(NamedBitArray { name, bit_length, set_ranges, unused_tail_bits });
    }
    let doc = GdbDoc {
        format: "BURIKO GDB 3.00".to_owned(),
        encoding: Some(cp.name().to_owned()),
        sdc_wrapped,
        sdc_seed,
        sdc_trailing_hex: to_hex(&sdc_trailing),
        window_x,
        window_y,
        fixed_size,
        fixed_nonzero,
        data_size,
        data_nonzero,
        strings,
        bit_arrays,
        trailing_hex: to_hex(&payload[pos..]),
    };
    toml::to_string_pretty(&doc).context("serialize gdb toml")
}

pub fn encode_gdb_from_toml(text: &str) -> Result<Vec<u8>> {
    encode_gdb_from_toml_with(text, None)
}

pub fn encode_gdb_from_toml_with(text: &str, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    let doc: GdbDoc = toml::from_str(text).with_context(|| tr!("无法解析 GDB TOML", "cannot parse GDB TOML"))?;
    ensure!(doc.format == "BURIKO GDB 3.00", "{}", tr!("TOML 的 format 必须为 BURIKO GDB 3.00", "TOML format must be BURIKO GDB 3.00"));
    let cp = resolve_doc_encoding(doc.encoding.as_deref(), override_cp)?;
    let fixed = decode_sparse(doc.fixed_size, &doc.fixed_nonzero)?;
    let data = decode_sparse(doc.data_size, &doc.data_nonzero)?;
    let trailing = from_hex(&doc.trailing_hex)?;
    let sdc_trailing = from_hex(&doc.sdc_trailing_hex)?;

    let mut payload = Vec::with_capacity(64 + fixed.len() + data.len());
    payload.extend_from_slice(GDB_MAGIC);
    payload.extend_from_slice(&0u32.to_le_bytes()); // declared_size 回填
    payload.extend_from_slice(&doc.window_x.to_le_bytes());
    payload.extend_from_slice(&doc.window_y.to_le_bytes());
    payload.extend_from_slice(&(fixed.len() as u32).to_le_bytes());
    payload.extend_from_slice(&fixed);
    payload.extend_from_slice(&(data.len() as u32).to_le_bytes());
    payload.extend_from_slice(&data);
    payload.extend_from_slice(&(doc.strings.len() as u32).to_le_bytes());
    for s in &doc.strings {
        payload.extend_from_slice(&encode_gdb_string(s, cp)?);
        payload.push(0);
    }
    payload.extend_from_slice(&(doc.bit_arrays.len() as u32).to_le_bytes());
    for arr in &doc.bit_arrays {
        payload.extend_from_slice(&encode_gdb_string(&arr.name, cp)?);
        payload.push(0);
        payload.extend_from_slice(&arr.bit_length.to_le_bytes());
        let byte_len = (arr.bit_length as usize).div_ceil(8);
        let mut bytes = vec![0u8; byte_len];
        for &[start, end] in &arr.set_ranges {
            ensure!(start <= end && end <= arr.bit_length, "{}", tr!("位数组区间越界", "bit array range out of bounds"));
            for b in start..end {
                bytes[(b / 8) as usize] |= 1u8 << (b & 7);
            }
        }
        let rem = (arr.bit_length & 7) as u8;
        if rem != 0 && !bytes.is_empty() {
            let last = bytes.len() - 1;
            bytes[last] |= arr.unused_tail_bits << rem;
        }
        payload.extend_from_slice(&bytes);
    }
    let declared_size = payload.len() as u32;
    payload[16..20].copy_from_slice(&declared_size.to_le_bytes());
    payload.extend_from_slice(&trailing);

    if doc.sdc_wrapped { encode_sdc(&payload, doc.sdc_seed, &sdc_trailing) } else { Ok(payload) }
}

// ============================================================================
// 2. BSI UTF-8 字符串表
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BsiDoc {
    format: String,
    blocks: Vec<BsiBlock>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct BsiBlock {
    name: String,
    entries: Vec<(String, String)>,
}

fn parse_bsi(data: &[u8]) -> Result<BsiDoc> {
    let mut pos = 0usize;
    let read_u32 = |pos: &mut usize| -> Result<u32> {
        ensure!(*pos + 4 <= data.len(), "{}", tr!("BSI 整数截断", "truncated BSI u32"));
        let v = u32::from_le_bytes([data[*pos], data[*pos + 1], data[*pos + 2], data[*pos + 3]]);
        *pos += 4;
        Ok(v)
    };
    let read_utf8 = |pos: &mut usize| -> Result<String> {
        let raw = read_cstr(data, pos)?;
        std::str::from_utf8(raw).map(str::to_owned).map_err(|_| anyhow::anyhow!("{}", tr!("BSI 字符串不是合法 UTF-8", "invalid UTF-8 string in BSI")))
    };
    let block_count = read_u32(&mut pos)? as usize;
    ensure!(block_count <= 0x10000 && block_count <= (data.len() - pos) / 5, "{}", tr!("BSI 块数无效", "invalid BSI block count"));
    let mut blocks = Vec::with_capacity(block_count);
    for _ in 0..block_count {
        let name = read_utf8(&mut pos)?;
        let count = read_u32(&mut pos)? as usize;
        ensure!(count <= 0x100000 && count <= (data.len() - pos) / 2, "{}", tr!("BSI 条目数无效", "invalid BSI entry count"));
        let mut entries = Vec::with_capacity(count);
        for _ in 0..count {
            let k = read_utf8(&mut pos)?;
            let v = read_utf8(&mut pos)?;
            entries.push((k, v));
        }
        blocks.push(BsiBlock { name, entries });
    }
    ensure!(pos == data.len(), "{}", tr!("BSI 尾部存在多余字节", "trailing bytes after BSI blocks"));
    Ok(BsiDoc { format: "BSI".to_owned(), blocks })
}

fn encode_bsi(doc: &BsiDoc) -> Result<Vec<u8>> {
    ensure!(doc.format == "BSI", "{}", tr!("TOML 的 format 必须为 BSI", "TOML format must be BSI"));
    let mut out = Vec::new();
    out.extend_from_slice(&(doc.blocks.len() as u32).to_le_bytes());
    for blk in &doc.blocks {
        ensure!(!blk.name.contains('\0'), "{}", tr!("BSI 块名不能包含 NUL", "BSI block name cannot contain NUL"));
        out.extend_from_slice(blk.name.as_bytes());
        out.push(0);
        out.extend_from_slice(&(blk.entries.len() as u32).to_le_bytes());
        for (k, v) in &blk.entries {
            ensure!(!k.contains('\0') && !v.contains('\0'), "{}", tr!("BSI 键值不能包含 NUL", "BSI key/value cannot contain NUL"));
            out.extend_from_slice(k.as_bytes());
            out.push(0);
            out.extend_from_slice(v.as_bytes());
            out.push(0);
        }
    }
    Ok(out)
}

// ============================================================================
// 3. BurikoAnimationDefinition / Set 动画定义与集合
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnmDefDoc {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    pub version_major: u16,
    pub version_minor: u16,
    pub mode: u32,
    pub reserved: [u32; 5],
    #[serde(default)]
    pub definitions: Vec<AnmDefRow>,
    #[serde(default)]
    pub sets: Vec<AnmSetRow>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub trailing_hex: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnmDefRow {
    pub key: String,
    pub name: String,
    pub option: String,
    pub params: Vec<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnmSetRow {
    pub key: String,
    pub slots: Vec<String>,
}

fn read_lp_str(data: &[u8], pos: &mut usize, cp: Codepage) -> Result<String> {
    ensure!(*pos + 2 <= data.len(), "{}", tr!("动画定义字符串长度截断", "truncated animation definition string length"));
    let len = u16::from_le_bytes([data[*pos], data[*pos + 1]]) as usize;
    *pos += 2;
    ensure!(*pos + len <= data.len(), "{}", tr!("动画定义字符串越界", "animation definition string out of range"));
    let raw = &data[*pos..*pos + len];
    *pos += len;
    Ok(decode_gdb_string(raw, cp))
}

fn write_lp_str(out: &mut Vec<u8>, s: &str, cp: Codepage) -> Result<()> {
    let raw = encode_gdb_string(s, cp)?;
    let len =
        u16::try_from(raw.len()).map_err(|_| anyhow::anyhow!("{}", tr!("动画定义字符串超过 65535 字节", "animation definition string exceeds 65535 bytes")))?;
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&raw);
    Ok(())
}

pub fn parse_anmdef(data: &[u8], cp: Codepage) -> Result<AnmDefDoc> {
    ensure!(data.len() >= 64, "{}", tr!("动画定义文件不足 64 字节", "animation definition file shorter than 64 bytes"));
    let nul = data[..32].iter().position(|&b| b == 0).unwrap_or(32);
    let kind = std::str::from_utf8(&data[..nul]).map_err(|_| anyhow::anyhow!("{}", tr!("动画定义头非 ASCII", "animation definition header is not ASCII")))?;
    ensure!(
        kind == "BurikoAnimationDefinition" || kind == "BurikoAnimationDefinitionSet",
        "{}",
        trf!("未知动画定义类型：{kind}", "unknown animation definition kind: {kind}")
    );
    let ver = u32::from_le_bytes([data[32], data[33], data[34], data[35]]);
    let mode = u32::from_le_bytes([data[36], data[37], data[38], data[39]]);
    let count = u32::from_le_bytes([data[40], data[41], data[42], data[43]]) as usize;
    let mut reserved = [0u32; 5];
    for (i, slot) in reserved.iter_mut().enumerate() {
        let p = 44 + i * 4;
        *slot = u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]);
    }
    let mut pos = 64usize;
    let mut definitions = Vec::new();
    let mut sets = Vec::new();
    if kind == "BurikoAnimationDefinition" {
        for _ in 0..count {
            let key = read_lp_str(data, &mut pos, cp)?;
            let name = read_lp_str(data, &mut pos, cp)?;
            let option = read_lp_str(data, &mut pos, cp)?;
            ensure!(pos + 160 <= data.len(), "{}", tr!("动画定义参数越界", "animation definition parameters out of range"));
            let mut params = Vec::with_capacity(40);
            for i in 0..40 {
                let p = pos + i * 4;
                params.push(i32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]]));
            }
            pos += 160;
            definitions.push(AnmDefRow { key, name, option, params });
        }
    } else {
        let slot_count = if mode == 0 { 16 } else { 20 };
        for _ in 0..count {
            let key = read_lp_str(data, &mut pos, cp)?;
            let mut slots = Vec::with_capacity(slot_count);
            for _ in 0..slot_count {
                slots.push(read_lp_str(data, &mut pos, cp)?);
            }
            sets.push(AnmSetRow { key, slots });
        }
    }
    Ok(AnmDefDoc {
        format: kind.to_owned(),
        encoding: Some(cp.name().to_owned()),
        version_major: (ver >> 16) as u16,
        version_minor: (ver & 0xFFFF) as u16,
        mode,
        reserved,
        definitions,
        sets,
        trailing_hex: to_hex(&data[pos..]),
    })
}

fn encode_anmdef(doc: &AnmDefDoc, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    let is_def = doc.format == "BurikoAnimationDefinition";
    ensure!(is_def || doc.format == "BurikoAnimationDefinitionSet", "{}", trf!("未知动画定义类型：{}", "unknown animation definition kind: {}", doc.format));
    let cp = resolve_doc_encoding(doc.encoding.as_deref(), override_cp)?;
    let mut hdr = [0u8; 64];
    hdr[..doc.format.len()].copy_from_slice(doc.format.as_bytes());
    let ver = (u32::from(doc.version_major) << 16) | u32::from(doc.version_minor);
    hdr[32..36].copy_from_slice(&ver.to_le_bytes());
    hdr[36..40].copy_from_slice(&doc.mode.to_le_bytes());
    let count = if is_def { doc.definitions.len() } else { doc.sets.len() } as u32;
    hdr[40..44].copy_from_slice(&count.to_le_bytes());
    for (i, &w) in doc.reserved.iter().enumerate() {
        hdr[44 + i * 4..48 + i * 4].copy_from_slice(&w.to_le_bytes());
    }
    let mut out = hdr.to_vec();
    if is_def {
        for r in &doc.definitions {
            ensure!(
                r.params.len() == 40,
                "{}",
                tr!("动画定义每条记录必须有 40 个整数参数", "each animation definition record must have 40 integer parameters")
            );
            write_lp_str(&mut out, &r.key, cp)?;
            write_lp_str(&mut out, &r.name, cp)?;
            write_lp_str(&mut out, &r.option, cp)?;
            for &v in &r.params {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
    } else {
        let slot_count = if doc.mode == 0 { 16 } else { 20 };
        for r in &doc.sets {
            ensure!(
                r.slots.len() == slot_count,
                "{}",
                trf!("动画定义集合每条记录必须有 {slot_count} 个槽位", "each animation set record must have {slot_count} slots")
            );
            write_lp_str(&mut out, &r.key, cp)?;
            for s in &r.slots {
                write_lp_str(&mut out, s, cp)?;
            }
        }
    }
    out.extend_from_slice(&from_hex(&doc.trailing_hex)?);
    Ok(out)
}

// ============================================================================
// 4. ScenarioDB 与 StringsDB 数据表
// ============================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScenarioDbDoc {
    format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encoding: Option<String>,
    record_size: usize,
    records: Vec<ScenarioRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ScenarioRow {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resource: Option<String>,
    label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StringsDbDoc {
    format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    encoding: Option<String>,
    records: Vec<StringsRow>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StringsRow {
    key: [u32; 4],
    text: String,
}

fn read_fixed_cstr(slot: &[u8], cp: Codepage) -> Result<String> {
    let nul = slot.iter().position(|&b| b == 0).ok_or_else(|| anyhow::anyhow!("{}", tr!("定长字符串缺少 NUL 结尾", "fixed-width string missing NUL")))?;
    ensure!(slot[nul + 1..].iter().all(|&b| b == 0), "{}", tr!("定长字符串后有非零填充字节", "non-zero padding after fixed-width string"));
    Ok(decode_gdb_string(&slot[..nul], cp))
}

fn write_fixed_cstr(s: &str, width: usize, cp: Codepage) -> Result<Vec<u8>> {
    let raw = encode_gdb_string(s, cp)?;
    ensure!(
        raw.len() < width,
        "{}",
        trf!("字符串编码后 {} 字节，超出字段上限 {} 字节", "encoded string ({} bytes) exceeds field limit ({} bytes)", raw.len(), width - 1)
    );
    let mut out = vec![0u8; width];
    out[..raw.len()].copy_from_slice(&raw);
    Ok(out)
}

fn parse_scenario_db(data: &[u8], cp: Codepage) -> Result<ScenarioDbDoc> {
    ensure!(data.len() >= 4, "{}", tr!("ScenarioDB 文件不足 4 字节", "ScenarioDB shorter than 4 bytes"));
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    ensure!(count <= 0x400, "{}", tr!("ScenarioDB 记录数超过上限", "ScenarioDB record count exceeds limit"));
    let rec_size = if count > 0 && data.len() == 4 + count * 64 {
        64
    } else if data.len() == 4 + count * 128 {
        128
    } else {
        bail!("{}", tr!("ScenarioDB 文件大小与记录数不符", "ScenarioDB file size does not match record count"));
    };
    let mut records = Vec::with_capacity(count);
    for i in 0..count {
        let row = &data[4 + i * rec_size..4 + (i + 1) * rec_size];
        if rec_size == 64 {
            records.push(ScenarioRow { resource: None, label: read_fixed_cstr(row, cp)? });
        } else {
            records.push(ScenarioRow { resource: Some(read_fixed_cstr(&row[..96], cp)?), label: read_fixed_cstr(&row[96..], cp)? });
        }
    }
    Ok(ScenarioDbDoc { format: "ScenarioDB".to_owned(), encoding: Some(cp.name().to_owned()), record_size: rec_size, records })
}

fn encode_scenario_db(doc: &ScenarioDbDoc, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    ensure!(
        doc.format == "ScenarioDB" && matches!(doc.record_size, 64 | 128) && doc.records.len() <= 0x400,
        "{}",
        tr!("ScenarioDB TOML 头无效", "invalid ScenarioDB TOML header")
    );
    let cp = resolve_doc_encoding(doc.encoding.as_deref(), override_cp)?;
    let mut out = Vec::with_capacity(4 + doc.records.len() * doc.record_size);
    out.extend_from_slice(&(doc.records.len() as u32).to_le_bytes());
    for r in &doc.records {
        if doc.record_size == 64 {
            out.extend_from_slice(&write_fixed_cstr(&r.label, 64, cp)?);
        } else {
            let res = r
                .resource
                .as_deref()
                .ok_or_else(|| anyhow::anyhow!("{}", tr!("128 字节 ScenarioDB 记录缺少 resource 字段", "128-byte ScenarioDB record missing resource")))?;
            out.extend_from_slice(&write_fixed_cstr(res, 96, cp)?);
            out.extend_from_slice(&write_fixed_cstr(&r.label, 32, cp)?);
        }
    }
    Ok(out)
}

fn parse_strings_db(data: &[u8], cp: Codepage) -> Result<StringsDbDoc> {
    ensure!(data.len() >= 4, "{}", tr!("StringsDB 文件不足 4 字节", "StringsDB shorter than 4 bytes"));
    let count = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    ensure!(count <= 0x2000 && data.len() == 4 + count * 32, "{}", tr!("StringsDB 文件大小与记录数不符", "StringsDB file size does not match record count"));
    let mut records = Vec::with_capacity(count);
    for i in 0..count {
        let row = &data[4 + i * 32..4 + (i + 1) * 32];
        let id = u32::from_le_bytes([row[0], row[1], row[2], row[3]]);
        let d = id % 1000;
        let q = id / 1000;
        let c = q % 100;
        let q = q / 100;
        let b = q % 100;
        let a = q / 100;
        records.push(StringsRow { key: [a, b, c, d], text: read_fixed_cstr(&row[4..], cp)? });
    }
    Ok(StringsDbDoc { format: "StringsDB".to_owned(), encoding: Some(cp.name().to_owned()), records })
}

fn encode_strings_db(doc: &StringsDbDoc, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    ensure!(doc.format == "StringsDB" && doc.records.len() <= 0x2000, "{}", tr!("StringsDB TOML 头无效", "invalid StringsDB TOML header"));
    let cp = resolve_doc_encoding(doc.encoding.as_deref(), override_cp)?;
    let mut out = Vec::with_capacity(4 + doc.records.len() * 32);
    out.extend_from_slice(&(doc.records.len() as u32).to_le_bytes());
    for r in &doc.records {
        let [a, b, c, d] = r.key;
        ensure!(b < 100 && c < 100 && d < 1000, "{}", tr!("StringsDB 管理号范围无效", "StringsDB key component out of range"));
        let id = u64::from(a) * 10_000_000 + u64::from(b) * 100_000 + u64::from(c) * 1000 + u64::from(d);
        let id_u32 = u32::try_from(id).map_err(|_| anyhow::anyhow!("{}", tr!("StringsDB ID 超出 32 位上限", "StringsDB ID overflows u32")))?;
        out.extend_from_slice(&id_u32.to_le_bytes());
        out.extend_from_slice(&write_fixed_cstr(&r.text, 28, cp)?);
    }
    Ok(out)
}

// ============================================================================
// 6. BWEF（`bwef    ` 语音口型包络数据，外层通常包裹 DSC FORMAT 1.00）
// ============================================================================

/// BGI 语音口型同步包络（`bwef    `，对应 `anmmngrm._bp` 加载的 `%s+` 文件）。
///
/// 布局（x64 `sub_140039030` / x86 `0x51100`）：
/// - `0x00..0x08`：`b"bwef    "`（8 字节魔数）
/// - `0x08..0x0C`：`reserved: u32`（固定 0）
/// - `0x0C..0x10`：`version: u32`（固定 1）
/// - `0x10..0x14`：`header_size: u32`（固定 `0x120 = 288`，引擎校验 `len == 0x120 + count * 4`）
/// - `0x14..0x18`：`count: u32`（帧数）
/// - `0x18..0x1C`：`frame_ms: u32`（单帧时长，毫秒，常见为 `40`）
/// - `0x1C..header_size`：配对语音名（NUL 结尾，260 字节 `MAX_PATH` 槽位；NUL 后可能保留原工具栈填充）
/// - `header_size..`：`frames: [u32; count]`（逐帧口型开合等级，常见值 `0..=3`）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BwefDoc {
    pub format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encoding: Option<String>,
    #[serde(default = "default_bwef_version")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub reserved: u32,
    #[serde(default = "default_bwef_header_size", skip_serializing_if = "is_default_bwef_header_size")]
    pub header_size: usize,
    pub frame_ms: u32,
    pub voice: String,
    #[serde(default)]
    pub frames: Vec<u32>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub header_tail_hex: String,
}

const fn default_bwef_version() -> u32 {
    1
}

const fn default_bwef_header_size() -> usize {
    BWEF_DEFAULT_HEADER_SIZE
}

fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

fn is_default_bwef_header_size(v: &usize) -> bool {
    *v == BWEF_DEFAULT_HEADER_SIZE
}

/// 解析已剥离 DSC 外层的 `bwef    ` 口型包络数据。
pub fn parse_bwef(data: &[u8], cp: Codepage) -> Result<BwefDoc> {
    ensure!(data.len() >= 28 && data.starts_with(BWEF_MAGIC), "{}", tr!("不是合法的 BWEF 口型文件", "not a valid BWEF lipsync file"));
    let reserved = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    let version = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let header_size = u32::from_le_bytes([data[16], data[17], data[18], data[19]]) as usize;
    let count = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    let frame_ms = u32::from_le_bytes([data[24], data[25], data[26], data[27]]);
    let expected = header_size
        .checked_add(count.checked_mul(4).ok_or_else(|| anyhow::anyhow!("{}", tr!("BWEF 帧数溢出", "BWEF frame count overflow")))?)
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("BWEF 长度溢出", "BWEF length overflow")))?;
    ensure!(
        header_size >= 28 && data.len() == expected,
        "{}",
        trf!("BWEF 长度不符（实有 {} 字节，预期 {} 字节）", "BWEF length mismatch (got {} bytes, expected {})", data.len(), expected)
    );
    let name_slot = &data[28..header_size];
    let (voice, header_tail_hex) = match name_slot.iter().position(|&b| b == 0) {
        Some(nul) => {
            let voice = decode_gdb_string(&name_slot[..nul], cp);
            let tail = &name_slot[nul + 1..];
            let trimmed_len = tail.iter().rposition(|&b| b != 0).map_or(0, |idx| idx + 1);
            let tail_hex = if trimmed_len > 0 { to_hex(&tail[..trimmed_len]) } else { String::new() };
            (voice, tail_hex)
        }
        None => (decode_gdb_string(name_slot, cp), String::new()),
    };
    let mut frames = Vec::with_capacity(count);
    for &chunk in data[header_size..].as_chunks::<4>().0 {
        frames.push(u32::from_le_bytes(chunk));
    }
    Ok(BwefDoc { format: "bwef".to_owned(), encoding: Some(cp.name().to_owned()), version, reserved, header_size, frame_ms, voice, frames, header_tail_hex })
}

/// 将 [`BwefDoc`] 格式化为紧凑易读、可直接被 `toml::from_str` 无损读回的 TOML 文本。
pub fn format_bwef_toml(doc: &BwefDoc) -> Result<String> {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(256 + doc.frames.len() * 4);
    let fmt_val = toml::Value::String(doc.format.clone()).to_string();
    let voice_val = toml::Value::String(doc.voice.clone()).to_string();
    let _ = writeln!(out, "format = {fmt_val}");
    if let Some(enc) = doc.encoding.as_deref()
        && !enc.is_empty()
    {
        let enc_val = toml::Value::String(enc.to_owned()).to_string();
        let _ = writeln!(out, "encoding = {enc_val}");
    }
    let _ = writeln!(out, "version = {}", doc.version);
    if doc.reserved != 0 {
        let _ = writeln!(out, "reserved = {}", doc.reserved);
    }
    if doc.header_size != BWEF_DEFAULT_HEADER_SIZE {
        let _ = writeln!(out, "header_size = {}", doc.header_size);
    }
    let _ = writeln!(out, "frame_ms = {}", doc.frame_ms);
    let _ = writeln!(out, "voice = {voice_val}");
    let duration_s = (doc.frames.len() as u64 * u64::from(doc.frame_ms)) as f64 / 1000.0;
    let _ =
        writeln!(out, "# {}", trf!("{} 帧 · {} ms/帧 · 总时长 {:.2} s", "{} frames · {} ms/frame · total {:.2} s", doc.frames.len(), doc.frame_ms, duration_s));
    if doc.frames.is_empty() {
        out.push_str("frames = []\n");
    } else {
        out.push_str("frames = [\n");
        for row in doc.frames.chunks(20) {
            out.push_str("    ");
            for (i, v) in row.iter().enumerate() {
                if i > 0 {
                    out.push_str(", ");
                }
                let _ = write!(out, "{v}");
            }
            out.push_str(",\n");
        }
        out.push_str("]\n");
    }
    if !doc.header_tail_hex.is_empty() {
        let tail_val = toml::Value::String(doc.header_tail_hex.clone()).to_string();
        let _ = writeln!(out, "header_tail_hex = {tail_val}");
    }
    Ok(out)
}

/// 将 [`BwefDoc`] 编码为原始 `bwef    ` 字节流（完整保留头尾填充与全部帧）。
pub fn encode_bwef(doc: &BwefDoc, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    ensure!(doc.format == "bwef", "{}", tr!("BWEF TOML 的 format 字段必须为 bwef", "BWEF TOML format must be \"bwef\""));
    ensure!(doc.header_size >= 28 && doc.header_size <= 0x1000, "{}", tr!("BWEF header_size 超出合理范围", "BWEF header_size out of range"));
    let cp = resolve_doc_encoding(doc.encoding.as_deref(), override_cp)?;
    let slot_len = doc.header_size - 28;
    let raw_voice = encode_gdb_string(&doc.voice, cp)?;
    ensure!(
        raw_voice.len() < slot_len,
        "{}",
        trf!("BWEF 语音名编码后 {} 字节，超出头槽位上限 {} 字节", "BWEF voice name ({} bytes) exceeds slot limit ({} bytes)", raw_voice.len(), slot_len - 1)
    );
    let count_u32 = u32::try_from(doc.frames.len()).map_err(|_| anyhow::anyhow!("{}", tr!("BWEF 帧数超出 32 位上限", "BWEF frame count overflows u32")))?;
    let mut out = Vec::with_capacity(doc.header_size + doc.frames.len() * 4);
    out.extend_from_slice(BWEF_MAGIC);
    out.extend_from_slice(&doc.reserved.to_le_bytes());
    out.extend_from_slice(&doc.version.to_le_bytes());
    out.extend_from_slice(&(doc.header_size as u32).to_le_bytes());
    out.extend_from_slice(&count_u32.to_le_bytes());
    out.extend_from_slice(&doc.frame_ms.to_le_bytes());
    let mut slot = vec![0u8; slot_len];
    slot[..raw_voice.len()].copy_from_slice(&raw_voice);
    if !doc.header_tail_hex.is_empty() {
        let tail = from_hex(&doc.header_tail_hex)?;
        let start = raw_voice.len() + 1;
        let end = start
            .checked_add(tail.len())
            .filter(|&e| e <= slot_len)
            .ok_or_else(|| anyhow::anyhow!("{}", tr!("BWEF 头尾部填充超出槽位上限", "BWEF header_tail_hex exceeds header slot")))?;
        slot[start..end].copy_from_slice(&tail);
    }
    out.extend_from_slice(&slot);
    for &v in &doc.frames {
        out.extend_from_slice(&v.to_le_bytes());
    }
    Ok(out)
}

// ============================================================================
// 7. BGI 槽位存档（`UserData\*.sud`，由 `sysprg/userdata._bp` 读写）
// ============================================================================

/// BGI 槽位存档（`.sud`）结构化元数据与快照摘要。
///
/// 由 `sysprg/userdata._bp` 定义：
/// - `0x00..0x10`：Win32 `SYSTEMTIME`（8 × `u16`）
/// - `0x10..ver_off`：对话摘要 + 章节标题（旧版 `ver_off = 0xE8`，新版 `ver_off = 0x168`）
/// - `ver_off..ver_off + 0x18`：`version = 0x00010001`、`payload_total_size`、`dcfs_sdc_size`、8B 元信息、`dcfs_sdc_size`
/// - `ver_off + 0x18..ver_off + 0xB24`（2828 B）：活动脚本调用栈（`u32 count` + `count × (name[32] + hash[8])`）与扩展槽位
/// - `ver_off + 0xB24..sdc_off`：原始 24 位 BGR 缩略图（`sdc_off = len - payload_total_size`）
/// - `sdc_off..EOF`：`SDC FORMAT 1.00\0` 封装的 `DCFS FORMAT 1.00` VM 回滚快照 + `u32 extra_count` + 可选第二段 `SDC`（预加载图形表）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SudDoc {
    pub format: String,
    pub saved_at: String,
    pub version: String,
    pub header_size: usize,
    pub comment: String,
    pub title: String,
    pub thumbnail_bytes: usize,
    pub dcfs_sdc_seed: u32,
    pub dcfs_compressed_bytes: usize,
    pub dcfs_unpacked_bytes: usize,
    pub dcfs_frame_size: u32,
    pub dcfs_frame_count: u32,
    #[serde(default)]
    pub scripts: Vec<SudScriptSlot>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preload_graphics: Vec<String>,
}

/// `.sud` 头部记录的活动脚本与 8 字节校验值。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SudScriptSlot {
    pub name: String,
    pub checksum_hex: String,
}

fn find_sud_version_offset(data: &[u8]) -> Option<usize> {
    if data.len() < 0xC20 || !is_valid_sud_head(data) {
        return None;
    }
    let check_at = |ver_off: usize| -> bool {
        if ver_off + SUD_HEADER_TAIL_BYTES >= data.len() {
            return false;
        }
        let ver = u32::from_le_bytes([data[ver_off], data[ver_off + 1], data[ver_off + 2], data[ver_off + 3]]);
        if ver != SUD_VERSION_MAGIC {
            return false;
        }
        let payload_total = u32::from_le_bytes([data[ver_off + 4], data[ver_off + 5], data[ver_off + 6], data[ver_off + 7]]) as usize;
        let dcfs_sdc_len = u32::from_le_bytes([data[ver_off + 8], data[ver_off + 9], data[ver_off + 10], data[ver_off + 11]]) as usize;
        let dcfs_sdc_len2 = u32::from_le_bytes([data[ver_off + 20], data[ver_off + 21], data[ver_off + 22], data[ver_off + 23]]) as usize;
        if payload_total == 0 || dcfs_sdc_len < 32 || dcfs_sdc_len != dcfs_sdc_len2 || dcfs_sdc_len > payload_total {
            return false;
        }
        let Some(sdc_off) = data.len().checked_sub(payload_total) else {
            return false;
        };
        sdc_off >= ver_off + SUD_HEADER_TAIL_BYTES && data[sdc_off..].starts_with(SDC_MAGIC)
    };
    for cand in [0xE8usize, 0x168usize] {
        if check_at(cand) {
            return Some(cand);
        }
    }
    let max_scan = data.len().saturating_sub(SUD_HEADER_TAIL_BYTES + 32).min(0x400);
    (0x80..=max_scan).step_by(4).find(|&off| check_at(off))
}

fn decode_sud_field(slot: &[u8], cp: Codepage) -> String {
    let raw = match slot.iter().position(|&b| b == 0) {
        Some(nul) => &slot[..nul],
        None => slot,
    };
    if raw.is_empty() {
        return String::new();
    }
    if let Ok(s) = std::str::from_utf8(raw) {
        return s.to_owned();
    }
    encoding::decode(raw, cp)
}

/// 解析 BGI `UserData\*.sud` 槽位存档。
pub fn parse_sud(data: &[u8], cp: Codepage) -> Result<SudDoc> {
    let ver_off = find_sud_version_offset(data).ok_or_else(|| anyhow::anyhow!("{}", tr!("不是合法的 BGI .sud 槽位存档", "not a valid BGI .sud save file")))?;
    let year = u16::from_le_bytes([data[0], data[1]]);
    let month = u16::from_le_bytes([data[2], data[3]]);
    let day = u16::from_le_bytes([data[6], data[7]]);
    let hour = u16::from_le_bytes([data[8], data[9]]);
    let minute = u16::from_le_bytes([data[10], data[11]]);
    let second = u16::from_le_bytes([data[12], data[13]]);
    let millis = u16::from_le_bytes([data[14], data[15]]);
    let saved_at = format!("{year:04}-{month:02}-{day:02} {hour:02}:{minute:02}:{second:02}.{millis:03}");

    let minor = u16::from_le_bytes([data[ver_off], data[ver_off + 1]]);
    let major = u16::from_le_bytes([data[ver_off + 2], data[ver_off + 3]]);
    let payload_total = u32::from_le_bytes([data[ver_off + 4], data[ver_off + 5], data[ver_off + 6], data[ver_off + 7]]) as usize;
    let dcfs_sdc_len = u32::from_le_bytes([data[ver_off + 8], data[ver_off + 9], data[ver_off + 10], data[ver_off + 11]]) as usize;

    let title_off = ver_off.saturating_sub(88).max(0x10);
    let comment = decode_sud_field(&data[0x10..title_off], cp);
    let title = decode_sud_field(&data[title_off..ver_off], cp);

    let header_size = ver_off + SUD_HEADER_TAIL_BYTES;
    let sdc_off = data.len() - payload_total;
    let thumbnail_bytes = sdc_off - header_size;

    let script_count = u32::from_le_bytes([data[ver_off + 24], data[ver_off + 25], data[ver_off + 26], data[ver_off + 27]]) as usize;
    let max_scripts = (SUD_HEADER_TAIL_BYTES - 28) / 40;
    let clamped_scripts = script_count.min(max_scripts);
    let mut scripts = Vec::with_capacity(clamped_scripts);
    for i in 0..clamped_scripts {
        let off = ver_off + 28 + i * 40;
        let name = decode_sud_field(&data[off..off + 32], cp);
        let checksum_hex = to_hex(&data[off + 32..off + 40]);
        scripts.push(SudScriptSlot { name, checksum_hex });
    }

    let sdc_slice = &data[sdc_off..sdc_off + dcfs_sdc_len];
    let (dcfs, dcfs_sdc_seed, _) = decode_sdc(sdc_slice).context(tr!("解码 .sud 内嵌 DCFS 快照失败", "failed to decode embedded DCFS snapshot in .sud"))?;
    ensure!(dcfs.len() >= 24 && dcfs.starts_with(DCFS_MAGIC), "{}", tr!(".sud 快照载荷不是 DCFS FORMAT 1.00", ".sud snapshot payload is not DCFS FORMAT 1.00"));
    let dcfs_frame_size = u32::from_le_bytes([dcfs[16], dcfs[17], dcfs[18], dcfs[19]]);
    let dcfs_frame_count = u32::from_le_bytes([dcfs[20], dcfs[21], dcfs[22], dcfs[23]]);

    let mut preload_graphics = Vec::new();
    let tail = &data[sdc_off + dcfs_sdc_len..];
    if tail.len() > 4 && tail[4..].starts_with(SDC_MAGIC) {
        let (extra_bytes, _, _) = decode_sdc(&tail[4..]).context(tr!("解码 .sud 预加载图形表失败", "failed to decode .sud preload graphics table"))?;
        for part in extra_bytes.split(|&b| b == 0) {
            if !part.is_empty() {
                preload_graphics.push(encoding::decode(part, cp));
            }
        }
    }

    Ok(SudDoc {
        format: "BGI Save (.sud)".to_owned(),
        saved_at,
        version: format!("{major}.{minor}"),
        header_size,
        comment,
        title,
        thumbnail_bytes,
        dcfs_sdc_seed,
        dcfs_compressed_bytes: dcfs_sdc_len,
        dcfs_unpacked_bytes: dcfs.len(),
        dcfs_frame_size,
        dcfs_frame_count,
        scripts,
        preload_graphics,
    })
}

/// 统一导出任意受支持的数据文件为 TOML 文本（默认 CP932）。
pub fn export_to_toml(kind: DataKind, raw: &[u8]) -> Result<String> {
    export_to_toml_with(kind, raw, Codepage::Cp932)
}

/// 按指定代码页导出任意受支持的数据文件为 TOML 文本。
pub fn export_to_toml_with(kind: DataKind, raw: &[u8], cp: Codepage) -> Result<String> {
    match kind {
        DataKind::Gdb => decode_gdb_to_toml_with(raw, cp),
        DataKind::Bsi => toml::to_string_pretty(&parse_bsi(raw)?).context("bsi toml"),
        DataKind::AnmDef => toml::to_string_pretty(&parse_anmdef(raw, cp)?).context("anmdef toml"),
        DataKind::ScenarioDb => toml::to_string_pretty(&parse_scenario_db(raw, cp)?).context("scenariodb toml"),
        DataKind::StringsDb => toml::to_string_pretty(&parse_strings_db(raw, cp)?).context("stringsdb toml"),
        DataKind::Bwef => format_bwef_toml(&parse_bwef(raw, cp)?),
        DataKind::Sud => toml::to_string_pretty(&parse_sud(raw, cp)?).context("sud toml"),
    }
}

/// 统一从 TOML 文本重建为二进制数据（遵循 TOML 内 `encoding` 字段，默认 CP932）。
pub fn import_from_toml(kind: DataKind, text: &str) -> Result<Vec<u8>> {
    import_from_toml_with(kind, text, None)
}

/// 从 TOML 文本重建为二进制数据（`override_cp` 非空时覆盖文件内 `encoding`）。
pub fn import_from_toml_with(kind: DataKind, text: &str, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    match kind {
        DataKind::Gdb => encode_gdb_from_toml_with(text, override_cp),
        DataKind::Bsi => encode_bsi(&toml::from_str(text).context("parse bsi toml")?),
        DataKind::AnmDef => encode_anmdef(&toml::from_str(text).context("parse anmdef toml")?, override_cp),
        DataKind::ScenarioDb => encode_scenario_db(&toml::from_str(text).context("parse scenariodb toml")?, override_cp),
        DataKind::StringsDb => encode_strings_db(&toml::from_str(text).context("parse stringsdb toml")?, override_cp),
        DataKind::Bwef => encode_bwef(&toml::from_str(text).context("parse bwef toml")?, override_cp),
        DataKind::Sud => bail!(
            "{}",
            tr!(
                "BGI .sud 槽位存档包含原始缩略图与 VM 状态快照，仅支持解析查看与导出，不支持纯 TOML 重建",
                "BGI .sud slot saves contain raw thumbnails and VM snapshots; export/inspection only"
            )
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bsi_preserves_order_and_duplicates_and_strings_db_honors_encoding() {
        let doc = BsiDoc {
            format: "BSI".into(),
            blocks: vec![BsiBlock {
                name: "ui".into(),
                entries: vec![("z_last".into(), "確定".into()), ("a_first".into(), "取消".into()), ("z_last".into(), "重覆".into())],
            }],
        };
        let bin = encode_bsi(&doc).unwrap();
        let txt = export_to_toml(DataKind::Bsi, &bin).unwrap();
        assert_eq!(import_from_toml(DataKind::Bsi, &txt).unwrap(), bin);
        let reparsed = parse_bsi(&bin).unwrap();
        assert_eq!(reparsed.blocks[0].entries.len(), 3);
        assert_eq!(reparsed.blocks[0].entries[0].0, "z_last");
        assert_eq!(reparsed.blocks[0].entries[1].0, "a_first");
        assert_eq!(reparsed.blocks[0].entries[2].0, "z_last");

        // StringsDB 的 GBK 编码透传校验
        let sdoc = StringsDbDoc {
            format: "StringsDB".into(),
            encoding: Some("gbk".into()),
            records: vec![StringsRow { key: [1, 2, 3, 4], text: "简体中文测试".into() }],
        };
        let sbin = encode_strings_db(&sdoc, None).unwrap();
        let stxt = export_to_toml_with(DataKind::StringsDb, &sbin, Codepage::Gbk).unwrap();
        assert!(stxt.contains("简体中文测试"));
        assert_eq!(import_from_toml_with(DataKind::StringsDb, &stxt, None).unwrap(), sbin);
        assert_eq!(import_from_toml_with(DataKind::StringsDb, &stxt, Some(Codepage::Gbk)).unwrap(), sbin);
    }

    #[test]
    fn bwef_roundtrip_preserves_header_tail_and_supports_editing() {
        // 构造含原工具栈残留填充的真实布局 BWEF
        let mut raw = vec![0u8; BWEF_DEFAULT_HEADER_SIZE + 5 * 4];
        raw[..8].copy_from_slice(BWEF_MAGIC);
        raw[12..16].copy_from_slice(&1u32.to_le_bytes());
        raw[16..20].copy_from_slice(&(BWEF_DEFAULT_HEADER_SIZE as u32).to_le_bytes());
        raw[20..24].copy_from_slice(&5u32.to_le_bytes());
        raw[24..28].copy_from_slice(&40u32.to_le_bytes());
        raw[28..35].copy_from_slice(b"tu_0002");
        raw[35] = 0;
        raw[36..40].copy_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
        for (i, v) in [0u32, 1, 2, 1, 0].iter().enumerate() {
            let off = BWEF_DEFAULT_HEADER_SIZE + i * 4;
            raw[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }

        assert_eq!(detect("tu_0002+", &raw), Some(DataKind::Bwef));
        let txt = export_to_toml(DataKind::Bwef, &raw).unwrap();
        assert!(txt.contains("voice = \"tu_0002\""));
        assert!(txt.contains("frame_ms = 40"));
        assert!(txt.contains("header_tail_hex = \"deadbeef\""));
        assert_eq!(import_from_toml(DataKind::Bwef, &txt).unwrap(), raw);

        // 修改帧序列并省略 header_tail_hex 也能重建合法 BWEF
        let edited = "format = \"bwef\"\nversion = 1\nframe_ms = 50\nvoice = \"tu_0002\"\nframes = [0, 2, 2]\n";
        let rebuilt = import_from_toml(DataKind::Bwef, edited).unwrap();
        assert_eq!(rebuilt.len(), BWEF_DEFAULT_HEADER_SIZE + 3 * 4);
        let parsed = parse_bwef(&rebuilt, Codepage::Cp932).unwrap();
        assert_eq!(parsed.frame_ms, 50);
        assert_eq!(parsed.frames, vec![0, 2, 2]);
        assert!(parsed.header_tail_hex.is_empty());
    }

    #[test]
    fn sud_parses_metadata_scripts_dcfs_and_preload_graphics() {
        let ver_off = 0xE8usize;
        let header_size = ver_off + SUD_HEADER_TAIL_BYTES;
        let thumb = vec![0x7Fu8; 300];
        let mut dcfs = Vec::new();
        dcfs.extend_from_slice(DCFS_MAGIC);
        dcfs.extend_from_slice(&203_004u32.to_le_bytes());
        dcfs.extend_from_slice(&12u32.to_le_bytes());
        dcfs.extend_from_slice(&[0u8; 32]);
        let sdc1 = encode_sdc(&dcfs, 0x3B0, &[]).unwrap();
        let sdc2 = encode_sdc(b"black\0bg01\0", 0x3B2, &[]).unwrap();
        let payload_total = sdc1.len() + 4 + sdc2.len();

        let mut buf = vec![0u8; header_size];
        for (i, v) in [2025u16, 9, 6, 20, 21, 38, 47, 797].iter().enumerate() {
            buf[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
        }
        let comment = "テスト台詞".as_bytes();
        buf[0x10..0x10 + comment.len()].copy_from_slice(comment);
        let title = encoding::encode("第01章", Codepage::Cp932).unwrap();
        buf[0x90..0x90 + title.len()].copy_from_slice(&title);
        buf[ver_off..ver_off + 4].copy_from_slice(&SUD_VERSION_MAGIC.to_le_bytes());
        buf[ver_off + 4..ver_off + 8].copy_from_slice(&(payload_total as u32).to_le_bytes());
        buf[ver_off + 8..ver_off + 12].copy_from_slice(&(sdc1.len() as u32).to_le_bytes());
        buf[ver_off + 20..ver_off + 24].copy_from_slice(&(sdc1.len() as u32).to_le_bytes());
        buf[ver_off + 24..ver_off + 28].copy_from_slice(&1u32.to_le_bytes());
        buf[ver_off + 28..ver_off + 32].copy_from_slice(b"Main");
        buf[ver_off + 60..ver_off + 68].copy_from_slice(&[1, 2, 3, 4, 5, 6, 7, 8]);
        buf.extend_from_slice(&thumb);
        buf.extend_from_slice(&sdc1);
        buf.extend_from_slice(&2u32.to_le_bytes());
        buf.extend_from_slice(&sdc2);

        assert_eq!(detect("UserData/save000.sud", &buf), Some(DataKind::Sud));
        let doc = parse_sud(&buf, Codepage::Cp932).unwrap();
        assert_eq!(doc.saved_at, "2025-09-20 21:38:47.797");
        assert_eq!(doc.version, "1.1");
        assert_eq!(doc.comment, "テスト台詞");
        assert_eq!(doc.title, "第01章");
        assert_eq!(doc.thumbnail_bytes, 300);
        assert_eq!(doc.dcfs_frame_size, 203_004);
        assert_eq!(doc.dcfs_frame_count, 12);
        assert_eq!(doc.scripts.len(), 1);
        assert_eq!(doc.scripts[0].name, "Main");
        assert_eq!(doc.preload_graphics, vec!["black", "bg01"]);
        let toml = export_to_toml(DataKind::Sud, &buf).unwrap();
        assert!(toml.contains("saved_at = \"2025-09-20 21:38:47.797\""));
    }
}
