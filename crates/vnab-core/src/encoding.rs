//! 所有引擎共享的文本编码模块：覆盖完整 encoding_rs 字符集（日/中/韩/西欧/中欧/西里尔/
//! 希腊/土耳其/希伯来/阿拉伯/波罗的海/越南/泰语/Mac/UTF-16 等），支持基于 `{\xHH…}` 的
//! 无损编解码、编码间转码，以及候选试探探测（[`probe`]）。
//!
//! 无损保证：逐字符解码；凡无法按原字节精确编回的内容（如 CP932 中 NEC/IBM 重复码位、
//! 非法字节）均记为十六进制原始字节转义，并在编码时原样还原，恒满足 `encode(decode(b)) == b`。
//!
//! 名称约定：反汇编文件头使用的六个常用编码沿用规范名（`cp932`、`gbk`、`gb18030`、`big5`、
//! `cp949`、`utf-8`）；解析时同时接受任意 WHATWG 标签（`shift_jis`、`euc-jp`、`windows-1251`、
//! `iso-8859-2`、`koi8-r` 等）与 Windows 代码页编号（`932`、`cp1252`、`65001`、`1200` 等）。

use anyhow::{Result, bail};
use encoding_rs::Encoding;

macro_rules! codepages {
    ($($variant:ident => $enc:ident, $name:literal, $cp:literal, $zh:literal, $en:literal;)*) => {
        /// 文本编码枚举。
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Codepage {
            $($variant,)*
        }

        impl Codepage {
            /// 全部支持的编码列表（按选择器展示顺序排列）。
            pub const ALL: &'static [Codepage] = &[$(Codepage::$variant,)*];

            /// 规范编码名（写入文件头，且可被 `parse` 解析）。
            #[must_use]
            pub fn name(self) -> &'static str {
                match self {
                    $(Codepage::$variant => $name,)*
                }
            }

            /// 对应的 Windows 代码页编号。
            #[must_use]
            pub fn windows_codepage(self) -> u32 {
                match self {
                    $(Codepage::$variant => $cp,)*
                }
            }

            /// 当前界面语言下的语种/文字说明。
            #[must_use]
            pub fn description(self) -> &'static str {
                match self {
                    $(Codepage::$variant => crate::tr!($zh, $en),)*
                }
            }

            fn encoding(self) -> &'static Encoding {
                match self {
                    $(Codepage::$variant => encoding_rs::$enc,)*
                }
            }
        }
    };
}

codepages! {
    Cp932 => SHIFT_JIS, "cp932", 932, "日文（Shift-JIS）", "Japanese (Shift-JIS)";
    EucJp => EUC_JP, "euc-jp", 51932, "日文（EUC-JP）", "Japanese (EUC-JP)";
    Iso2022Jp => ISO_2022_JP, "iso-2022-jp", 50220, "日文（JIS）", "Japanese (JIS)";
    Gbk => GBK, "gbk", 936, "简体中文（GBK）", "Simplified Chinese (GBK)";
    Gb18030 => GB18030, "gb18030", 54936, "简体中文（GB18030）", "Simplified Chinese (GB18030)";
    Big5 => BIG5, "big5", 950, "繁体中文（Big5）", "Traditional Chinese (Big5)";
    Cp949 => EUC_KR, "cp949", 949, "韩文（UHC / EUC-KR）", "Korean (UHC / EUC-KR)";
    Utf8 => UTF_8, "utf-8", 65001, "Unicode（UTF-8）", "Unicode (UTF-8)";
    Utf16Le => UTF_16LE, "utf-16le", 1200, "Unicode（UTF-16LE）", "Unicode (UTF-16LE)";
    Utf16Be => UTF_16BE, "utf-16be", 1201, "Unicode（UTF-16BE）", "Unicode (UTF-16BE)";
    Windows1252 => WINDOWS_1252, "windows-1252", 1252, "西欧（Windows）", "Western European (Windows)";
    Iso8859_15 => ISO_8859_15, "iso-8859-15", 28605, "西欧（ISO-8859-15）", "Western European (ISO-8859-15)";
    Macintosh => MACINTOSH, "macintosh", 10000, "西欧（Mac）", "Western European (Mac)";
    Windows1250 => WINDOWS_1250, "windows-1250", 1250, "中欧（Windows）", "Central European (Windows)";
    Iso8859_2 => ISO_8859_2, "iso-8859-2", 28592, "中欧（ISO-8859-2）", "Central European (ISO-8859-2)";
    Iso8859_16 => ISO_8859_16, "iso-8859-16", 28606, "东南欧（ISO-8859-16）", "South-Eastern European (ISO-8859-16)";
    Windows1251 => WINDOWS_1251, "windows-1251", 1251, "西里尔文（Windows）", "Cyrillic (Windows)";
    Koi8R => KOI8_R, "koi8-r", 20866, "西里尔文（KOI8-R）", "Cyrillic (KOI8-R)";
    Koi8U => KOI8_U, "koi8-u", 21866, "西里尔文（KOI8-U）", "Cyrillic (KOI8-U)";
    Iso8859_5 => ISO_8859_5, "iso-8859-5", 28595, "西里尔文（ISO-8859-5）", "Cyrillic (ISO-8859-5)";
    Ibm866 => IBM866, "ibm866", 866, "西里尔文（DOS 866）", "Cyrillic (DOS 866)";
    MacCyrillic => X_MAC_CYRILLIC, "x-mac-cyrillic", 10007, "西里尔文（Mac）", "Cyrillic (Mac)";
    Windows1253 => WINDOWS_1253, "windows-1253", 1253, "希腊文（Windows）", "Greek (Windows)";
    Iso8859_7 => ISO_8859_7, "iso-8859-7", 28597, "希腊文（ISO-8859-7）", "Greek (ISO-8859-7)";
    Windows1254 => WINDOWS_1254, "windows-1254", 1254, "土耳其文（Windows）", "Turkish (Windows)";
    Windows1255 => WINDOWS_1255, "windows-1255", 1255, "希伯来文（Windows）", "Hebrew (Windows)";
    Iso8859_8 => ISO_8859_8, "iso-8859-8", 28598, "希伯来文（ISO-8859-8 视觉序）", "Hebrew (ISO-8859-8 visual)";
    Iso8859_8I => ISO_8859_8_I, "iso-8859-8-i", 38598, "希伯来文（ISO-8859-8-I 逻辑序）", "Hebrew (ISO-8859-8-I logical)";
    Windows1256 => WINDOWS_1256, "windows-1256", 1256, "阿拉伯文（Windows）", "Arabic (Windows)";
    Iso8859_6 => ISO_8859_6, "iso-8859-6", 28596, "阿拉伯文（ISO-8859-6）", "Arabic (ISO-8859-6)";
    Windows1257 => WINDOWS_1257, "windows-1257", 1257, "波罗的海文（Windows）", "Baltic (Windows)";
    Iso8859_4 => ISO_8859_4, "iso-8859-4", 28594, "波罗的海文（ISO-8859-4）", "Baltic (ISO-8859-4)";
    Iso8859_13 => ISO_8859_13, "iso-8859-13", 28603, "波罗的海文（ISO-8859-13）", "Baltic (ISO-8859-13)";
    Iso8859_10 => ISO_8859_10, "iso-8859-10", 28600, "北欧（ISO-8859-10）", "Nordic (ISO-8859-10)";
    Iso8859_3 => ISO_8859_3, "iso-8859-3", 28593, "南欧（ISO-8859-3）", "South European (ISO-8859-3)";
    Iso8859_14 => ISO_8859_14, "iso-8859-14", 28604, "凯尔特文（ISO-8859-14）", "Celtic (ISO-8859-14)";
    Windows1258 => WINDOWS_1258, "windows-1258", 1258, "越南文（Windows）", "Vietnamese (Windows)";
    Windows874 => WINDOWS_874, "windows-874", 874, "泰文（Windows）", "Thai (Windows)";
}

