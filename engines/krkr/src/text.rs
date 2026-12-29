//! 引擎的文本文件（`.ks`、`.tjs`、`.txt`、`.csv`……）：编码和混淆。
//!
//! - `FE FE`、模式字节、`FF FE`、内容：模式 0 是低字节异或进高字节、模式 1 是相邻位互换（都逐个 UTF-16 码元），
//!   模式 2 是 zlib（存长、原长、压缩流）。
//! - `FF FE` 是 UTF-16LE，`EF BB BF` 是 UTF-8。
//! - 没有记号的按引擎自己的读取编码（[`engine_encoding`]），也可以指定；不知道时在 cp932、UTF-8 里严格地试，唯一解得开才认。
//!
//! 解不出来的字节写成 `{\xHH…}`（[`vnab_core::encoding`] 的写法），换行原样，所以没改的文本写回逐字节相同
//! （模式 2 的压缩流除外）。参考引擎源码 TextStream.cpp 和 vnlens 的 `vnlens-script/src/krkr/text.rs`（MIT）。

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::{self, Codepage};

use crate::io::{Reader, deflate, hex, inflate, utf16_bytes};

const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";
const UTF16_BOM: &[u8] = b"\xFF\xFE";

/// 解压后的文本大到这个程度就是坏数据。
const LIMIT: u64 = 1 << 30;

/// 文件是怎么存的。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 没有记号，按某个编码存。
    Plain(Codepage),
    /// `EF BB BF`。
    Utf8,
    /// `FF FE`。
    Utf16,
    /// `FE FE`，模式 0（按码元的低字节异或）或 1（相邻的位互换）。
    Cipher(u8),
    /// `FE FE`，模式 2（zlib）。`bom`：压缩的内容里还有一个 `FF FE`。
    Zlib { bom: bool },
}

impl Kind {
    /// 信息行的“编码”：内容的字符编码（`FE FE` 开头的里面都是 UTF-16LE）。
    pub fn encoding(self) -> String {
        match self {
            Kind::Plain(cp) => cp.name().to_owned(),
            Kind::Utf8 => "UTF-8 BOM".to_owned(),
            Kind::Utf16 => "UTF-16LE BOM".to_owned(),
            Kind::Cipher(_) | Kind::Zlib { .. } => "UTF-16LE".to_owned(),
        }
    }

    /// 信息行的“混淆”：引擎 TextStream.cpp 里 `FE FE` 后面那个字节选的变换的真实算法（[`open`]）。
    pub fn scramble(self) -> &'static str {
        match self {
            // 模式 0：码元 w ≥ 0x20 时 w ^ ((w & 0xFE) << 8) ^ 1，即低字节（去掉最低位）异或进高字节、最低位取反。
            Kind::Cipher(0) => tr!("低字节异或进高字节（FE FE 0）", "low byte XORed into the high byte (FE FE 0)"),
            // 模式 1：每个码元相邻的两位互换（0xAAAA、0x5555 两组位对调）。
            Kind::Cipher(_) => tr!("相邻位互换（FE FE 1）", "adjacent bits swapped (FE FE 1)"),
            _ => "",
        }
    }

    /// 信息行的“压缩”。模式 2：u64 压缩后的长、u64 原长、zlib 流。
    pub fn compression(self) -> &'static str {
        match self {
            Kind::Zlib { .. } => "zlib（FE FE 2）",
            _ => "",
        }
    }
}

/// 解出来的文本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    pub text: String,
    pub kind: Kind,
    /// 按给定的编码有解不出的字节（写成了 `{\xHH}`）。
    pub lossy: bool,
}

/// `FE FE` 开头的模式。
fn mode(b: &[u8]) -> Option<u8> {
    match *b {
        [0xFE, 0xFE, m @ 0..=2, 0xFF, 0xFE, ..] => Some(m),
        _ => None,
    }
}

