//! BGI / Ethornell 底层压缩与封装原语：
//! - 32 位线性同余 PRNG（`Generator`）
//! - `DSC FORMAT 1.00\0` 规范霍夫曼 + 12 位 LZSS 解压与压缩
//! - `BSE 1.0` / `BSE 1.01`（`0x100` / `0x101`）首部 64 字节解扰与加扰
//! - `SDC FORMAT 1.00\0` 校验 + 加密 + 2 字节回溯 LZ77 解压与压缩
//! - `WeightOrder::V1` / `WeightOrder::V2` 加权霍夫曼树（支持 MSB/LSB 位流编解码）

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

pub const DSC_MAGIC: &[u8; 16] = b"DSC FORMAT 1.00\0";
pub const SDC_MAGIC: &[u8; 16] = b"SDC FORMAT 1.00\0";
pub const UNWRAP_MANIFEST: &str = "_unwrap.toml";
pub const MAX_UNPACKED_SIZE: usize = 512 * 1024 * 1024;
const MAX_WRAPPER_DEPTH: usize = 8;

/// 单成员的压缩 / 封装详细标签（用于 `pak list`：`DSC 1.00` / `SDC 1.00` / `BSE 1.0` / `BSE 1.01` / `CBG` / `CBG_MT` / `无`）。
#[must_use]
pub fn member_compression_label(raw: &[u8]) -> &'static str {
    if raw.len() >= 16 && raw.starts_with(DSC_MAGIC) {
        "DSC 1.00"
    } else if raw.len() >= 16 && raw.starts_with(SDC_MAGIC) {
        "SDC 1.00"
    } else if raw.len() >= 16 && raw.starts_with(b"BSE 1.0") {
        if raw.get(7..10) == Some(b"1\0\0") || u16::from_le_bytes([raw[8], raw[9]]) == 0x0101 { "BSE 1.01" } else { "BSE 1.0" }
    } else if raw.len() >= 16 && raw.starts_with(crate::images::CBG_MT_MAGIC) {
        "CBG_MT"
    } else if raw.len() >= 16 && raw.starts_with(crate::images::CBG_MAGIC) {
        "CBG"
    } else {
        tr!("无", "None")
    }
}

/// 单成员的压缩 / 封装简短代号（用于封包表汇总）。
#[must_use]
pub fn member_compression_short(raw: &[u8]) -> Option<&'static str> {
    if raw.len() >= 16 && raw.starts_with(DSC_MAGIC) {
        Some("DSC")
    } else if raw.len() >= 16 && raw.starts_with(SDC_MAGIC) {
        Some("SDC")
    } else if raw.len() >= 16 && raw.starts_with(b"BSE 1.0") {
        Some("BSE")
    } else if raw.len() >= 16 && raw.starts_with(crate::images::CBG_MT_MAGIC) {
        Some("CBG_MT")
    } else if raw.len() >= 16 && raw.starts_with(crate::images::CBG_MAGIC) {
        Some("CBG")
    } else {
        None
    }
}

/// 快速抽样探测一个封包的压缩 / 封装汇总（至多抽 12 个均匀分布成员，毫秒级完成）。
#[must_use]
pub fn archive_compression_summary(arc: &crate::arc::Archive) -> String {
    let n = arc.entries.len();
    if n == 0 {
        return tr!("无", "None").to_owned();
    }
    let mut kinds: Vec<&'static str> = Vec::new();
    let sample_count = n.min(12);
    for s in 0..sample_count {
        let mi = if n <= 12 { s } else { s * (n - 1) / (sample_count - 1) };
        if let Ok(raw) = arc.raw_slice(mi)
            && let Some(k) = member_compression_short(raw)
            && !kinds.contains(&k)
        {
            kinds.push(k);
        }
    }
    if kinds.is_empty() { tr!("无", "None").to_owned() } else { kinds.join("/") }
}

/// BGI 32 位回绕伪随机数发生器（`sub_1400F5750`）。
#[derive(Debug, Clone, Copy)]
pub struct Generator(u32);

impl Generator {
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self(seed)
    }

    /// 生成下一个低 15 位随机数（SDC 加密与 CBG/DSC 掩码共用同一状态转移）。
    pub fn next_u15(&mut self) -> u32 {
        let low = 20021u32.wrapping_mul(self.0 & 0xFFFF);
        let high = (low >> 16).wrapping_add(346u32.wrapping_mul(self.0)).wrapping_add(20021u32.wrapping_mul(self.0 >> 16));
        self.0 = (low & 0xFFFF).wrapping_add(1).wrapping_add(high.wrapping_shl(16));
        high & 0x7FFF
    }

    pub fn next_byte(&mut self) -> u8 {
        self.next_u15() as u8
    }
}

/// 用 BGI PRNG 对字节流做模 256 加法加密或减法解密。
#[must_use]
pub fn crypt_bytes(data: &[u8], seed: u32, encode: bool) -> Vec<u8> {
    let mut g = Generator::new(seed);
    data.iter()
        .map(|&b| {
            let k = g.next_byte();
            if encode { b.wrapping_add(k) } else { b.wrapping_sub(k) }
        })
        .collect()
}

/// 读取一个 32 位无符号 ULEB128 变长整数。
pub fn read_uleb32(data: &[u8], pos: &mut usize) -> Result<u32> {
    let mut value = 0u32;
    let mut shift = 0u32;
    for _ in 0..5 {
        let Some(&b) = data.get(*pos) else {
            bail!("{}", tr!("变长整数意外截断", "unexpected end of varint"));
        };
        *pos += 1;
        value |= u32::from(b & 0x7F).wrapping_shl(shift);
        if b < 0x80 {
            return Ok(value);
        }
        shift += 7;
    }
    bail!("{}", tr!("变长整数超过 32 位上限", "varint overflows 32 bits"))
}

/// 写入一个 32 位无符号 ULEB128 变长整数。
pub fn write_uleb32(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(((value & 0x7F) | 0x80) as u8);
        value >>= 7;
    }
    out.push(value as u8);
}

/// MSB 优先位流读取器（DSC、CBG v1、CBG v2、BM 使用）。
#[derive(Debug, Clone)]
pub struct MsbBitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> MsbBitReader<'a> {
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, byte_pos: 0, bit_pos: 0 }
    }

    #[must_use]
    pub const fn bytes_consumed(&self) -> usize {
        self.byte_pos + if self.bit_pos > 0 { 1 } else { 0 }
    }

    pub fn align_byte(&mut self) {
        if self.bit_pos != 0 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
    }

    #[must_use]
    pub fn peek_byte(&self) -> Option<u8> {
        let &cur = self.data.get(self.byte_pos)?;
        if self.bit_pos == 0 {
            return Some(cur);
        }
        let &next = self.data.get(self.byte_pos + 1)?;
        Some((cur << self.bit_pos) | (next >> (8 - self.bit_pos)))
    }

    #[inline]
    pub fn skip_bits(&mut self, count: u8) {
        let total = usize::from(self.bit_pos) + usize::from(count);
        self.byte_pos += total >> 3;
        self.bit_pos = (total & 7) as u8;
    }

    pub fn read_bit(&mut self) -> Result<u8> {
        let Some(&b) = self.data.get(self.byte_pos) else {
            bail!("{}", tr!("位流提前结束", "bitstream ended unexpectedly"));
        };
        let bit = (b >> (7 - self.bit_pos)) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Ok(bit)
    }

    pub fn read_bits(&mut self, mut count: u8) -> Result<u32> {
        let mut val = 0u32;
        while count > 0 {
            let Some(&b) = self.data.get(self.byte_pos) else {
                bail!("{}", tr!("位流提前结束", "bitstream ended unexpectedly"));
            };
            let avail = 8 - self.bit_pos;
            let take = count.min(avail);
            let shift = avail - take;
            let mask = ((1u16 << take) - 1) as u8;
            let chunk = (b >> shift) & mask;
            val = (val << take) | u32::from(chunk);
            self.bit_pos += take;
            if self.bit_pos == 8 {
                self.bit_pos = 0;
                self.byte_pos += 1;
            }
            count -= take;
        }
        Ok(val)
    }
}

/// MSB 优先位流写入器。
#[derive(Debug, Default)]
pub struct MsbBitWriter {
    pub data: Vec<u8>,
    cache: u8,
    count: u8,
}

