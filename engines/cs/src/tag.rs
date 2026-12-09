//! CatSystem2 语音 `.tag`：每条 20 字节 NUL 填充的 ASCII 标签和一个 LE u32 时间位置。

use anyhow::{Result, ensure};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Marker {
    pub label: String,
    pub position: u32,
}

pub fn parse(bytes: &[u8]) -> Result<Vec<Marker>> {
    ensure!(
        !bytes.is_empty() && bytes.len().is_multiple_of(24),
        "{}",
        tr!("TAG 长度不是 24 字节记录的整数倍", "TAG length is not a multiple of 24-byte records")
    );
    bytes
        .chunks_exact(24)
        .map(|entry| {
            let name = &entry[..20];
            let end = name.iter().position(|&b| b == 0).unwrap_or(name.len());
            ensure!(
                end > 0 && name[..end].iter().all(u8::is_ascii_graphic) && name[end..].iter().all(|&b| b == 0),
                "{}",
                tr!("TAG 标签不是 NUL 填充的 ASCII 字符串", "TAG label is not a NUL-padded ASCII string")
            );
            Ok(Marker {
                label: String::from_utf8_lossy(&name[..end]).into_owned(),
                position: u32::from_le_bytes(entry[20..24].try_into().expect("four bytes")),
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_and_validation() {
        let mut one = [0u8; 24];
        one[..2].copy_from_slice(b"01");
        one[20..].copy_from_slice(&2714u32.to_le_bytes());
        assert_eq!(parse(&one).unwrap(), [Marker { label: "01".into(), position: 2714 }]);
        assert!(parse(&one[..23]).is_err());
        one[3] = b'X';
        assert!(parse(&one).is_err());
    }
}