/// 嗅探无 BOM 的 UTF-16LE 纯文本（如 KiriKiri `hwexcept.log`）：偶数长度、不含 NUL 码元、开头码元中 ASCII 可见/空白字符占比 ≥ 75%。
#[must_use]
pub fn is_bomless_utf16le(b: &[u8]) -> bool {
    let check_len = b.len().min(64) & !1;
    if check_len < 8 {
        return false;
    }
    let pairs = b[..check_len].as_chunks::<2>().0;
    let mut ascii_ok = 0usize;
    for &[lo, hi] in pairs {
        if lo == 0 && hi == 0 {
            return false;
        }
        if hi == 0 && (matches!(lo, b'\t' | b'\n' | b'\r') || (0x20..=0x7E).contains(&lo)) {
            ascii_ok += 1;
        } else if hi == 0 {
            return false;
        }
    }
    ascii_ok * 4 >= pairs.len() * 3
}

/// 有记号的文本（`FE FE` 模式、UTF-16LE / UTF-8 BOM、或无 BOM UTF-16LE 文本）。没有记号的文本按扩展名认（[`TEXT_EXTENSIONS`]）。
pub fn is_text(head: &[u8]) -> bool {
    mode(head).is_some() || head.starts_with(UTF16_BOM) || head.starts_with(UTF8_BOM) || is_bomless_utf16le(head)
}

/// 引擎和 KAG 当文本读的扩展名（没有记号的文本只认这些）：剧本 `.ks`（KAGParser）、脚本 `.tjs`（Scripts.execStorage）、
/// 脚本里用 `Array.load`、`Dictionary` 读的表和定义（`.txt`、`.csv`、`.ini`、`.func`、`.json`）、KAG 的动画、立绘、声音的附属定义
/// （`.asd`、`.pos`、`.stand`、`.sinfo`、`.sli`、`.dref`），以及引擎签名 `.sig` 与控制台/异常日志 `.log`。
pub const TEXT_EXTENSIONS: &[&str] = &[
    "ks", "tjs", "txt", "csv", "ini", "cf", "cfu", "kep", "func", "json", "asd", "anm", "pos", "stand", "mstand", "sinfo", "stage", "sli", "dref", "sig", "log",
];

/// 吉里吉里 Z 的 exe 里两种读取编码的写法（TextStream.cpp：`DefaultReadEncoding`，只认这两种，别的报 Unsupported）。
const READ_ENCODINGS: [(&str, Codepage); 2] = [("Shift_JIS", Codepage::Cp932), ("UTF-8", Codepage::Utf8)];

const ENCODING_CACHE_MAGIC: &[u8] = b"VENC0003";

/// 静态识别到的 KiriKiri 引擎代际。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum EngineVariant {
    Krkr2,
    KrkrZ,
}

/// 引擎自己的读取编码（没有记号的文本），见 [`engine_profile`]。
pub fn engine_encoding(root: &std::path::Path) -> Result<Option<Codepage>> {
    engine_profile(root).map(|(cp, _)| cp)
}

