//! 数据包（PackinOne 的 `saveDataPack`）：一个 TJS 值（字典、数组……）的二进制形式，立绘的图层表 `.pbd` 就是这种。
//!
//! 头 16 字节：`TJS/`（小端）或 `TJS\`（大端）、压缩方式（`n` 不压缩，`4` LZ4）、`s0\0`、种子 u32、加密方式 u16、IV 长度 u16，
//! 后面是 IV。其余是内容：先压缩后加密。内容是一个值，末尾 4 字节是类型字节的校验和。
//!
//! 照 `PackinOne.dll` 的静态分析：头 0x10018860、0x1001C860；密钥 0x1000BB80；密钥流 0x100154E0、0x10011ED0；
//! 值 0x10011A30；校验 0x1001BAE0、0x10018600；LZ4 分块 0x100181C0。

use anyhow::{Context, Result, bail, ensure};
use blake2::Blake2sMac256;
use blake2::digest::Mac;

use crate::io::{Reader, hex, utf16, utf16_bytes};
use crate::psb::Value;

/// 文本形式的开头。
const TEXT_HEAD: &str = "#datapack";
/// 值嵌套的最大层数（防坏数据）。
const MAX_DEPTH: usize = 256;
/// LZ4 一块最多多少字节。
const BLOCK: usize = 0x1000;

/// 头。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub big_endian: bool,
    pub lz4: bool,
    /// 0 不加密；1–3 是 ChaCha8/12/20，一块后面各接 15、7、3 块扩展；4–6 同样的轮数，不扩展。
    pub crypt: u16,
    pub seed: u32,
    pub iv: Vec<u8>,
}

/// 一个数据包。
#[derive(Debug, Clone, PartialEq)]
pub struct Pack {
    pub header: Header,
    pub value: Value,
}

pub fn is_datapack(h: &[u8]) -> bool {
    (h.starts_with(b"TJS/") || h.starts_with(b"TJS\\")) && matches!(h.get(4), Some(b'n' | b'4')) && h.get(5..8) == Some(b"s0\0")
}

/// xxHash32（密钥流的 nonce）。
fn xxh32(b: &[u8], seed: u32) -> u32 {
    const P: [u32; 5] = [0x9E37_79B1, 0x85EB_CA77, 0xC2B2_AE3D, 0x27D4_EB2F, 0x1656_67B1];
    let round = |acc: u32, w: u32| acc.wrapping_add(w.wrapping_mul(P[1])).rotate_left(13).wrapping_mul(P[0]);
    let (stripes, rest) = b.as_chunks::<16>();
    let mut h = if stripes.is_empty() {
        seed.wrapping_add(P[4])
    } else {
        let mut v = [seed.wrapping_add(P[0]).wrapping_add(P[1]), seed.wrapping_add(P[1]), seed, seed.wrapping_sub(P[0])];
        for s in stripes {
            for (v, w) in v.iter_mut().zip(s.as_chunks::<4>().0) {
                *v = round(*v, u32::from_le_bytes(*w));
            }
        }
        v.iter().zip([1, 7, 12, 18]).fold(0u32, |h, (v, r)| h.wrapping_add(v.rotate_left(r)))
    };
    h = h.wrapping_add(b.len() as u32);
    let (words, tail) = rest.as_chunks::<4>();
    for w in words {
        h = h.wrapping_add(u32::from_le_bytes(*w).wrapping_mul(P[2])).rotate_left(17).wrapping_mul(P[3]);
    }
    for c in tail {
        h = h.wrapping_add(u32::from(*c).wrapping_mul(P[4])).rotate_left(11).wrapping_mul(P[0]);
    }
    h = (h ^ (h >> 15)).wrapping_mul(P[1]);
    h = (h ^ (h >> 13)).wrapping_mul(P[2]);
    h ^ (h >> 16)
}

/// 密钥流。
struct Stream {
    state: [u32; 16],
    rounds: usize,
    /// 一次产生几块（第一块是 ChaCha，后面的逐字用 xorshift32 从前一块得到）。
    blocks: usize,
    /// xorshift 得到 0 时换成它。
    zero: u32,
    counter: u64,
    buf: Vec<u8>,
    at: usize,
}

