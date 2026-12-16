//! 同游戏 PSB 的正文密钥候选：只从已验证的加密头恢复，目标仍须完整解析验证。

use std::sync::Arc;

use anyhow::{Result, bail};

use crate::psb::{self, Psb};
use crate::xp3::Archive;

/// 有界、惰性探测；不扫描整个模型库，也不执行游戏插件。
pub(crate) fn discover(archives: &[Arc<Archive>]) -> Vec<u32> {
    discover_refs(archives.iter().map(Arc::as_ref))
}

pub(crate) fn discover_refs<'a>(archives: impl IntoIterator<Item = &'a Archive>) -> Vec<u32> {
    let mut keys = Vec::new();
    let mut probes = 0;
    let mut verified = 0;
    let mut remaining = 64u64 << 20;
    for archive in archives {
        for (i, entry) in archive.entries.iter().enumerate() {
            if entry.notice || !matches!(crate::game::ext_of(&entry.name).as_str(), "psb" | "mtn") || entry.size > 16 << 20 {
                continue;
            }
            if probes >= 64 || verified >= 8 {
                return keys;
            }
            if entry.size > remaining {
                continue;
            }
            probes += 1;
            remaining -= entry.size;
            if let Ok(bytes) = archive.read(i)
                && let Ok(Some(key)) = psb::header_key(&bytes)
            {
                verified += 1;
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
        }
    }
    keys
}

/// 显式密钥与能正常自动解析的文件始终优先；失败后才尝试同游戏候选。
pub(crate) fn parse(bytes: &[u8], explicit: Option<u32>, candidates: impl FnOnce() -> Vec<u32>) -> Result<Psb> {
    let original = match Psb::parse_key(bytes, explicit) {
        Ok(psb) => return Ok(psb),
        Err(error) if explicit.is_some() => return Err(error),
        Err(error) => error,
    };
    let mut found = None;
    let mut tried = Vec::new();
    for key in candidates() {
        if tried.contains(&key) {
            continue;
        }
        tried.push(key);
        if let Ok(psb) = Psb::parse_key(bytes, Some(key)) {
            if found.is_some() {
                bail!("{}", tr!("多个 PSB 密钥均能解析此文件，无法确定", "multiple PSB keys can parse this file; cannot choose"));
            }
            found = Some(psb);
        }
    }
    found.ok_or(original)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::psb::{Crypt, Value};

    #[test]
    fn body_key_candidates_require_full_parse_and_respect_explicit_key() {
        let key = 0x1234abcd;
        let root = Value::Dict(vec![("name".into(), Value::str("body key regression"))]);
        let mut source = Psb::new(2, root.clone());
        source.crypt = Some(Crypt { key, header: false, body: true });
        let bytes = source.build().unwrap();
        assert!(Psb::parse(&bytes).is_err());
        assert_eq!(parse(&bytes, None, || vec![0, key, key]).unwrap().root, root);
        assert!(parse(&bytes, Some(key ^ 1), || panic!("must not replace explicit key")).is_err());
        assert!(parse(&bytes, None, || vec![0]).is_err());
        source.crypt = None;
        assert_eq!(parse(&source.build().unwrap(), None, || panic!("plaintext must not scan other files")).unwrap().root, root);
        source.version = 3;
        source.flags = 1;
        source.crypt = Some(Crypt { key, header: true, body: false });
        assert_eq!(psb::header_key(&source.build().unwrap()).unwrap(), Some(key));
        let bytes = source.build().unwrap();
        assert_eq!(parse(&bytes, None, || panic!("v3 auto detection must remain independent")).unwrap().root, root);
    }

    #[test]
    fn game_uses_verified_header_sample_for_body_only_psb() {
        let temp = crate::samples::TempDir::new("psb-body-key");
        let root = Value::Dict(vec![("value".into(), Value::str("sample body"))]);
        let mut body = Psb::new(2, root.clone());
        let key = 0x10203040;
        body.crypt = Some(Crypt { key, header: false, body: true });
        let bytes = body.build().unwrap();
        let mut sample = Psb::new(3, Value::Dict(vec![("sample".into(), Value::int(7))]));
        sample.flags = 1;
        sample.crypt = Some(Crypt { key, header: true, body: true });
        let header = sample.build().unwrap();
        let plain = Psb::new(3, Value::Dict(vec![("plain".into(), Value::int(1))])).build().unwrap();
        let mut files = (0..10).map(|i| (format!("plain{i}.psb"), plain.clone())).collect::<Vec<_>>();
        files.extend([("model.psb".into(), bytes.clone()), ("sample.psb".into(), header.clone())]);
        let entries = files.iter().map(|(name, data)| (name.as_str(), data.as_slice(), false)).collect::<Vec<_>>();
        crate::xp3::tests::create(&entries, &crate::keys::Scheme::Plain, &temp.0.join("data.xp3"));
        let game = crate::game::Game::open(Some(temp.0.clone()), Some(temp.0.join("work"))).unwrap();
        assert!(game.psb_key.is_none(), "inference must not overwrite user settings");
        assert_eq!(game.parse_psb(&bytes).unwrap().root, root);
        assert_eq!(game.parse_psb(&header).unwrap().root, sample.root);
        let text = game.script_text("model.psb", &bytes, None).unwrap().0;
        assert!(game.script_from_text("model.psb", &bytes, &text, None, None).unwrap().is_none());
        let edited = text.replace("sample body", "edited body");
        let encoded = game.script_from_text("model.psb", &bytes, &edited, None, None).unwrap().unwrap();
        let parsed = game.parse_psb(&encoded).unwrap();
        assert_eq!(parsed.crypt, body.crypt);
        assert_eq!(parsed.get("value").and_then(Value::as_str), Some("edited body"));
    }
}
