//! CatSystem model keys verified against complete PSB documents.
use anyhow::Result;
use vnab_psb::psb::Psb;

// The second body key was recovered from the SS system logo's encrypted
// name trie (931 entries, 149 names), then checked by full parsing/rendering.
// Keep this engine policy out of the format parser; never substitute assets.
const BODY_KEYS: [u32; 2] = [742_877_301, 1_151_155_262];

pub(crate) fn parse(bytes: &[u8]) -> Result<Psb> {
    match Psb::parse(bytes) {
        Ok(psb) => Ok(psb),
        Err(original) => {
            for key in BODY_KEYS {
                if let Ok(psb) = Psb::parse_key(bytes, Some(key)) {
                    return Ok(psb);
                }
            }
            Err(original)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vnab_psb::psb::{Crypt, Shell, Value};

    #[test]
    fn model_keys_support_body_only_encryption_without_accepting_unknown_keys() {
        for version in [2, 3] {
            for key in BODY_KEYS.into_iter().chain([0x1234_5678]) {
                let mut source = Psb::new(version, Value::Dict(vec![("source".into(), Value::Str("fixture".into()))]));
                source.shell = Shell::Psz(0);
                source.crypt = Some(Crypt { key, header: false, body: true });
                let bytes = source.build().unwrap();
                if BODY_KEYS.contains(&key) {
                    let parsed = parse(&bytes).unwrap();
                    assert_eq!(parsed.root, source.root);
                    assert_eq!(parsed.crypt, source.crypt);
                    assert_eq!(parsed.build().unwrap(), bytes);
                } else {
                    assert!(parse(&bytes).is_err());
                }
            }
        }
        assert!(parse(b"PSZ\0broken").is_err());
    }
}
