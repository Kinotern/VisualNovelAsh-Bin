//! 找名字用的字串：图、声音里带的文字（PNG 的文字块、TLG0 的标签、Ogg 的注释），程序（exe、插件 DLL）里的字串，
//! 游戏目录里封包外的文本。找出来的只是候选，哈希对上才认。

use std::io::Read;
use std::path::Path;

/// 常见图像编辑软件/色彩配置元数据键（如 Photoshop XMP XML、ImageMagick EXIF/IPTC 十六进制块）：
/// 单张 PNG 可达数十至数百 KB，绝不含 KiriKiri 资源文件名，提前跳过以免污染候选词与拖慢恢复。
pub(crate) fn is_noise_png_keyword(k: &[u8]) -> bool {
    let k = match k.iter().position(|&c| c == 0) {
        Some(i) => &k[..i],
        None => k,
    };
    let eq_ci = |a: &[u8], b: &[u8]| a.eq_ignore_ascii_case(b);
    let starts_ci = |a: &[u8], pre: &[u8]| a.len() >= pre.len() && a[..pre.len()].eq_ignore_ascii_case(pre);
    starts_ci(k, b"xml:com.adobe.") || starts_ci(k, b"raw profile type") || eq_ci(k, b"software") || eq_ci(k, b"creation time")
}

/// PNG 的 `tEXt`、`iTXt`、`zTXt` 块的关键字和内容（iTXt、zTXt 压缩的解开）。
pub fn png_text(b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let Some(mut rest) = b.strip_prefix(b"\x89PNG\r\n\x1a\n".as_slice()) else { return out };
    while rest.len() >= 12 {
        let len = u32::from_be_bytes([rest[0], rest[1], rest[2], rest[3]]) as usize;
        let (kind, body) = (&rest[4..8], rest.get(8..8 + len));
        let Some(body) = body else { break };
        let mut put = |k: &[u8], v: &[u8]| {
            out.push(String::from_utf8_lossy(k).into_owned());
            out.push(String::from_utf8_lossy(v).into_owned());
        };
        match kind {
            b"tEXt" => {
                if let Some((k, v)) = split0(body)
                    && !is_noise_png_keyword(k)
                {
                    // 规范是 Latin-1；当 UTF-8 读（多数工具写的是 UTF-8），解不开的字符换掉，只用来找候选。
                    put(k, v);
                }
            }
            b"zTXt" => {
                if let Some((k, v)) = split0(body)
                    && !is_noise_png_keyword(k)
                    && let Some(v) = v.get(1..).and_then(inflate)
                {
                    put(k, &v);
                }
            }
            b"iTXt" => {
                if let Some((k, v)) = split0(body)
                    && !is_noise_png_keyword(k)
                    && let [flag, _method, rest @ ..] = v
                    && let Some((_lang, rest)) = split0(rest)
                    && let Some((_translated, text)) = split0(rest)
                {
                    match flag {
                        0 => put(k, text),
                        _ => {
                            if let Some(t) = inflate(text) {
                                put(k, &t);
                            }
                        }
                    }
                }
            }
            b"IEND" => break,
            _ => {}
        }
        rest = rest.get(12 + len..).unwrap_or_default();
    }
    out
}

fn split0(b: &[u8]) -> Option<(&[u8], &[u8])> {
    let i = b.iter().position(|&c| c == 0)?;
    Some((b.get(..i)?, b.get(i + 1..)?))
}

fn inflate(b: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::ZlibDecoder::new(b).take(16 << 20).read_to_end(&mut out).ok()?;
    Some(out)
}

/// Ogg 的注释（Vorbis 的 `\x03vorbis`、Opus 的 `OpusTags` 包）：厂商串和每条 `键=值`。`b` 是文件开头。
pub fn ogg_comments(b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for marker in [b"\x03vorbis".as_slice(), b"OpusTags"] {
        let Some(at) = crate::pe::find(b, marker) else { continue };
        let mut r = b.get(at + marker.len()..).unwrap_or_default();
        let take = |r: &mut &[u8]| -> Option<String> {
            let n = u32::from_le_bytes(*r.first_chunk::<4>()?) as usize;
            let s = r.get(4..4 + n)?;
            *r = r.get(4 + n..)?;
            Some(String::from_utf8_lossy(s).into_owned())
        };
        let Some(vendor) = take(&mut r) else { continue };
        out.push(vendor);
        let Some(count) = r.first_chunk::<4>().map(|c| u32::from_le_bytes(*c)) else { continue };
        r = r.get(4..).unwrap_or_default();
        for _ in 0..count.min(1024) {
            let Some(c) = take(&mut r) else { break };
            out.extend(c.split_once('=').map(|(_, v)| v.to_owned()));
            out.push(c);
        }
    }
    out
}

