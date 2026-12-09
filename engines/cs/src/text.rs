//! 文本编码：用 core 的通用编码模块（[`vnab_core::encoding`]，encoding_rs 的全部编码 + UTF-16LE/BE）。
//!
//! 逐字符无损解码，凡是不能原样回编的字节（CP932 的重码字、非法字节……）写成转义 `{\xHHHH}`
//! （原始字节的十六进制），编码时再还原，因此 `encode(decode(b)) == b` 恒成立。
//! 这里只是转出，保持 `crate::text::…` 的路径不变；另有 [`undecodable`]。

use anyhow::{Context, Result, bail};

pub use vnab_core::encoding::{Codepage, decode, encode, encode_plain, recode, unencodable};

/// 引擎自己的编码：原版引擎是 MBCS 程序，双字节字符按 Shift_JIS 判断（原版 cs2.exe `0x4B15C0`）。
/// 封包里的成员名、没有 XML 声明的 startup.xml 按它读；脚本、数据的读取编码是 `auto` 时见 [`Read`]。
pub const ENGINE: Codepage = Codepage::Cp932;

/// `auto` 时逐个试的编码：原版 cp932、汉化版 gbk、UTF-8。
pub const CANDIDATES: [Codepage; 3] = [Codepage::Cp932, Codepage::Gbk, Codepage::Utf8];

/// 读取编码：指定的，或 `auto`（带着游戏目录，没有游戏目录是 `Auto(None)`）。
#[derive(Clone, Copy, Debug)]
pub enum Read<'a> {
    Given(Codepage),
    Auto(Option<&'a std::path::Path>),
}

impl<'a> Read<'a> {
    /// CatSystem2 的独立脚本可以与台词使用不同编码；逐文件按无损字节优先判定，
    /// 避免在没有 <voice> 表的游戏中借剧本说话人名单做无关仲裁。
    pub fn script(self, samples: &[&[u8]]) -> Result<Codepage> {
        if let Self::Given(cp) = self {
            return Ok(cp);
        }
        let non_ascii = samples.iter().any(|s| s.iter().any(|b| !b.is_ascii()));
        if non_ascii && samples.iter().all(|s| vnab_core::encoding::clean(s, Codepage::Utf8)) {
            return Ok(Codepage::Utf8);
        }
        if samples.iter().all(|s| vnab_core::encoding::clean(s, Codepage::Cp932)) {
            return Ok(Codepage::Cp932);
        }
        self.resolve(samples)
    }

    /// 命令行 / 设置的读取编码（None = `auto`）。
    pub fn of(read: Option<Codepage>, root: Option<&'a std::path::Path>) -> Self {
        match read {
            Some(cp) => Self::Given(cp),
            None => Self::Auto(root),
        }
    }

    /// 一个文件的读取编码，`samples` 是它的字符串（原字节）。指定了就是指定的；`auto` 时靠试：
    /// [`CANDIDATES`] 逐个严格解码全部样本（解得开、编得回原样），只有一种解得开就是它；几种解出的文字完全一样（例如全是
    /// ASCII）取第一种；几种都解得开、文字不同时，和游戏文字的编码（[`crate::game::text_codepage`]，用游戏自己的数据核对过）
    /// 一样的那种才算匹配。没有游戏目录、游戏的编码定不了、或都不匹配时报错，让用户用 `--encoding` 指定。
    pub fn resolve(self, samples: &[&[u8]]) -> Result<Codepage> {
        if let Self::Given(cp) = self {
            return Ok(cp);
        }
        let clean: Vec<(Codepage, String)> = CANDIDATES
            .into_iter()
            .filter(|cp| samples.iter().all(|s| vnab_core::encoding::clean(s, *cp)))
            .map(|cp| (cp, samples.iter().map(|s| decode(s, cp)).collect::<Vec<_>>().join("\0")))
            .collect();
        self.pick(&clean)
    }

    /// 从解得开的几种（编码, 解出的文字）里挑：只有一种就是它；文字都一样取第一种；否则和游戏文字的编码一样的那种。
    pub fn pick(self, clean: &[(Codepage, String)]) -> Result<Codepage> {
        let names = |l: &[(Codepage, String)]| l.iter().map(|(c, _)| c.name()).collect::<Vec<_>>().join(tr!("、", ", "));
        let tried = CANDIDATES.iter().map(|c| c.name()).collect::<Vec<_>>().join(tr!("、", ", "));
        let root = match self {
            Self::Given(cp) => return Ok(cp),
            Self::Auto(root) => root,
        };
        match clean {
            [] => bail!(
                "{}",
                trf!("试过 {tried}，没有一种能解开，用 --encoding 指定读取编码", "tried {tried}: none decodes; give the read encoding with --encoding")
            ),
            [(cp, _)] => return Ok(*cp),
            [(cp, first), rest @ ..] if rest.iter().all(|(_, t)| t == first) => return Ok(*cp),
            _ => {}
        }
        let Some(root) = root else {
            bail!(
                "{}",
                trf!(
                    "{} 都解得开，文字不同，没有游戏目录可核对：用 --encoding 指定读取编码",
                    "{} all decode to different text and there is no game directory to check against: give the read encoding with --encoding",
                    names(clean)
                )
            )
        };
        let game = crate::game::text_codepage(root)
            .with_context(|| trf!("{} 都解得开，要用游戏文字的编码核对", "{} all decode; checking against the game's text encoding", names(clean)))?;
        match clean.iter().find(|(c, _)| *c == game) {
            Some((c, _)) => Ok(*c),
            None => bail!(
                "{}",
                trf!(
                    "解得开的 {} 里没有游戏文字的编码 {}：用 --encoding 指定读取编码",
                    "the game's text encoding {1} is not among those that decode ({0}): give the read encoding with --encoding",
                    names(clean),
                    game.name()
                )
            ),
        }
    }
}