/// 同时探测引擎读取编码与代际（KiriKiri 2 / KiriKiri Z），结果缓存在本地分析缓存池中：
/// - 引擎设置（游戏目录里的 `.cf` / `.cfu`）写了 `readencoding` 的优先采用其编码，并可直接确认属 KiriKiri Z；
/// - 吉里吉里 Z（exe 含 `-readencoding` 选项）：读取 `DefaultReadEncoding` 初值，并标记 [`EngineVariant::KrkrZ`]；
/// - 吉里吉里 2（匹配引擎特征但无 `-readencoding`）：默认 cp932，标记 [`EngineVariant::Krkr2`]。
///
/// 找不到引擎的 exe 时编码为 None（文本解码时逐个试解）。几个引擎 exe 的编码不一致报错。
pub fn engine_profile(root: &std::path::Path) -> Result<(Option<Codepage>, Option<EngineVariant>)> {
    let mut entries: Vec<std::path::PathBuf> =
        std::fs::read_dir(root).with_context(|| trf!("无法读取 {}", "cannot read {}", root.display()))?.map(|e| Ok(e?.path())).collect::<Result<_>>()?;
    entries.sort();
    let mut stamp = vnab_core::cache::Stamp::new("krkr-encoding", 3);
    stamp.path(root);
    for p in &entries {
        if p.is_file() && matches!(crate::game::ext_of(&p.to_string_lossy()).as_str(), "cf" | "cfu" | "exe") {
            stamp.file(p);
        }
    }
    let cache_key = stamp.finish_hex();
    let scope = vnab_core::cache::Scope::engine("krkr", vnab_core::cache::kind::ANALYSIS);
    if let Some(raw) = vnab_core::cache::read_bytes(scope, &cache_key, ENCODING_CACHE_MAGIC)
        && let Ok((cached_cp, cached_var)) = rmp_serde::from_slice::<(Option<String>, Option<EngineVariant>)>(&raw)
    {
        let cp = match cached_cp {
            None => None,
            Some(name) => Some(Codepage::parse(&name)?),
        };
        return Ok((cp, cached_var));
    }
    let write_cache = |cp: Option<Codepage>, var: Option<EngineVariant>| {
        let wire = (cp.map(|c| c.name().to_owned()), var);
        if let Ok(encoded) = rmp_serde::to_vec(&wire) {
            let _ = vnab_core::cache::write_bytes_for(scope, &cache_key, ENCODING_CACHE_MAGIC, &encoded, root);
        }
    };
    // 引擎设置：`.cfu`（用户覆盖）优先于 `.cf`；同一后缀按文件名排序保持确定性。
    let mut cf_cp: Option<Codepage> = None;
    for want in ["cf", "cfu"] {
        for p in &entries {
            if !p.is_file() || crate::game::ext_of(&p.to_string_lossy()) != want {
                continue;
            }
            let t = String::from_utf8_lossy(&crate::fsx::read(p)?).into_owned();
            if let Some(v) = crate::save::setting(&t, "readencoding") {
                let cp = READ_ENCODINGS
                    .iter()
                    .find(|(n, _)| n.eq_ignore_ascii_case(&v))
                    .map(|x| x.1)
                    .with_context(|| trf!("{}：readencoding={v} 引擎不支持", "{}: readencoding={v} is not supported by the engine", p.display()))?;
                cf_cp = Some(cp);
            }
        }
    }
    if cf_cp.is_some() {
        write_cache(cf_cp, Some(EngineVariant::KrkrZ));
        return Ok((cf_cp, Some(EngineVariant::KrkrZ)));
    }
    let mut found: Vec<(String, Codepage, EngineVariant)> = Vec::new();
    for p in &entries {
        if !p.is_file() || crate::game::ext_of(&p.to_string_lossy()) != "exe" {
            continue;
        }
        // 只映射并读取 PE 本体段，避免整文件读入数 GB 自解压封包 exe。
        let Some(b) = crate::pe::read_pe(p)? else { continue };
        let Some(image) = crate::pe::Image::parse(&b) else { continue };
        // 引擎本体：和识别引擎用的 PE 证据一样（engine.rs）。
        let engine = vnab_core::pe::PeImage::parse(b.clone())?.is_some_and(|pe| vnab_core::engine::Engine::pe_evidence(&crate::engine::KrkrEngine, &pe));
        if !engine {
            continue;
        }
        let (cp, variant) = if let Some(res139) = image.resource(crate::pe::Id::Name("TEXT"), crate::pe::Id::Number(139))
            && let text139 = String::from_utf8_lossy(res139.strip_suffix(&[0]).unwrap_or(res139))
            && let Some(v) = crate::save::setting(&text139, "readencoding").filter(|s| !s.is_empty())
        {
            // KrKrZ 内嵌配置资源 `TEXT/139`（embedded.cf）显式覆盖编译期 `DefaultReadEncoding`。
            let cp = READ_ENCODINGS.iter().find(|(n, _)| n.eq_ignore_ascii_case(&v)).map(|x| x.1).with_context(|| {
                trf!("{}：内嵌配置 readencoding={v} 引擎不支持", "{}: embedded readencoding={v} is not supported by the engine", p.display())
            })?;
            (cp, EngineVariant::KrkrZ)
        } else if image.has(&utf16_bytes("-readencoding\0")) {
            let initialized = |s: &str| {
                let lit = utf16_bytes(&format!("{s}\0"));
                image.sections.iter().any(|sec| {
                    crate::pe::find_all(image.data(sec), &lit).any(|at| {
                        let va = image.base + u64::from(sec.va) + at as u64;
                        let Ok(va) = u32::try_from(va) else { return false };
                        let mut code = vec![0x6A, 0xFF, 0x68];
                        code.extend(va.to_le_bytes());
                        image.code().any(|(_, c)| crate::pe::find(c, &code).is_some())
                    })
                })
            };
            if initialized(READ_ENCODINGS[0].0) {
                (Codepage::Cp932, EngineVariant::KrkrZ)
            } else if initialized(READ_ENCODINGS[1].0) {
                (Codepage::Utf8, EngineVariant::KrkrZ)
            } else {
                bail!("{}", trf!("{}：找不到读取编码的初值，用 --encoding 指定", "{}: the default read encoding was not found; use --encoding", p.display()))
            }
        } else {
            (Codepage::Cp932, EngineVariant::Krkr2)
        };
        found.push((crate::game::file_name(p), cp, variant));
    }
    let variant = if found.iter().any(|x| x.2 == EngineVariant::KrkrZ) {
        Some(EngineVariant::KrkrZ)
    } else if found.iter().any(|x| x.2 == EngineVariant::Krkr2) {
        Some(EngineVariant::Krkr2)
    } else {
        None
    };
    let result = match found.as_slice() {
        [] => None,
        [first, rest @ ..] if rest.iter().all(|x| x.1 == first.1) => Some(first.1),
        _ => bail!(
            "{}",
            trf!(
                "游戏目录里几个引擎 exe 的读取编码不一样（{}），用 --encoding 指定",
                "the engine executables disagree on the read encoding ({}); use --encoding",
                found.iter().map(|(n, c, _)| format!("{n}: {}", c.name())).collect::<Vec<_>>().join("、")
            )
        ),
    };
    write_cache(result, variant);
    Ok((result, variant))
}