impl std::fmt::Display for Codepage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Codepage {
    /// 解析编码名称：支持规范名、常用别名、WHATWG 标签与 Windows 代码页编号
    /// （`932`、`cp1251`、`windows-874`、`65001`、`1200` 等）。
    pub fn parse(name: &str) -> Result<Self> {
        let key = name.trim().to_ascii_lowercase().replace('_', "-");
        let alias = match key.as_str() {
            "cp932" | "sjis" | "shift-jis" | "shiftjis" | "windows-31j" | "ms932" => Some(Codepage::Cp932),
            "gb2312" | "cp936" | "ms936" => Some(Codepage::Gbk),
            "cp950" => Some(Codepage::Big5),
            "cp949" | "uhc" | "euckr" | "ms949" => Some(Codepage::Cp949),
            "utf8" => Some(Codepage::Utf8),
            "utf16" | "utf-16" | "utf16le" | "unicode" => Some(Codepage::Utf16Le),
            "utf16be" => Some(Codepage::Utf16Be),
            _ => None,
        };
        if let Some(cp) = alias.or_else(|| Codepage::ALL.iter().copied().find(|c| c.name() == key)) {
            return Ok(cp);
        }
        let number = key.strip_prefix("cp").or_else(|| key.strip_prefix("windows-")).or_else(|| key.strip_prefix("ibm")).unwrap_or(&key);
        if let Ok(n) = number.parse::<u32>()
            && let Some(cp) = Codepage::ALL.iter().copied().find(|c| c.windows_codepage() == n).or(match n {
                // WHATWG 映射为超集的 Windows 代码页。
                28591 | 1252 => Some(Codepage::Windows1252),
                20932 => Some(Codepage::EucJp),
                50221 | 50222 => Some(Codepage::Iso2022Jp),
                51949 => Some(Codepage::Cp949),
                _ => None,
            })
        {
            return Ok(cp);
        }
        if let Some(enc) = Encoding::for_label(key.as_bytes())
            && let Some(cp) = Codepage::ALL.iter().copied().find(|c| c.encoding() == enc)
        {
            return Ok(cp);
        }
        bail!(
            "{}",
            crate::trf!(
                "未知编码“{name}”（可用名称、WHATWG 标签或 Windows 代码页号，如 cp932、gbk、utf-8、windows-1252、936）",
                "unknown encoding \"{name}\" (use a name, a WHATWG label or a Windows code page number, e.g. cp932, gbk, utf-8, windows-1252, 936)"
            )
        )
    }

    /// 选择器展示标签，如 `cp932 — 日文（Shift-JIS）`。
    #[must_use]
    pub fn label(self) -> String {
        format!("{} — {}", self.name(), self.description())
    }

    fn utf16(self) -> Option<bool> {
        match self {
            Codepage::Utf16Le => Some(false),
            Codepage::Utf16Be => Some(true),
            _ => None,
        }
    }
}