/// 无损解码的文本里第一个解不出的转义（这些字节不是 `cp` 的字符）；没有是 None。
/// 解得出、只是不能原样编回的重码字（`{\x8790}`）、控制字符的转义不算。
#[must_use]
pub fn undecodable(text: &str, cp: Codepage) -> Option<String> {
    vnab_core::encoding::undecodable(text, cp).into_iter().next()
}

/// 无损解码的文本里全部解不出的转义（编码警告要写有几处）；规则同 [`undecodable`]。
#[must_use]
pub fn undecodable_all(text: &str, cp: Codepage) -> Vec<String> {
    vnab_core::encoding::undecodable(text, cp)
}

/// 同 [`undecodable_all`]，看的是导出的文本（反斜杠可能写成两个）。
#[must_use]
pub fn undecodable_export_all(text: &str, cp: Codepage) -> Vec<String> {
    undecodable_all(&text.replace("{\\\\x", "{\\x"), cp)
}

/// 同 [`undecodable`]，看的是导出的文本：那里面反斜杠可能写成两个（KCS、QDB、TOML 的引号里）。
#[must_use]
pub fn undecodable_export(text: &str, cp: Codepage) -> Option<String> {
    undecodable(&text.replace("{\\\\x", "{\\x"), cp)
}

/// 写回用的编码：有解不出的字节（转义）就报错，其余同 [`encode`]。
pub fn to_bytes(text: &str, cp: Codepage) -> Result<Vec<u8>> {
    check_decodable(text, cp)?;
    encode(text, cp)
}