/// 模式 0、1 的解密（都是自己的逆，除了 [`seal`] 里说的）。
fn open(m: u8, w: u16) -> u16 {
    match m {
        0 if w >= 0x20 => w ^ ((w & 0xFE) << 8) ^ 1,
        1 => ((w & 0xAAAA) >> 1) | ((w & 0x5555) << 1),
        _ => w,
    }
}

/// 模式 0、1 的加密。模式 0 有些字（U+0404 等，高低字节差不多相同的）变换后落到控制字符里，引擎读不回来：None。
fn seal(m: u8, w: u16) -> Option<u16> {
    let c = open(m, w);
    (open(m, c) == w).then_some(c)
}

fn words(b: &[u8], f: impl Fn(u16) -> u16) -> Vec<u8> {
    let (pairs, odd) = b.as_chunks::<2>();
    let mut out: Vec<u8> = pairs.iter().flat_map(|p| f(u16::from_le_bytes(*p)).to_le_bytes()).collect();
    out.extend_from_slice(odd);
    out
}

/// UTF-16LE → 文本；单个的代理、末尾的半个码元、文本里原有的 `{\x` 写成转义。
fn from_utf16(b: &[u8]) -> String {
    let (pairs, odd) = b.as_chunks::<2>();
    let units: Vec<u16> = pairs.iter().map(|p| u16::from_le_bytes(*p)).collect();
    let mut out = String::with_capacity(b.len());
    let mut at = 0;
    for c in char::decode_utf16(units.iter().copied()) {
        let literal = units.get(at..at + 3).is_some_and(|u| u == [0x7B, 0x5C, 0x78]);
        match c {
            Ok(c) if !literal => out.push(c),
            c => {
                let unit = c.map_or_else(|e| e.unpaired_surrogate(), |_| 0x7B);
                out.push_str(&format!("{{\\x{}}}", hex(&unit.to_le_bytes())));
            }
        }
        at += c_len(units.get(at..).unwrap_or_default());
    }
    if !odd.is_empty() {
        out.push_str(&format!("{{\\x{}}}", hex(odd)));
    }
    out
}