const ESCAPE: &str = "{\\x";

fn unhex(text: &str) -> Result<Vec<u8>> {
    let digits: Vec<u8> = text.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if digits.is_empty() {
        bail!("{}", crate::tr!("转义里没有十六进制字节", "escape contains no hex bytes"));
    }
    if !digits.len().is_multiple_of(2) {
        bail!("{}", crate::trf!("十六进制串长度是奇数：{text}", "hex string has odd length: {text}"));
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        b'A'..=b'F' => Ok(c - b'A' + 10),
        _ => bail!("{}", crate::trf!("“{}”不是十六进制数字", "\"{}\" is not a hex digit", c as char)),
    };
    digits.chunks(2).map(|p| Ok((nibble(p[0])? << 4) | nibble(*p.get(1).unwrap_or(&b'0'))?)).collect()
}

fn escape(out: &mut String, raw: &[u8]) {
    use std::fmt::Write as _;
    out.push_str(ESCAPE);
    for b in raw {
        let _ = write!(out, "{b:02X}");
    }
    out.push('}');
}

/// 零堆分配试解单个候选字节切片：恰好无损解为单个字符时返回 `Some(c)`。
fn one_char(cp: Codepage, raw: &[u8]) -> Option<char> {
    let mut buf = [0u8; 8];
    let mut dec = cp.encoding().new_decoder_without_bom_handling();
    let (res, _, written) = dec.decode_to_utf8_without_replacement(raw, &mut buf, true);
    if !matches!(res, encoding_rs::DecoderResult::InputEmpty) {
        return None;
    }
    let s = std::str::from_utf8(&buf[..written]).ok()?;
    let mut chars = s.chars();
    let c = chars.next()?;
    chars.next().is_none().then_some(c)
}

/// 零分配获取 `bytes[at]` 起始的字符及其字节长度。
fn char_at(cp: Codepage, bytes: &[u8], at: usize) -> Option<(usize, char)> {
    // GBK 不含 4 字节序列：encoding_rs 的 GBK 解码器会按 GB18030 解出但无法编回，
    // 因此将其视作非法字节逐字节转义，而非单个转义字符。
    let longest = if cp == Codepage::Gbk { 2 } else { 4 };
    let max = longest.min(bytes.len() - at);
    (1..=max).find_map(|n| one_char(cp, &bytes[at..at + n]).map(|c| (n, c)))
}

/// 返回 `bytes[at]` 处起始字符的字节长度：取能解为单个字符的最短 1–4 字节切片
/// （无匹配时返回 0，表示非法字节）。
#[must_use]
pub fn char_len(cp: Codepage, bytes: &[u8], at: usize) -> usize {
    char_at(cp, bytes, at).map_or(0, |(n, _)| n)
}

/// 零分配判断字符 `c` 在编码 `cp` 下是否恰好编码为 `raw`。
fn encodes_to(c: char, cp: Codepage, raw: &[u8]) -> bool {
    let mut utf8 = [0u8; 4];
    let s = c.encode_utf8(&mut utf8);
    match cp.utf16() {
        Some(big) => {
            let mut u16s = [0u16; 2];
            let units = c.encode_utf16(&mut u16s);
            let mut out = [0u8; 4];
            for (i, u) in units.iter().enumerate() {
                let b = if big { u.to_be_bytes() } else { u.to_le_bytes() };
                out[i * 2] = b[0];
                out[i * 2 + 1] = b[1];
            }
            &out[..units.len() * 2] == raw
        }
        None if cp == Codepage::Utf8 => s.as_bytes() == raw,
        None => {
            let mut out = [0u8; 8];
            let mut enc = cp.encoding().new_encoder();
            let (res, _, written) = enc.encode_from_utf8_without_replacement(s, &mut out, true);
            matches!(res, encoding_rs::EncoderResult::InputEmpty) && &out[..written] == raw
        }
    }
}

/// 扫描从 `bytes[at]` 起始（`\x1b$B` 或 `\x1b(J`）并切回 ASCII（`\x1b(B`）的完整 ISO-2022-JP 转义块。
fn iso2022jp_shift_end(bytes: &[u8], at: usize) -> Option<usize> {
    enum State {
        Ascii,
        Jis208,
        Roman,
    }
    let mut i = at;
    let mut state = State::Ascii;
    let mut entered = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b == 0x1B {
            let esc = bytes.get(i..i + 3)?;
            match esc {
                b"\x1b$B" => {
                    state = State::Jis208;
                    entered = true;
                    i += 3;
                }
                b"\x1b(J" => {
                    state = State::Roman;
                    entered = true;
                    i += 3;
                }
                b"\x1b(B" if entered => return Some(i + 3),
                _ => return None,
            }
        } else {
            match state {
                State::Ascii => return None,
                State::Jis208 => {
                    let b2 = *bytes.get(i + 1)?;
                    if !(0x21..=0x7E).contains(&b) || !(0x21..=0x7E).contains(&b2) {
                        return None;
                    }
                    i += 2;
                }
                State::Roman => {
                    if !(0x20..=0x7E).contains(&b) {
                        return None;
                    }
                    i += 1;
                }
            }
        }
    }
    None
}