/// 写回前：有解不出的字节就报错（多半是读取编码不对）。
pub fn check_decodable(text: &str, cp: Codepage) -> Result<()> {
    if let Some(t) = undecodable(text, cp) {
        bail!(
            "{}",
            trf!(
                "文本里有不是 {} 的字节 {t}，不能写回；用 --encoding 指定读取编码重新导出",
                "the text has bytes {t} that are not {}, refusing to write back; export again with the right --encoding",
                cp.name()
            )
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lossless() {
        // FA40（ⅰ 的 IBM 码位）与 EEEF 重码；0x80 单独是非法字节；F040 是用户自定义区。
        let raw = b"\x82\xa0\xfa\x40\xee\xef\x80{\xf0\x40A";
        let text = decode(raw, Codepage::Cp932);
        assert_eq!(encode(&text, Codepage::Cp932).unwrap(), raw);
        // 非法首字节后面跟换行：换行不能被吞进转义里。
        let raw = b"\x81\x0aA";
        let text = decode(raw, Codepage::Cp932);
        assert!(text.contains('\n'));
        assert_eq!(encode(&text, Codepage::Cp932).unwrap(), raw);
    }

    /// 原来六种编码的解码结果（含转义）逐字不变：这些期望值是旧实现的输出。
    #[test]
    fn same_as_before() {
        let cases: [(Codepage, &[u8], &str); 8] = [
            (Codepage::Cp932, b"\x82\xa0\xfa\x40\xee\xef\x80{\\x41}\xa0\xfd", "あⅰ{\\xEEEF}\u{80}{\\x7B}\\x41}{\\xA0}{\\xFD}"),
            (Codepage::Cp932, b"A\x87\x90\x81\x0a", "A{\\x8790}{\\x81}\n"),
            (Codepage::Gbk, b"\xd6\xd0\x80\xff\x81\x20", "中€{\\xFF}{\\x81} "),
            (Codepage::Gb18030, b"\x81\x30\x81\x30\x81\x30", "\u{80}{\\x81}0"),
            (Codepage::Big5, b"\xa4\xa4\x88\x62\x80", "中{\\x88}b{\\x80}"),
            (Codepage::Cp949, b"\xc7\xd1\xff", "한{\\xFF}"),
            (Codepage::Utf8, b"\xe4\xb8\xad\xc3\x28\xf0", "中{\\xC3}({\\xF0}"),
            (Codepage::Utf8, b"plain", "plain"),
        ];
        for (cp, raw, want) in cases {
            let got = decode(raw, cp);
            assert_eq!(got, want, "{cp}");
            assert_eq!(encode(&got, cp).unwrap(), raw, "{cp}");
        }
    }

    #[test]
    fn undecodable_bytes() {
        let cp = Codepage::Cp932;
        assert_eq!(undecodable(&decode(b"A\x87\x90\xfa\x40", cp), cp), None, "重码字解得出");
        assert_eq!(undecodable(&decode(b"A\xfdB", cp), cp).as_deref(), Some("{\\xFD}"));
        assert_eq!(undecodable("x{\\x0A}y", cp), None, "控制字符的转义不算");
        assert_eq!(undecodable(&decode(b"a{\\x41}b", cp), cp), None, "原文里的转义写法不算");
        assert_eq!(undecodable(&decode(b"\xe4\xb8\xff", Codepage::Utf8), Codepage::Utf8).as_deref(), Some("{\\xE4}"));
        assert!(undecodable_export("a = \"{\\\\xFD}\"", cp).is_some() && undecodable_export("{\\x8790}", cp).is_none());
        assert_eq!(to_bytes("{\\x8790}", cp).unwrap(), [0x87, 0x90]);
        assert!(to_bytes("{\\xFD}", cp).is_err());
        assert!(check_decodable("ok", cp).is_ok() && check_decodable("{\\xFD}", cp).is_err());
        // 编码警告数的是全部几处：重码字、控制字符不算。
        assert_eq!(undecodable_all(&decode(b"\xfdA\x87\x90\xfd{\\x0A}", cp), cp), ["{\\xFD}", "{\\xFD}"]);
        assert_eq!(undecodable_export_all("a = \"{\\\\xFD}\"", cp).len(), 1);
    }

    #[test]
    fn recode_restores_characters() {
        // 0x8790（≒ 的 NEC 码位）在 cp932 里不能原样回编，解码时转义；换成 GBK 时要按字符编码，不能把原字节写进去。
        let text = decode(b"A\x87\x90", Codepage::Cp932);
        assert!(text.contains("{\\x8790}"));
        let gbk = recode(&text, Codepage::Cp932, Codepage::Gbk).unwrap();
        assert!(gbk.starts_with("A≒"), "{gbk}");
        assert_eq!(encode(&gbk, Codepage::Gbk).unwrap(), [b"A".as_slice(), &encode("≒", Codepage::Gbk).unwrap()].concat());
        assert_eq!(recode(&text, Codepage::Cp932, Codepage::Cp932).unwrap(), text);
    }

    #[test]
    fn other_codepages() {
        for (cp, s) in [(Codepage::Big5, "繁體中文"), (Codepage::Cp949, "한국어"), (Codepage::Gb18030, "简体€😀"), (Codepage::Windows1251, "Привет")]
        {
            let b = encode(s, cp).unwrap();
            assert_eq!(decode(&b, cp), s);
            assert_eq!(Codepage::parse(cp.name()).unwrap(), cp);
        }
        // 非法字节也要无损。
        for &cp in Codepage::ALL {
            let raw = b"\x81\x30\xff\xa4\x40A\x80";
            assert_eq!(encode(&decode(raw, cp), cp).unwrap(), raw, "{cp}");
        }
    }

    /// `auto`：只有一种解得开就是它；全是 ASCII 取第一种；几种都解得开、又没有游戏可核对时报错。
    #[test]
    fn auto_probe() {
        let auto = Read::Auto(None);
        let gbk = encode("你好齄", Codepage::Gbk).unwrap();
        assert_eq!(auto.resolve(&[gbk.as_slice()]).unwrap(), Codepage::Gbk);
        assert_eq!(auto.resolve(&[b"abc".as_slice()]).unwrap(), Codepage::Cp932);
        let ja = encode("あい", Codepage::Cp932).unwrap();
        assert!(auto.resolve(&[ja.as_slice()]).is_err());
        assert_eq!(Read::Given(Codepage::Big5).resolve(&[ja.as_slice()]).unwrap(), Codepage::Big5);
        let utf8 = "日本語テキスト".as_bytes();
        assert_eq!(auto.resolve(&[utf8]).unwrap(), Codepage::Utf8);
    }

    #[test]
    fn independent_script_encoding_does_not_need_voice_table() {
        let auto = Read::Auto(None);
        let japanese = encode("システム", Codepage::Cp932).unwrap();
        assert_eq!(auto.script(&[japanese.as_slice()]).unwrap(), Codepage::Cp932);
        let utf8 = "保存ボリューム".as_bytes();
        assert_eq!(auto.script(&[utf8]).unwrap(), Codepage::Utf8);
        assert_eq!(Read::Given(Codepage::Gbk).script(&[japanese.as_slice()]).unwrap(), Codepage::Gbk);
    }
}