impl MsbBitWriter {
    pub fn put_bit(&mut self, bit: u8) {
        self.cache = (self.cache << 1) | (bit & 1);
        self.count += 1;
        if self.count == 8 {
            self.data.push(self.cache);
            self.cache = 0;
            self.count = 0;
        }
    }

    pub fn put_bits(&mut self, value: u32, mut n: u8) {
        while n > 0 {
            n -= 1;
            self.put_bit(((value >> n) & 1) as u8);
        }
    }

    pub fn align_byte(&mut self) {
        if self.count > 0 {
            self.data.push(self.cache << (8 - self.count));
            self.cache = 0;
            self.count = 0;
        }
    }
}

/// LSB 优先位流读取器（`CompressedBG_MT` 条带霍夫曼使用，已通过 `ona.exe` `sub_1400BEA80` 确认）。
#[derive(Debug, Clone)]
pub struct LsbBitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> LsbBitReader<'a> {
    #[must_use]
    pub const fn new(data: &'a [u8]) -> Self {
        Self { data, byte_pos: 0, bit_pos: 0 }
    }

    #[inline]
    #[must_use]
    pub fn peek_byte(&self) -> Option<u8> {
        let &cur = self.data.get(self.byte_pos)?;
        if self.bit_pos == 0 {
            return Some(cur);
        }
        let &next = self.data.get(self.byte_pos + 1)?;
        Some((cur >> self.bit_pos) | (next << (8 - self.bit_pos)))
    }

    #[inline]
    pub fn skip_bits(&mut self, count: u8) {
        let total = usize::from(self.bit_pos) + usize::from(count);
        self.byte_pos += total >> 3;
        self.bit_pos = (total & 7) as u8;
    }

    pub fn read_bit(&mut self) -> Result<u8> {
        let Some(&b) = self.data.get(self.byte_pos) else {
            bail!("{}", tr!("位流提前结束", "bitstream ended unexpectedly"));
        };
        let bit = (b >> self.bit_pos) & 1;
        self.bit_pos += 1;
        if self.bit_pos == 8 {
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
        Ok(bit)
    }
}

/// LSB 优先位流写入器（`CompressedBG_MT` 编码用）。
#[derive(Debug, Default)]
pub struct LsbBitWriter {
    pub data: Vec<u8>,
    cache: u8,
    bit: u8,
}

impl LsbBitWriter {
    pub fn put_bit(&mut self, b: u8) {
        if (b & 1) != 0 {
            self.cache |= 1u8 << self.bit;
        }
        self.bit += 1;
        if self.bit == 8 {
            self.data.push(self.cache);
            self.cache = 0;
            self.bit = 0;
        }
    }

    pub fn flush(&mut self) {
        if self.bit > 0 {
            self.data.push(self.cache);
            self.cache = 0;
            self.bit = 0;
        }
    }
}

/// 加权霍夫曼树的候选扫描次序：
/// - `V1`（CBG v1，`sub_1400BF610`）：两次选最小权重均从下标 0 扫起；
/// - `V2`（CBG v2 `sub_140104AF0`、CBG_MT `sub_1400BEBA0`、BM）：第 `which` 次从 `which + 1` 扫起。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeightOrder {
    V1,
    V2,
}

#[derive(Debug, Clone)]
struct WeightNode {
    weight: u64,
    active: bool,
    children: Option<[Option<usize>; 2]>,
}

/// BGI 加权霍夫曼树（支持 CBG v1/v2、CBG_MT 与 BM）。
#[derive(Debug, Clone)]
pub struct WeightedHuffman {
    nodes: Vec<WeightNode>,
    root: usize,
    msb_lookup: OnceLock<Box<[(usize, u8); 256]>>,
    lsb_lookup: OnceLock<Box<[(usize, u8); 256]>>,
}

impl WeightedHuffman {
    pub fn build(weights: &[u32], order: WeightOrder) -> Result<Self> {
        let mut nodes: Vec<WeightNode> = weights.iter().map(|&w| WeightNode { weight: u64::from(w), active: w != 0, children: None }).collect();
        let total: u64 = weights.iter().map(|&w| u64::from(w)).sum();
        ensure!(total > 0, "{}", tr!("霍夫曼权重表全为零", "Huffman weight table is all zeros"));
        loop {
            let mut children = [None; 2];
            let mut sum = 0u64;
            for (which, slot) in children.iter_mut().enumerate() {
                let Some(first) = nodes.iter().position(|n| n.active) else {
                    break;
                };
                let start = match order {
                    WeightOrder::V1 => 0,
                    WeightOrder::V2 => which + 1,
                };
                let mut best = first;
                for idx in start..nodes.len() {
                    if nodes[idx].active && nodes[idx].weight < nodes[best].weight {
                        best = idx;
                    }
                }
                nodes[best].active = false;
                sum += nodes[best].weight;
                *slot = Some(best);
            }
            let root = nodes.len();
            nodes.push(WeightNode { weight: sum, active: true, children: Some(children) });
            if sum >= total {
                return Ok(Self { nodes, root, msb_lookup: OnceLock::new(), lsb_lookup: OnceLock::new() });
            }
        }
    }

    fn msb_table(&self) -> &[(usize, u8); 256] {
        self.msb_lookup.get_or_init(|| {
            Box::new(std::array::from_fn(|prefix| {
                let mut idx = self.root;
                let mut consumed = 0u8;
                while let Some(ch) = self.nodes[idx].children {
                    if consumed == 8 {
                        break;
                    }
                    let Some(next) = ch[(prefix >> (7 - consumed)) & 1] else {
                        return (usize::MAX, 0);
                    };
                    idx = next;
                    consumed += 1;
                }
                (idx, consumed)
            }))
        })
    }

    fn lsb_table(&self) -> &[(usize, u8); 256] {
        self.lsb_lookup.get_or_init(|| {
            Box::new(std::array::from_fn(|prefix| {
                let mut idx = self.root;
                let mut consumed = 0u8;
                while let Some(ch) = self.nodes[idx].children {
                    if consumed == 8 {
                        break;
                    }
                    let Some(next) = ch[(prefix >> consumed) & 1] else {
                        return (usize::MAX, 0);
                    };
                    idx = next;
                    consumed += 1;
                }
                (idx, consumed)
            }))
        })
    }

    pub fn decode_msb(&self, bits: &mut MsbBitReader<'_>) -> Result<usize> {
        let mut node = self.root;
        if let Some(prefix) = bits.peek_byte() {
            let (idx, count) = self.msb_table()[usize::from(prefix)];
            ensure!(idx != usize::MAX, "{}", tr!("无效霍夫曼分支", "invalid Huffman branch"));
            bits.skip_bits(count);
            node = idx;
        }
        while let Some(ch) = self.nodes[node].children {
            let bit = usize::from(bits.read_bit()?);
            let Some(next) = ch[bit] else {
                bail!("{}", tr!("无效霍夫曼分支", "invalid Huffman branch"));
            };
            node = next;
        }
        Ok(node)
    }

    pub fn decode_lsb(&self, bits: &mut LsbBitReader<'_>) -> Result<usize> {
        let mut node = self.root;
        if let Some(prefix) = bits.peek_byte() {
            let (idx, count) = self.lsb_table()[usize::from(prefix)];
            ensure!(idx != usize::MAX, "{}", tr!("无效霍夫曼分支", "invalid Huffman branch"));
            bits.skip_bits(count);
            node = idx;
        }
        while let Some(ch) = self.nodes[node].children {
            let bit = usize::from(bits.read_bit()?);
            let Some(next) = ch[bit] else {
                bail!("{}", tr!("无效霍夫曼分支", "invalid Huffman branch"));
            };
            node = next;
        }
        Ok(node)
    }

    /// 为编码生成每个叶符号的位串（按从根到叶顺序）。
    #[must_use]
    pub fn codes(&self, alphabet: usize) -> Vec<Vec<u8>> {
        fn visit(nodes: &[WeightNode], node: usize, path: &mut Vec<u8>, out: &mut [Vec<u8>]) {
            match nodes[node].children {
                None => {
                    if let Some(slot) = out.get_mut(node) {
                        *slot = path.clone();
                    }
                }
                Some(ch) => {
                    for (bit, child) in ch.into_iter().enumerate() {
                        if let Some(c) = child {
                            path.push(bit as u8);
                            visit(nodes, c, path, out);
                            path.pop();
                        }
                    }
                }
            }
        }
        let mut out = vec![Vec::new(); alphabet];
        let mut path = Vec::new();
        visit(&self.nodes, self.root, &mut path, &mut out);
        out
    }
}

