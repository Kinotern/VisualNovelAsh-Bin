//! 窄字节文本的无损编解码：编码本身（全部 encoding_rs 编码 + UTF-16LE/BE）、`{\xHH…}` 转义、换编码都在
//! [`vnab_core::encoding`]；这里只加 params 系自己的一层“占位符”和引擎的编码常量。
//!
//! 占位符：message.dat 里的自定义人名控制码（如 CP932 的 `F0 40`）按字符边界识别为 `[FirstName]`
//! 这样的名字，编码时再换回原字节。占位符之间的字节照常交给通用的无损解码，因此结果与不带占位符时
//! 逐字符解码完全一致。正文里本来就有占位符名字那几个字的，首字符写成 `{\xHH}`，编码时不会被当成占位符。

use anyhow::{Result, bail};

pub use vnab_core::encoding::{Codepage, decode, encode, encode_plain, recode};

/// 引擎自己的编码。日文原版的 Start.exe 把窄字符串直接交给 ANSI 的多字节函数（`_mbsstr`、`_mbsicmp`……），
/// 写死的字符串（存档文件头「データを改造すると誤動作します。」、资源名）都是 cp932。
pub const ENGINE: Codepage = Codepage::Cp932;

/// 靠试时的候选：原版 cp932、汉化版 gbk、Steam 版 UTF-8。
pub const CANDIDATES: [Codepage; 3] = [Codepage::Cp932, Codepage::Gbk, Codepage::Utf8];

/// 命令行 / 设置里的编码写法：`auto` = None（按 [`probe`] 试出来）。
pub fn codepage(name: &str) -> Result<Option<Codepage>> {
    if name.trim().eq_ignore_ascii_case("auto") { Ok(None) } else { Codepage::parse(name).map(Some) }
}

/// 试编码：[`CANDIDATES`] 逐个严格解码全部样本（解得开、编得回原样）。只有一个解得开就是它；几个都解得开时要
/// `check`（游戏自己的数据：名字匹配……）核对，唯一匹配才认。几个结果文字完全一样（例如全是 ASCII）时取第一个。
/// 都不行、或几个都匹配时报错，让用户指定。样本里的占位符字节（引擎在显示前换掉的控制码）先换成空格。
pub fn probe(samples: &[&[u8]], ph: &Placeholders, check: impl Fn(Codepage) -> bool) -> Result<Codepage> {
    if ph.items.is_empty() {
        return probe_clean(samples, check);
    }
    let owned: Vec<std::borrow::Cow<'_, [u8]>> =
        samples.iter().map(|&s| if ph.any_in(s) { std::borrow::Cow::Owned(ph.blank(s)) } else { std::borrow::Cow::Borrowed(s) }).collect();
    let refs: Vec<&[u8]> = owned.iter().map(std::borrow::Cow::as_ref).collect();
    probe_clean(&refs, check)
}

