//! 成员级的操作：按内容认种类、脚本和文本导出成可编辑的文本、编回。命令行和浏览后端共用。

use anyhow::{Result, bail, ensure};
use vnab_core::encoding::Codepage;

use crate::images;
use crate::{datapack, psb, text, tjs2};

/// 内容的种类（只看内容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// TJS2 字节码。
    Tjs2,
    /// PSB（剧本、图层图、E-mote、动作）。
    Psb,
    /// 数据包（`.pbd` 等）。
    DataPack,
    /// 文本（KAG 剧本、TJS、定义）。
    Text,
    Image(images::Format),
    Ogg,
    Opus,
    Wav,
    Audio,
    Video,
    /// AlphaMovie 透明通道影片（`.amv`，`AJPM`）。
    Amv,
    /// KiriKiri 预渲染位图字体（`.tft`）。
    Font,
    Other,
}

/// 按开头几十个字节认种类：格式签名；文本只认有记号的（[`text::is_text`]）。没有记号的文本用 [`detect_member`]。
pub fn detect(h: &[u8]) -> Kind {
    const ASF: [u8; 16] = [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11, 0xA6, 0xD9, 0x00, 0xAA, 0x00, 0x62, 0xCE, 0x6C];
    if tjs2::is_tjs2(h) {
        Kind::Tjs2
    } else if psb::is_psb(h) {
        Kind::Psb
    } else if datapack::is_datapack(h) {
        Kind::DataPack
    } else if crate::tft::is_tft(h) {
        Kind::Font
    } else if crate::amv::is_amv(h) {
        Kind::Amv
    } else if let Some(f) = images::detect(h) {
        Kind::Image(f)
    } else if h.starts_with(b"OggS") {
        if vnab_core::media::is_ogg_video(h) {
            Kind::Video
        } else if h.get(28..36) == Some(b"OpusHead") {
            Kind::Opus
        } else {
            Kind::Ogg
        }
    } else if h.starts_with(b"RIFF") && h.get(8..12) == Some(b"WAVE") {
        Kind::Wav
    } else if h.starts_with(b"fLaC")
        || h.starts_with(b"ID3")
        || (h.starts_with(b"FORM") && matches!(h.get(8..12), Some(b"AIFF" | b"AIFC")))
        || h.starts_with(b".snd")
    {
        Kind::Audio
    } else if (h.starts_with(b"RIFF") && h.get(8..12) == Some(b"AVI "))
        || h.starts_with(&[0, 0, 1, 0xBA])
        || h.starts_with(&[0, 0, 1, 0xB3])
        || h.starts_with(&ASF)
        || h.starts_with(b"FLV\x01")
        || h.get(4..8) == Some(b"ftyp")
        || h.starts_with(&[0x1A, 0x45, 0xDF, 0xA3])
    {
        Kind::Video
    } else if text::is_text(h)
        || h.starts_with(b"-- SIGNATURE - ")
        || h.starts_with(b"Warning: Extracting this archive")
        || (h.starts_with(b"#2.00")
            && (h.windows(22).any(|w| w == b"Sound Loop Information") || h.windows(5).any(|w| w == b"Loop ") || h.windows(6).any(|w| w == b"Label ")))
    {
        Kind::Text
    } else {
        Kind::Other
    }
}