/// 单层外封装信息（用于层叠 DSC / BSE / SDC 无损还原）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WrapperLayer {
    Dsc([u8; 32]),
    Bse([u8; 16]),
    Sdc { seed: u32, trailing: Vec<u8> },
}

impl WrapperLayer {
    #[must_use]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Dsc(_) => "DSC 1.00",
            Self::Bse(h) => {
                if u16::from_le_bytes([h[8], h[9]]) == 0x101 {
                    "BSE 1.01"
                } else {
                    "BSE 1.0"
                }
            }
            Self::Sdc { .. } => "SDC 1.00",
        }
    }
}

/// 成员的外层封装信息（支持单层或层叠 DSC / BSE / SDC，用于无损重封时保持原封装链与头字节）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Wrapper {
    None,
    Dsc([u8; 32]),
    Bse([u8; 16]),
    Sdc { seed: u32, trailing: Vec<u8> },
    Stack(Vec<WrapperLayer>),
}

impl Wrapper {
    #[must_use]
    pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::None => String::new(),
            Self::Dsc(_) => "DSC 1.00".to_owned(),
            Self::Bse(h) => WrapperLayer::Bse(*h).label().to_owned(),
            Self::Sdc { .. } => "SDC 1.00".to_owned(),
            Self::Stack(layers) => layers.iter().map(WrapperLayer::label).collect::<Vec<_>>().join(" -> "),
        }
    }

    /// 展开为由外到内的封装层序列。
    #[must_use]
    pub fn layers(&self) -> Vec<WrapperLayer> {
        match self {
            Self::None => Vec::new(),
            Self::Dsc(h) => vec![WrapperLayer::Dsc(*h)],
            Self::Bse(h) => vec![WrapperLayer::Bse(*h)],
            Self::Sdc { seed, trailing } => vec![WrapperLayer::Sdc { seed: *seed, trailing: trailing.clone() }],
            Self::Stack(ls) => ls.clone(),
        }
    }

    /// 由外到内的封装层序列折叠为 `Wrapper`。
    #[must_use]
    pub fn from_layers(mut layers: Vec<WrapperLayer>) -> Self {
        match layers.len() {
            0 => Self::None,
            1 => match layers.pop() {
                Some(WrapperLayer::Dsc(h)) => Self::Dsc(h),
                Some(WrapperLayer::Bse(h)) => Self::Bse(h),
                Some(WrapperLayer::Sdc { seed, trailing }) => Self::Sdc { seed, trailing },
                None => Self::None,
            },
            _ => Self::Stack(layers),
        }
    }

    #[must_use]
    pub fn to_manifest_layers(&self) -> Vec<ManifestLayer> {
        self.layers()
            .into_iter()
            .map(|layer| match layer {
                WrapperLayer::Dsc(h) => ManifestLayer::Dsc { header_hex: bytes_to_hex(&h) },
                WrapperLayer::Bse(h) => ManifestLayer::Bse { header_hex: bytes_to_hex(&h) },
                WrapperLayer::Sdc { seed, trailing } => ManifestLayer::Sdc { seed, trailing_hex: bytes_to_hex(&trailing) },
            })
            .collect()
    }

    pub fn from_manifest_layers(layers: &[ManifestLayer]) -> Result<Self> {
        let mut out = Vec::with_capacity(layers.len());
        for layer in layers {
            match layer {
                ManifestLayer::Dsc { header_hex } => {
                    let bytes = hex_to_bytes(header_hex)?;
                    let hdr: [u8; 32] =
                        bytes.try_into().map_err(|_| anyhow::anyhow!("{}", tr!("清单中的 DSC 头必须为 32 字节", "DSC header in manifest must be 32 bytes")))?;
                    out.push(WrapperLayer::Dsc(hdr));
                }
                ManifestLayer::Bse { header_hex } => {
                    let bytes = hex_to_bytes(header_hex)?;
                    let hdr: [u8; 16] =
                        bytes.try_into().map_err(|_| anyhow::anyhow!("{}", tr!("清单中的 BSE 头必须为 16 字节", "BSE header in manifest must be 16 bytes")))?;
                    out.push(WrapperLayer::Bse(hdr));
                }
                ManifestLayer::Sdc { seed, trailing_hex } => {
                    let trailing = hex_to_bytes(trailing_hex)?;
                    out.push(WrapperLayer::Sdc { seed: *seed, trailing });
                }
            }
        }
        Ok(Self::from_layers(out))
    }
}

/// `pak extract --unwrap` 写入的 `_unwrap.toml` 清单，供 `pak pack` 自动按原层叠方式重封。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UnwrapManifest {
    pub format: String,
    #[serde(default)]
    pub entries: Vec<UnwrapManifestEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnwrapManifestEntry {
    pub name: String,
    pub layers: Vec<ManifestLayer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ManifestLayer {
    Dsc {
        header_hex: String,
    },
    Bse {
        header_hex: String,
    },
    Sdc {
        seed: u32,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        trailing_hex: String,
    },
}

pub fn manifest_to_toml(manifest: &UnwrapManifest) -> Result<String> {
    toml::to_string_pretty(manifest).context("serialize unwrap manifest")
}

pub fn manifest_from_toml(text: &str) -> Result<HashMap<String, Wrapper>> {
    let manifest: UnwrapManifest =
        toml::from_str(text).with_context(|| tr!("无法解析解包封装清单 _unwrap.toml", "cannot parse unwrap manifest _unwrap.toml"))?;
    ensure!(manifest.format == "bgi-unwrap-v1", "{}", trf!("不支持的解包封装清单格式：{}", "unsupported unwrap manifest format: {}", manifest.format));
    let mut out = HashMap::with_capacity(manifest.entries.len());
    for entry in manifest.entries {
        let wrap = Wrapper::from_manifest_layers(&entry.layers)?;
        out.insert(entry.name.replace('\\', "/").to_ascii_lowercase(), wrap);
    }
    Ok(out)
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        use std::fmt::Write as _;
        let _ = write!(s, "{b:02x}");
    }
    s
}

fn hex_to_bytes(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    ensure!(s.len().is_multiple_of(2), "{}", tr!("十六进制字符串长度必须为偶数", "hex string length must be even"));
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        let txt = std::str::from_utf8(pair).context("hex utf8")?;
        out.push(u8::from_str_radix(txt, 16).with_context(|| trf!("无效的十六进制字节：{txt}", "invalid hex byte: {txt}"))?);
    }
    Ok(out)
}

#[must_use]
fn is_bse_header(data: &[u8]) -> bool {
    data.len() >= 10 && data.starts_with(b"BSE 1.") && matches!(u16::from_le_bytes([data[8], data[9]]), 0x100 | 0x101)
}

#[must_use]
pub fn is_wrapped_head(data: &[u8]) -> bool {
    (data.len() >= 544 && data.starts_with(DSC_MAGIC)) || (data.len() >= 80 && is_bse_header(data)) || (data.len() >= 32 && data.starts_with(SDC_MAGIC))
}

#[must_use]
fn looks_like_wrapper_prefix(head: &[u8]) -> bool {
    head.starts_with(DSC_MAGIC) || is_bse_header(head) || head.starts_with(SDC_MAGIC)
}

/// 判断是否带有 DSC / BSE / SDC 封装；支持层叠解开（最多 8 层）并记住原始封装链。
pub fn unwrap_layer(data: &[u8]) -> Result<(Vec<u8>, Wrapper)> {
    let mut cur: Cow<'_, [u8]> = Cow::Borrowed(data);
    let mut layers = Vec::new();
    for _ in 0..MAX_WRAPPER_DEPTH {
        if cur.len() >= 544 && cur.starts_with(DSC_MAGIC) {
            let mut hdr = [0u8; 32];
            hdr.copy_from_slice(&cur[..32]);
            let (decoded, _) = decode_dsc_stream(&cur)?;
            layers.push(WrapperLayer::Dsc(hdr));
            cur = Cow::Owned(decoded);
            continue;
        }
        if cur.len() >= 80 && is_bse_header(&cur) {
            let mut hdr = [0u8; 16];
            hdr.copy_from_slice(&cur[..16]);
            let decoded = unwrap_bse(&cur)?;
            layers.push(WrapperLayer::Bse(hdr));
            cur = Cow::Owned(decoded);
            continue;
        }
        if cur.len() >= 32 && cur.starts_with(SDC_MAGIC) {
            let (decoded, seed, trailing) = decode_sdc(&cur)?;
            layers.push(WrapperLayer::Sdc { seed, trailing });
            cur = Cow::Owned(decoded);
            continue;
        }
        break;
    }
    Ok((cur.into_owned(), Wrapper::from_layers(layers)))
}