/// 有状态 ISO-2022-JP 的流式慢路径解码器，避免合法转义块被拆碎为单字节转义。
fn decode_iso2022jp(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    let mut at = 0;
    let mut prev_shifted = false;
    while at < bytes.len() {
        let b = bytes[at];
        if b == 0x1B {
            if let Some(end) = iso2022jp_shift_end(bytes, at) {
                let raw = &bytes[at..end];
                let (text, bad) = Codepage::Iso2022Jp.encoding().decode_without_bom_handling(raw);
                let literal_escape = text.ends_with('{') && decode_starts_with_x(bytes, end, Codepage::Iso2022Jp);
                if !prev_shifted && !bad && !text.contains(ESCAPE) && !literal_escape && encode_plain(&text, Codepage::Iso2022Jp).as_deref() == Some(raw) {
                    out.push_str(&text);
                    prev_shifted = true;
                } else {
                    escape(&mut out, raw);
                    prev_shifted = false;
                }
                at = end;
                continue;
            }
            escape(&mut out, &bytes[at..=at]);
            prev_shifted = false;
            at += 1;
            continue;
        }
        if b < 0x80 && b != 0x0E && b != 0x0F {
            let c = b as char;
            let literal_escape = c == '{' && decode_starts_with_x(bytes, at + 1, Codepage::Iso2022Jp);
            if !literal_escape {
                out.push(c);
            } else {
                escape(&mut out, &bytes[at..=at]);
            }
        } else {
            escape(&mut out, &bytes[at..=at]);
        }
        prev_shifted = false;
        at += 1;
    }
    out
}

/// 无损解码：凡无法解码或无法按原字节编回的内容均转为 `{\xHH…}` 转义；
/// 文本中字面出现的 `{\x` 也会同步转义。
#[must_use]
pub fn decode(bytes: &[u8], cp: Codepage) -> String {
    let (text, bad) = cp.encoding().decode_without_bom_handling(bytes);
    if !bad && !text.contains(ESCAPE) && encode_plain(&text, cp).is_some_and(|b| b == bytes) {
        return text.into_owned();
    }
    if cp == Codepage::Iso2022Jp {
        return decode_iso2022jp(bytes);
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    let mut at = 0;
    while at < bytes.len() {
        let Some((n, ch)) = char_at(cp, bytes, at) else {
            // 非法字节序列：仅转义首字节，后续字节（如 ASCII 换行符）独立继续解码。
            escape(&mut out, &bytes[at..=at]);
            at += 1;
            continue;
        };
        let raw = &bytes[at..at + n];
        let literal_escape = ch == '{' && decode_starts_with_x(bytes, at + n, cp);
        if !literal_escape && encodes_to(ch, cp, raw) {
            out.push(ch);
        } else {
            // 有效字符但无法编回原字节（重复码位），或字面 `{\x` 序列。
            escape(&mut out, raw);
        }
        at += n;
    }
    out
}

/// 判断 `bytes[at..]` 解码结果是否以 `\x` 开头。
fn decode_starts_with_x(bytes: &[u8], at: usize, cp: Codepage) -> bool {
    let tail = &bytes[at..(at + 8).min(bytes.len())];
    let (text, _) = cp.encoding().decode_without_bom_handling(tail);
    text.starts_with("\\x")
}

/// 零堆分配判断字符 `c` 能否在编码 `cp` 下表示。
fn can_encode_char(c: char, cp: Codepage) -> bool {
    if cp == Codepage::Utf8 || cp.utf16().is_some() {
        return true;
    }
    let mut utf8 = [0u8; 4];
    let s = c.encode_utf8(&mut utf8);
    let mut out = [0u8; 16];
    let mut enc = cp.encoding().new_encoder();
    let (res, _, _) = enc.encode_from_utf8_without_replacement(s, &mut out, true);
    matches!(res, encoding_rs::EncoderResult::InputEmpty)
}

/// 不处理转义的直接编码；存在无法表示的字符时返回 `None`。
#[must_use]
pub fn encode_plain(text: &str, cp: Codepage) -> Option<Vec<u8>> {
    match cp.utf16() {
        Some(big) => Some(text.encode_utf16().flat_map(|u| if big { u.to_be_bytes() } else { u.to_le_bytes() }).collect()),
        None if cp == Codepage::Utf8 => Some(text.as_bytes().to_vec()),
        None => {
            let (bytes, _, bad) = cp.encoding().encode(text);
            (!bad).then(|| bytes.into_owned())
        }
    }
}

/// 还原 `{\xHH…}` 转义的编码函数；若含目标编码无法表示的字符，则在错误中列出。
pub fn encode(text: &str, cp: Codepage) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut bad: Vec<char> = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let plain_end = rest.find(ESCAPE).unwrap_or(rest.len());
        let plain = &rest[..plain_end];
        match encode_plain(plain, cp) {
            Some(b) => out.extend(b),
            None => bad.extend(plain.chars().filter(|&c| !can_encode_char(c, cp))),
        }
        rest = &rest[plain_end..];
        if rest.is_empty() {
            break;
        }
        let Some(close) = rest.find('}') else {
            let head: String = rest.chars().take(16).collect();
            bail!("{}", crate::trf!("转义“{head}”缺少右花括号", "escape \"{head}\" is missing the closing brace"))
        };
        out.extend(unhex(&rest[ESCAPE.len()..close])?);
        rest = &rest[close + 1..];
    }
    if !bad.is_empty() {
        let mut seen = std::collections::HashSet::new();
        bad.retain(|c| seen.insert(*c));
        let list: String = bad.iter().take(20).collect();
        bail!(
            "{}",
            crate::trf!(
                "有 {} 无法用 {} 表示：{list}",
                "{} cannot be represented in {}: {list}",
                crate::log::items(bad.len(), "个字符", "characters"),
                cp.name()
            )
        );
    }
    Ok(out)
}

