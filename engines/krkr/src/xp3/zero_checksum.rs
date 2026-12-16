//! 少数CxFilterFS补丁将adlr写为0：仅对已恢复名字的成员使用完整格式解析验证。
//! 这不提供原文件校验和的完整性保证，不能替代其他成员的非零Adler校验。
use super::{Entry, Scheme, hashed_name};

pub(super) fn applies(entry: &Entry, scheme: &Scheme) -> bool {
    entry.adler == 0 && matches!(scheme, Scheme::CxdecFs(_)) && hashed_name(&entry.raw_name) && entry.name != entry.raw_name
}

pub(super) fn valid(name: &str, bytes: &[u8], keys: &[u32]) -> bool {
    match crate::game::ext_of(name).as_str() {
        "psb" | "psz" | "pimg" | "scn" => crate::psb_keys::parse(bytes, None, || keys.to_vec()).is_ok(),
        "png" | "jpg" | "jpeg" | "tlg" | "bmp" => crate::images::decode(bytes).is_ok(),
        "tjs" => {
            if bytes.starts_with(b"TJS2") {
                return crate::tjs2::bodies(bytes).is_ok();
            }
            let text = if bytes.starts_with(b"\xff\xfe") {
                if bytes.len() % 2 != 0 {
                    return false;
                }
                String::from_utf16(&bytes[2..].chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]])).collect::<Vec<_>>()).ok()
            } else {
                std::str::from_utf8(bytes).ok().map(str::to_owned)
            };
            // 本地补丁两份脚本分别为空UTF-16脚本与完整TJS常量字典。
            text.is_some_and(|s| s.trim().is_empty() || crate::tjsdata::parse(&s).is_ok())
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_structure_is_required_instead_of_magic() {
        assert!(!valid("test.psb", b"PSB\0\x03\0\0\0", &[]));
        assert!(!valid("test.png", b"\x89PNG\r\n\x1a\n", &[]));
        assert!(!valid("test.tjs", b"\xff\xfe\0", &[]));
        assert!(valid("empty.tjs", b"\xff\xfe", &[]));
        let p = crate::psb::Psb::new(3, crate::psb::Value::Dict(Vec::new()));
        assert!(valid("test.psb", &p.build().unwrap(), &[]));
    }

    #[test]
    fn body_only_psb_requires_a_verified_candidate_and_full_parse() {
        let key = 0x13572468;
        let mut p = crate::psb::Psb::new(2, crate::psb::Value::Dict(vec![("value".into(), crate::psb::Value::str("test"))]));
        p.crypt = Some(crate::psb::Crypt { key, header: false, body: true });
        let bytes = p.build().unwrap();
        assert!(!valid("test.psb", &bytes, &[]));
        assert!(!valid("test.psb", &bytes, &[key ^ 1]));
        assert!(valid("test.psb", &bytes, &[key]));
        assert!(!valid("test.psb", &bytes[..12], &[key]));
    }
}