/// 程序里的字串：可打印 ASCII 连续 4 个以上；UTF-16LE 连续 3 个以上（ASCII、假名、汉字、全角，至少有一个 ASCII）。
pub fn binary_strings(b: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut run = String::new();
    for &c in b {
        if (0x20..0x7F).contains(&c) {
            run.push(char::from(c));
        } else {
            if run.len() >= 4 {
                out.push(std::mem::take(&mut run));
            }
            run.clear();
        }
    }
    if run.len() >= 4 {
        out.push(std::mem::take(&mut run));
    }
    let wide = |w: u16| matches!(w, 0x20..=0x7E | 0x3000..=0x30FF | 0x4E00..=0x9FFF | 0xFF01..=0xFF9F);
    for start in [0, 1] {
        let words = b.get(start..).unwrap_or_default().as_chunks::<2>().0;
        let mut run: Vec<u16> = Vec::new();
        for w in words.iter().map(|p| u16::from_le_bytes(*p)).chain([0]) {
            if wide(w) {
                run.push(w);
                continue;
            }
            // 至少有一个 ASCII（扩展名、分隔符）：单字节的 ASCII 文本两两拼成的码元都在汉字区，没有 ASCII，不收这种。
            if run.len() >= 3 && run.iter().any(|w| *w < 0x80) {
                out.push(String::from_utf16_lossy(&run));
            }
            run.clear();
        }
    }
    out
}

/// 私钥类的文件（`.key`、`.pem`、`.pub`、`私钥.*`）：不打开。
fn private_key(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(ext.as_str(), "key" | "pem" | "pub") || p.file_stem().is_some_and(|s| s.to_string_lossy() == "私钥")
}

/// 明显不含脚本或 PE 字符串的常见二进制扩展名：跳过，避免整文件读入内存。
fn skip_binary_ext(p: &Path) -> bool {
    let ext = p.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    matches!(
        ext.as_str(),
        "png"
            | "jpg"
            | "jpeg"
            | "bmp"
            | "webp"
            | "tlg"
            | "ogg"
            | "opus"
            | "wav"
            | "mp3"
            | "mp4"
            | "wmv"
            | "mpg"
            | "avi"
            | "mkv"
            | "ttf"
            | "otf"
            | "woff"
            | "woff2"
            | "pdf"
    )
}

/// 大于 64 KB 的非 PE 文件先探前 4 KB：无文本记号且含 NUL 的二进制直接跳过，避免整文件读入几十 MB。
fn skip_large_binary(p: &Path, len: u64) -> bool {
    if len <= 64 << 10 {
        return false;
    }
    let Ok(mut f) = std::fs::File::open(p) else { return true };
    let mut buf = [0u8; 4096];
    let mut n = 0usize;
    while n < buf.len() {
        match f.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return true,
        }
    }
    let head = &buf[..n];
    !head.starts_with(b"MZ") && !crate::text::is_text(head) && head.contains(&0)
}