impl Stream {
    fn new(mode: u16, seed: u32, iv: &[u8]) -> Result<Self> {
        let (rounds, blocks) = match mode {
            1 => (8, 16),
            2 => (12, 8),
            3 => (20, 4),
            4 => (8, 1),
            5 => (12, 1),
            6 => (20, 1),
            m => bail!("{}", trf!("未知的数据包加密方式 {m}", "unknown data pack encryption {m}")),
        };
        // 带密钥的 BLAKE2s：密钥是种子，内容是 IV。
        let key = <Blake2sMac256 as Mac>::new_from_slice(&seed.to_le_bytes())?.chain_update(iv).finalize().into_bytes();
        let nonce = xxh32(iv, seed);
        let mut state = [0u32; 16];
        state[..4].copy_from_slice(&[0x6170_7865, 0x3320_646E, 0x7962_2D32, 0x6B20_6574]);
        for (s, w) in state[4..12].iter_mut().zip(key.as_chunks::<4>().0) {
            *s = u32::from_le_bytes(*w);
        }
        state[14] = nonce;
        state[15] = seed;
        let zero = match (nonce ^ seed, seed) {
            (0, 0) => u32::MAX,
            (0, s) => s,
            (x, _) => x,
        };
        Ok(Self { state, rounds, blocks, zero, counter: 0, buf: Vec::new(), at: 0 })
    }

    fn refill(&mut self) {
        const QUARTERS: [[usize; 4]; 8] =
            [[0, 4, 8, 12], [1, 5, 9, 13], [2, 6, 10, 14], [3, 7, 11, 15], [0, 5, 10, 15], [1, 6, 11, 12], [2, 7, 8, 13], [3, 4, 9, 14]];
        let mut start = self.state;
        start[12] = self.counter as u32;
        start[13] = (self.counter >> 32) as u32;
        self.counter = self.counter.wrapping_add(1);
        let mut x = start;
        for _ in 0..self.rounds / 2 {
            for [a, b, c, d] in QUARTERS {
                for (r, s) in [(16, 12), (8, 7)] {
                    x[a] = x[a].wrapping_add(x[b]);
                    x[d] = (x[d] ^ x[a]).rotate_left(r);
                    x[c] = x[c].wrapping_add(x[d]);
                    x[b] = (x[b] ^ x[c]).rotate_left(s);
                }
            }
        }
        for (x, s) in x.iter_mut().zip(start) {
            *x = x.wrapping_add(s);
        }
        self.buf.clear();
        self.at = 0;
        for _ in 0..self.blocks {
            self.buf.extend(x.iter().flat_map(|w| w.to_le_bytes()));
            for w in &mut x {
                *w ^= *w << 13;
                *w ^= *w >> 17;
                *w ^= *w << 5;
                if *w == 0 {
                    *w = self.zero;
                }
            }
        }
    }

    fn apply(&mut self, b: &mut [u8]) {
        for c in b {
            if self.at >= self.buf.len() {
                self.refill();
            }
            *c ^= self.buf.get(self.at).copied().unwrap_or(0);
            self.at += 1;
        }
    }
}

/// 一块 LZ4，接在 `out` 后面（可以引用前面的块）。
fn unlz4(b: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let more = |at: &mut usize, mut n: usize| -> Option<usize> {
        if n == 15 {
            loop {
                let c = *b.get(*at)?;
                *at += 1;
                n += usize::from(c);
                if c != 255 {
                    break;
                }
            }
        }
        Some(n)
    };
    let mut at = 0;
    loop {
        let token = *b.get(at)?;
        at += 1;
        let n = more(&mut at, usize::from(token >> 4))?;
        out.extend(b.get(at..at.checked_add(n)?)?);
        at += n;
        if at == b.len() {
            return Some(());
        }
        let distance = usize::from(u16::from_le_bytes(*b.get(at..)?.first_chunk()?));
        at += 2;
        let n = more(&mut at, usize::from(token & 15))? + 4;
        let from = out.len().checked_sub(distance).filter(|_| distance > 0)?;
        for k in from..from + n {
            out.push(*out.get(k)?);
        }
    }
}

/// 压一块（各块独立，贪心找最近的重复）。
fn lz4(b: &[u8]) -> Vec<u8> {
    fn length(out: &mut Vec<u8>, n: usize) {
        if n >= 15 {
            let n = n - 15;
            out.resize(out.len() + n / 255, 255);
            out.push((n % 255) as u8);
        }
    }
    fn sequence(out: &mut Vec<u8>, literals: &[u8], found: Option<(usize, usize)>) {
        let n = found.map_or(0, |f| f.1 - 4);
        out.push(((literals.len().min(15) << 4) | n.min(15)) as u8);
        length(out, literals.len());
        out.extend(literals);
        if let Some((distance, _)) = found {
            out.extend((distance as u16).to_le_bytes());
            length(out, n);
        }
    }
    let mut out = Vec::new();
    let mut seen = std::collections::HashMap::new();
    let (mut at, mut literal) = (0, 0);
    // 格式规定：最后 5 字节是字面的，最后一个重复要在末尾 12 字节之前开始。
    let end = b.len().saturating_sub(5);
    while at + 12 < b.len() {
        let Some(key) = b.get(at..at + 4) else { break };
        let Some(from) = seen.insert(key, at) else {
            at += 1;
            continue;
        };
        let n = b.iter().skip(from).zip(b.iter().take(end).skip(at)).take_while(|(x, y)| x == y).count();
        if n < 4 {
            at += 1;
            continue;
        }
        sequence(&mut out, b.get(literal..at).unwrap_or_default(), Some((at - from, n)));
        at += n;
        literal = at;
    }
    sequence(&mut out, b.get(literal..).unwrap_or_default(), None);
    out
}