/// 按原封装链由内向外重新包装回封包内格式。
pub fn wrap_layer(payload: &[u8], wrapper: &Wrapper) -> Result<Vec<u8>> {
    let layers = wrapper.layers();
    if layers.is_empty() {
        return Ok(payload.to_vec());
    }
    let mut cur = payload.to_vec();
    for layer in layers.into_iter().rev() {
        cur = match layer {
            WrapperLayer::Dsc(hdr) => encode_dsc(&cur, Some(&hdr))?,
            WrapperLayer::Bse(hdr) => wrap_bse(&cur, &hdr)?,
            WrapperLayer::Sdc { seed, trailing } => encode_sdc(&cur, seed, &trailing)?,
        };
    }
    Ok(cur)
}

/// 仅解扰 `BSE 1.0` / `BSE 1.01` 的前 64 字节头到栈数组（零堆分配）。
#[must_use]
fn peek_bse_hdr64(data: &[u8]) -> Option<[u8; 64]> {
    if data.len() < 80 || !is_bse_header(data) {
        return None;
    }
    let version = u16::from_le_bytes([data[8], data[9]]);
    let key = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let mut hdr64 = [0u8; 64];
    hdr64.copy_from_slice(&data[16..80]);
    bse_transform(&mut hdr64, version, key, false).ok()?;
    Some(hdr64)
}

/// 仅解扰 `BSE 1.0` / `BSE 1.01` 的前 64 字节头，返回 `(前 max_out 字节, 解封后总大小)`。
#[must_use]
pub fn peek_bse_head(data: &[u8], max_out: usize) -> Option<(Vec<u8>, usize)> {
    let hdr64 = peek_bse_hdr64(data)?;
    let full_size = data.len() - 16;
    let take = max_out.min(full_size);
    let mut out = Vec::with_capacity(take);
    let htake = take.min(64);
    out.extend_from_slice(&hdr64[..htake]);
    if take > 64 {
        out.extend_from_slice(&data[80..80 + (take - 64)]);
    }
    Some((out, full_size))
}

/// 仅解码 `DSC FORMAT 1.00\0` 的前 `out.len()` 字节到给定切片（全程栈数组，零堆分配），返回 `(已写入字节数, 声明解压后总大小)`。
#[must_use]
fn peek_dsc_head_buf(data: &[u8], out: &mut [u8]) -> Option<(usize, usize)> {
    if data.len() < 544 || !data.starts_with(DSC_MAGIC) {
        return None;
    }
    let seed = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let output_size = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    let tokens = u32::from_le_bytes([data[24], data[25], data[26], data[27]]) as usize;
    if output_size > MAX_UNPACKED_SIZE {
        return None;
    }
    let target = out.len().min(output_size);
    if target == 0 || (tokens == 0 && output_size == 0) {
        return Some((0, output_size));
    }
    let mut g = Generator::new(seed);
    let mut lengths = [(0u8, 0u16); 512];
    let mut len_count = 0usize;
    for (sym, &b) in data[32..544].iter().enumerate() {
        let depth = b.wrapping_sub(g.next_byte());
        if depth != 0 {
            if depth > 32 {
                return None;
            }
            lengths[len_count] = (depth, sym as u16);
            len_count += 1;
        }
    }
    if len_count == 0 {
        return None;
    }
    lengths[..len_count].sort_unstable();
    // 最多 512 叶、深度 ≤ 32 的规范霍夫曼树内部节点上限为 511 + 32 = 543，总节点上限 1 + 2 * 543 = 1087。
    let mut nodes = [DscNode::Vacant; 1152];
    let mut node_count = 1usize;
    let mut code = [0u8; 32];
    let mut code_len = 0usize;
    for (i, &(depth, sym)) in lengths[..len_count].iter().enumerate() {
        if i != 0 {
            let zero = code[..code_len].iter().rposition(|&b| b == 0)?;
            code[zero] = 1;
            code[zero + 1..code_len].fill(0);
        }
        let new_len = usize::from(depth);
        if new_len > code_len {
            code[code_len..new_len].fill(0);
        }
        code_len = new_len;
        let mut idx = 0usize;
        for &bit in &code[..code_len] {
            if matches!(nodes[idx], DscNode::Vacant) {
                if node_count + 2 > nodes.len() {
                    return None;
                }
                let child = node_count as u16;
                nodes[idx] = DscNode::Branch([child, child + 1]);
                node_count += 2;
            }
            let DscNode::Branch(ch) = nodes[idx] else {
                return None;
            };
            idx = usize::from(ch[usize::from(bit)]);
        }
        if !matches!(nodes[idx], DscNode::Vacant) {
            return None;
        }
        nodes[idx] = DscNode::Leaf(sym);
    }
    let mut bits = MsbBitReader::new(&data[544..]);
    let mut written = 0usize;
    for _ in 0..tokens {
        if written >= target {
            break;
        }
        let mut idx = 0usize;
        let sym = loop {
            match nodes[idx] {
                DscNode::Leaf(s) => break s,
                DscNode::Branch(ch) => idx = usize::from(ch[usize::from(bits.read_bit().ok()?)]),
                DscNode::Vacant => return None,
            }
        };
        if sym < 256 {
            if written >= output_size {
                return None;
            }
            out[written] = sym as u8;
            written += 1;
        } else {
            let dist = bits.read_bits(12).ok()? as usize + 2;
            let count = usize::from(sym & 255) + 2;
            if dist > written || count > output_size - written {
                return None;
            }
            for _ in 0..count {
                out[written] = out[written - dist];
                written += 1;
                if written >= target {
                    break;
                }
            }
        }
    }
    if written < target {
        return None;
    }
    Some((written, output_size))
}

/// 仅解码 `DSC FORMAT 1.00\0` 的前 `max_out` 字节，返回 `(前段字节, 声明解压后总大小)`。
#[must_use]
pub fn peek_dsc_head(data: &[u8], max_out: usize) -> Option<(Vec<u8>, usize)> {
    if data.len() < 544 || !data.starts_with(DSC_MAGIC) {
        return None;
    }
    let output_size = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    if output_size > MAX_UNPACKED_SIZE {
        return None;
    }
    let target = max_out.min(output_size);
    let mut out = vec![0u8; target];
    let (written, total) = peek_dsc_head_buf(data, &mut out)?;
    out.truncate(written);
    Some((out, total))
}

/// 仅解码 `SDC FORMAT 1.00\0` 的前 `out.len()` 字节到给定切片（支持前缀输入，`full_len` 为当前层真实长度，零堆分配）。
#[must_use]
fn peek_sdc_head_buf(data: &[u8], full_len: usize, out: &mut [u8]) -> Option<(usize, usize)> {
    if full_len < 32 || data.len() < 32 || !data.starts_with(SDC_MAGIC) {
        return None;
    }
    let seed = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let packed_size = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    let output_size = u32::from_le_bytes([data[24], data[25], data[26], data[27]]) as usize;
    if output_size > MAX_UNPACKED_SIZE {
        return None;
    }
    let end = 32usize.checked_add(packed_size).filter(|&e| e <= full_len)?;
    let target = out.len().min(output_size);
    if target == 0 {
        return Some((0, output_size));
    }
    let encrypted = &data[32..end.min(data.len())];
    let mut g = Generator::new(seed);
    let mut src = 0usize;
    let mut next_byte = |src: &mut usize| -> Option<u8> {
        let &v = encrypted.get(*src)?;
        *src += 1;
        Some(v.wrapping_sub(g.next_u15() as u8))
    };
    let mut written = 0usize;
    while src < encrypted.len() && written < target {
        let ctl = next_byte(&mut src)?;
        if (ctl & 0x80) == 0 {
            let count = usize::from(ctl) + 1;
            if src + count > packed_size || written + count > output_size {
                return None;
            }
            for _ in 0..count {
                if written >= target {
                    break;
                }
                let b = next_byte(&mut src)?;
                out[written] = b;
                written += 1;
            }
        } else {
            let low = next_byte(&mut src)?;
            let count = usize::from((ctl >> 3) & 0x0F) + 2;
            let dist = ((usize::from(ctl & 7)) << 8) + usize::from(low) + 2;
            if dist > written || written + count > output_size {
                return None;
            }
            for _ in 0..count {
                out[written] = out[written - dist];
                written += 1;
                if written >= target {
                    break;
                }
            }
        }
    }
    if written < target {
        return None;
    }
    Some((written, output_size))
}