/// 解析 `rest`（以 `{\x` 开头）起始处的转义，返回 `(原始字节, 转义串长度)`。
/// 缺少右花括号或十六进制数字非法时报错并指出该转义。
fn escape_at(rest: &str) -> Result<(Vec<u8>, usize)> {
    let head = || rest.chars().take(16).collect::<String>();
    let Some(close) = rest.find('}') else {
        bail!("{}", crate::trf!("转义“{}”缺少右花括号", "escape \"{}\" is missing the closing brace", head()))
    };
    let raw = unhex(&rest[ESCAPE.len()..close]).map_err(|e| anyhow::anyhow!("{}", crate::trf!("转义“{}”不对：{e}", "bad escape \"{}\": {e}", head())))?;
    Ok((raw, close + 1))
}

/// 列出 `text` 中 `cp` 无法表示的字符（跳过合法转义）；遇到损坏转义时报错。
pub fn unencodable(text: &str, cp: Codepage) -> Result<Vec<char>> {
    let unicode = cp == Codepage::Utf8 || cp.utf16().is_some();
    let mut bad = Vec::new();
    let mut rest = text;
    while !rest.is_empty() {
        let plain_end = rest.find(ESCAPE).unwrap_or(rest.len());
        let plain = &rest[..plain_end];
        if !unicode && !plain.is_empty() && encode_plain(plain, cp).is_none() {
            bad.extend(plain.chars().filter(|&c| !can_encode_char(c, cp)));
        }
        rest = &rest[plain_end..];
        if rest.is_empty() {
            break;
        }
        let (_, len) = escape_at(rest)?;
        rest = &rest[len..];
    }
    Ok(bad)
}

/// 将文本从编码 `from` 转换至编码 `to`：转义块中保存的是 `from` 的原始字节，先按 `from` 解为字符
/// （如重复码位、控制字符），再交由目标编码处理。无法在 `from` 中解为字符的字节不可带入 `to`
/// （否则会把旧编码字节混入新编码文件），遇到此类字节或损坏转义均报错；`from == to` 时原样返回。
pub fn recode(text: &str, from: Codepage, to: Codepage) -> Result<String> {
    if from == to || !text.contains(ESCAPE) {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find(ESCAPE) {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        let (raw, len) = escape_at(rest)?;
        let token = &rest[..len];
        rest = &rest[len..];
        let (decoded, bad) = from.encoding().decode_without_bom_handling(&raw);
        if bad || raw.is_empty() {
            bail!(
                "{}",
                crate::trf!(
                    "转义 {token} 里的字节不是 {} 的字符，无法转换为 {}",
                    "the bytes of {token} are no {} character and cannot be carried into {}",
                    from.name(),
                    to.name()
                )
            );
        }
        // 紧邻 `\x` 前的 `{` 会被误识为转义起始，需按新编码中 `{` 的字节保持转义。
        if decoded.ends_with('{') && rest.starts_with("\\x") {
            let Some(brace) = encode_plain("{", to) else { bail!("{}", crate::trf!("{} 表示不了“{{”", "{} cannot represent \"{{\"", to.name())) };
            out.push_str(&decoded[..decoded.len() - 1]);
            escape(&mut out, &brace);
        } else {
            out.push_str(&decoded);
        }
    }
    out.push_str(rest);
    Ok(out)
}

/// 按顺序列出 [`decode`] 结果中不属于 `cp` 任何有效字符的转义块。
/// 仅因重复码位无法按字节编回的字符以及字面 `{\x}` 不计入其中（它们均能正常解码）。
/// 控制台编码告警统计即基于此结果。
#[must_use]
pub fn undecodable(text: &str, cp: Codepage) -> Vec<String> {
    let other = if cp == Codepage::Utf8 { Codepage::Utf16Le } else { Codepage::Utf8 };
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(i) = rest.find(ESCAPE) {
        rest = &rest[i..];
        let Some(close) = rest.find('}') else { break };
        let token = &rest[..=close];
        if recode(token, cp, other).is_err() {
            out.push(token.to_owned());
        }
        rest = &rest[close + 1..];
    }
    out
}

/// GB18030 的四字节序列（`81-FE 30-39 81-FE 30-39`）不是 GBK 字符，与 [`decode`] 一致排除。
fn has_gb18030_four_byte(bytes: &[u8]) -> bool {
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b <= 0x80 {
            i += 1;
        } else if b <= 0xFE {
            match bytes.get(i + 1).copied() {
                Some(0x30..=0x39) => return true,
                Some(0x40..=0x7E | 0x80..=0xFE) => i += 2,
                _ => return true,
            }
        } else {
            return true;
        }
    }
    false
}

/// 判断 `bytes` 能否在 `cp` 下无错误解码（拥有双字节映射的字符，如 CP932 的 NEC 选定 IBM 扩展字，
/// 视为可正常解码；[`decode`] 会以转义形式无损保留其原始字节）。
#[must_use]
pub fn clean(bytes: &[u8], cp: Codepage) -> bool {
    if cp == Codepage::Utf8 {
        return std::str::from_utf8(bytes).is_ok();
    }
    if cp == Codepage::Gbk && has_gb18030_four_byte(bytes) {
        return false;
    }
    let mut dec = cp.encoding().new_decoder_without_bom_handling();
    let mut buf = [0u8; 4096];
    let mut pos = 0usize;
    loop {
        let (res, read, _) = dec.decode_to_utf8_without_replacement(&bytes[pos..], &mut buf, true);
        pos += read;
        match res {
            encoding_rs::DecoderResult::InputEmpty => return true,
            encoding_rs::DecoderResult::OutputFull => continue,
            encoding_rs::DecoderResult::Malformed(_, _) => return false,
        }
    }
}