/// 类型字节的校验。
struct Check([u8; 3]);

impl Check {
    fn new(seed: u32) -> Self {
        let [a, b, c, d] = seed.to_le_bytes();
        Self([a ^ d, b, c])
    }

    fn step(&mut self) -> u8 {
        let [x, y, z] = self.0;
        let t = x ^ (x << 1);
        let n = t ^ z ^ ((z ^ (t >> 2)) >> 3);
        self.0 = [y, z, n];
        n
    }

    /// 一个类型字节对应的校验字节。
    fn of(&mut self, kind: u8) -> u8 {
        if kind == 0 { self.0[2] } else { self.step() }
    }

    fn end(&mut self) -> u32 {
        (0..3).fold(0, |v, _| (v << 8) | u32::from(self.step()))
    }
}

struct Read<'a> {
    r: Reader<'a>,
    big: bool,
    check: Check,
}

impl Read<'_> {
    fn u32(&mut self) -> Result<u32> {
        if self.big { self.r.u32_be() } else { self.r.u32() }
    }

    fn u64(&mut self) -> Result<u64> {
        if self.big { self.r.u64_be() } else { self.r.u64() }
    }

    fn string(&mut self) -> Result<String> {
        let n = self.u32()? as usize;
        // 字串总是小端（引擎直接读进内存）。
        utf16(self.r.take(n.saturating_mul(2))?)
    }

    fn value(&mut self, depth: usize) -> Result<Value> {
        ensure!(depth < MAX_DEPTH, "{}", tr!("数据包嵌套太深", "data pack is nested too deep"));
        let (kind, check) = (self.r.u8()?, self.r.u8()?);
        ensure!(self.check.of(kind) == check, "{}", tr!("数据包的校验不对（密钥不对，或者文件已损坏）", "data pack check failed (wrong key or damaged file)"));
        Ok(match kind {
            0 => Value::Void,
            1 => Value::Null,
            2 => Value::Str(self.string()?),
            3 => {
                let n = self.u32()? as usize;
                Value::Array(self.r.take(n)?.iter().map(|c| u64::from(*c)).collect())
            }
            4 => Value::int(self.u64()?.cast_signed()),
            5 => Value::Double(f64::from_bits(self.u64()?)),
            0x81 => {
                let n = self.u32()?;
                Value::List((0..n).map(|_| self.value(depth + 1)).collect::<Result<_>>()?)
            }
            0xC1 => {
                let n = self.u32()?;
                Value::Dict((0..n).map(|_| Ok((self.string()?, self.value(depth + 1)?))).collect::<Result<_>>()?)
            }
            k => bail!("{}", trf!("数据包中包含未知类型 0x{k:02X}", "unknown data pack type 0x{k:02X}")),
        })
    }
}

struct Write {
    out: Vec<u8>,
    big: bool,
    check: Check,
}

impl Write {
    fn u16(&mut self, v: u16) {
        self.out.extend(if self.big { v.to_be_bytes() } else { v.to_le_bytes() });
    }

    fn u32(&mut self, v: u32) {
        self.out.extend(if self.big { v.to_be_bytes() } else { v.to_le_bytes() });
    }

    fn u64(&mut self, v: u64) {
        self.out.extend(if self.big { v.to_be_bytes() } else { v.to_le_bytes() });
    }

    fn kind(&mut self, kind: u8) {
        let check = self.check.of(kind);
        self.out.extend([kind, check]);
    }

    fn string(&mut self, s: &str) -> Result<()> {
        let units = utf16_bytes(s);
        self.u32(u32::try_from(units.len() / 2)?);
        self.out.extend(units);
        Ok(())
    }