/// 开头一个字占几个码元。
fn c_len(u: &[u16]) -> usize {
    match u {
        [0xD800..=0xDBFF, 0xDC00..=0xDFFF, ..] => 2,
        _ => 1,
    }
}

/// 解出文本。`cp` 是没有记号的文件的编码：用户指定的或引擎自己的（[`engine_encoding`]）；
/// None（不知道引擎的读取编码）时在引擎认得的两种（cp932、UTF-8）里逐个严格地试，唯一解得开才认，否则报错要求指定。
/// 按给定的编码有解不出的字节时照样无损地解（`{\xHH}`），`lossy` 记下来：导出时报出来，写回时报错。
pub fn decode(bytes: &[u8], cp: Option<Codepage>) -> Result<Text> {
    let whole = |text, kind| Ok(Text { text, kind, lossy: false });
    if let Some(m) = mode(bytes) {
        let body = bytes.get(5..).unwrap_or_default();
        if m == 2 {
            let b = unzip(body)?;
            let bom = b.starts_with(UTF16_BOM);
            let content = if bom { b.get(2..).unwrap_or_default() } else { &b };
            return whole(from_utf16(content), Kind::Zlib { bom });
        }
        let plain = words(body, |w| open(m, w));
        // 模式 0 的密文里有引擎自己也写不出来的码元时，写不回原样。
        ensure!(scramble(&plain, m)? == body, "{}", tr!("混淆文本里有写不回去的字", "the scrambled text has characters that cannot be written back"));
        return whole(from_utf16(&plain), Kind::Cipher(m));
    }
    ensure!(!bytes.starts_with(&[0xFE, 0xFE]), "{}", trf!("未知的混淆文本（模式 {}）", "unknown scrambled text (mode {})", bytes.get(2).copied().unwrap_or(0)));
    if let Some(b) = bytes.strip_prefix(UTF16_BOM) {
        return whole(from_utf16(b), Kind::Utf16);
    }
    if let Some(b) = bytes.strip_prefix(UTF8_BOM) {
        return Ok(Text { text: encoding::decode(b, Codepage::Utf8), kind: Kind::Utf8, lossy: !encoding::clean(b, Codepage::Utf8) });
    }
    if bytes.len().is_multiple_of(2) && is_bomless_utf16le(bytes) {
        return Ok(Text {
            text: from_utf16(bytes),
            kind: Kind::Plain(Codepage::Utf16Le),
            lossy: char::decode_utf16(bytes.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes(*p))).any(|c| c.is_err()),
        });
    }
    let cp = match cp {
        Some(cp) => cp,
        None => encoding::probe(&[bytes], &[Codepage::Cp932, Codepage::Utf8], |_| true)?,
    };
    if cp == Codepage::Utf16Le {
        return Ok(Text {
            text: from_utf16(bytes),
            kind: Kind::Plain(cp),
            lossy: !bytes.len().is_multiple_of(2) || char::decode_utf16(bytes.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes(*p))).any(|c| c.is_err()),
        });
    }
    Ok(Text { text: encoding::decode(bytes, cp), kind: Kind::Plain(cp), lossy: !encoding::clean(bytes, cp) })
}

/// 解出来的文本有解不出的字节时的说明。
pub fn lossy_note(t: &Text) -> String {
    let cp = match t.kind {
        Kind::Plain(cp) => cp.name(),
        _ => "UTF-8",
    };
    trf!("存在无法解码的字节：不是 {cp}，用 --encoding 指定读取编码", "has undecodable bytes: not {cp}; give the read encoding with --encoding")
}

fn unzip(b: &[u8]) -> Result<Vec<u8>> {
    let mut r = Reader::new(b);
    let (stored, size) = (r.u64()?, r.u64()?);
    ensure!(
        stored == r.remaining() as u64 && size <= LIMIT,
        "{}",
        trf!("压缩文本的长度不对（{stored}，实有 {}）", "wrong compressed text length ({stored}, got {})", r.remaining())
    );
    inflate(r.rest(), usize::try_from(size)?)
}

