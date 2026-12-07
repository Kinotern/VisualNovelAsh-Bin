//! Lossless editable views for koikake's MIX voice lists and ANI bytecode.

use anyhow::{Result, ensure};

pub fn mix_text(bytes: &[u8]) -> Result<String> {
    ensure!(!bytes.is_empty() && bytes.len().is_multiple_of(64) && bytes.len() / 64 <= 8, "invalid MIX slot count");
    let mut lines = Vec::new();
    for slot in bytes.as_chunks::<64>().0 {
        let mut name = String::new();
        let mut ended = false;
        for pair in slot.as_chunks::<2>().0 {
            let c = u16::from_le_bytes([pair[0], pair[1]]);
            if c == 0 {
                ended = true;
                continue;
            }
            ensure!(!ended && c <= 0x7f && (0x20..=0x7e).contains(&c), "MIX contains an unsupported name or padding");
            name.push(char::from(c as u8));
        }
        lines.push(name);
    }
    Ok(lines.join("\n"))
}

pub fn mix_bytes(text: &str, slots: usize) -> Result<Vec<u8>> {
    ensure!((1..=8).contains(&slots), "invalid MIX slot count");
    let clean = text.trim_end_matches(['\r', '\n']);
    let lines: Vec<_> = clean.split('\n').map(|s| s.trim_end_matches('\r')).collect();
    ensure!(lines.len() == slots, "MIX must contain exactly {slots} lines");
    let mut out = vec![0; slots * 64];
    for (index, name) in lines.iter().enumerate() {
        ensure!(name.len() <= 31 && name.bytes().all(|b| (0x20..=0x7e).contains(&b)), "invalid MIX name on line {}", index + 1);
        for (i, c) in name.bytes().enumerate() {
            out[index * 64 + i * 2] = c;
        }
    }
    Ok(out)
}

pub use crate::ani::{bytes as ani_bytes, text as ani_text};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mix_round_trip_and_rejects_extra_slots() {
        let mut original = vec![0; 128];
        for (slot, name) in ["vo98_005", "vo98_006"].iter().enumerate() {
            for (i, b) in name.bytes().enumerate() {
                original[slot * 64 + i * 2] = b;
            }
        }
        let text = mix_text(&original).unwrap();
        assert_eq!(mix_bytes(&text, 2).unwrap(), original);
        assert!(mix_bytes("vo98_005", 2).is_err());
    }

    #[test]
    fn ani_round_trip_and_rejects_bad_offset() {
        let original = [0xfc, 0x13, 0xfd, 2, 0xec, 0xff, 0xff, 0xff, 0x20, 0x4e, 0, 0, 0xfe, 0x20, 0x4e, 0, 0, 0xff, 0, 0, 0, 0, 0, 0, 0, 0];
        let text = ani_text(&original).unwrap();
        assert_eq!(ani_bytes(&text, original.len()).unwrap(), original);
        assert!(ani_bytes(&text.replace("0000:", "0001:"), original.len()).is_err());
    }
}
