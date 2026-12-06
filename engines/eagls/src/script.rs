//! 脚本（`.dat`）：加密的脚本源码 + 标签表。
//!
//! ```text
//! 0x000  标签表：100 项 × { 名字[32]（0 结尾、0 填充）, u32 标签在正文里的位置 }，没用到的项全 0
//! 0xE10  正文（脚本源码，窄字节文本）
//! 之后   1 字节 0（正文的结束符，和正文一起加密）
//! 末尾   1 字节：加密种子
//! ```
//!
//! - 加密：正文每隔一个字节（第 0、2、4……个）用 C 运行库发生器按数据密钥异或，种子是文件最后一个字节按有符号数扩展
//!   （见 [`crate::crypt`]）。结束符算在正文里：它落在偶数位置时也被异或，所以文件里倒数第二个字节不一定是 0。
//!   标签表和种子不加密。引擎的脚本缓冲不清零，靠这个结束符知道脚本到哪为止。
//! - 标签：正文里的 `$名字`（引号外，名字到行尾为止）就是一个标签，标签表按出现的顺序记下名字和 `$` 的位置。
//!   所以标签表完全由正文决定——导出的文本里不写标签表，写回时重新生成（最多 100 个、名字最多 31 字节）。
//! - 换行：标签行以 LF 结尾，其余行以 CRLF 结尾。
//!
//! ## 导出的文本
//!
//! ```text
//! ;! vnab 脚本：SCPACK.idx/sca18.dat
//! .encoding cp932
//! .seed 3A
//! $sca18
//! 52("_GRPName","black")
//! &27431"「……」"
//! ```
//!
//! 开头是说明行（`;`）和几条指示：`.encoding` 是正文的编码（写回也按它，可以改成 gbk 等），`.seed` 是加密种子（文件最后一个字节）。
//! `.seed` 之后全部是正文，一行对应原文的一行：以 `$` 开头的行写回时以 LF 结尾，其余以 CRLF 结尾；
//! 不合这个规律的地方用转义标出（标签行原来是 CRLF 结尾的写成 `$名字{\x0D}`，行中间单独的 LF 写成 `{\x0A}`），
//! 不能原样表示的字节也是 `{\xHH}`。没改过的文本写回与原文件逐字节相同。
//! 标签表与正文对不上的脚本（没见过）导出时多一行 `.labels 十六进制`，写回照抄它（正文改了就报错，见 [`Script::build_over`]）；结束符不是 0 的（也没见过）多一行 `.terminator 十六进制`。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use crate::crypt;
use crate::text::{self, Codepage};

/// 标签表的项数、每项的字节数、整个表的长度。
pub const LABELS: usize = 100;
const LABEL_ROW: usize = 36;
const LABEL_NAME: usize = 32;
pub const HEADER: usize = LABELS * LABEL_ROW;
/// 导出文本里 `.layout` 指示的值：正文按 [`crate::layout`] 排过版。
pub const LAYOUT: &str = "1";

/// 一个脚本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    /// 正文（已解密的原始字节）。
    pub body: Vec<u8>,
    /// 正文后面的结束符（解密后的，正常是 0）和加密种子（文件最后一个字节）。
    pub tail: [u8; 2],
    /// 标签表与“由正文生成的”不一样时，原样保留在这里。
    pub labels: Option<Vec<u8>>,
}

/// 正文里的标签：(名字, `$` 的位置)。按引擎顶层分派切出的语句里以 `$` 开头的那些（[`crate::ir::statement_spans`]，
/// 逆向笔记 §2.1：`$` 语句读到 CR / LF 为止），不是按前后字符推断；名字是空的不算。
/// 切语句只看 0x40 以下的分隔符（`"` `(` `)` `,` `$` CR LF……），这些字节不会是 cp932 / GBK 等双字节字的第二个字节，
/// 所以不用知道正文的编码。
pub fn labels_in(body: &[u8]) -> Vec<(&[u8], usize)> {
    crate::ir::statement_spans(body)
        .into_iter()
        .filter(|(b, _)| *b == b'$')
        .filter_map(|(_, r)| {
            let name = body.get(r.start + 1..r.end)?;
            (!name.is_empty()).then_some((name, r.start))
        })
        .collect()
}