/// 仅解码 `SDC FORMAT 1.00\0` 的前 `max_out` 字节，返回 `(前段字节, 声明解压后总大小)`。
#[must_use]
pub fn peek_sdc_head(data: &[u8], max_out: usize) -> Option<(Vec<u8>, usize)> {
    if data.len() < 32 || !data.starts_with(SDC_MAGIC) {
        return None;
    }
    let output_size = u32::from_le_bytes([data[24], data[25], data[26], data[27]]) as usize;
    if output_size > MAX_UNPACKED_SIZE {
        return None;
    }
    let target = max_out.min(output_size);
    let mut out = vec![0u8; target];
    let (written, total) = peek_sdc_head_buf(data, data.len(), &mut out)?;
    out.truncate(written);
    Some((out, total))
}

/// 逐层按需窥探封装前缀（支持 `BSE->DSC` / `DSC->BSE` / `DSC->SDC` / `BSE->SDC` / `DSC->BSE->SDC` 等层叠，不解压多 MB 全文）。
#[must_use]
fn peek_unwrapped_into(data: &[u8], full_len: usize, out: &mut [u8], depth: usize) -> Option<(usize, usize)> {
    if depth < MAX_WRAPPER_DEPTH {
        if full_len >= 80 && is_bse_header(data) {
            if data.len() < 80 {
                return None;
            }
            let hdr64 = peek_bse_hdr64(data)?;
            let inner_full = full_len - 16;
            let inner_avail = data.len() - 16;
            if looks_like_wrapper_prefix(&hdr64) {
                let mut stack_buf = [0u8; 2048];
                let stack_take = stack_buf.len().min(inner_avail);
                let htake = stack_take.min(64);
                stack_buf[..htake].copy_from_slice(&hdr64[..htake]);
                if stack_take > 64 {
                    stack_buf[64..stack_take].copy_from_slice(&data[80..80 + (stack_take - 64)]);
                }
                if let Some(res) = peek_unwrapped_into(&stack_buf[..stack_take], inner_full, out, depth + 1) {
                    return Some(res);
                }
                // 仅当 2 KiB 前缀不足以解出内层头时才扩大前缀重试，避免多 MB 全量复制。
                if inner_avail > stack_take {
                    let wider = inner_avail.min(out.len().saturating_add(16 * 1024).max(16 * 1024));
                    let mut tmp = Vec::with_capacity(wider);
                    tmp.extend_from_slice(&hdr64);
                    tmp.extend_from_slice(&data[80..80 + (wider - 64)]);
                    if let Some(res) = peek_unwrapped_into(&tmp, inner_full, out, depth + 1) {
                        return Some(res);
                    }
                    if wider < inner_avail
                        && data.len() == full_len
                        && let Ok(inner) = unwrap_bse(data)
                        && let Some(res) = peek_unwrapped_into(&inner, inner.len(), out, depth + 1)
                    {
                        return Some(res);
                    }
                }
                if data.len() < full_len {
                    return None;
                }
            }
            let target = out.len().min(inner_full);
            if inner_avail < target {
                return None;
            }
            let htake = target.min(64);
            out[..htake].copy_from_slice(&hdr64[..htake]);
            if target > 64 {
                out[64..target].copy_from_slice(&data[80..80 + (target - 64)]);
            }
            return Some((target, inner_full));
        }

        if full_len >= 544 && data.starts_with(DSC_MAGIC) {
            if data.len() < 544 {
                return None;
            }
            let mut stack_head = [0u8; 80];
            let mut heap_head: Vec<u8>;
            let head_buf: &mut [u8] = if out.len() <= 80 {
                &mut stack_head
            } else {
                heap_head = vec![0u8; out.len()];
                &mut heap_head
            };
            let (n, inner_full) = peek_dsc_head_buf(data, head_buf)?;
            let head = &head_buf[..n];
            if looks_like_wrapper_prefix(head) {
                if let Some(res) = peek_unwrapped_into(head, inner_full, out, depth + 1) {
                    return Some(res);
                }
                let ladder = [out.len().saturating_add(192).max(256), out.len().saturating_add(1024).max(1024), out.len().saturating_add(4096).max(4096)];
                let mut prev = n;
                for want in ladder {
                    let try_len = want.min(inner_full);
                    if try_len <= prev {
                        continue;
                    }
                    prev = try_len;
                    let mut sbuf = [0u8; 1024];
                    let mut hbuf: Vec<u8>;
                    let buf: &mut [u8] = if try_len <= sbuf.len() {
                        &mut sbuf[..try_len]
                    } else {
                        hbuf = vec![0u8; try_len];
                        &mut hbuf
                    };
                    if let Some((m, _)) = peek_dsc_head_buf(data, buf)
                        && let Some(res) = peek_unwrapped_into(&buf[..m], inner_full, out, depth + 1)
                    {
                        return Some(res);
                    }
                }
                if prev < inner_full
                    && data.len() == full_len
                    && let Ok(inner) = decode_dsc(data)
                    && let Some(res) = peek_unwrapped_into(&inner, inner.len(), out, depth + 1)
                {
                    return Some(res);
                }
                if data.len() < full_len {
                    return None;
                }
            }
            let take = out.len().min(n);
            out[..take].copy_from_slice(&head[..take]);
            return Some((take, inner_full));
        }

        if full_len >= 32 && data.starts_with(SDC_MAGIC) {
            if data.len() < 32 {
                return None;
            }
            let mut stack_head = [0u8; 80];
            let mut heap_head: Vec<u8>;
            let head_buf: &mut [u8] = if out.len() <= 80 {
                &mut stack_head
            } else {
                heap_head = vec![0u8; out.len()];
                &mut heap_head
            };
            let (n, inner_full) = peek_sdc_head_buf(data, full_len, head_buf)?;
            let head = &head_buf[..n];
            if looks_like_wrapper_prefix(head) {
                if let Some(res) = peek_unwrapped_into(head, inner_full, out, depth + 1) {
                    return Some(res);
                }
                let ladder = [out.len().saturating_add(192).max(256), out.len().saturating_add(1024).max(1024), out.len().saturating_add(4096).max(4096)];
                let mut prev = n;
                for want in ladder {
                    let try_len = want.min(inner_full);
                    if try_len <= prev {
                        continue;
                    }
                    prev = try_len;
                    let mut sbuf = [0u8; 1024];
                    let mut hbuf: Vec<u8>;
                    let buf: &mut [u8] = if try_len <= sbuf.len() {
                        &mut sbuf[..try_len]
                    } else {
                        hbuf = vec![0u8; try_len];
                        &mut hbuf
                    };
                    if let Some((m, _)) = peek_sdc_head_buf(data, full_len, buf)
                        && let Some(res) = peek_unwrapped_into(&buf[..m], inner_full, out, depth + 1)
                    {
                        return Some(res);
                    }
                }
                if prev < inner_full
                    && data.len() == full_len
                    && let Ok((inner, _, _)) = decode_sdc(data)
                    && let Some(res) = peek_unwrapped_into(&inner, inner.len(), out, depth + 1)
                {
                    return Some(res);
                }
                if data.len() < full_len {
                    return None;
                }
            }
            let take = out.len().min(n);
            out[..take].copy_from_slice(&head[..take]);
            return Some((take, inner_full));
        }
    }

    let target = out.len().min(full_len);
    if data.len() < target {
        return None;
    }
    out[..target].copy_from_slice(&data[..target]);
    Some((target, full_len))
}

/// 快速剥离外层 DSC / BSE / SDC 封装并窥探前 64 字节到栈数组（常见单层与层叠均零堆分配）。
#[must_use]
pub(crate) fn peek_unwrapped_head_64(data: &[u8]) -> ([u8; 64], usize, usize) {
    let mut buf = [0u8; 64];
    if let Some((n, full_size)) = peek_unwrapped_into(data, data.len(), &mut buf, 0) {
        return (buf, n, full_size);
    }
    let take = data.len().min(64);
    buf[..take].copy_from_slice(&data[..take]);
    (buf, take, data.len())
}