/// 一个有名字的成员的种类：没有签名的，扩展名是引擎当文本读的（[`text::TEXT_EXTENSIONS`]）就是文本。
pub fn detect_member(name: &str, h: &[u8]) -> Kind {
    let e = crate::game::ext_of(name);
    match detect(h) {
        Kind::Ogg if e == "ogv" => Kind::Video,
        Kind::Video if matches!(e.as_str(), "m4a" | "m4b" | "m4r" | "wma" | "mka" | "weba") => Kind::Audio,
        Kind::Other
            if matches!(
                e.as_str(),
                "mp3"
                    | "mp2"
                    | "mp1"
                    | "aac"
                    | "adts"
                    | "flac"
                    | "ac3"
                    | "eac3"
                    | "aif"
                    | "aiff"
                    | "aifc"
                    | "au"
                    | "snd"
                    | "wma"
                    | "m4a"
                    | "mka"
                    | "weba"
                    | "opus"
                    | "oga"
            ) =>
        {
            Kind::Audio
        }
        Kind::Other
            if matches!(
                e.as_str(),
                "mp4"
                    | "m4v"
                    | "mkv"
                    | "webm"
                    | "avi"
                    | "mov"
                    | "qt"
                    | "flv"
                    | "wmv"
                    | "asf"
                    | "mpg"
                    | "mpeg"
                    | "m1v"
                    | "m2v"
                    | "vob"
                    | "ts"
                    | "m2ts"
                    | "ogv"
                    | "3gp"
            ) =>
        {
            Kind::Video
        }
        Kind::Other if e == "tga" => Kind::Image(images::Format::Tga),
        Kind::Other if text::TEXT_EXTENSIONS.contains(&e.as_str()) => Kind::Text,
        k => k,
    }
}

/// 能导出成文本的种类。
pub fn is_script(k: Kind) -> bool {
    matches!(k, Kind::Tjs2 | Kind::Psb | Kind::DataPack | Kind::Text)
}

/// 可编辑的文本（按内容认种类）。`read` 是没有记号的文本的读取编码（None：见 [`text::decode`]）。
pub fn to_text(bytes: &[u8], read: Option<Codepage>) -> Result<String> {
    Ok(text_of(detect(bytes), bytes, read, None, b"")?.0)
}

/// 成员的可编辑文本（按名字和内容认种类，[`detect_member`]）。第二项：文本有解不出的字节时的说明（要报出来）。
pub fn to_text_named(name: &str, bytes: &[u8], read: Option<Codepage>) -> Result<(String, Option<String>)> {
    to_text_opts(name, bytes, read, None, b"")
}

/// 带可选 PSB 密钥与 DataPack IV 的成员转文本。
pub fn to_text_opts(name: &str, bytes: &[u8], read: Option<Codepage>, psb_key: Option<u32>, datapack_iv: &[u8]) -> Result<(String, Option<String>)> {
    text_of(detect_member(name, bytes), bytes, read, psb_key, datapack_iv)
}

fn text_of(kind: Kind, bytes: &[u8], read: Option<Codepage>, psb_key: Option<u32>, datapack_iv: &[u8]) -> Result<(String, Option<String>)> {
    match kind {
        Kind::Tjs2 => match crate::tjs::decompile::source(bytes) {
            Ok(src) => Ok((src, None)),
            Err(e) => {
                let note = trf!("TJS2 反编译失败（{e:#}），已回退为反汇编视图", "TJS2 decompilation failed ({e:#}); showing disassembly instead");
                Ok((tjs2::disassemble(bytes)?, Some(note)))
            }
        },
        Kind::Psb => Ok((psb::Psb::parse_key(bytes, psb_key)?.to_text(), None)),
        Kind::DataPack => Ok((datapack::Pack::parse(bytes, datapack_iv)?.to_text(), None)),
        Kind::Text => {
            let t = text::decode(bytes, read)?;
            let note = t.lossy.then(|| text::lossy_note(&t));
            Ok((t.text, note))
        }
        _ => bail!("{}", tr!("不是脚本或文本", "not a script or text")),
    }
}

/// 文本编回（按内容认种类）；没改的返回 None。
pub fn from_text(old: &[u8], new: &str, read: Option<Codepage>, write: Option<Codepage>) -> Result<Option<Vec<u8>>> {
    back(detect(old), "", old, new, read, write, None, b"")
}

/// 成员的文本编回（按名字和内容认种类）；没改的返回 None。
#[cfg(test)]
pub fn from_text_named(name: &str, old: &[u8], new: &str, read: Option<Codepage>, write: Option<Codepage>) -> Result<Option<Vec<u8>>> {
    from_text_opts(name, old, new, read, write, None, b"")
}

