use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::browse::{Body, Frame, Media};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Png,
    Jpeg,
    Bmp,
    Ogg,
    Wav,
    Mp3,
    Font,
    Text,
    Script,
    Binary,
}

impl Kind {
    pub fn sniff(b: &[u8]) -> Self {
        if b.starts_with(b"\x89PNG\r\n\x1a\n") {
            Self::Png
        } else if b.starts_with(b"\xff\xd8\xff") {
            Self::Jpeg
        } else if b.starts_with(b"BM") {
            Self::Bmp
        } else if b.starts_with(b"OggS") {
            Self::Ogg
        } else if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") {
            Self::Wav
        } else if b.starts_with(b"\xff\xfe") || b.starts_with(b"\xfe\xff") {
            Self::Text
        } else if b.starts_with(b"ID3") {
            Self::Mp3
        } else if b.starts_with(b"OTTO") || b.starts_with(b"\0\x01\0\0") || b.starts_with(b"ttcf") {
            Self::Font
        } else if b.starts_with(b"bkc") {
            Self::Script
        } else if b.starts_with(b"\xff\xfe")
            || b.starts_with(b"\xfe\xff")
            || std::str::from_utf8(b).is_ok_and(|s| !s.is_empty() && s.chars().all(|c| !c.is_control() || "\r\n\t".contains(c)))
        {
            Self::Text
        } else {
            Self::Binary
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Bmp => "bmp",
            Self::Ogg => "ogg",
            Self::Wav => "wav",
            Self::Mp3 => "mp3",
            Self::Font => "otf",
            Self::Text => "txt",
            Self::Script => "bkbin",
            Self::Binary => "bin",
        }
    }
    pub fn media(self) -> Media {
        match self {
            Self::Png | Self::Jpeg | Self::Bmp => Media::Image,
            Self::Ogg | Self::Wav | Self::Mp3 => Media::Audio,
            Self::Text => Media::Text,
            Self::Script => Media::Data,
            _ => Media::Binary,
        }
    }
    pub fn accepts_name(self, name: &str) -> bool {
        let name = if self == Self::Text { name.strip_suffix(".orig").or_else(|| name.strip_suffix(".bak")).unwrap_or(name) } else { name };
        let ext = name.rsplit('.').next().unwrap_or_default();
        match self {
            Self::Png | Self::Jpeg | Self::Bmp => matches!(ext, "png" | "jpg" | "jpeg" | "bmp"),
            Self::Ogg | Self::Wav | Self::Mp3 => matches!(ext, "ogg" | "wav" | "mp3"),
            Self::Font => matches!(ext, "otf" | "ttf" | "ttc"),
            Self::Text => matches!(ext, "txt" | "csv" | "map" | "edu" | "tjs" | "bkpsr" | "bkscr" | "ini" | "json"),
            Self::Script => ext == "bkbin",
            Self::Binary => true,
        }
    }
    pub fn dimensions(self, b: &[u8]) -> (u32, u32) {
        if self == Self::Png && b.len() >= 24 {
            return (u32::from_be_bytes(b[16..20].try_into().unwrap_or_default()), u32::from_be_bytes(b[20..24].try_into().unwrap_or_default()));
        }
        (0, 0)
    }
}

pub fn text(bytes: &[u8]) -> Result<String> {
    if bytes.starts_with(b"\xff\xfe") || bytes.starts_with(b"\xfe\xff") {
        ensure!(bytes.len() % 2 == 0, "truncated UTF-16 BKEngine text");
        let be = bytes[0] == 0xfe;
        let words: Vec<u16> =
            bytes[2..].chunks_exact(2).map(|c| if be { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
        return String::from_utf16(&words).context("invalid UTF-16 BKEngine text");
    }
    Ok(std::str::from_utf8(bytes).context("invalid UTF-8 BKEngine text")?.trim_start_matches('\u{feff}').to_owned())
}

pub fn frame(bytes: &[u8]) -> Result<Frame> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(32768);
    limits.max_image_height = Some(32768);
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits);
    let rgba = reader.decode()?.into_rgba8();
    Ok(Frame { width: rgba.width(), height: rgba.height(), channels: 4, pixels: rgba.into_raw(), delay_ms: 0 })
}

pub fn decode(kind: Kind, bytes: &Arc<Vec<u8>>) -> Result<(String, Body)> {
    Ok(match kind {
        Kind::Png | Kind::Jpeg | Kind::Bmp => {
            let f = frame(bytes)?;
            (format!("{} · {}×{}", kind.ext().to_ascii_uppercase(), f.width, f.height), Body::Image(vec![f]))
        }
        Kind::Ogg | Kind::Wav | Kind::Mp3 => {
            let (audio, format) = vnab_core::media::decode_audio(bytes)?;
            (format, Body::Audio(Arc::new(audio)))
        }
        Kind::Text => (
            if bytes.starts_with(b"\xff\xfe") {
                "UTF-16LE"
            } else if bytes.starts_with(b"\xfe\xff") {
                "UTF-16BE"
            } else {
                "UTF-8"
            }
            .into(),
            Body::text(text(bytes)?.lines().map(str::to_owned).collect(), None),
        ),
        Kind::Script => ("BKEngine bkc".into(), crate::script::inspect(bytes)?),
        Kind::Font => ("OpenType / TrueType".into(), Body::Info(Vec::new())),
        Kind::Binary => (tr!("二进制资源", "Binary resource").into(), Body::Info(Vec::new())),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn utf16_is_strict_and_not_lossily_replaced() {
        assert_eq!(text(&[0xff, 0xfe, 0x41, 0, 0x00, 0x4e]).ok().as_deref(), Some("A一"));
        assert!(text(&[0xff, 0xfe, 0]).is_err());
        assert!(text(&[0xff, 0xfe, 0, 0xd8]).is_err());
        assert_eq!(Kind::sniff(b"bkc\x06\xbc\x07\0\0"), Kind::Script);
        assert_eq!(Kind::sniff(&[0xff, 0xfe, b'A', 0]), Kind::Text);
        assert_eq!(Kind::sniff(b"ID3\x03\0\0"), Kind::Mp3);
        // Real collision between a CG name and a candidate from EXE noise.
        assert_eq!(crate::names::hash("data/bgimage/cg_06.jpg"), crate::names::hash("data/map/ns4o.csv"));
        assert!(Kind::Jpeg.accepts_name("data/bgimage/cg_06.jpg"));
        assert!(!Kind::Jpeg.accepts_name("data/map/ns4o.csv"));
    }
}