/// 快速剥离外层 DSC / BSE / SDC 封装并窥探内层前 `max_out` 字节及内层总大小（单层及层叠均不解压全文）。
#[must_use]
pub fn peek_unwrapped_head(data: &[u8], max_out: usize) -> (Vec<u8>, usize) {
    if max_out == 0 {
        let mut dummy = [0u8; 0];
        let full = peek_unwrapped_into(data, data.len(), &mut dummy, 0).map_or(data.len(), |(_, s)| s);
        return (Vec::new(), full);
    }
    if max_out <= 64 {
        let (buf, n, full) = peek_unwrapped_head_64(data);
        let take = max_out.min(n);
        return (buf[..take].to_vec(), full);
    }
    let mut out = vec![0u8; max_out];
    if let Some((n, full_size)) = peek_unwrapped_into(data, data.len(), &mut out, 0) {
        out.truncate(n);
        return (out, full_size);
    }
    let take = max_out.min(data.len());
    (data[..take].to_vec(), data.len())
}

#[derive(Debug, Clone, Copy)]
enum DscNode {
    Leaf(u16),
    Branch([u16; 2]),
    Vacant,
}

/// 解压一份 `DSC FORMAT 1.00\0` 流，返回 `(解压字节, 消费的原始字节长度)`。
pub fn decode_dsc_stream(data: &[u8]) -> Result<(Vec<u8>, usize)> {
    ensure!(data.len() >= 544 && data.starts_with(DSC_MAGIC), "{}", tr!("不是完整的 DSC FORMAT 1.00 文件", "not a complete DSC FORMAT 1.00 stream"));
    let seed = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let output_size = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    let tokens = u32::from_le_bytes([data[24], data[25], data[26], data[27]]) as usize;
    ensure!(
        output_size <= MAX_UNPACKED_SIZE,
        "{}",
        trf!("DSC 声明的输出大小 {output_size} 字节超出上限", "DSC declared output size {output_size} bytes exceeds limit")
    );
    let mut g = Generator::new(seed);
    let mut lengths = [(0u8, 0u16); 512];
    let mut len_count = 0usize;
    for (sym, &b) in data[32..544].iter().enumerate() {
        let depth = b.wrapping_sub(g.next_byte());
        if depth != 0 {
            ensure!(depth <= 32, "{}", trf!("DSC 霍夫曼码长 {depth} 无效", "invalid DSC Huffman code length {depth}"));
            lengths[len_count] = (depth, sym as u16);
            len_count += 1;
        }
    }
    if tokens == 0 && output_size == 0 {
        return Ok((Vec::new(), 544));
    }
    ensure!(len_count > 0, "{}", tr!("DSC 霍夫曼符号表为空", "DSC Huffman alphabet is empty"));
    lengths[..len_count].sort_unstable();
    let mut nodes = [DscNode::Vacant; 1152];
    let mut node_count = 1usize;
    let mut code = [0u8; 32];
    let mut code_len = 0usize;
    for (i, &(depth, sym)) in lengths[..len_count].iter().enumerate() {
        if i != 0 {
            let Some(zero) = code[..code_len].iter().rposition(|&b| b == 0) else {
                bail!("{}", tr!("DSC 霍夫曼树超额分配", "oversubscribed DSC Huffman tree"));
            };
            code[zero] = 1;
            code[zero + 1..code_len].fill(0);
        }
        let new_len = usize::from(depth);
        if new_len > code_len {
            code[code_len..new_len].fill(0);
        }
        code_len = new_len;
        let mut idx = 0usize;
        for &bit in &code[..code_len] {
            if matches!(nodes[idx], DscNode::Vacant) {
                ensure!(node_count + 2 <= nodes.len(), "{}", tr!("DSC 霍夫曼树节点数超出上限", "DSC Huffman tree node count exceeds limit"));
                let child = node_count as u16;
                nodes[idx] = DscNode::Branch([child, child + 1]);
                node_count += 2;
            }
            let DscNode::Branch(ch) = nodes[idx] else {
                bail!("{}", tr!("DSC 霍夫曼码字重叠", "overlapping DSC Huffman codes"));
            };
            idx = usize::from(ch[usize::from(bit)]);
        }
        ensure!(matches!(nodes[idx], DscNode::Vacant), "{}", tr!("DSC 霍夫曼码字重叠", "overlapping DSC Huffman codes"));
        nodes[idx] = DscNode::Leaf(sym);
    }
    let dsc_lookup: [(u16, u8); 256] = std::array::from_fn(|prefix| {
        let mut idx = 0usize;
        let mut consumed = 0u8;
        while consumed < 8 {
            match nodes[idx] {
                DscNode::Leaf(_) => break,
                DscNode::Branch(ch) => {
                    idx = usize::from(ch[(prefix >> (7 - consumed)) & 1]);
                    consumed += 1;
                }
                DscNode::Vacant => return (u16::MAX, 0),
            }
        }
        (idx as u16, consumed)
    });
    let mut bits = MsbBitReader::new(&data[544..]);
    let mut out = Vec::with_capacity(output_size);
    for _ in 0..tokens {
        let mut idx = 0usize;
        if let Some(prefix) = bits.peek_byte() {
            let (next_idx, count) = dsc_lookup[usize::from(prefix)];
            ensure!(next_idx != u16::MAX, "{}", tr!("DSC 霍夫曼节点缺失", "missing DSC Huffman node"));
            bits.skip_bits(count);
            idx = usize::from(next_idx);
        }
        let sym = loop {
            match nodes[idx] {
                DscNode::Leaf(s) => break s,
                DscNode::Branch(ch) => idx = usize::from(ch[usize::from(bits.read_bit()?)]),
                DscNode::Vacant => bail!("{}", tr!("DSC 霍夫曼节点缺失", "missing DSC Huffman node")),
            }
        };
        if sym < 256 {
            ensure!(out.len() < output_size, "{}", tr!("DSC 输出超过文件头声明的长度", "DSC output exceeds declared size"));
            out.push(sym as u8);
        } else {
            let dist = bits.read_bits(12)? as usize + 2;
            let count = usize::from(sym & 255) + 2;
            ensure!(dist <= out.len() && count <= output_size - out.len(), "{}", tr!("DSC 回溯距离或长度越界", "DSC back-reference out of range"));
            for _ in 0..count {
                let b = out[out.len() - dist];
                out.push(b);
            }
        }
    }
    ensure!(
        out.len() == output_size,
        "{}",
        trf!("DSC 输出长度 {} 与文件头声明 {} 不符", "DSC output length {} does not match header {}", out.len(), output_size)
    );
    Ok((out, 544 + bits.bytes_consumed()))
}

pub fn decode_dsc(data: &[u8]) -> Result<Vec<u8>> {
    Ok(decode_dsc_stream(data)?.0)
}

/// 编码一份合法的 `DSC FORMAT 1.00\0`（8 位字面规范码，保留原 32 字节头的 seed 与保留字段）。
pub fn encode_dsc(payload: &[u8], header: Option<&[u8; 32]>) -> Result<Vec<u8>> {
    let len = u32::try_from(payload.len()).map_err(|_| anyhow::anyhow!("{}", tr!("DSC 输入超过 4 GiB 上限", "DSC input exceeds 4 GiB limit")))?;
    let mut hdr = match header {
        Some(h) => {
            ensure!(h.starts_with(DSC_MAGIC), "{}", tr!("DSC 原始头魔数无效", "invalid DSC header magic"));
            *h
        }
        None => {
            let mut h = [0u8; 32];
            h[..16].copy_from_slice(DSC_MAGIC);
            h
        }
    };
    hdr[20..24].copy_from_slice(&len.to_le_bytes());
    hdr[24..28].copy_from_slice(&len.to_le_bytes());
    let seed = u32::from_le_bytes([hdr[16], hdr[17], hdr[18], hdr[19]]);
    let mut depths = [0u8; 512];
    depths[..256].fill(8);
    let enc_depths = crypt_bytes(&depths, seed, true);
    let mut out = Vec::with_capacity(544 + payload.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&enc_depths);
    out.extend_from_slice(payload);
    Ok(out)
}