/// 严格解码：在首个非法字节或无法无损编回的序列处快速失败，不分配完整输出缓冲也不走 `{\xHH}` 转义路径；
/// 仅当全部字节在 `cp` 下均能无误解码并按原字节精确编回时返回 `Some(text)`。
#[must_use]
pub fn strict(bytes: &[u8], cp: Codepage) -> Option<String> {
    if cp == Codepage::Utf8 {
        return std::str::from_utf8(bytes).ok().map(str::to_owned);
    }
    if let Some(big) = cp.utf16() {
        if !bytes.len().is_multiple_of(2) {
            return None;
        }
        let mut out = String::new();
        let iter = bytes.as_chunks::<2>().0.iter().map(|&c| if big { u16::from_be_bytes(c) } else { u16::from_le_bytes(c) });
        for r in char::decode_utf16(iter) {
            out.push(r.ok()?);
        }
        return Some(out);
    }
    if cp == Codepage::Gbk && has_gb18030_four_byte(bytes) {
        return None;
    }
    let mut dec = cp.encoding().new_decoder_without_bom_handling();
    let mut enc = cp.encoding().new_encoder();
    let mut out = String::new();
    let mut utf8_buf = [0u8; 4096];
    let mut enc_buf = [0u8; 4096];
    let mut src_pos = 0usize;
    let mut enc_pos = 0usize;
    loop {
        let (dec_res, read, written) = dec.decode_to_utf8_without_replacement(&bytes[src_pos..], &mut utf8_buf, true);
        src_pos += read;
        let dec_done = match dec_res {
            encoding_rs::DecoderResult::InputEmpty => true,
            encoding_rs::DecoderResult::OutputFull => false,
            encoding_rs::DecoderResult::Malformed(_, _) => return None,
        };
        let chunk = std::str::from_utf8(&utf8_buf[..written]).ok()?;
        let mut c_pos = 0usize;
        loop {
            let (enc_res, e_read, e_written) = enc.encode_from_utf8_without_replacement(&chunk[c_pos..], &mut enc_buf, dec_done);
            c_pos += e_read;
            if bytes.get(enc_pos..enc_pos + e_written) != Some(&enc_buf[..e_written]) {
                return None;
            }
            enc_pos += e_written;
            match enc_res {
                encoding_rs::EncoderResult::InputEmpty => break,
                encoding_rs::EncoderResult::OutputFull => continue,
                encoding_rs::EncoderResult::Unmappable(_) => return None,
            }
        }
        out.push_str(chunk);
        if dec_done {
            break;
        }
    }
    (enc_pos == bytes.len()).then_some(out)
}