/// 由正文生成标签表。标签太多、名字太长时出错。
pub fn label_table(body: &[u8]) -> Result<Vec<u8>> {
    let labels = labels_in(body);
    ensure!(
        labels.len() <= LABELS,
        "{}",
        tr!(
            format!("标签 {} 个，超过了 {LABELS} 个的上限", labels.len()),
            format!(
                "{} {} {} the limit of {LABELS}",
                labels.len(),
                vnab_core::log::noun(labels.len(), "labels"),
                vnab_core::log::verb(labels.len(), "exceeds", "exceed")
            )
        )
    );
    let mut table = vec![0u8; HEADER];
    for (k, (name, at)) in labels.into_iter().enumerate() {
        ensure!(
            name.len() < LABEL_NAME,
            "{}",
            trf!("标签 ${} 太长（最多 {} 字节）", "label ${} is too long (at most {} bytes)", String::from_utf8_lossy(name), LABEL_NAME - 1)
        );
        let row = &mut table[k * LABEL_ROW..(k + 1) * LABEL_ROW];
        row[..name.len()].copy_from_slice(name);
        row[LABEL_NAME..].copy_from_slice(&u32::try_from(at)?.to_le_bytes());
    }
    Ok(table)
}

impl Script {
    /// 解密并解析。
    pub fn parse(bytes: &[u8], key: &[u8]) -> Result<Self> {
        ensure!(bytes.len() >= HEADER + 2, "{}", tr!("脚本太短（不到一张标签表）", "script is too short (smaller than the label table)"));
        let n = bytes.len();
        let tail = [bytes[n - 2], bytes[n - 1]];
        // 结束符和正文一起解密。
        let mut body = bytes[HEADER..n - 1].to_vec();
        crypt::xor_crand(&mut body, Self::seed(tail), key, 2)?;
        let Some(end) = body.pop() else { bail!("{}", tr!("脚本太短（没有结束符）", "script is too short (no terminator)")) };
        let tail = [end, tail[1]];
        let labels = (label_table(&body).ok().as_deref() != Some(&bytes[..HEADER])).then(|| bytes[..HEADER].to_vec());
        Ok(Self { body, tail, labels })
    }

    /// 加密种子：最后一个字节按有符号数扩展。
    fn seed(tail: [u8; 2]) -> u32 {
        tail[1] as i8 as i32 as u32
    }

    /// 生成脚本文件（标签表按正文重新生成，除非原表与正文不匹配而被保留）。
    pub fn build(&self, key: &[u8]) -> Result<Vec<u8>> {
        let mut out = match &self.labels {
            Some(t) => {
                ensure!(t.len() == HEADER, "{}", tr!("保留的标签表长度不对", "the kept label table has the wrong length"));
                t.clone()
            }
            None => label_table(&self.body)?,
        };
        let mut body = self.body.clone();
        body.push(self.tail[0]);
        crypt::xor_crand(&mut body, Self::seed(self.tail), key, 2)?;
        out.extend_from_slice(&body);
        out.push(self.tail[1]);
        Ok(out)
    }

    /// 改过的脚本写回：和 [`Self::build`] 一样，另外核对两件事——
    /// 原脚本的标签表与正文不匹配（`.labels` 原样保留）时正文不能改（保留的表里的位置是旧正文的，引擎按它跳转会跳错）；
    /// 正文比任何一代引擎的脚本缓冲都长（[`BUFFER_NEW`]）时报错（引擎截断）。
    pub fn build_over(&self, original: &Script, key: &[u8]) -> Result<Vec<u8>> {
        if self.labels.is_some() && self.body != original.body {
            bail!(
                "{}",
                tr!(
                    "这个脚本的标签表和正文不匹配（文本里有 .labels 行，原样保留的表）：表里的位置对应旧正文，正文改了引擎会跳错，不能写回",
                    "this script's label table does not match its body (the .labels line keeps the original table): its positions belong to the old body, so a changed body cannot be written back"
                )
            );
        }
        let len = self.body.len() + 1;
        ensure!(
            len <= BUFFER_NEW,
            "{}",
            trf!(
                "正文 {len} 字节，超过引擎的脚本缓冲（{BUFFER_NEW} 字节，exe 里 ReadFile 写死的），引擎会截断",
                "the body is {len} bytes, more than the engine's script buffer ({BUFFER_NEW} bytes, fixed in the exe's ReadFile call); it would be truncated"
            )
        );
        self.build(key)
    }

