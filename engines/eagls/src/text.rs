//! 文本编解码：用 core 的通用编码模块（[`vnab_core::encoding`]，encoding_rs 的全部编码 + UTF-16LE/BE）。
//!
//! CP932 有重码字（NEC 选定 IBM 扩展与 IBM 扩展、¬ 等），解码再编码不一定回到原字节；
//! 文件里也可能有非法字节。core 逐字符解码，凡是不能原样回编的字符都写成转义 `{\xHHHH}`
//! （原始字节的十六进制），编码时再还原，因此 `encode(decode(b)) == b` 恒成立。

pub use vnab_core::encoding::{Codepage, decode, encode, encode_plain, recode, unencodable};

/// 无损解码的文本里第一个解不出的转义（这些字节不是 `cp` 的字符）；没有是 None。
/// 解得出、只是不能原样编回的重码字（`{\x8790}`）不算。
#[must_use]
pub fn undecodable(text: &str, cp: Codepage) -> Option<String> {
    vnab_core::encoding::undecodable(text, cp).into_iter().next()
}

/// 无损解码的文本里全部解不出的转义（按出现的次序）。
#[must_use]
pub fn undecodable_all(text: &str, cp: Codepage) -> Vec<String> {
    vnab_core::encoding::undecodable(text, cp)
}

/// 写回前：有解不出的字节就报错（多半是读取编码不对）。
pub fn check_decodable(text: &str, cp: Codepage) -> anyhow::Result<()> {
    if let Some(t) = undecodable(text, cp) {
        anyhow::bail!(
            "{}",
            trf!(
                "文本里有不是 {} 的字节 {t}，不能写回 — 用 --encoding 指定读取编码重新导出",
                "the text has bytes {t} that are not {}, refusing to write back — export again with the right --encoding",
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

    /// 以前那六种编码的转义写法不变（导出的文本还能原样读回）。
    #[test]
    fn escapes_unchanged() {
        assert_eq!(decode(b"A\x87\x90\xff{\\x", Codepage::Cp932), r"A{\x8790}{\xFF}{\x7B}\x");
        assert_eq!(decode(b"\xff\x41", Codepage::Gbk), r"{\xFF}A");
        assert_eq!(decode(b"\xc3\x0a", Codepage::Utf8), "{\\xC3}\n");
        for name in ["cp932", "gbk", "gb18030", "big5", "cp949", "utf-8"] {
            assert_eq!(Codepage::parse(name).unwrap().name(), name);
        }
    }

    #[test]
    fn recode_restores_characters() {
        // 0x8790（≒ 的 NEC 码位）在 cp932 里不能原样回编，解码时转义；换成 GBK 时要按字符编码，不能把原字节写进去。
        let text = decode(b"A\x87\x90", Codepage::Cp932);
        assert!(text.contains(r"{\x8790}"));
        let gbk = recode(&text, Codepage::Cp932, Codepage::Gbk).unwrap();
        assert!(gbk.starts_with("A≒"), "{gbk}");
        assert_eq!(encode(&gbk, Codepage::Gbk).unwrap(), [b"A".as_slice(), &encode("≒", Codepage::Gbk).unwrap()].concat());
        assert_eq!(recode(&text, Codepage::Cp932, Codepage::Cp932).unwrap(), text);
    }

    #[test]
    fn any_codepage() {
        for (cp, s) in [(Codepage::Big5, "繁體中文"), (Codepage::Cp949, "한국어"), (Codepage::Gb18030, "简体€😀"), (Codepage::Windows1251, "Привет")]
        {
            let b = encode(s, cp).unwrap();
            assert_eq!(decode(&b, cp), s);
            assert_eq!(Codepage::parse(cp.name()).unwrap(), cp);
        }
        // 非法字节也要无损。
        for &cp in Codepage::ALL {
            let raw = b"\x81\x30\xff\xa4\x40A\x80";
            assert_eq!(encode(&decode(raw, cp), cp).unwrap(), raw);
        }
    }
}