fn probe_clean(samples: &[&[u8]], check: impl Fn(Codepage) -> bool) -> Result<Codepage> {
    let clean: Vec<Codepage> = CANDIDATES.into_iter().filter(|cp| samples.iter().all(|s| vnab_core::encoding::clean(s, *cp))).collect();
    // 逐样本短路比较，避免给 30k 条文本构造整表 Vec<String>；纯 ASCII 样本在 cp932 / gbk / utf-8 下解码必然一致。
    let same = |first: Codepage, rest: &[Codepage]| -> bool { rest.iter().all(|&c| samples.iter().all(|s| s.is_ascii() || decode(s, c) == decode(s, first))) };
    match clean.as_slice() {
        [] => bail!(
            "{}",
            trf!(
                "试过 {}，没有一种能解开并匹配，请指定编码",
                "tried {}: none decodes and matches, please give the encoding",
                CANDIDATES.map(|c| c.name()).join("、")
            )
        ),
        [one] => Ok(*one),
        [first, rest @ ..] => {
            // 解得开的几种解出的文字完全一样（例如全是 ASCII）：用哪种都一样，不必核对。
            if same(*first, rest) {
                return Ok(*first);
            }
            let fits: Vec<Codepage> = clean.iter().copied().filter(|&cp| check(cp)).collect();
            match fits.as_slice() {
                [] => {
                    let names = clean.iter().map(|c| c.name()).collect::<Vec<_>>().join(tr!("、", ", "));
                    bail!(
                        "{}",
                        trf!(
                            "{names} 都解得开，游戏自己的数据里核对不出是哪一种，请指定编码",
                            "{names} all decode and the game's own data cannot tell which one it is; please give the encoding"
                        )
                    );
                }
                [one] => Ok(*one),
                [fit_first, fit_rest @ ..] => {
                    if same(*fit_first, fit_rest) {
                        Ok(*fit_first)
                    } else {
                        bail!(
                            "{}",
                            trf!(
                                "{} 都能解开并匹配，请指定编码",
                                "{} all decode and match, please give the encoding",
                                fits.iter().map(|c| c.name()).collect::<Vec<_>>().join("、")
                            )
                        )
                    }
                }
            }
        }
    }
}

/// `bytes` 里按 `cp` 解不出的字节数（有替换写法但解得出的重码不算）。
pub fn undecodable(bytes: &[u8], cp: Codepage) -> usize {
    if bytes.is_ascii() && !matches!(cp, Codepage::Utf16Le | Codepage::Utf16Be) {
        return 0;
    }
    let (mut at, mut bad) = (0, 0);
    while at < bytes.len() {
        match char_len(cp, bytes, at) {
            0 => {
                bad += 1;
                at += 1;
            }
            n => at += n,
        }
    }
    bad
}

/// 解不出的字节的一句话（资源浏览器预览的附注用；控制台用 [`vnab_kit::cli::undecodable`]，说法和它一样）。
/// `back` 照写回代码的真实行为选：message.dat 回注时原版里有解不出的字节就报错（Refused），
/// 脚本、params.dat、存档写回同一编码时还原原字节、换编码时报错（SameEncoding）。
pub fn undecodable_note(n: usize, cp: Codepage, back: vnab_kit::cli::Back, option: &str) -> String {
    vnab_kit::cli::undecodable_text(n, cp.name(), back, option)
}