/// 候选试探探测编码：筛出能使全部样本无误解码（[`clean`]）且通过引擎校验 `check`
/// （如引用名称存在、标签可解析等）的候选。唯一命中则采用；多候选对所有样本解码结果完全相同时
/// 取首个；其余歧义或无匹配情况报错并列出候选。
pub fn probe(samples: &[&[u8]], candidates: &[Codepage], check: impl Fn(Codepage) -> bool) -> Result<Codepage> {
    let text = |cp: Codepage| samples.iter().map(|s| cp.encoding().decode_without_bom_handling(s).0.into_owned()).collect::<Vec<_>>();
    let clean_ones: Vec<Codepage> = candidates.iter().copied().filter(|cp| samples.iter().all(|s| clean(s, *cp))).collect();
    // 至少两个候选解出来都一样的（例如全是 ASCII）不用核对；单候选必须执行 check 核对。
    if let [first, rest @ ..] = clean_ones.as_slice()
        && !rest.is_empty()
    {
        let first_text = text(*first);
        if rest.iter().all(|c| text(*c) == first_text) {
            return Ok(*first);
        }
    }
    let fits: Vec<Codepage> = clean_ones.into_iter().filter(|cp| check(*cp)).collect();
    match fits.as_slice() {
        [] => bail!(
            "{}",
            crate::trf!(
                "试过 {}，没有一种能解开并匹配，请指定编码",
                "tried {}: none decodes and matches, please give the encoding",
                candidates.iter().map(|c| c.name()).collect::<Vec<_>>().join("、")
            )
        ),
        [one] => Ok(*one),
        [first, rest @ ..] => {
            let first_text = text(*first);
            if rest.iter().all(|c| text(*c) == first_text) {
                Ok(*first)
            } else {
                bail!(
                    "{}",
                    crate::trf!(
                        "{} 都能解开并匹配，请指定编码",
                        "{} all decode and match, please give the encoding",
                        fits.iter().map(|c| c.name()).collect::<Vec<_>>().join("、")
                    )
                )
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probing() {
        // CP932 的 NEC 选定 IBM 扩展字（ED 9D）编回去是 FA xx，也算解得开。
        assert!(clean(&[0xed, 0x9d], Codepage::Cp932));
        let sj: &[u8] = &[0x82, 0xa0, 0x82, 0xa2];
        assert_eq!(probe(&[sj], &[Codepage::Utf8, Codepage::Cp932], |_| true).unwrap(), Codepage::Cp932);
        assert_eq!(probe(&[b"abc"], &[Codepage::Cp932, Codepage::Gbk], |_| false).unwrap(), Codepage::Cp932);
        assert!(probe(&[sj], &[Codepage::Cp932, Codepage::Gbk], |_| true).is_err());
        assert_eq!(probe(&[sj], &[Codepage::Cp932, Codepage::Gbk], |c| c == Codepage::Gbk).unwrap(), Codepage::Gbk);
        assert!(probe(&[&[0xff, 0xff]], &[Codepage::Utf8], |_| true).is_err());
    }

    #[test]
    fn lossless_cp932() {
        // FA40（ⅰ 的 IBM 码位）与 EEEF 重复；单独 0x80 非法；F040 为用户自定义区。
        let raw = b"\x82\xa0\xfa\x40\xee\xef\x80{\xf0\x40A";
        let text = decode(raw, Codepage::Cp932);
        assert_eq!(encode(&text, Codepage::Cp932).unwrap(), raw);
        // 非法前导字节后紧跟换行符：换行符不得被转义吞掉。
        let raw = b"\x81\x0aA";
        let text = decode(raw, Codepage::Cp932);
        assert!(text.contains('\n'));
        assert_eq!(encode(&text, Codepage::Cp932).unwrap(), raw);
        // 文本中的字面 `{\x` 应无损保留。
        let raw = b"a{\\x41}b";
        assert_eq!(encode(&decode(raw, Codepage::Cp932), Codepage::Cp932).unwrap(), raw);
    }

    #[test]
    fn every_codepage_round_trips() {
        let junk = b"\x81\x30\xff\xa4\x40A\x80\x1b$B\xe9\x7f\x00";
        for &cp in Codepage::ALL {
            assert_eq!(encode(&decode(junk, cp), cp).unwrap(), junk, "{cp}");
            assert_eq!(Codepage::parse(cp.name()).unwrap(), cp, "{cp}");
            assert_eq!(Codepage::parse(&cp.windows_codepage().to_string()).unwrap(), cp, "{cp}");
        }
        for (cp, s) in [
            (Codepage::Big5, "繁體中文"),
            (Codepage::Cp949, "한국어"),
            (Codepage::Gb18030, "简体€😀"),
            (Codepage::Windows1251, "Привет"),
            (Codepage::Iso8859_7, "Γειά"),
            (Codepage::Windows1258, "Đươ"),
            (Codepage::EucJp, "日本語"),
            (Codepage::Utf16Le, "あ😀"),
            (Codepage::Utf16Be, "あ😀"),
        ] {
            let b = encode(s, cp).unwrap();
            assert_eq!(decode(&b, cp), s, "{cp}");
        }
    }

    #[test]
    fn gbk_four_byte_sequences_stay_bytes() {
        // GBK 文本中的 GB18030 四字节序列应逐字节转义，数字字符保持原样。
        let raw = b"\x81\x30\x88\x30";
        let text = decode(raw, Codepage::Gbk);
        assert_eq!(text, "{\\x81}0{\\x88}0");
        assert_eq!(encode(&text, Codepage::Gbk).unwrap(), raw);
    }

    #[test]
    fn parse_aliases() {
        assert_eq!(Codepage::parse("Shift_JIS").unwrap(), Codepage::Cp932);
        assert_eq!(Codepage::parse("936").unwrap(), Codepage::Gbk);
        assert_eq!(Codepage::parse("cp1252").unwrap(), Codepage::Windows1252);
        assert_eq!(Codepage::parse("latin1").unwrap(), Codepage::Windows1252);
        assert_eq!(Codepage::parse("UTF-16").unwrap(), Codepage::Utf16Le);
        assert!(Codepage::parse("nope").is_err());
        // 六个常用编码的规范名保持不变。
        let old: Vec<&str> =
            [Codepage::Cp932, Codepage::Gbk, Codepage::Gb18030, Codepage::Big5, Codepage::Cp949, Codepage::Utf8].iter().map(|c| c.name()).collect();
        assert_eq!(old, ["cp932", "gbk", "gb18030", "big5", "cp949", "utf-8"]);
    }

    #[test]
    fn recode_restores_characters() {
        // 0x8790（NEC 码位的 ≒）在 CP932 下无法编回原字节而被转义；转码至 GBK 时
        // 应还原为对应字符，而非复制原始字节。
        let text = decode(b"A\x87\x90", Codepage::Cp932);
        assert!(text.contains("{\\x8790}"));
        let gbk = recode(&text, Codepage::Cp932, Codepage::Gbk).unwrap();
        assert!(gbk.starts_with("A≒"), "{gbk}");
        assert_eq!(recode(&text, Codepage::Cp932, Codepage::Cp932).unwrap(), text);
    }

    #[test]
    fn recode_refuses_what_it_cannot_carry() {
        let (cp, gbk) = (Codepage::Cp932, Codepage::Gbk);
        // 单独的 0xFD 不是 CP932 字符：其原始字节不可写入 GBK 文件。
        let e = recode(&decode(b"A\xFDB", cp), cp, gbk).unwrap_err().to_string();
        assert!(e.contains("{\\xFD}"), "{e}");
        for broken in ["a{\\x41", "a{\\xZZ}", "a{\\x4}"] {
            assert!(recode(broken, cp, gbk).is_err(), "{broken}");
            assert!(unencodable(broken, gbk).is_err(), "{broken}");
        }
        // 文本中的字面 `{\x` 转码后仍保持字面形式。
        let raw = b"a{\\x41}b";
        let text = recode(&decode(raw, cp), cp, gbk).unwrap();
        assert_eq!(encode(&text, gbk).unwrap(), raw);
        // 控制字符及单个转义块内的多个字符应正确解码。
        assert_eq!(recode("{\\x0A}{\\x82A082A2}", cp, gbk).unwrap(), "\nあい");
        assert_eq!(unencodable("あ{\\xFF}€", cp).unwrap(), ['€']);
    }

    #[test]
    fn probe_single_candidate_checks_and_gbk_excludes_gb18030() {
        let sj: &[u8] = &[0x82, 0xa0, 0x82, 0xa2];
        // 即使只有一个无误解码的候选，也必须通过 `check` 校验。
        assert!(probe(&[sj], &[Codepage::Cp932], |_| false).is_err());
        assert_eq!(probe(&[sj], &[Codepage::Cp932], |_| true).unwrap(), Codepage::Cp932);
        // GBK 下 `clean()` 拒绝 4 字节 GB18030 序列，与 `decode()` 行为一致。
        let four_byte = &[0x81, 0x30, 0x88, 0x30];
        assert!(!clean(four_byte, Codepage::Gbk));
        assert!(clean(four_byte, Codepage::Gb18030));
    }

    #[test]
    fn encode_dedup_empty_escape_and_iso2022jp_slow_path() {
        // 非相邻的不可编码字符按首次出现顺序去重。
        let err = encode("€a£b€", Codepage::Cp932).unwrap_err().to_string();
        assert_eq!(err.matches('€').count(), 1, "{err}");
        assert!(err.find('€').unwrap() < err.find('£').unwrap(), "{err}");
        // 空转义应报错拒绝。
        assert!(encode("a{\\x}b", Codepage::Cp932).is_err());
        assert!(unencodable("a{\\x}b", Codepage::Cp932).is_err());
        // 测试 `unencodable` 的快路径与慢路径。
        assert!(unencodable("plain ascii 123", Codepage::Cp932).unwrap().is_empty());
        assert!(unencodable("任意文字€£", Codepage::Utf8).unwrap().is_empty());
        // ISO-2022-JP 慢路径应保留完整合法 JIS 转义块，而非逐字节拆碎。
        let iso = Codepage::parse("iso-2022-jp").unwrap();
        let raw = b"\x1b$B\x24\x22\x24\x24\x1b(B\xffA{\\x41}";
        let text = decode(raw, iso);
        assert!(text.contains("あい"), "{text}");
        assert!(text.contains("{\\xFF}"), "{text}");
        assert_eq!(encode(&text, iso).unwrap(), raw);
    }

    #[test]
    fn strict_accepts_valid_and_rejects_binary_fast() {
        // 各编码下的合法文本应无损往返。
        for (cp, s) in [
            (Codepage::Utf8, "你好世界😀{\\x41}"),
            (Codepage::Cp932, "こんにちは、世界！"),
            (Codepage::Gbk, "简体中文测试"),
            (Codepage::Gb18030, "简体€😀"),
            (Codepage::Utf16Le, "あ😀"),
            (Codepage::Utf16Be, "あ😀"),
            (Codepage::Iso2022Jp, "abcあいdef"),
        ] {
            let raw = encode_plain(s, cp).unwrap();
            assert_eq!(strict(&raw, cp).as_deref(), Some(s), "{cp}");
        }
        // 空输入在所有编码下均应成功。
        for &cp in Codepage::ALL {
            assert_eq!(strict(b"", cp).as_deref(), Some(""), "{cp}");
        }
        // CP932 重复码位（EE EF -> ⅰ -> FA 40、87 90 -> ≒ -> 81 E0）会被 `strict` 拒绝，但 `clean()` 接受。
        assert!(clean(b"\xEE\xEF", Codepage::Cp932));
        assert!(strict(b"\xEE\xEF", Codepage::Cp932).is_none());
        assert!(clean(b"\x87\x90", Codepage::Cp932));
        assert!(strict(b"\x87\x90", Codepage::Cp932).is_none());
        // GB18030 四字节序列在 GBK 下被拒绝，在 GB18030 下被接受。
        let four_byte = b"\x81\x30\x88\x30";
        assert!(strict(four_byte, Codepage::Gbk).is_none());
        assert!(strict(four_byte, Codepage::Gb18030).is_some());
        // UTF-16 奇数字节长度与孤立代理项应被拒绝。
        assert!(strict(&[0x41], Codepage::Utf16Le).is_none());
        assert!(strict(&[0x00, 0xD8, 0x41, 0x00], Codepage::Utf16Le).is_none());
        assert!(strict(&[0xD8, 0x00, 0x00, 0x41], Codepage::Utf16Be).is_none());

        // 大块二进制数据应在首个非法序列处快速失败。
        let mut bin = vec![0xFFu8; 4 * 1024 * 1024];
        bin[..4].copy_from_slice(b"\x89PNG");
        let start = std::time::Instant::now();
        for cp in [Codepage::Utf8, Codepage::Cp932, Codepage::Gbk, Codepage::Gb18030, Codepage::EucJp, Codepage::Iso2022Jp] {
            assert!(strict(&bin, cp).is_none(), "{cp}");
        }
        assert!(start.elapsed() < std::time::Duration::from_secs(1), "strict binary rejection took {:?}", start.elapsed());
    }
}