    /// 导出成可编辑的文本（见模块说明）。`name` 写在第一行的说明里。
    pub fn to_text(&self, name: &str, cp: Codepage) -> String {
        self.to_text_with(name, cp, true)
    }

    /// 同 [`Self::to_text`]；`formatted` 为假时正文不排版（一行对应原文一行，语句挤在一起的原样）。
    pub fn to_text_with(&self, name: &str, cp: Codepage, formatted: bool) -> String {
        let mut out = String::with_capacity(self.body.len() * 2);
        let _ = writeln!(out, ";! {}", trf!("vnab 脚本：{name}", "vnab script: {name}"));
        let _ = writeln!(
            out,
            ";! {}",
            tr!(
                "$ 开头的行是标签（标签表写回时自动生成）；.encoding 是正文的编码，写回也按它",
                "lines starting with $ are labels (the label table is rebuilt on import); .encoding is the body encoding, also used to write back"
            )
        );
        let body = self.body_text(cp);
        let laid = if formatted { crate::layout::format(&body).map(|body| crate::vm::command_names(&body, true).into_owned()) } else { None };
        if laid.is_some() {
            let _ = writeln!(
                out,
                ";! {}",
                tr!(
                    "正文排过版：一行一条语句，行尾的 \\ 表示原脚本里下一条接在同一行；命令业务名、name、if / else / until / break、a + 1 写回时还原成引擎写法",
                    "the body is laid out: one statement per line, a trailing \\ means the next one follows on the same line in the original; command names, name, if / else / until / break and a + 1 return to the engine's notation on import"
                )
            );
        }
        let _ = writeln!(out, ".encoding {}", cp.name());
        if let Some(t) = &self.labels {
            let _ = writeln!(out, ".labels {}", crate::io::hex(t));
        }
        if laid.is_some() {
            let _ = writeln!(out, ".layout {LAYOUT}");
        }
        if self.tail[0] != 0 {
            let _ = writeln!(out, ".terminator {}", crate::io::hex(&self.tail[..1]));
        }
        let _ = writeln!(out, ".seed {}", crate::io::hex(&self.tail[1..]));
        out.push_str(laid.as_deref().unwrap_or(&body));
        out
    }

    /// 正文的文本：一行对应原文的一行（行尾的换行符按规则省掉，不合规律的用转义标出，见模块说明）。
    pub fn body_text(&self, cp: Codepage) -> String {
        let mut out = String::with_capacity(self.body.len() * 2);
        let decoded = text::decode(&self.body, cp);
        let mut line = String::new();
        let mut rest = decoded.as_str();
        while let Some(at) = rest.find('\n') {
            let (seg, after) = (&rest[..at], &rest[at + 1..]);
            rest = after;
            line.push_str(seg);
            let label = line.starts_with('$');
            match (line.ends_with('\r'), label) {
                // 普通行以 CRLF 结尾：导入时按规则补回。
                (true, false) => {
                    line.pop();
                }
                // 标签行以 LF 结尾：同上。
                (false, true) => {}
                // 标签行却是 CRLF 结尾：把 CR 标出来（LF 仍由规则补）。
                (true, true) => {
                    line.pop();
                    line.push_str("{\\x0D}");
                }
                // 普通行里单独的 LF：标出来，这一行继续。
                (false, false) => {
                    line.push_str("{\\x0A}");
                    continue;
                }
            }
            out.push_str(&line);
            out.push('\n');
            line.clear();
        }
        // 最后一段没有换行符。
        line.push_str(rest);
        out.push_str(&line);
        out
    }

    /// 从导出的文本读回，正文按文本里 `.encoding` 写的编码编回字节。返回脚本和用的编码。
    pub fn from_text(src: &str) -> Result<(Self, Codepage)> {
        Self::from_text_with(src, None)
    }