/// 游戏目录里封包外的文件里的字串：根上和下一层的（工作目录 `skip` 不算），exe / DLL 取字串，文本（严格解得开的）
/// 取全文，封包和别的二进制不看。返回（文本，看了几个文件）。
pub fn outside(root: &Path, skip: &Path) -> (String, usize) {
    let mut files = Vec::new();
    let list = |d: &Path| -> Vec<std::path::PathBuf> {
        let mut v: Vec<_> = std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path()).collect();
        v.sort();
        v
    };
    let norm =
        |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()).to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let skip_norm = norm(skip);
    for p in list(root) {
        if p.is_dir() {
            if norm(&p) != skip_norm {
                files.extend(list(&p).into_iter().filter(|p| p.is_file()));
            }
        } else {
            files.push(p);
        }
    }
    use rayon::prelude::*;
    let parts: Vec<(String, usize)> = files
        .par_iter()
        .filter_map(|p| {
            let meta = std::fs::metadata(p).ok()?;
            let len = meta.len();
            if len > 64 << 20 || private_key(p) || skip_binary_ext(p) || crate::xp3::is_xp3(p) || skip_large_binary(p, len) {
                return None;
            }
            let b = std::fs::read(p).ok()?;
            if b.starts_with(b"MZ") {
                let mut chunk = String::new();
                for s in binary_strings(&b) {
                    chunk.push_str(&s);
                    chunk.push('\n');
                }
                Some((chunk, 1))
            } else {
                let decoded = super::decodings(&b);
                if decoded.is_empty() {
                    return None;
                }
                let mut chunk = String::new();
                for t in decoded {
                    chunk.push_str(&t);
                    chunk.push('\n');
                }
                Some((chunk, 1))
            }
        })
        .collect();
    let total_len: usize = parts.iter().map(|(s, _)| s.len()).sum();
    let mut text = String::with_capacity(total_len);
    let mut n = 0;
    for (chunk, count) in parts {
        text.push_str(&chunk);
        n += count;
    }
    (text, n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_ogg_and_binary_strings() {
        let chunk = |kind: &[u8], body: &[u8]| {
            let mut c = u32::try_from(body.len()).unwrap().to_be_bytes().to_vec();
            c.extend(kind);
            c.extend(body);
            c.extend([0; 4]);
            c
        };
        let z = {
            let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            std::io::Write::write_all(&mut e, "bg01.png".as_bytes()).unwrap();
            e.finish().unwrap()
        };
        let png = [
            b"\x89PNG\r\n\x1a\n".to_vec(),
            chunk(b"tEXt", b"Title\0al_circle.png"),
            chunk(b"tEXt", b"Software\0Adobe ImageReady"),
            chunk(b"iTXt", b"XML:com.adobe.xmp\0\0\0\0\0<x:xmpmeta>bg_TIME_noise.png</x:xmpmeta>"),
            chunk(b"iTXt", &[b"k\0\x01\0\0\0".as_slice(), &z].concat()),
            chunk(b"IEND", b""),
            chunk(b"tEXt", b"after\0no"),
        ]
        .concat();
        assert_eq!(png_text(&png), ["Title", "al_circle.png", "k", "bg01.png"]);
        let mut ogg = b"OggS....\x03vorbis".to_vec();
        for s in ["vendor", ""] {
            if s.is_empty() {
                ogg.extend(1u32.to_le_bytes());
                ogg.extend(10u32.to_le_bytes());
                ogg.extend(b"TITLE=se01");
            } else {
                ogg.extend(6u32.to_le_bytes());
                ogg.extend(s.as_bytes());
            }
        }
        assert_eq!(ogg_comments(&ogg), ["vendor", "se01", "TITLE=se01"]);
        let mut b = b"\0\0startup.tjs\0ab\0".to_vec();
        b.extend("\0えらぶ.ks".encode_utf16().flat_map(u16::to_le_bytes));
        b.push(0);
        let s = binary_strings(&b);
        assert!(s.contains(&"startup.tjs".to_owned()) && s.contains(&"えらぶ.ks".to_owned()) && !s.contains(&"ab".to_owned()), "{s:?}");
    }

    #[test]
    fn outside_skips_junk_binaries_but_keeps_pe_and_scripts() {
        let t = crate::samples::TempDir::new("meta-outside");
        let work = t.0.join("workplace");
        std::fs::create_dir_all(&work).unwrap();
        // 明确跳过的非文本扩展名（即便内容像文本也不读）。
        std::fs::write(t.0.join("cover.png"), "SKIP_PNG_TOKEN").unwrap();
        std::fs::write(t.0.join("voice.ogg"), "SKIP_OGG_TOKEN").unwrap();
        // 大于 64 KB 且前 4 KB 含 NUL 的未知二进制：跳过。
        let mut big_bin = vec![0u8; 80 << 10];
        big_bin[100..114].copy_from_slice(b"SKIP_BIN_TOKEN");
        std::fs::write(t.0.join("junk.dat"), &big_bin).unwrap();
        // 大于 64 KB 的 PE（MZ 开头含 NUL）：必须保留。
        let mut big_pe = vec![0u8; 80 << 10];
        big_pe[0..2].copy_from_slice(b"MZ");
        big_pe[100..113].copy_from_slice(b"pe_target.tjs");
        std::fs::write(t.0.join("plugin.tpm"), &big_pe).unwrap();
        // 大于 64 KB 的 UTF-16LE BOM 文本（含 NUL）：必须保留。
        let mut big_u16 = vec![0xFFu8, 0xFE];
        let body = format!("utf16_target.ks\n{}", "a".repeat(40_000));
        big_u16.extend(body.encode_utf16().flat_map(u16::to_le_bytes));
        std::fs::write(t.0.join("script_u16.ks"), &big_u16).unwrap();
        // 大于 64 KB 的无 BOM 文本（不含 NUL）：必须保留。
        let big_txt = format!("plain_target.ks\n{}", "b".repeat(70_000));
        std::fs::write(t.0.join("script_plain.ks"), &big_txt).unwrap();

        let (text, count) = outside(&t.0, &work);
        assert_eq!(count, 3);
        assert!(text.contains("pe_target.tjs") && text.contains("utf16_target.ks") && text.contains("plain_target.ks"));
        assert!(!text.contains("SKIP_PNG_TOKEN") && !text.contains("SKIP_OGG_TOKEN") && !text.contains("SKIP_BIN_TOKEN"));
    }
}