/// 带可选 PSB 密钥与 DataPack IV 的成员文本编回。
pub fn from_text_opts(
    name: &str, old: &[u8], new: &str, read: Option<Codepage>, write: Option<Codepage>, psb_key: Option<u32>, datapack_iv: &[u8],
) -> Result<Option<Vec<u8>>> {
    back(detect_member(name, old), name, old, new, read, write, psb_key, datapack_iv)
}

#[allow(clippy::too_many_arguments)]
fn back(
    kind: Kind, name: &str, old: &[u8], new: &str, read: Option<Codepage>, write: Option<Codepage>, psb_key: Option<u32>, datapack_iv: &[u8],
) -> Result<Option<Vec<u8>>> {
    let out = match kind {
        Kind::Tjs2 => {
            if new.trim_start_matches('\u{FEFF}').trim_start().starts_with(".tjs2 ") {
                tjs2::assemble(new)?
            } else {
                let clean = new.strip_prefix('\u{FEFF}').unwrap_or(new);
                if crate::tjs::decompile::source(old).ok().is_some_and(|orig| orig.replace("\r\n", "\n") == clean.replace("\r\n", "\n")) {
                    return Ok(None);
                }
                crate::tjs::compile::compile_source(clean, name)?
            }
        }
        Kind::Psb => {
            let p = psb::Psb::parse_key(old, psb_key)?;
            if p.to_text() == new {
                return Ok(None);
            }
            p.from_text(new)?.build()?
        }
        Kind::DataPack => {
            // LZ4 怎么切是压缩器定的：内容没变就用原来的字节。
            let new = datapack::Pack::from_text(new)?;
            if datapack::Pack::parse(old, datapack_iv)? == new {
                return Ok(None);
            }
            new.build(datapack_iv)?
        }
        Kind::Text => {
            let t = text::decode(old, read)?;
            if t.text == new && write.is_none() {
                return Ok(None);
            }
            // 原文按读取编码有解不出的字节：编码多半不对，写回会把整篇按错的编码写。
            ensure!(!t.lossy, "{}", text::lossy_note(&t));
            text::encode(new, t.kind, write)?
        }
        _ => bail!("{}", tr!("不是脚本或文本", "not a script or text")),
    };
    Ok((out != old).then_some(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_and_text() {
        assert_eq!(detect(b"OggS"), Kind::Ogg);
        assert_eq!(detect(b"\0\0\x01\xBA...."), Kind::Video);
        assert_eq!(detect(b""), Kind::Other);
        let old = "\u{FEFF}本文[r]\r\n次\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>();
        assert_eq!(detect(&old), Kind::Text);
        let t = to_text(&old, None).unwrap();
        assert!(from_text(&old, &t, None, None).unwrap().is_none());
        let new = from_text(&old, &t.replace("本文", "正文"), None, None).unwrap().unwrap();
        assert!(to_text(&new, None).unwrap().contains("正文[r]"));
        assert!(to_text(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR", None).is_err());
    }

    /// 没有记号的文本按扩展名认；按读取编码解不开的照样导出（报出来），写回时报错。
    #[test]
    fn plain_text_by_extension() {
        let sjis = b"\x82\xa0=1\r\n";
        assert_eq!((detect(sjis), detect_member("a.ks", sjis), detect_member("a.bin", sjis)), (Kind::Other, Kind::Text, Kind::Other));
        let cp = Some(Codepage::Cp932);
        assert_eq!(to_text_named("a.ks", sjis, cp).unwrap(), ("あ=1\r\n".to_owned(), None));
        assert!(to_text_named("a.bin", sjis, cp).is_err());
        let bad = b"\x82\xa0\xFF=1\r\n";
        let (t, note) = to_text_named("a.ks", bad, cp).unwrap();
        assert!(note.is_some());
        assert!(from_text_named("a.ks", bad, &t, cp, None).unwrap().is_none());
        assert!(from_text_named("a.ks", bad, &t.replace('1', "2"), cp, None).is_err());
    }

    /// TJS2 字节码默认反编译为源码，编辑源码可回编为 `TJS2100\0` 字节码；旧式 `.tjs2 ` 反汇编输入保持兼容。
    #[test]
    fn tjs2_source_first_and_assembly_compat() {
        let src_in = "var greeting = \"hello\";\nfunction bump(x) {\n\treturn x + 1;\n}\n";
        let bc = crate::tjs::compile::compile_source(src_in, "test.tjs").unwrap();
        assert_eq!(detect_member("test.tjs", &bc), Kind::Tjs2);

        // 1) to_text_named 默认返回 TJS 源码而非 `.tjs2 ` 反汇编。
        let (decompiled, note) = to_text_named("test.tjs", &bc, None).unwrap();
        assert!(note.is_none(), "{note:?}");
        assert!(!decompiled.trim_start().starts_with(".tjs2 "), "{decompiled}");
        assert!(decompiled.contains("\"hello\"") && decompiled.contains("function bump"), "{decompiled}");

        // 2) 未修改源码回编返回 None；修改源码回编为合法 TJS2 字节码且反编译反映改动。
        assert!(from_text_named("test.tjs", &bc, &decompiled, None, None).unwrap().is_none());
        let edited = decompiled.replace("\"hello\"", "\"world\"");
        let new_bc = from_text_named("test.tjs", &bc, &edited, None, None).unwrap().expect("edited TJS2 source should rebuild");
        assert!(tjs2::is_tjs2(&new_bc));
        let (after, _) = to_text_named("test.tjs", &new_bc, None).unwrap();
        assert!(after.contains("\"world\"") && !after.contains("\"hello\""), "{after}");

        // 3) `.tjs2 ` 反汇编格式输入仍走汇编器（向后兼容）。
        let disasm = tjs2::disassemble(&bc).unwrap();
        assert!(disasm.starts_with(".tjs2 "));
        assert!(from_text_named("test.tjs", &bc, &disasm, None, None).unwrap().is_none());
        let disasm_edited = disasm.replace("\"hello\"", "\"asm_ok\"");
        let asm_bc = from_text_named("test.tjs", &bc, &disasm_edited, None, None).unwrap().expect("edited .tjs2 assembly should rebuild");
        assert!(tjs2::is_tjs2(&asm_bc));
        assert!(to_text_named("test.tjs", &asm_bc, None).unwrap().0.contains("\"asm_ok\""));
    }

    #[test]
    fn ogv_routes_to_video_and_tft_routes_to_font() {
        let mk_ogg_page = |payload: &[u8]| {
            let mut p = Vec::new();
            p.extend_from_slice(b"OggS");
            p.extend_from_slice(&[0u8; 22]);
            p.push(1); // 1 个分段
            p.push(payload.len() as u8);
            p.extend_from_slice(payload);
            p
        };
        assert_eq!(detect(&mk_ogg_page(b"\x80theora\x03\x02\x01")), Kind::Video);
        assert_eq!(detect(&mk_ogg_page(b"fishead\0\x03\x00")), Kind::Video);
        assert_eq!(detect(&mk_ogg_page(b"\x4fVP80\x01\x00")), Kind::Video);
        assert_eq!(detect(&mk_ogg_page(b"\x01vorbis\x00\x00")), Kind::Ogg);
        assert_eq!(detect(&mk_ogg_page(b"OpusHead\x01\x02")), Kind::Opus);
        assert_eq!(detect_member("op.ogv", &mk_ogg_page(b"\x01vorbis")), Kind::Video);
        assert_eq!(detect(b"TVP pre-rendered font\x1a\x01\x02"), Kind::Font);
        assert_eq!(detect(b"AJPM\x00\x00\x00\x00"), Kind::Amv);
        assert_eq!(detect(b"-- SIGNATURE - \r\nabcdef"), Kind::Text);
        assert_eq!(detect(b"Warning: Extracting this archive may infringe copyright."), Kind::Text);
        assert_eq!(detect(b"#2.00\r\n# Sound Loop Information\r\nLoop { From=0; To=100; }"), Kind::Text);
        assert_eq!(detect_member("data.xp3.sig", b"-- SIGNATURE - \r\n"), Kind::Text);
    }
}