    /// 同 [`Self::from_text`]，`write` 给了就用它当写回编码（不管文本里写的是什么）。
    pub fn from_text_with(src: &str, write: Option<Codepage>) -> Result<(Self, Codepage)> {
        let (script, _, to) = Self::from_text_full(src, write)?;
        Ok((script, to))
    }

    /// 同 [`Self::from_text_with`]，同时返回文本里 `.encoding` 声明的原编码与最终写回编码。
    /// 写回编码与原编码不同时，先用 [`text::recode`] 还原重码字转义再按目标编码写出。
    pub fn from_text_full(src: &str, write: Option<Codepage>) -> Result<(Self, Codepage, Codepage)> {
        let src = src.strip_prefix('\u{FEFF}').unwrap_or(src);
        let normalized = src.replace("\r\n", "\n");
        let mut rest = normalized.as_str();
        let (mut cp, mut tail, mut labels, mut laid, mut terminator) = (None, None, None, false, 0u8);
        // 开头的说明行和指示，到 `.seed` 为止。
        loop {
            let (line, after) = rest.split_once('\n').unwrap_or((rest, ""));
            let t = line.trim();
            if let Some(v) = t.strip_prefix(".encoding ") {
                cp = Some(Codepage::parse(v.trim())?);
            } else if let Some(v) = t.strip_prefix(".labels ") {
                labels = Some(crate::io::unhex(v.trim())?);
            } else if let Some(v) = t.strip_prefix(".layout ") {
                ensure!(
                    v.trim() == LAYOUT,
                    "{}",
                    trf!("未知的排版 .layout {}（当前版本仅支持 {LAYOUT}）", "unknown .layout {} (this version only knows {LAYOUT})", v.trim())
                );
                laid = true;
            } else if let Some(v) = t.strip_prefix(".terminator ") {
                let b = crate::io::unhex(v.trim())?;
                terminator = *b.first().filter(|_| b.len() == 1).context(tr!(".terminator 要正好一个字节", ".terminator needs exactly one byte"))?;
            } else if let Some(v) = t.strip_prefix(".seed ") {
                let b = crate::io::unhex(v.trim())?;
                let seed = *b.first().filter(|_| b.len() == 1).context(tr!(".seed 要正好一个字节", ".seed needs exactly one byte"))?;
                tail = Some([terminator, seed]);
                rest = after;
                break;
            } else if !(t.is_empty() || t.starts_with(';')) {
                bail!(
                    "{}",
                    tr!(
                        "文本开头缺少 .seed 行（它之前只能有 ; 说明行和 .encoding / .labels / .layout）",
                        "missing the .seed line at the top (only ; comments and .encoding / .labels / .layout may come before it)"
                    )
                );
            }
            if after.is_empty() && !line.is_empty() && tail.is_none() && rest == line {
                bail!("{}", tr!("文本里没有 .seed 行", "the text has no .seed line"));
            }
            if rest.is_empty() {
                bail!("{}", tr!("文本里没有 .seed 行", "the text has no .seed line"));
            }
            rest = after;
        }
        // .encoding 必填（导出时总会写）：没写报错，不猜。
        let from = cp.context(tr!("文本开头缺少 .encoding 行：重新导出", "the .encoding line is missing at the top: export again"))?;
        let to = write.unwrap_or(from);
        let tail = tail.context(tr!("文本里没有 .seed 行", "the text has no .seed line"))?;
        // 排过版的先还原成一行对应原文一行的样子。
        let plain;
        if laid {
            let clean = crate::resource_notes::strip(rest);
            let numeric = crate::vm::command_numbers(&clean)?;
            plain = crate::layout::unformat(&numeric)?;
            rest = &plain;
        }
        // 正文：每行按规则补回换行符（最后一段没有）。
        let mut body_text = String::with_capacity(rest.len() + rest.len() / 16);
        let mut lines = rest.split('\n').peekable();
        while let Some(line) = lines.next() {
            body_text.push_str(line);
            if lines.peek().is_some() {
                body_text.push_str(if line.starts_with('$') { "\n" } else { "\r\n" });
            }
        }
        let body = if to == from { text::encode(&body_text, to)? } else { text::encode(&text::recode(&body_text, from, to)?, to)? };
        Ok((Self { body, tail, labels }, from, to))
    }
}