/// 换编码：按 `from` 写成转义的重码换成字符，好让 `to` 编码（[`recode`]）。单个 ASCII 字节的转义不动——
/// 那是字面占位符名字的首字符（见 [`Placeholders::escape_names`]），换成字符就变成占位符了。不是 `from` 字符的字节报错。
pub fn recode_keeping_names(text: &str, from: Codepage, to: Codepage) -> Result<String> {
    if from == to {
        return Ok(text.to_owned());
    }
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    let utf16 = matches!(to, Codepage::Utf16Le | Codepage::Utf16Be);
    while let Some(at) = rest.find("{\\x") {
        out.push_str(&rest[..at]);
        rest = &rest[at..];
        let Some(close) = rest.find('}') else {
            bail!("{}", tr!("转义 {\\x...} 缺少右括号", "escape {\\x...} is missing closing '}'"));
        };
        let token = &rest[..=close];
        let inner = &rest[3..close];
        let ascii = !utf16 && inner.len() == 2 && u8::from_str_radix(inner, 16).is_ok_and(|b| b.is_ascii());
        out.push_str(&if ascii { token.to_owned() } else { recode(token, from, to)? });
        rest = &rest[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// 一组占位符：名字 ↔ 原始字节。
#[derive(Debug, Clone, Default)]
pub struct Placeholders {
    pub items: Vec<(String, Vec<u8>)>,
}

impl Placeholders {
    /// 占位符的字节换成空格（试编码用：控制码本身不是文字）。
    pub fn blank(&self, bytes: &[u8]) -> Vec<u8> {
        if self.items.is_empty() || !self.any_in(bytes) {
            return bytes.to_vec();
        }
        let mut out = Vec::with_capacity(bytes.len());
        let mut at = 0;
        while at < bytes.len() {
            match self.at_bytes(&bytes[at..]) {
                Some((_, code)) => {
                    out.extend(std::iter::repeat_n(b' ', code.len()));
                    at += code.len();
                }
                None => {
                    out.push(bytes[at]);
                    at += 1;
                }
            }
        }
        out
    }

    fn at_bytes(&self, bytes: &[u8]) -> Option<&(String, Vec<u8>)> {
        self.items.iter().filter(|(_, code)| !code.is_empty() && bytes.starts_with(code)).max_by_key(|(_, code)| code.len())
    }

    /// `bytes` 里有没有哪个占位符的字节（不管字符边界；没有就不必逐字符找）。
    fn any_in(&self, bytes: &[u8]) -> bool {
        self.items.iter().any(|(_, code)| !code.is_empty() && bytes.windows(code.len()).any(|w| w == code.as_slice()))
    }

    /// 正文里字面写着占位符名字的地方：首字符换成 `{\xHH}`，免得编码时变成控制码。
    fn escape_names(&self, text: String, cp: Codepage) -> String {
        if !self.items.iter().any(|(name, _)| !name.is_empty() && text.contains(name.as_str())) {
            return text;
        }
        let mut out = String::with_capacity(text.len() + 16);
        let mut rest = text.as_str();
        while let Some(c) = rest.chars().next() {
            let first = &rest[..c.len_utf8()];
            match encode_plain(first, cp) {
                Some(raw) if self.items.iter().any(|(name, _)| !name.is_empty() && rest.starts_with(name.as_str())) => {
                    out.push_str(&format!("{{\\x{}}}", crate::io::hex(&raw)));
                }
                _ => out.push(c),
            }
            rest = &rest[c.len_utf8()..];
        }
        out
    }
}

use vnab_core::encoding::char_len;

/// 无损解码，按字符边界把占位符的字节换成名字。
pub fn decode_with(bytes: &[u8], cp: Codepage, placeholders: &Placeholders) -> String {
    let plain = |b: &[u8]| placeholders.escape_names(decode(b, cp), cp);
    if !placeholders.any_in(bytes) {
        return plain(bytes);
    }
    let mut out = String::with_capacity(bytes.len() * 2);
    let (mut start, mut at) = (0, 0);
    while at < bytes.len() {
        if let Some((name, code)) = placeholders.at_bytes(&bytes[at..]) {
            out.push_str(&plain(&bytes[start..at]));
            out.push_str(name);
            at += code.len();
            start = at;
            continue;
        }
        at += char_len(cp, bytes, at).max(1);
    }
    out.push_str(&plain(&bytes[start..]));
    out
}

/// 编码；还原转义与占位符。无法表示的字符会全部列出来报错。
pub fn encode_with(text: &str, cp: Codepage, placeholders: &Placeholders) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        // 下一个占位符（同一位置按列表顺序取第一个）。
        let next = placeholders
            .items
            .iter()
            .filter(|(name, _)| !name.is_empty())
            .filter_map(|(name, code)| rest.find(name.as_str()).map(|i| (i, name.len(), code)))
            .min_by_key(|&(i, ..)| i);
        let plain_end = next.map_or(rest.len(), |(i, ..)| i);
        match encode(&rest[..plain_end], cp) {
            Ok(b) => out.extend(b),
            Err(e) => {
                let raw = unencodable(text, cp, placeholders)?;
                if raw.is_empty() {
                    return Err(e);
                }
                let mut seen = std::collections::HashSet::new();
                let bad: Vec<char> = raw.into_iter().filter(|c| seen.insert(*c)).collect();
                let list: String = bad.iter().take(20).collect();
                bail!(
                    "{}",
                    tr!(
                        format!("有 {} 个字符无法用 {} 表示：{list}", bad.len(), cp.name()),
                        format!("{} {} cannot be represented in {}: {list}", bad.len(), vnab_core::log::noun(bad.len(), "characters"), cp.name())
                    )
                );
            }
        }
        let Some((i, len, code)) = next else { break };
        out.extend(code);
        rest = &rest[i + len..];
    }
    Ok(out)
}

/// 列出 `text` 里无法用 `cp` 表示的字符（转义与占位符除外）。
pub fn unencodable(text: &str, cp: Codepage, placeholders: &Placeholders) -> Result<Vec<char>> {
    let mut stripped = text.to_owned();
    for (name, _) in placeholders.items.iter().filter(|(name, _)| !name.is_empty()) {
        stripped = stripped.replace(name.as_str(), "");
    }
    vnab_core::encoding::unencodable(&stripped, cp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use encoding_rs::Encoding;

    /// 返回代码页对应的 `encoding_rs` 编码（旧实现曾用它定位字符边界）。
    fn whatwg(cp: Codepage) -> &'static Encoding {
        match cp {
            Codepage::Cp932 => encoding_rs::SHIFT_JIS,
            Codepage::Cp949 => encoding_rs::EUC_KR,
            _ => Encoding::for_label(cp.name().as_bytes()).unwrap_or(encoding_rs::UTF_8),
        }
    }

    #[test]
    fn lossless() {
        // FA40（ⅰ 的 IBM 码位）与 EEEF 重码；0x80 单独是非法字节；F040 是用户自定义区。
        let raw = b"\x82\xa0\xfa\x40\xee\xef\x80{\xf0\x40A";
        let text = decode(raw, Codepage::Cp932);
        assert_eq!(encode(&text, Codepage::Cp932).unwrap(), raw);
        let ph = Placeholders { items: vec![("[FirstName]".into(), vec![0xF0, 0x40])] };
        let text = decode_with(raw, Codepage::Cp932, &ph);
        assert!(text.contains("[FirstName]"));
        assert_eq!(encode_with(&text, Codepage::Cp932, &ph).unwrap(), raw);
        assert_eq!(encode_with("你好[FirstName]", Codepage::Gbk, &ph).unwrap(), b"\xc4\xe3\xba\xc3\xf0\x40");
        // 非法首字节后面跟换行：换行不能被吞进转义里。
        let raw = b"\x81\x0aA";
        let text = decode(raw, Codepage::Cp932);
        assert!(text.contains('\n'));
        assert_eq!(encode(&text, Codepage::Cp932).unwrap(), raw);
    }

    /// 正文里字面就有占位符的名字：首字符写成转义，编回去还是那几个字，不会变成控制码。
    #[test]
    fn literal_placeholder_names_survive() {
        let ph = Placeholders { items: vec![("[FirstName]".into(), vec![0xF0, 0x40])] };
        let raw = b"a[FirstName]\xf0\x40[FirstName";
        let text = decode_with(raw, Codepage::Cp932, &ph);
        assert_eq!(text, "a{\\x5B}FirstName][FirstName][FirstName");
        assert_eq!(encode_with(&text, Codepage::Cp932, &ph).unwrap(), raw);
        // 换编码时字面的名字还是字面的，重码换成字符。
        let moved = recode_keeping_names("{\\x5B}FirstName]{\\xFA40}", Codepage::Cp932, Codepage::Utf8).unwrap();
        assert_eq!(moved, "{\\x5B}FirstName]ⅰ");
    }

    /// `auto` 就是引擎自己的编码；解不出的字节数得出来，重码不算。
    #[test]
    fn engine_encoding() {
        assert_eq!(codepage("auto").unwrap(), None);
        assert_eq!(codepage("gbk").unwrap(), Some(Codepage::Gbk));
        assert!(codepage("no such").is_err());
        assert_eq!(undecodable(b"\x82\xa0\xfa\x40\xf0\x40abc", Codepage::Cp932), 0);
        assert_eq!(undecodable(b"\x82\xa0\x81\x0a", Codepage::Cp932), 1);
        assert!(undecodable("你好".as_bytes(), Codepage::Gbk) < 6);
    }

    /// 占位符只认字符边界：`82 F0 40` 里的 `F0 40` 不是开头，`F0 40` 本身才是。
    #[test]
    fn placeholders_on_char_boundaries() {
        let ph = Placeholders { items: vec![("[FirstName]".into(), vec![0xF0, 0x40])] };
        let raw = b"\x88\xf0\x40\xf0\x40\x82\xa0";
        let text = decode_with(raw, Codepage::Cp932, &ph);
        assert_eq!(text.matches("[FirstName]").count(), 1, "{text}");
        assert_eq!(encode_with(&text, Codepage::Cp932, &ph).unwrap(), raw);
        // 没有占位符字节时与通用解码相同。
        assert_eq!(decode_with(b"\x82\xa0", Codepage::Cp932, &ph), decode(b"\x82\xa0", Codepage::Cp932));
        // 无法表示的字符全部列出（跨占位符）。
        let e = encode_with("한[FirstName]국", Codepage::Cp932, &ph).unwrap_err().to_string();
        assert!(e.contains('한') && e.contains('국'), "{e}");
    }

    #[test]
    fn other_codepages() {
        for (cp, s) in [(Codepage::Big5, "繁體中文"), (Codepage::Cp949, "한국어"), (Codepage::Gb18030, "简体€😀"), (Codepage::Windows1251, "Привет")]
        {
            let b = encode(s, cp).unwrap();
            assert_eq!(decode(&b, cp), s);
            assert_eq!(Codepage::parse(cp.name()).unwrap(), cp);
        }
        // 非法字节也要无损，带占位符时也一样；每个编码都找得到 encoding_rs 的对应。
        let ph = Placeholders { items: vec![("[X]".into(), vec![0x40])] };
        for &cp in Codepage::ALL {
            let raw = b"\x81\x30\xff\xa4\x40A\x80";
            assert_eq!(encode(&decode(raw, cp), cp).unwrap(), raw, "{cp}");
            assert_eq!(encode_with(&decode_with(raw, cp, &ph), cp, &ph).unwrap(), raw, "{cp}");
            assert!(matches!(cp, Codepage::Cp932 | Codepage::Cp949) || Encoding::for_label(cp.name().as_bytes()).is_some(), "{cp}");
        }
    }

    /// 试编码：只有一种解得开就是它；几种都解得开要数据核对，唯一匹配才认；全是 ASCII 取第一个；占位符字节不算文字。
    #[test]
    fn probe_needs_one_fit() {
        let none = Placeholders::default();
        let sjis = |t: &str| encode(t, Codepage::Cp932).unwrap();
        let gbk = |t: &str| encode(t, Codepage::Gbk).unwrap();
        // GBK 汉字按 cp932 常常也解得开；“齄”（F7 FE）的尾字节 cp932 没有，只有 GBK 解得开。
        assert_eq!(probe(&[gbk("你好齄").as_slice()], &none, |_| false).unwrap(), Codepage::Gbk);
        // 日文的 cp932 按 GBK 也解得开：要核对。
        let ja = sjis("あいうえお、テスト");
        assert!(probe(&[ja.as_slice()], &none, |_| false).is_err());
        assert_eq!(probe(&[ja.as_slice()], &none, |cp| cp == Codepage::Cp932).unwrap(), Codepage::Cp932);
        assert!(probe(&[ja.as_slice()], &none, |_| true).is_err());
        assert_eq!(probe(&["日本語のテキスト".as_bytes()], &none, |cp| cp == Codepage::Utf8).unwrap(), Codepage::Utf8);
        assert_eq!(probe(&[b"abc".as_slice()], &none, |_| false).unwrap(), Codepage::Cp932);
        assert_eq!(probe(&[], &none, |_| false).unwrap(), Codepage::Cp932);
        let ph = Placeholders { items: vec![("[名]".into(), vec![0xF0, 0x40])] };
        assert_eq!(ph.blank(b"a\xf0\x40b"), b"a  b");
    }

    /// 与原来按编码规则切字符的实现逐字节对比（六种编码、各种非法 / 重码 / 边界序列）：解出的文本相同。
    #[test]
    fn same_text_as_before() {
        let samples: [&[u8]; 6] = [
            b"\x82\xa0\xfa\x40\xee\xef\x80{\xf0\x40A\x81\x0a\xa0\xfd\xff\x87\x90{\\x41}",
            b"\xc4\xe3\xba\xc3\x80\xa1\xa1\x81\x7f\xff\x81\x30\x81\x30",
            b"\x81\x30\x81\x30\x81\x30\xff\xa4\x40\xa1\x40\x84\x31\xa4\x39",
            b"\xa4\x40\x88\x62\xa4\x0a\x81\x40\xc6\xa1\xf9\xfe",
            b"\xb0\xa1\x81\x41\xc9\xa1\x80\xff\xa4\x0a",
            "日本語\u{20ac}😀".as_bytes(),
        ];
        let old = |raw: &[u8], cp: Codepage| -> String {
            // 旧实现：按首字节规则定长度；非法只转义首字节；合法但不能原样回编的整个转义。
            let enc = whatwg(cp);
            let len = |at: usize| {
                let b = raw[at];
                let n = match cp {
                    Codepage::Cp932 => usize::from(matches!(b, 0x81..=0x9F | 0xE0..=0xFC)) + 1,
                    Codepage::Gb18030 => match (b, raw.get(at + 1)) {
                        (0x81..=0xFE, Some(0x30..=0x39)) => 4,
                        (0x81..=0xFE, _) => 2,
                        _ => 1,
                    },
                    Codepage::Utf8 => match b {
                        0xC0..=0xDF => 2,
                        0xE0..=0xEF => 3,
                        0xF0..=0xF7 => 4,
                        _ => 1,
                    },
                    _ => usize::from(b >= 0x81 && b != 0xFF) + 1,
                };
                n.min(raw.len() - at)
            };
            let mut out = String::new();
            let mut at = 0;
            while at < raw.len() {
                let n = len(at);
                let r = &raw[at..at + n];
                let (t, bad) = enc.decode_without_bom_handling(r);
                let lit = r == b"{" && raw[at + 1..].starts_with(b"\\x");
                let single = t.chars().count() == 1;
                let back = vnab_core::encoding::encode_plain(&t, cp);
                if !bad && single && !lit && back.is_some_and(|b| b == r) {
                    out.push_str(&t);
                } else if !bad && single {
                    out.push_str(&format!("{{\\x{}}}", crate::io::hex(r)));
                } else {
                    out.push_str(&format!("{{\\x{}}}", crate::io::hex(&r[..1])));
                    at += 1;
                    continue;
                }
                at += n;
            }
            out
        };
        for cp in [Codepage::Cp932, Codepage::Gbk, Codepage::Gb18030, Codepage::Big5, Codepage::Cp949, Codepage::Utf8] {
            for raw in samples {
                let now = decode(raw, cp);
                assert_eq!(encode(&now, cp).unwrap(), raw, "{cp}");
                // GBK 里的 GB18030 四字节序列：现在整个转义（原来逐字节转义），两种都无损。
                if cp == Codepage::Gbk && raw.windows(2).any(|w| w[0] >= 0x81 && (0x30..=0x39).contains(&w[1])) {
                    continue;
                }
                assert_eq!(now, old(raw, cp), "{cp} {raw:02X?}");
            }
        }
    }
}
