//! 预览用的小件：键值文本的表、影片的说明。

use vnab_core::browse::{Body, MovieSource, Row};

use crate::cli::size;

/// 去掉引号外的注释：返回 (内容, 注释)。`marks` 是注释起始符（ini 为 `;` 和 `#`，TOML 为 `#`，脚本只认 `;`——脚本里 `#` 是编号）。
pub fn split_comment<'a>(line: &'a str, marks: &[char]) -> (&'a str, &'a str) {
    let mut quote: Option<char> = None;
    let mut escaped = false;
    for (i, c) in line.char_indices() {
        match quote {
            Some(q) => {
                if escaped {
                    escaped = false;
                } else if c == '\\' && q == '"' {
                    escaped = true;
                } else if c == q {
                    quote = None;
                }
            }
            None if c == '"' || c == '\'' => quote = Some(c),
            None if marks.contains(&c) => return (line[..i].trim_end(), line[i + c.len_utf8()..].trim()),
            None => {}
        }
    }
    (line.trim_end(), "")
}

pub fn kv_rows(lines: &[String], mark: char) -> Vec<Row> {
    let mut rows = Vec::new();
    let one = [mark];
    let marks: &[char] = if mark == ';' { &[';', '#'] } else { &one };
    for (i, l) in lines.iter().enumerate() {
        let t = l.trim();
        if t.is_empty() {
            continue;
        }
        let (body, comment) = split_comment(t, marks);
        let pos = (i + 1).to_string();
        if body.starts_with('[') && body.ends_with(']') {
            rows.push(Row { pos, label: body.to_owned(), op: String::new(), args: String::new(), comment: comment.to_owned(), line: i, cells: Vec::new() });
            continue;
        }
        let (op, args) = match body.split_once('=') {
            // 键不含空白以外的特殊字符时才当作“键 = 值”；数组 / 表的续行原样放在值里。
            Some((k, v)) if !k.trim().is_empty() && !k.contains('{') && !k.contains('[') => (k.trim().to_owned(), v.trim().to_owned()),
            _ => (String::new(), body.to_owned()),
        };
        rows.push(Row { pos, label: String::new(), op, args, comment: comment.to_owned(), line: i, cells: Vec::new() });
    }
    rows
}

pub fn clock(secs: f64) -> String {
    format!("{}:{:04.1}", (secs / 60.0) as u32, secs % 60.0)
}

/// 十六进制加 ASCII 字节转储（每行 16 字节），供各引擎预览原始二进制头或未知文件。
pub fn hex_dump(b: &[u8]) -> Vec<String> {
    b.chunks(16)
        .enumerate()
        .map(|(i, c)| {
            let hex: Vec<String> = c.iter().map(|x| format!("{x:02X}")).collect();
            let ascii: String = c.iter().map(|&x| if (0x20..0x7F).contains(&x) { x as char } else { '.' }).collect();
            format!("{:08X}  {:<48} {ascii}", i * 16, hex.join(" "))
        })
        .collect()
}

/// Unix 纪元起的天数 → 公历 `(年, 月, 日)`（Howard Hinnant 的 `civil_from_days` 算法）。
pub const fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + if month <= 2 { 1 } else { 0 };
    (year, month as u32, day as u32)
}

/// Unix 秒数 → `YYYY-MM-DD hh:mm:ss`（UTC）。
pub fn utc_datetime(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn video_body(movie: MovieSource, len: u64) -> (String, Body) {
    let (info, body, _) = video_body_inspect(movie, len);
    (info, body)
}

/// 探测影片并返回 `(info, Body, Option<InspectReport>)`，供引擎同时挂入容器/全流/章节/标签元数据。
pub fn video_body_inspect(movie: MovieSource, len: u64) -> (String, Body, Option<vnab_core::inspect::InspectReport>) {
    match vnab_core::media::probe_video(&movie) {
        Ok(i) => {
            let audio = if i.has_audio { vnab_core::tr!(" · 有声音", " · with audio") } else { vnab_core::tr!(" · 无声音", " · no audio") };
            let length = if i.seconds > 0.0 { clock(i.seconds) } else { vnab_core::tr!("时长未知", "length unknown").to_owned() };
            let codec_tag =
                i.detail.as_ref().filter(|d| !d.video_codec.is_empty()).map(|d| format!(" · {}", d.video_codec.to_ascii_uppercase())).unwrap_or_default();
            let inspect = i.detail.as_ref().map(|d| d.to_inspect(i.width, i.height, i.fps, i.seconds)).filter(|r| !r.is_empty());
            (
                format!("{} · {}×{} · {:.2} fps · {length}{codec_tag}{audio} · {}", vnab_core::tr!("影片", "Video"), i.width, i.height, i.fps, size(len)),
                Body::Video(movie),
                inspect,
            )
        }
        Err(e) => (
            vnab_core::trf!("影片 · {}", "Video · {}", size(len)),
            Body::Info(vec![
                vnab_core::tr!("无法播放该视频：内置解码器（FFmpeg）无法打开它。", "This video cannot be played: the bundled decoder (FFmpeg) cannot open it.")
                    .to_owned(),
                format!("{e:#}"),
            ]),
            None,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_dump_and_utc_helpers() {
        let dump = hex_dump(b"Hello\x00World");
        assert_eq!(dump.len(), 1);
        assert!(dump[0].starts_with("00000000  48 65 6C 6C 6F 00 57 6F 72 6C 64"));
        assert!(dump[0].ends_with("Hello.World"));
        assert_eq!(utc_datetime(0), "1970-01-01 00:00:00");
        assert_eq!(utc_datetime(1_762_000_000), "2025-11-01 12:26:40");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
    }
}