    fn value(&mut self, v: &Value) -> Result<()> {
        match v {
            Value::Void => self.kind(0),
            Value::Null => self.kind(1),
            Value::Str(s) => {
                self.kind(2);
                self.string(s)?;
            }
            Value::Array(a) => {
                self.kind(3);
                self.u32(u32::try_from(a.len())?);
                for c in a {
                    self.out.push(u8::try_from(*c)?);
                }
            }
            Value::Int(n, _) => {
                self.kind(4);
                self.u64(n.cast_unsigned());
            }
            Value::Double(f) => {
                self.kind(5);
                self.u64(f.to_bits());
            }
            Value::List(l) => {
                self.kind(0x81);
                self.u32(u32::try_from(l.len())?);
                l.iter().try_for_each(|v| self.value(v))?;
            }
            Value::Dict(d) => {
                self.kind(0xC1);
                self.u32(u32::try_from(d.len())?);
                for (k, v) in d {
                    self.string(k)?;
                    self.value(v)?;
                }
            }
            _ => bail!(
                "{}",
                tr!(
                    "数据包里只能有 void、null、字串、整数、双精度、字节（array）、列表、字典",
                    "a data pack holds only void, null, strings, integers, doubles, bytes (array), lists and dictionaries"
                )
            ),
        }
        Ok(())
    }
}

impl Pack {
    /// `outer`：游戏另外给的 IV（多数没有），有就代替文件里的。
    pub fn parse(b: &[u8], outer: &[u8]) -> Result<Self> {
        ensure!(is_datapack(b), "{}", tr!("不是数据包", "not a data pack"));
        let big_endian = b.get(3) == Some(&b'\\');
        let bad = || tr!("数据包的头不完整", "truncated data pack header").to_owned();
        let short = |at: usize| -> Result<u16> {
            let w: [u8; 2] = *b.get(at..).and_then(|x| x.first_chunk()).with_context(bad)?;
            Ok(if big_endian { u16::from_be_bytes(w) } else { u16::from_le_bytes(w) })
        };
        let seed: [u8; 4] = *b.get(8..).and_then(|x| x.first_chunk()).with_context(bad)?;
        let seed = if big_endian { u32::from_be_bytes(seed) } else { u32::from_le_bytes(seed) };
        let (crypt, end) = (short(12)?, 16 + usize::from(short(14)?));
        let iv = b.get(16..end).with_context(bad)?;
        let header = Header { big_endian, lz4: b.get(4) == Some(&b'4'), crypt, seed, iv: iv.to_vec() };
        let mut body = b.get(end..).unwrap_or_default().to_vec();
        if crypt != 0 {
            Stream::new(crypt, seed, if outer.is_empty() { iv } else { outer })?.apply(&mut body);
        }
        if header.lz4 {
            body = Self::unpack(&body)?;
        }
        let mut r = Read { r: Reader::new(&body), big: big_endian, check: Check::new(seed) };
        let value = r.value(0)?;
        let end = r.u32()?;
        ensure!(r.check.end() == end, "{}", tr!("数据包末尾的校验不对", "data pack checksum mismatch"));
        Ok(Self { header, value })
    }

    /// LZ4 的各块：长度 u16、数据，到文件尾或者长度 0。
    fn unpack(b: &[u8]) -> Result<Vec<u8>> {
        let bad = || tr!("数据包的 LZ4 不对（密钥不对，或者文件已损坏）", "bad LZ4 in data pack (wrong key or damaged file)").to_owned();
        let (mut out, mut rest) = (Vec::new(), b);
        while let Some((n, after)) = rest.split_first_chunk::<2>() {
            let n = usize::from(u16::from_le_bytes(*n));
            if n == 0 {
                break;
            }
            let (block, after) = after.split_at_checked(n).with_context(bad)?;
            unlz4(block, &mut out).with_context(bad)?;
            rest = after;
        }
        Ok(out)
    }

    pub fn build(&self, outer: &[u8]) -> Result<Vec<u8>> {
        let h = &self.header;
        let mut w = Write { out: Vec::new(), big: h.big_endian, check: Check::new(h.seed) };
        w.value(&self.value)?;
        let end = w.check.end();
        w.u32(end);
        let mut body = std::mem::take(&mut w.out);
        if h.lz4 {
            let mut packed = Vec::new();
            for c in body.chunks(BLOCK) {
                let c = lz4(c);
                packed.extend(u16::try_from(c.len())?.to_le_bytes());
                packed.extend(c);
            }
            body = packed;
        }
        if h.crypt != 0 {
            Stream::new(h.crypt, h.seed, if outer.is_empty() { &h.iv } else { outer })?.apply(&mut body);
        }
        w.out.extend(if h.big_endian { b"TJS\\" } else { b"TJS/" });
        w.out.push(if h.lz4 { b'4' } else { b'n' });
        w.out.extend(b"s0\0");
        w.u32(h.seed);
        w.u16(h.crypt);
        w.u16(u16::try_from(h.iv.len())?);
        w.out.extend(&h.iv);
        w.out.extend(body);
        Ok(w.out)
    }