fn bse_transform(header64: &mut [u8; 64], version: u16, mut key: u32, encode: bool) -> Result<()> {
    let (a, shift, b, c, xor): (i64, u32, i64, i64, u32) = match version {
        0x100 => (257, 8, 97, 23, 0xA6CD_9B75),
        0x101 => (127, 7, 83, 53, 0xB97A_7E5C),
        _ => bail!("{}", trf!("不支持的 BSE 版本：{version:#x}", "unsupported BSE version: {version:#x}")),
    };
    let mut next_key = || -> u32 {
        let signed = i64::from(key as i32);
        let prod = ((signed.wrapping_mul(a)) as u32) as i32;
        let shifted = i64::from(prod >> shift);
        let val = (shifted.wrapping_add(signed.wrapping_mul(b)).wrapping_add(c) as u32) ^ xor;
        key = val.rotate_right(16);
        key
    };
    let mut done = [false; 64];
    for _ in 0..64 {
        let mut dst = (next_key() & 63) as usize;
        while done[dst] {
            dst = (dst + 1) & 63;
        }
        let rot = next_key() & 7;
        let right = (next_key() & 1) == 0;
        let kbyte = next_key() as u8;
        if encode {
            let sym = header64[dst];
            let rotated = if right { sym.rotate_left(rot) } else { sym.rotate_right(rot) };
            header64[dst] = rotated.wrapping_add(kbyte);
        } else {
            let sym = header64[dst].wrapping_sub(kbyte);
            header64[dst] = if right { sym.rotate_right(rot) } else { sym.rotate_left(rot) };
        }
        done[dst] = true;
    }
    Ok(())
}

/// 解开 `BSE 1.0` / `BSE 1.01` 封装。
pub fn unwrap_bse(data: &[u8]) -> Result<Vec<u8>> {
    ensure!(data.len() >= 80 && data.starts_with(b"BSE 1."), "{}", tr!("不是完整的 BSE 封装文件", "not a complete BSE container"));
    let version = u16::from_le_bytes([data[8], data[9]]);
    let key = u32::from_le_bytes([data[12], data[13], data[14], data[15]]);
    let mut hdr64 = [0u8; 64];
    hdr64.copy_from_slice(&data[16..80]);
    bse_transform(&mut hdr64, version, key, false)?;
    let mut out = Vec::with_capacity(data.len() - 16);
    out.extend_from_slice(&hdr64);
    out.extend_from_slice(&data[80..]);
    Ok(out)
}

/// 重新封装为 `BSE 1.0` / `BSE 1.01`（保留原始 16 字节头）。
pub fn wrap_bse(payload: &[u8], header: &[u8; 16]) -> Result<Vec<u8>> {
    ensure!(header.starts_with(b"BSE 1."), "{}", tr!("BSE 封装头无效", "invalid BSE wrapper header"));
    ensure!(payload.len() >= 64, "{}", tr!("BSE 封装的数据不能少于 64 字节", "BSE payload must be at least 64 bytes"));
    let version = u16::from_le_bytes([header[8], header[9]]);
    let key = u32::from_le_bytes([header[12], header[13], header[14], header[15]]);
    let mut hdr64 = [0u8; 64];
    hdr64.copy_from_slice(&payload[..64]);
    bse_transform(&mut hdr64, version, key, true)?;
    let mut out = Vec::with_capacity(16 + payload.len());
    out.extend_from_slice(header);
    out.extend_from_slice(&hdr64);
    out.extend_from_slice(&payload[64..]);
    Ok(out)
}

fn sdc_checksum(data: &[u8]) -> (u16, u16) {
    let mut sum = 0u16;
    let mut xor = 0u16;
    for &b in data {
        sum = sum.wrapping_add(u16::from(b));
        xor ^= u16::from(b);
    }
    (sum, xor)
}

/// 解压 `SDC FORMAT 1.00\0`，返回 `(解压数据, seed, 尾部字节)`。
pub fn decode_sdc(data: &[u8]) -> Result<(Vec<u8>, u32, Vec<u8>)> {
    ensure!(data.len() >= 32 && data.starts_with(SDC_MAGIC), "{}", tr!("不是完整的 SDC FORMAT 1.00 文件", "not a complete SDC FORMAT 1.00 stream"));
    let seed = u32::from_le_bytes([data[16], data[17], data[18], data[19]]);
    let packed_size = u32::from_le_bytes([data[20], data[21], data[22], data[23]]) as usize;
    let output_size = u32::from_le_bytes([data[24], data[25], data[26], data[27]]) as usize;
    let expected_sum = u16::from_le_bytes([data[28], data[29]]);
    let expected_xor = u16::from_le_bytes([data[30], data[31]]);
    ensure!(
        output_size <= MAX_UNPACKED_SIZE,
        "{}",
        trf!("SDC 声明的输出大小 {output_size} 字节超出上限", "SDC declared output size {output_size} bytes exceeds limit")
    );
    let end = 32usize
        .checked_add(packed_size)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("SDC 压缩流被截断", "SDC compressed stream is truncated")))?;
    let encrypted = &data[32..end];
    let (actual_sum, actual_xor) = sdc_checksum(encrypted);
    ensure!(
        actual_sum == expected_sum && actual_xor == expected_xor,
        "{}",
        trf!(
            "SDC 校验不符（sum={actual_sum}/{expected_sum}，xor={actual_xor}/{expected_xor}）",
            "SDC checksum mismatch (sum={actual_sum}/{expected_sum}, xor={actual_xor}/{expected_xor})"
        )
    );
    let mut g = Generator::new(seed);
    let packed: Vec<u8> = encrypted.iter().map(|&v| v.wrapping_sub(g.next_u15() as u8)).collect();
    let mut out = Vec::with_capacity(output_size);
    let mut src = 0usize;
    while src < packed.len() {
        let ctl = packed[src];
        src += 1;
        if (ctl & 0x80) == 0 {
            let count = usize::from(ctl) + 1;
            ensure!(src + count <= packed.len(), "{}", tr!("SDC 字面量段越界", "SDC literal extends past stream"));
            ensure!(out.len() + count <= output_size, "{}", tr!("SDC 输出超过文件头声明的长度", "SDC output exceeds declared size"));
            out.extend_from_slice(&packed[src..src + count]);
            src += count;
        } else {
            ensure!(src < packed.len(), "{}", tr!("SDC 回溯缺少偏移字节", "SDC back-reference missing offset byte"));
            let low = packed[src];
            src += 1;
            let count = usize::from((ctl >> 3) & 0x0F) + 2;
            let dist = ((usize::from(ctl & 7)) << 8) + usize::from(low) + 2;
            ensure!(dist <= out.len() && out.len() + count <= output_size, "{}", tr!("SDC 回溯距离或长度越界", "SDC back-reference out of range"));
            for _ in 0..count {
                let b = out[out.len() - dist];
                out.push(b);
            }
        }
    }
    ensure!(
        out.len() == output_size,
        "{}",
        trf!("SDC 输出长度 {} 与文件头声明 {} 不符", "SDC output length {} does not match header {}", out.len(), output_size)
    );
    Ok((out, seed, data[end..].to_vec()))
}