/// 引擎给每个脚本线程的缓冲：exe 里 `ReadFile` 写死的长度，早期版本为 100000、后续版本为 500000，
/// 脚本比它长就被截断。本工具还不能从 exe 定位这个调用（调用是经寄存器的），所以写回时超过 500000 报错，超过 100000 只提醒。
pub const BUFFER_OLD: usize = 100_000;
pub const BUFFER_NEW: usize = 500_000;

/// 用引擎 exe 的首字节规则（`lead`，见 [`crate::exe::Exe::lead`]）读这份正文，会读错多少处、第一处在第几行。
///
/// 引擎分词、跳过块、认句中代码都靠“这个字节是不是双字节的首字节”，而这个判断写死成日文的范围。
/// 正文是别的编码（如 GBK）时，首字节落在范围外的字（0xA1–0xDF 开头）被当成单字节，
/// 它的第二个字节可能正好是 `"` `{` `}` `,` 这类符号，或者是范围里的值、把后面一个字节吞掉。
/// 这里按 `cp` 的规则找出真正的字符边界，再按引擎的规则走一遍，数两边不匹配的地方。
/// 改过这个范围的 exe（汉化版常见，上限改成 0xFE）不受影响。
pub fn engine_misreads(body: &[u8], cp: Codepage, engine_lead: &dyn Fn(u8) -> bool) -> Option<(usize, usize)> {
    // 真正的字符长度。
    let true_len = |i: usize| -> usize {
        let b = body[i];
        let n = match cp {
            Codepage::Cp932 if matches!(b, 0x81..=0x9F | 0xE0..=0xFC) => 2,
            Codepage::Utf8 => match b {
                0xC0..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF7 => 4,
                _ => 1,
            },
            Codepage::Gb18030 if b >= 0x81 && body.get(i + 1).is_some_and(|n| n.is_ascii_digit()) => 4,
            Codepage::Gbk | Codepage::Gb18030 | Codepage::Big5 | Codepage::Cp949 if b >= 0x81 => 2,
            Codepage::EucJp => match b {
                0x8F => 3,
                0x8E | 0xA1..=0xFE => 2,
                _ => 1,
            },
            Codepage::Utf16Le | Codepage::Utf16Be => 2,
            // 单字节编码（西欧、西里尔文……）和 7 位的 ISO-2022-JP：一个字节一个字符。
            _ => 1,
        };
        n.min(body.len() - i)
    };
    let (mut count, mut first, mut line) = (0, 0, 1);
    // 引擎读到的位置：它认为下一个字符从哪开始。
    let mut engine_at = 0;
    let mut i = 0;
    while i < body.len() {
        let n = true_len(i);
        if body[i] == b'\n' {
            line += 1;
        }
        // 引擎这时正好也在字符开头吗？它对这个字符的长度判断一样吗？
        let engine_n = if engine_lead(body[i]) { 2 } else { 1 };
        let aligned = engine_at == i;
        // 对不上的两种情况：引擎还陷在上一个字符里（把这个字符的开头吞了），或者它把一个多字节字符拆开、拆出来的后续字节里有 ASCII 符号 / 首字节。
        let split_badly = aligned && engine_n < n && body[i + engine_n..i + n].iter().any(|&t| b"\"'{}(),=<_@:;#&$\\".contains(&t) || engine_lead(t));
        if (!aligned && body[i] < 0x80) || split_badly {
            count += 1;
            if first == 0 {
                first = line;
            }
        }
        if aligned {
            engine_at = i + engine_n;
        }
        // 引擎落在字符中间时，让它按自己的规则继续往前走。
        while engine_at < i + n {
            engine_at += if engine_lead(body[engine_at]) { 2 } else { 1 };
        }
        i += n;
    }
    (count > 0).then_some((count, first))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Vec<u8> {
        crypt::Keys::default().data
    }

    /// 没改过的引擎（首字节上限 0xA0）读 GBK：首字节在 A1–DF 的字被拆开，第二个字节是符号或落在 E0–FC 时就读错；
    /// 改过的 exe（上限 0xFE）不读错。
    #[test]
    fn engine_reads_gbk() {
        let enc = |t: &str| text::encode(t, Codepage::Gbk).unwrap();
        let original = |b: u8| matches!(b, 0x81..=0xA0 | 0xE0..=0xFC);
        let patched = |b: u8| matches!(b, 0x81..=0xFE);
        // “这”= D5 E2：E2 被当首字节，吞掉后面的引号。
        assert_eq!(engine_misreads(&enc("&1\"这\"\n"), Codepage::Gbk, &original).map(|m| m.1), Some(1));
        assert_eq!(engine_misreads(&enc("&1\"这\"\n"), Codepage::Gbk, &patched), None);
        // “啊”= B0 A1：两个字节都不在范围里，各当单字节，没有影响。
        assert_eq!(engine_misreads(&enc("&1\"啊啊\"\r\n"), Codepage::Gbk, &original), None);
        assert_eq!(engine_misreads(&[0x82, 0xA0], Codepage::Cp932, &original), None);
    }

    #[test]
    fn roundtrip() {
        // 标签行 LF、普通行 CRLF；一个 CRLF 结尾的标签；行中单独的 LF；引号里的 $ 不是标签；结尾没有换行。
        let body = "$start\n\r\n52(\"_A\",\"$x\")\r\n&1\"「あ」\"#優衣\r\n$end\r\n1,\n2\r\n41(\"z\",0)".to_owned();
        let s = Script { body: text::encode(&body, Codepage::Cp932).unwrap(), tail: [0, 0x83], labels: None };
        let file = s.build(&key()).unwrap();
        assert_eq!(&file[..5], b"start");
        assert_eq!(&file[32..36], [0, 0, 0, 0]);
        assert_eq!(&file[36..39], b"end");
        let back = Script::parse(&file, &key()).unwrap();
        assert_eq!(back, s);
        assert_eq!(labels_in(&s.body).iter().map(|l| l.0).collect::<Vec<_>>(), [&b"start"[..], b"end"]);
        // 式子里的 $ 不是标签；接在正文后面的是。
        let mid = b"$a\n_w=$2,\r\n&1\"x\"$b\n";
        assert_eq!(labels_in(mid).iter().map(|l| l.0).collect::<Vec<_>>(), [&b"a"[..], b"b"]);
        let t = s.to_text_with("T.idx/a.dat", Codepage::Cp932, false);
        // 默认是排过版的：多一行 .layout，读回一样。
        let laid = s.to_text("T.idx/a.dat", Codepage::Cp932);
        assert!(laid.contains(".layout 1\n.seed 83\n$start\n\nset_string(\"_A\", \"$x\")\ntext(1, \"「あ」\") \\\nname(\"優衣\")\n"), "{laid}");
        assert_eq!(Script::from_text(&laid).unwrap().0, s);
        assert!(t.contains(".encoding cp932\n.seed 83\n$start\n\n52(\"_A\",\"$x\")\n&1\"「あ」\"#優衣\n$end{\\x0D}\n1,{\\x0A}2\n41(\"z\",0)"), "{t}");
        let (again, cp) = Script::from_text(&t).unwrap();
        assert_eq!((again.clone(), cp), (s.clone(), Codepage::Cp932));
        // 旧版 `; ` 开头注释同样兼容解析。
        assert_eq!(Script::from_text(&t.replace(";! ", "; ")).unwrap().0, s);
        // Windows 换行的文本、带 BOM 也一样。
        assert_eq!(Script::from_text(&format!("\u{FEFF}{}", t.replace('\n', "\r\n"))).unwrap().0, s);
        // 改正文、加一个标签：标签表跟着变。
        let edited = t.replace("&1\"「あ」\"", "$mid\n&1\"「い」\"");
        let (e, _) = Script::from_text(&edited).unwrap();
        let f = e.build_over(&s, &key()).unwrap();
        assert_eq!(&f[36..39], b"mid");
        assert_eq!(&f[72..75], b"end");
        assert_eq!(Script::parse(&f, &key()).unwrap(), e);
        // 换编码写回：.encoding 改成 gbk。
        let (g, cp) = Script::from_text(&t.replace(".encoding cp932", ".encoding gbk").replace("「あ」", "“啊”").replace("優衣", "优衣")).unwrap();
        assert_eq!(cp, Codepage::Gbk);
        assert!(g.body.windows(2).any(|w| w == [0xB0, 0xA1]));
        assert!(Script::from_text("no header\n").is_err());
        // 没有 .encoding、种子写成 .tail（以前的写法）：报错。
        assert!(Script::from_text(&t.replace(".encoding cp932\n", "")).is_err());
        assert!(Script::from_text(&t.replace(".seed 83", ".tail 0083")).is_err());
        // .terminator 必须是正好 1 个字节。
        assert!(Script::from_text(&t.replace(".seed 83", ".terminator 0001\n.seed 83")).is_err());
        // 跨编码写回（--encoding gbk）：CP932 NEC 重码字 0x8790（≒）通过 text::recode 按字符编成 GBK，不再直接吐 CP932 字节。
        let nec = Script { body: b"$a\n&1\"A\x87\x90\"\r\n".to_vec(), tail: [0, 1], labels: None };
        let nec_txt = nec.to_text_with("nec", Codepage::Cp932, false);
        let (recoded, from, to) = Script::from_text_full(&nec_txt, Some(Codepage::Gbk)).unwrap();
        assert_eq!((from, to), (Codepage::Cp932, Codepage::Gbk));
        assert_eq!(text::decode(&recoded.body, Codepage::Gbk), "$a\n&1\"A≒\"\r\n");
    }

    /// 标签表和正文不匹配的脚本：原表保留，正文不改可以写回，改了报错；太长报错。
    #[test]
    fn kept_labels_and_length() {
        let s = Script { body: b"$a\n1()\r\n".to_vec(), tail: [0, 1], labels: None };
        let mut file = s.build(&key()).unwrap();
        file[32] = 9;
        let odd = Script::parse(&file, &key()).unwrap();
        assert!(odd.labels.is_some());
        let t = odd.to_text_with("x", Codepage::Cp932, false);
        let (same, _) = Script::from_text(&t).unwrap();
        assert_eq!(same.build_over(&odd, &key()).unwrap(), file);
        let (changed, _) = Script::from_text(&t.replace("1()", "2()")).unwrap();
        assert!(changed.build_over(&odd, &key()).is_err());
        let long = Script { body: vec![b' '; BUFFER_NEW], tail: [0, 1], labels: None };
        assert!(long.build_over(&s, &key()).is_err());
    }

    /// 样本：全部脚本解析 → 生成、导出文本 → 读回 → 生成，都与原文件逐字节相同；标签表都能由正文生成。
    #[test]
    #[ignore]
    fn samples_roundtrip() {
        let keys = crypt::Keys::default();
        let (mut files, mut kept, mut lines) = (0usize, 0usize, 0usize);
        for g in crate::samples::games() {
            let game = crate::game::Game::open(Some(g.clone()), None, None).unwrap();
            let Some(p) = game.archive_of(crate::ini::Category::Script) else { continue };
            let arc = game.open_archive(&p).unwrap();
            for (i, e) in arc.index.entries.iter().enumerate() {
                let raw = arc.read(i).unwrap();
                let s = Script::parse(raw, &keys.data).unwrap();
                assert_eq!(s.build(&keys.data).unwrap(), raw, "{} 生成", e.name);
                assert_eq!(s.tail[0], 0, "{} 的结束符", e.name);
                if s.labels.is_some() {
                    kept += 1;
                    eprintln!("标签表照原样保留：{} / {}", p.display(), e.name);
                }
                let t = s.to_text(&e.name, Codepage::Cp932);
                lines += t.lines().count();
                let (back, _) = Script::from_text(&t).unwrap_or_else(|err| panic!("{}: {err:#}", e.name));
                assert_eq!(back.build(&keys.data).unwrap(), raw, "{} 文本往返", e.name);
                files += 1;
            }
        }
        eprintln!("{files} 个脚本，文本共 {lines} 行；标签表不能由正文生成的 {kept} 个");
        assert!(files > 1500 && kept == 0);
    }
}