fn scramble(plain: &[u8], m: u8) -> Result<Vec<u8>> {
    let bad = plain.as_chunks::<2>().0.iter().map(|p| u16::from_le_bytes(*p)).find(|&w| seal(m, w).is_none());
    if let Some(w) = bad {
        let c = char::from_u32(u32::from(w)).map(String::from).unwrap_or_default();
        bail!(
            "{}",
            trf!("混淆文本里不能用“{c}”（U+{w:04X}），引擎读不回来", "\"{c}\" (U+{w:04X}) cannot be used in scrambled text: the engine cannot read it back")
        );
    }
    Ok(words(plain, |w| open(m, w)))
}

fn join(head: &[u8], body: &[u8]) -> Vec<u8> {
    [head, body].concat()
}

/// 编回文件。`cp` 是写回的编码（None 是原来的）；有记号的文件引擎按记号读，不受它影响。
/// 没有记号的换成 UTF-16、UTF-8 时补上记号，引擎才认得。
pub fn encode(text: &str, kind: Kind, cp: Option<Codepage>) -> Result<Vec<u8>> {
    let unicode = || {
        // 只有转义和不成对的码元要一段段编。
        if text.contains("{\\x") { encoding::encode(text, Codepage::Utf16Le) } else { Ok(utf16_bytes(text)) }
    };
    Ok(match kind {
        Kind::Plain(from) => {
            let to = cp.unwrap_or(from);
            let b = encoding::encode(&encoding::recode(text, from, to)?, to)?;
            match to {
                _ if to == from => b,
                Codepage::Utf16Le => join(UTF16_BOM, &b),
                Codepage::Utf8 if !b.is_ascii() => join(UTF8_BOM, &b),
                _ => b,
            }
        }
        Kind::Utf8 => join(UTF8_BOM, &encoding::encode(text, Codepage::Utf8)?),
        Kind::Utf16 => join(UTF16_BOM, &unicode()?),
        Kind::Cipher(m) => join(&[0xFE, 0xFE, m, 0xFF, 0xFE], &scramble(&unicode()?, m)?),
        Kind::Zlib { bom } => {
            let b = unicode()?;
            let b = if bom { join(UTF16_BOM, &b) } else { b };
            let packed = deflate(&b).context(tr!("文本压缩失败", "cannot compress the text"))?;
            let mut out = vec![0xFE, 0xFE, 2, 0xFF, 0xFE];
            out.extend((packed.len() as u64).to_le_bytes());
            out.extend((b.len() as u64).to_le_bytes());
            out.extend(packed);
            out
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn back(b: &[u8]) -> Text {
        let t = decode(b, None).unwrap();
        assert_eq!(encode(&t.text, t.kind, None).unwrap(), b, "{:?}", t.kind);
        t
    }

    #[test]
    fn every_kind() {
        let s = "*start|シナリオ\r\n「こんにちは」𠮷[p]\r\n\t;end\n";
        let u = utf16_bytes(s);
        for (kind, head) in
            [(Kind::Utf16, vec![0xFF, 0xFE]), (Kind::Cipher(0), vec![0xFE, 0xFE, 0, 0xFF, 0xFE]), (Kind::Cipher(1), vec![0xFE, 0xFE, 1, 0xFF, 0xFE])]
        {
            let b = encode(s, kind, Some(Codepage::Gbk)).unwrap();
            assert!(b.starts_with(&head) && is_text(&b[..7]));
            assert_eq!(b[head.len()..] == u, kind == Kind::Utf16);
            assert_eq!(back(&b), Text { text: s.into(), kind, lossy: false });
        }
        for bom in [false, true] {
            let b = encode(s, Kind::Zlib { bom }, None).unwrap();
            assert_eq!(back(&b), Text { text: s.into(), kind: Kind::Zlib { bom }, lossy: false });
            assert!(decode(&b[..b.len() - 1], None).is_err());
        }
        assert_eq!(back(&join(UTF8_BOM, s.as_bytes())).kind, Kind::Utf8);
        assert_eq!(back(s.as_bytes()).kind, Kind::Plain(Codepage::Utf8));
        // 只有 ASCII：两种解出来一样，用第一种。
        assert_eq!(back(b"abc\n").kind, Kind::Plain(Codepage::Cp932));
        // 已知的密文：「あ」= 3042 → 模式 0 异或 4201，模式 1 相邻位互换。
        assert_eq!(decode(b"\xFE\xFE\x00\xFF\xFE\x43\x72", None).unwrap().text, "あ");
        assert_eq!(decode(b"\xFE\xFE\x01\xFF\xFE\x81\x30", None).unwrap().text, "あ");
        assert!(decode(b"\xFE\xFE\x05\xFF\xFE", None).is_err() && encode("Є", Kind::Cipher(0), None).is_err());
    }

    #[test]
    fn plain_encodings() {
        let sjis = b"\x83V\x83i\x83\x8a\x83I\r\n\x81u\x82\xb1\x81v\xfa\x40\r\n";
        let t = back(sjis);
        assert_eq!(t.kind, Kind::Plain(Codepage::Cp932));
        assert!(t.text.starts_with("シナリオ\r\n「こ」") && !t.lossy);
        let plain = "シナリオ";
        assert_eq!(encode(plain, t.kind, Some(Codepage::Utf16Le)).unwrap(), join(UTF16_BOM, &utf16_bytes(plain)));
        assert_eq!(encode(plain, t.kind, Some(Codepage::Utf8)).unwrap(), join(UTF8_BOM, plain.as_bytes()));
        assert!(encode("简体", t.kind, None).is_err());
        assert_eq!(decode(b"\xc4\xe3\xba\xc3", Some(Codepage::Gbk)).unwrap().text, "你好");
        // 不成对的代理、半个码元、原有的 `{\x`。
        let odd = back(b"\xFF\xFE\x00\xD8a\0{\0\\\0x\0}\0z");
        assert_eq!(odd.text, "{\\x00D8}a{\\x7B00}\\x}{\\x7A}");
        // 给定的编码解不开：照样无损，记下 lossy。
        let bad = decode(b"\x83V\xFF", Some(Codepage::Cp932)).unwrap();
        assert!(bad.lossy && !lossy_note(&bad).is_empty());
        assert_eq!(encode(&bad.text, bad.kind, None).unwrap(), b"\x83V\xFF");
        // 不知道编码时两种都解不开：报错要求指定。
        assert!(decode(b"\x83V\xFF", None).is_err());
    }

    #[test]
    fn sniffing() {
        // 没有记号的不看样子（按扩展名认）。
        assert!(!is_text("これは".as_bytes()) && !is_text(b"a=1\r\n"));
        assert!(is_text(b"\xFF\xFEa\0") && is_text(b"\xEF\xBB\xBFa") && is_text(b"\xFE\xFE\x02\xFF\xFE"));
        assert!(!is_text(b"") && !is_text(b"\x89PNG\r\n\x1a\n\0\0") && !is_text(b"OggS\0") && !is_text(b"TJS2100\0"));
        // 无 BOM 的 UTF-16LE 日志文本（如 hwexcept.log）能自动识别并解码。
        let log_utf16: Vec<u8> = "Exception 0xC0000005\r\nRegister EAX=00000000\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(is_bomless_utf16le(&log_utf16) && is_text(&log_utf16));
        let dec = decode(&log_utf16, Some(Codepage::Cp932)).unwrap();
        assert_eq!(dec.kind, Kind::Plain(Codepage::Utf16Le));
        assert!(dec.text.contains("Exception 0xC0000005"));
    }

    #[test]
    fn engine_settings_give_the_encoding() {
        let t = crate::samples::TempDir::new("enc");
        assert_eq!(engine_encoding(&t.0).unwrap(), None);
        // readencoding="UTF-8"（引擎设置的 \x 写法）。
        let cf = "readencoding=\"\\x55\\x54\\x46\\x2d\\x38\"\r\n";
        std::fs::write(t.0.join("game.cf"), cf).unwrap();
        assert_eq!(engine_encoding(&t.0).unwrap(), Some(Codepage::Utf8));
        std::fs::write(t.0.join("game.cf"), "readencoding=\"\\x45\\x55\\x43\"\r\n").unwrap();
        assert!(engine_encoding(&t.0).is_err());
    }
}