/// 压缩为 `SDC FORMAT 1.00\0`（与引擎一致的贪心最长匹配 + 最近优先策略）。
pub fn encode_sdc(payload: &[u8], seed: u32, trailing: &[u8]) -> Result<Vec<u8>> {
    ensure!(payload.len() <= MAX_UNPACKED_SIZE, "{}", tr!("SDC 输入超过 512 MiB 上限", "SDC input exceeds 512 MiB limit"));
    const WIN_SIZE: usize = 4096;
    const WIN_MASK: usize = WIN_SIZE - 1;
    const NONE: u32 = u32::MAX;
    let mut head = vec![NONE; 65536];
    let mut prev = [NONE; WIN_SIZE];
    let mut next_add = 0usize;
    let longest_match = |pos: usize, next_add: &mut usize, head: &mut [u32], prev: &mut [u32; WIN_SIZE]| -> (usize, usize) {
        while *next_add + 2 <= pos {
            if *next_add + 1 < payload.len() {
                let key = (usize::from(payload[*next_add]) << 8) | usize::from(payload[*next_add + 1]);
                prev[*next_add & WIN_MASK] = head[key];
                head[key] = *next_add as u32;
            }
            *next_add += 1;
        }
        if pos + 1 >= payload.len() {
            return (0, 0);
        }
        let key = (usize::from(payload[pos]) << 8) | usize::from(payload[pos + 1]);
        let cutoff = pos.saturating_sub(2049);
        let mut best_len = 0usize;
        let mut best_dist = 0usize;
        let mut cur = head[key];
        while cur != NONE {
            let p = cur as usize;
            if p < cutoff {
                break;
            }
            let dist = pos - p;
            let mut len = 2usize;
            while len < 17 && pos + len < payload.len() && payload[pos + len] == payload[pos + len - dist] {
                len += 1;
            }
            if len > best_len {
                best_len = len;
                best_dist = dist;
                if len == 17 {
                    break;
                }
            }
            cur = prev[p & WIN_MASK];
        }
        (best_len, best_dist)
    };
    let mut packed = Vec::new();
    let mut pos = 0usize;
    let mut pending: Option<(usize, usize)> = None;
    while pos < payload.len() {
        let (len, dist) = pending.take().unwrap_or_else(|| longest_match(pos, &mut next_add, &mut head, &mut prev));
        if len >= 2 {
            let enc_dist = dist - 2;
            packed.push(0x80 | (((len - 2) as u8) << 3) | (((enc_dist >> 8) & 7) as u8));
            packed.push((enc_dist & 0xFF) as u8);
            pos += len;
            continue;
        }
        let start = pos;
        pos += 1;
        while pos - start < 128 && pos < payload.len() {
            let (nlen, ndist) = longest_match(pos, &mut next_add, &mut head, &mut prev);
            if nlen >= 2 {
                pending = Some((nlen, ndist));
                break;
            }
            pos += 1;
        }
        packed.push((pos - start - 1) as u8);
        packed.extend_from_slice(&payload[start..pos]);
    }
    let mut g = Generator::new(seed);
    let encrypted: Vec<u8> = packed.iter().map(|&v| v.wrapping_add(g.next_u15() as u8)).collect();
    let (sum, xor) = sdc_checksum(&encrypted);
    let mut out = Vec::with_capacity(32 + encrypted.len() + trailing.len());
    out.extend_from_slice(SDC_MAGIC);
    out.extend_from_slice(&seed.to_le_bytes());
    out.extend_from_slice(&(encrypted.len() as u32).to_le_bytes());
    out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    out.extend_from_slice(&sum.to_le_bytes());
    out.extend_from_slice(&xor.to_le_bytes());
    out.extend_from_slice(&encrypted);
    out.extend_from_slice(trailing);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dsc_bse_sdc_roundtrip() {
        let sample = b"BurikoCompiledScriptVer1.00\0hello world hello world 0123456789abcdef0123456789abcdef0123456789abcdef";
        let dsc = encode_dsc(sample, None).unwrap();
        assert_eq!(decode_dsc(&dsc).unwrap(), sample);

        let mut hdr = [0u8; 16];
        hdr[..8].copy_from_slice(b"BSE 1.0\0");
        hdr[8..10].copy_from_slice(&0x100u16.to_le_bytes());
        hdr[12..16].copy_from_slice(&0x1234_5678u32.to_le_bytes());
        let bse = wrap_bse(sample, &hdr).unwrap();
        assert_eq!(unwrap_bse(&bse).unwrap(), sample);

        hdr[8..10].copy_from_slice(&0x101u16.to_le_bytes());
        let bse2 = wrap_bse(sample, &hdr).unwrap();
        assert_eq!(unwrap_bse(&bse2).unwrap(), sample);

        let sdc = encode_sdc(sample, 0x308, b"tail").unwrap();
        let (dec, seed, trail) = decode_sdc(&sdc).unwrap();
        assert_eq!(dec, sample);
        assert_eq!(seed, 0x308);
        assert_eq!(trail, b"tail");
    }

    #[test]
    fn huffman_v1_v2_msb_lsb_roundtrip() {
        let data = b"aaaabbbccdeeeeeeffff0123456789aaabbb";
        let mut weights = [0u32; 256];
        for &b in data {
            weights[usize::from(b)] += 1;
        }
        for order in [WeightOrder::V1, WeightOrder::V2] {
            let tree = WeightedHuffman::build(&weights, order).unwrap();
            let codes = tree.codes(256);
            let mut mw = MsbBitWriter::default();
            let mut lw = LsbBitWriter::default();
            for &b in data {
                for &bit in &codes[usize::from(b)] {
                    mw.put_bit(bit);
                    lw.put_bit(bit);
                }
            }
            mw.align_byte();
            lw.flush();
            let mut mr = MsbBitReader::new(&mw.data);
            let mut lr = LsbBitReader::new(&lw.data);
            let dec_m: Vec<u8> = (0..data.len()).map(|_| tree.decode_msb(&mut mr).unwrap() as u8).collect();
            let dec_l: Vec<u8> = (0..data.len()).map(|_| tree.decode_lsb(&mut lr).unwrap() as u8).collect();
            assert_eq!(dec_m, data);
            assert_eq!(dec_l, data);
        }
    }

    #[test]
    fn stacked_wrapper_manifest_and_peek_roundtrip() {
        let sample = b"BurikoCompiledScriptVer1.00\0hello world hello world 0123456789abcdef0123456789abcdef0123456789abcdef";
        let mut bse_hdr = [0u8; 16];
        bse_hdr[..8].copy_from_slice(b"BSE 1.0\0");
        bse_hdr[8..10].copy_from_slice(&0x101u16.to_le_bytes());
        bse_hdr[12..16].copy_from_slice(&0x1234_5678u32.to_le_bytes());

        // 封装层级由内到外：SDC → BSE → DSC
        let sdc = encode_sdc(sample, 0x308, b"tail").unwrap();
        let bse = wrap_bse(&sdc, &bse_hdr).unwrap();
        let dsc = encode_dsc(&bse, None).unwrap();

        let (unwrapped, wrap) = unwrap_layer(&dsc).unwrap();
        assert_eq!(unwrapped, sample);
        assert_eq!(wrap.label(), "DSC 1.00 -> BSE 1.01 -> SDC 1.00");

        let (head, full_size) = peek_unwrapped_head(&dsc, 32);
        assert_eq!(head, &sample[..32]);
        assert_eq!(full_size, sample.len());

        let manifest = UnwrapManifest {
            format: "bgi-unwrap-v1".to_owned(),
            entries: vec![UnwrapManifestEntry { name: "sys/main".to_owned(), layers: wrap.to_manifest_layers() }],
        };
        let toml_text = manifest_to_toml(&manifest).unwrap();
        let parsed = manifest_from_toml(&toml_text).unwrap();
        let restored_wrap = parsed.get("sys/main").unwrap();
        assert_eq!(restored_wrap, &wrap);

        let rewrapped = wrap_layer(sample, restored_wrap).unwrap();
        let (unwrapped2, wrap2) = unwrap_layer(&rewrapped).unwrap();
        assert_eq!(unwrapped2, sample);
        assert_eq!(wrap2, wrap);
    }

    #[test]
    fn stacked_peek_matches_full_unwrap_for_all_wrapper_pairs() {
        let mut payload = vec![0u8; 64 * 1024];
        payload[..16].copy_from_slice(b"CompressedBG___\0");
        for (i, b) in payload[16..].iter_mut().enumerate() {
            *b = ((i * 37 + 11) & 0xFF) as u8;
        }
        let mut bse_hdr = [0u8; 16];
        bse_hdr[..8].copy_from_slice(b"BSE 1.0\0");
        bse_hdr[8..10].copy_from_slice(&0x101u16.to_le_bytes());
        bse_hdr[12..16].copy_from_slice(&0xCAFE_BABEu32.to_le_bytes());

        let dsc = encode_dsc(&payload, None).unwrap();
        let bse = wrap_bse(&payload, &bse_hdr).unwrap();
        let sdc = encode_sdc(&payload, 0x308, &[]).unwrap();

        let bse_dsc = wrap_bse(&dsc, &bse_hdr).unwrap();
        let dsc_bse = encode_dsc(&bse, None).unwrap();
        let bse_sdc = wrap_bse(&sdc, &bse_hdr).unwrap();
        let dsc_sdc = encode_dsc(&sdc, None).unwrap();
        let dsc_bse_sdc = encode_dsc(&bse_sdc, None).unwrap();

        for (label, wrapped) in
            [("BSE->DSC", &bse_dsc), ("DSC->BSE", &dsc_bse), ("BSE->SDC", &bse_sdc), ("DSC->SDC", &dsc_sdc), ("DSC->BSE->SDC", &dsc_bse_sdc)]
        {
            let (h64, n64, full64) = peek_unwrapped_head_64(wrapped);
            assert_eq!(n64, 64, "{label}");
            assert_eq!(full64, payload.len(), "{label}");
            assert_eq!(&h64[..n64], &payload[..64], "{label}");

            let (h96, full96) = peek_unwrapped_head(wrapped, 96);
            assert_eq!(full96, payload.len(), "{label}");
            assert_eq!(h96, &payload[..96], "{label}");
        }
    }
}