    pub fn to_text(&self) -> String {
        let h = &self.header;
        let (order, pack) = (if h.big_endian { "big" } else { "little" }, if h.lz4 { "lz4" } else { "none" });
        format!("{TEXT_HEAD} endian={order} compress={pack} crypt={} seed=0x{:08X} iv={}\n{}\n", h.crypt, h.seed, hex(&h.iv), self.value.to_text())
    }

    pub fn from_text(text: &str) -> Result<Self> {
        let text = text.trim_start_matches('\u{FEFF}');
        let (head, body) = text.split_once('\n').filter(|x| x.0.starts_with(TEXT_HEAD)).with_context(|| {
            tr!("不是数据包的文本形式（第一行应当以 #datapack 开头）", "not data pack text (the first line should start with #datapack)").to_owned()
        })?;
        let bad = |k: &str| trf!("第一行的 {k} 不对", "bad {k} in the first line");
        let get = |k: &str| head.split_whitespace().find_map(|w| w.strip_prefix(k)?.strip_prefix('=')).with_context(|| bad(k));
        let unhex = |s: &str| (0..s.len().div_ceil(2)).map(|i| u8::from_str_radix(s.get(i * 2..i * 2 + 2)?, 16).ok()).collect::<Option<Vec<u8>>>();
        let pick = |k: &str, yes: &str, no: &str| {
            let v = get(k)?;
            ensure!(v == yes || v == no, "{}", bad(k));
            Ok(v == yes)
        };
        let seed = get("seed")?.strip_prefix("0x").and_then(|v| u32::from_str_radix(v, 16).ok());
        let header = Header {
            big_endian: pick("endian", "big", "little")?,
            lz4: pick("compress", "lz4", "none")?,
            crypt: get("crypt")?.parse().ok().with_context(|| bad("crypt"))?,
            seed: seed.with_context(|| bad("seed"))?,
            iv: unhex(get("iv")?).with_context(|| bad("iv"))?,
        };
        Ok(Self { header, value: Value::from_text(body)? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_and_streams() {
        assert_eq!((xxh32(b"", 0), xxh32(b"a", 0)), (0x02CC_5D05, 0x550D_7456));
        assert_eq!(xxh32(b"Nobody inspects the spammish repetition", 0), 0xE229_3B2F);
        let mut a = [0u8; 2000];
        Stream::new(1, 5, b"iv").unwrap().apply(&mut a);
        // 分几次用也一样。
        let mut b = [0u8; 2000];
        let mut s = Stream::new(1, 5, b"iv").unwrap();
        b.chunks_mut(77).for_each(|c| s.apply(c));
        assert!(a == b && a[..64] != a[1024..1088] && Stream::new(7, 0, b"").is_err());
    }

    #[test]
    fn lz4_round_trip() {
        for n in [0usize, 1, 5, 12, 13, 64, 300, 4096] {
            for m in [1usize, 3, 7, 251] {
                let b: Vec<u8> = (0..n).map(|i| (i * i / 7 % m) as u8).collect();
                let mut out = Vec::new();
                unlz4(&lz4(&b), &mut out).unwrap();
                assert_eq!(out, b);
            }
        }
        let mut out = Vec::new();
        assert!(unlz4(&[0x10], &mut out).is_none() && unlz4(&[0x00, 5, 0, 0], &mut out).is_none());
    }

    #[test]
    fn packs_round_trip() {
        let value = Value::from_text("{\"幅\": 1280, s: \"立絵\", list: [void, null, -5, 0.5d, array [1, 2, 255]], empty: {}}").unwrap();
        for crypt in 0..=6 {
            for (big_endian, lz4, iv) in [(false, true, vec![]), (true, false, vec![1, 2, 3]), (false, false, vec![9; 40])] {
                let p = Pack { header: Header { big_endian, lz4, crypt, seed: 0x7CC5_404C, iv }, value: value.clone() };
                let b = p.build(b"").unwrap();
                assert!(is_datapack(&b));
                assert_eq!(Pack::parse(&b, b"").unwrap(), p);
                assert_eq!(Pack::from_text(&p.to_text()).unwrap(), p);
                assert!(crypt == 0 || Pack::parse(&b, b"other").is_err());
                assert!(Pack::parse(&b[..b.len() - 3], b"").is_err());
            }
        }
        assert!(Pack::from_text("#datapack endian=x\n1").is_err() && Pack::parse(b"TJS2100\0", b"").is_err());
    }
}
