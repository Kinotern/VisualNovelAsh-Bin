//! 存档 `save####_##.dat` / `qsave##.dat` / `asave##.dat`（Start.exe 4C7B10 写，4C7420 读）。
//!
//! ```text
//! 32 字节 magic（cp932「データを改造すると誤動作します。」）
//! u32 seed（rand()；正文每字节与 seed 的最低字节异或）
//! 块 1：u32 长度 + 正文   标题、描述两个以 NUL 结尾的字符串
//! 块 2：u32 长度 + 正文   i32 脚本编号（params pattern 下标）、i32 存档点、512 × i32 脚本变量
//! 块 3：u32 长度 [+ 正文] u32 n、n × u32 履历（message.dat Commands 下标）；长度 0 表示没存履历
//! ```
//! 同名 `.bmp` 是缩略图，单独的文件。没有压缩和校验。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{Doc, cstr, encode_str, hex, int, quote, ranged, show, tail_line};
use crate::io::Reader;
use crate::msg::MessageFile;
use crate::params::Params;
use crate::text::{self, Codepage, Placeholders};
use crate::vars::Variables;
use vnab_core::log::noun;

/// 脚本变量数量上限（引擎固定 512 个；留足余量防畸形 TOML 触发 OOM）。
const MAX_VARS: usize = 65_536;

pub const MAGIC: [u8; 32] = [
    0x83, 0x66, 0x81, 0x5B, 0x83, 0x5E, 0x82, 0xF0, 0x89, 0xFC, 0x91, 0xA2, 0x82, 0xB7, 0x82, 0xE9, 0x82, 0xC6, 0x8C, 0xEB, 0x93, 0xAE, 0x8D, 0xEC, 0x82, 0xB5,
    0x82, 0xDC, 0x82, 0xB7, 0x81, 0x42,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveData {
    pub seed: u32,
    pub title: Vec<u8>,
    pub description: Vec<u8>,
    /// 块 1 两个字符串之后多出的字节（正常没有）。
    pub extra1: Vec<u8>,
    pub script: i32,
    pub point: i32,
    pub vars: Vec<i32>,
    /// 块 2 长度不是 4 的倍数时多出的字节。
    pub extra2: Vec<u8>,
    /// None = 块 3 长度为 0（没存履历）。
    pub history: Option<Vec<u32>>,
    pub extra3: Vec<u8>,
    pub tail: Vec<u8>,
}

/// 给存档加注释用的名字来源（都可以没有）。
#[derive(Default, Clone, Copy)]
pub struct Names<'a> {
    pub params: Option<&'a Params>,
    pub vars: Option<&'a Variables>,
    pub message: Option<(&'a MessageFile, Codepage, &'a Placeholders)>,
}

impl Names<'_> {
    fn script(&self, id: i32) -> Option<&str> {
        let p = self.params?;
        p.pattern.items.get(usize::try_from(id).ok()?).map(|i| i.name.as_str()).filter(|n| !n.is_empty())
    }

    fn var(&self, i: usize) -> String {
        self.vars.and_then(|v| v.display(i as u16)).unwrap_or_else(|| format!("v{i}"))
    }

    fn var_index(&self, key: &str) -> Option<usize> {
        if let Some(n) = key.strip_prefix('v').and_then(|n| n.parse().ok()) {
            return Some(n);
        }
        self.vars?.lookup(key).map(usize::from)
    }

    /// 文本指令的原文（说话人 + 正文第一行）。
    pub fn line(&self, format: u32) -> Option<String> {
        let (msg, cp, ph) = self.message?;
        let cmd = msg.commands.get(format as usize)?;
        let speaker = usize::try_from(cmd.name).ok().and_then(|n| msg.names.get(n)).map(|n| text::decode_with(n, cp, ph));
        let body: Vec<String> =
            cmd.bodies.iter().filter_map(|&b| msg.bodies.get(usize::try_from(b).ok()?)).map(|b| text::decode_with(&b.text, cp, ph).replace('\n', "")).collect();
        let body = body.join(" ｜ ");
        Some(match speaker {
            Some(s) => format!("【{s}】{body}"),
            None => body,
        })
    }
}

fn xor(bytes: &[u8], k: u8) -> Vec<u8> {
    bytes.iter().map(|b| b ^ k).collect()
}

impl SaveData {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        // 引擎读档时核对这 32 字节，不符就不读。
        if r.take(32).ok() != Some(&MAGIC[..]) {
            bail!("{}", tr!("不是这个引擎的存档（文件头不符）", "not a save file of this engine (bad header)"));
        }
        let seed = r.u32()?;
        let k = seed as u8;
        let mut blocks = Vec::with_capacity(3);
        for n in 1..=3 {
            let len = r.u32().with_context(|| trf!("第 {n} 块的长度被截断", "length of block {n} is truncated"))? as usize;
            blocks.push(xor(
                r.take(len).with_context(|| {
                    tr!(
                        format!("第 {n} 块应有 {len} 字节，文件不够长"),
                        format!("block {n} should have {len} {}, but the file is too short", noun(len, "bytes"))
                    )
                })?,
                k,
            ));
        }
        let Ok([b1, b2, b3]): std::result::Result<[Vec<u8>; 3], _> = <[Vec<u8>; 3]>::try_from(blocks) else {
            bail!("{}", tr!("存档块数不对", "wrong number of save blocks"))
        };
        // 块 3 长度为 0 = 没存履历（与“存了 0 条”区分开：后者长度是 4）。
        let has_history = !b3.is_empty();
        let tail = r.rest().to_vec();

        let mut r1 = Reader::new(&b1);
        let title = cstr(&mut r1).context(tr!("块 1 的标题", "title in block 1"))?;
        let description = cstr(&mut r1).context(tr!("块 1 的描述", "description in block 1"))?;
        let extra1 = r1.rest().to_vec();

        if b2.len() < 8 {
            let n = b2.len();
            bail!("{}", tr!(format!("块 2 只有 {n} 字节，至少要 8 字节"), format!("block 2 is only {n} {}, needs at least 8", noun(n, "bytes"))));
        }
        let ints: Vec<i32> = b2.as_chunks::<4>().0.iter().map(|c| i32::from_le_bytes(*c)).collect();
        let extra2 = b2[ints.len() * 4..].to_vec();

        let (history, extra3) = if has_history {
            let mut r3 = Reader::new(&b3);
            let n = r3.u32().context(tr!("块 3 的履历个数", "history count in block 3"))? as usize;
            if n > r3.remaining() / 4 {
                let left = r3.remaining();
                bail!(
                    "{}",
                    tr!(
                        format!("块 3 声称有 {n} 条履历，只有 {left} 字节"),
                        format!("block 3 claims {n} {} but has only {left} {}", noun(n, "history entries"), noun(left, "bytes"))
                    )
                );
            }
            let list: Vec<u32> = (0..n).map(|_| r3.u32()).collect::<Result<_>>()?;
            (Some(list), r3.rest().to_vec())
        } else {
            (None, Vec::new())
        };
        Ok(Self { seed, title, description, extra1, script: ints[0], point: ints[1], vars: ints[2..].to_vec(), extra2, history, extra3, tail })
    }

    pub fn build(&self) -> Vec<u8> {
        let k = self.seed as u8;
        let mut out = Vec::new();
        out.extend(MAGIC);
        out.extend(self.seed.to_le_bytes());
        let mut put = |body: Vec<u8>| {
            out.extend((body.len() as u32).to_le_bytes());
            out.extend(xor(&body, k));
        };
        let mut b1 = self.title.clone();
        b1.push(0);
        b1.extend(&self.description);
        b1.push(0);
        b1.extend(&self.extra1);
        put(b1);
        let mut b2: Vec<u8> = [self.script, self.point].iter().chain(&self.vars).flat_map(|v| v.to_le_bytes()).collect();
        b2.extend(&self.extra2);
        put(b2);
        match &self.history {
            None => put(Vec::new()),
            Some(h) => {
                let mut b3 = (h.len() as u32).to_le_bytes().to_vec();
                b3.extend(h.iter().flat_map(|v| v.to_le_bytes()));
                b3.extend(&self.extra3);
                put(b3);
            }
        }
        out.extend(&self.tail);
        out
    }

    /// 概要的几列：脚本、存档点、履历数、存档列表里显示的那句（描述，没有就是标题；换行去掉）。
    pub fn columns(&self, cp: Codepage, names: &Names<'_>) -> [String; 4] {
        let raw = if self.description.is_empty() { &self.title } else { &self.description };
        let text: String = show(raw, cp).chars().filter(|c| !c.is_control()).collect();
        let (id, point) = (self.script, self.point);
        let script = names.script(id).map_or_else(
            || trf!("脚本 {id}", "script {id}"),
            |n| n.rsplit_once('.').filter(|(_, e)| e.eq_ignore_ascii_case("scr")).map_or(n, |(s, _)| s).to_owned(),
        );
        let history = self.history.as_ref().map_or_else(|| "—".to_owned(), |h| vnab_core::log::count(h.len()));
        [script, vnab_core::log::count(point as usize), history, text.trim().to_owned()]
    }

    pub fn to_toml(&self, source: &str, cp: Codepage, names: &Names<'_>) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}",
            trf!(
                "#! {source} —— 存档（vnab 导出，改完用 vnab params save import 写回）",
                "#! {source} — save data (exported by vnab; write back with vnab params save import after editing)"
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 存档时间不在文件里，是文件的修改时间；缩略图是同名 .bmp。\n",
                "#! The save time is not stored in the file; it is the file's modification time. The thumbnail is the .bmp with the same name.\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"save\"  # {}", tr!("文件种类，回写时据此识别", "file kind, used to identify it on write-back"));
        let _ = writeln!(out, "name = {}  # {}", quote(source), tr!("写回时的文件名", "file name used on write-back"));
        let _ = writeln!(
            out,
            "encoding = {}  # {}",
            quote(cp.name()),
            tr!("标题和描述的编码（原版 cp932，汉化版 gbk）", "encoding of title and description (cp932 for the original, gbk for the Chinese patch)")
        );
        let _ = writeln!(
            out,
            "seed = {}  # {}",
            self.seed,
            tr!("文件里的随机数；正文按它的最低字节异或存放", "random number stored in the file; the body is XORed with its lowest byte")
        );
        let _ = writeln!(out, "vars = {}  # {}", self.vars.len(), tr!("脚本变量个数", "number of script variables"));
        for (k, b) in [("extra1", &self.extra1), ("extra2", &self.extra2), ("extra3", &self.extra3)] {
            if !b.is_empty() {
                let _ = writeln!(out, "{k} = {}  # {}", quote(&hex(b)), tr!("块里多出的字节，原样保留", "extra bytes in the block, kept as is"));
            }
        }
        out.push_str(&tail_line(&self.tail));

        let _ = writeln!(out, "\n[info]");
        let _ = writeln!(out, "title = {}  # {}", quote(&show(&self.title, cp)), tr!("存档列表的标题（章节名）", "title in the save list (chapter name)"));
        let _ = writeln!(
            out,
            "description = {}  # {}",
            quote(&show(&self.description, cp)),
            tr!("存档列表优先显示这一句（当前台词）", "shown first in the save list (current line)")
        );

        let _ = writeln!(out, "\n[position]");
        let script = names.script(self.script).map(|n| format!("  # {}", super::comment(n))).unwrap_or_default();
        let _ = writeln!(out, "script = {}{script}", self.script);
        let _ =
            writeln!(out, "point = {}  # {}", self.point, tr!("脚本里的存档点编号，读档从这里继续", "save point number in the script; loading resumes here"));

        let nvars = self.vars.len();
        let _ = writeln!(
            out,
            "\n[vars]  # {}",
            trf!(
                "脚本变量（全部 {nvars} 个）；名字与 scr 反汇编一致，没有名字的写成 v编号",
                "script variables ({nvars} in total); names match the scr disassembly, unnamed ones are written as v<number>"
            )
        );
        // Start.exe 的变量名表：系统变量 + 空项 + 本作变量；之后的编号 exe 里没有名字，脚本直接按编号用。
        let table = names.vars.map_or(0, |v| v.names.len());
        let system = names.vars.map_or(0, |v| v.system);
        for (i, v) in self.vars.iter().enumerate() {
            if i == 0 && table > 0 {
                let _ = writeln!(out, "{}", tr!("#! —— 系统变量（引擎定义）——", "#! — system variables (defined by the engine) —"));
            } else if i == system && system < table {
                let _ = writeln!(out, "{}", tr!("#! —— 本作变量（名字来自 Start.exe）——", "#! — title variables (names from Start.exe) —"));
            } else if i == table && table > 0 {
                let last = table - 1;
                let _ = writeln!(
                    out,
                    "{}",
                    trf!(
                        "#! —— 没有名字的变量（Start.exe 的名字表只到 #{last}，脚本按编号直接用，多是临时变量）——",
                        "#! — unnamed variables (Start.exe's name table ends at #{last}; scripts use them by number, mostly temporaries) —"
                    )
                );
            }
            let _ = writeln!(out, "{} = {v}  # #{i}", super::key(&names.var(i)));
        }

        let _ = writeln!(
            out,
            "\n[history]  # {}",
            tr!(
                "履历：读过的文本指令（message.dat Commands 下标），读档后显示在履历里",
                "history: text commands already read (message.dat Commands indices), shown in the backlog after loading"
            )
        );
        match &self.history {
            None => {
                let _ = writeln!(
                    out,
                    "saved = false  # {}",
                    tr!(
                        "存档时没存履历（设置里关掉了“保存履历”或还没有文本）",
                        "no history was saved (\"save history\" is off in settings, or there was no text yet)"
                    )
                );
            }
            Some(h) => {
                let _ = writeln!(out, "saved = true\nformats = [");
                for f in h {
                    let line = names.line(*f).map(|l| format!("  # {}", super::comment(&l))).unwrap_or_default();
                    let _ = writeln!(out, "  {f},{line}");
                }
                let _ = writeln!(out, "]");
            }
        }
        out
    }

    pub fn from_toml(text: &str, names: &Names<'_>) -> Result<Self> {
        Self::from_toml_with(text, names, None)
    }

    pub fn from_toml_with(text: &str, names: &Names<'_>, forced: Option<Codepage>) -> Result<Self> {
        let doc = Doc::parse(text)?;
        doc.check_sections(&["file", "info", "position", "vars", "history"])?;
        doc.check_keys("file", &["kind", "name", "encoding", "seed", "vars", "extra1", "extra2", "extra3", "tail"])?;
        doc.check_keys("info", &["title", "description"])?;
        doc.check_keys("position", &["script", "point"])?;
        let from_cp = doc.opt_encoding("encoding")?;
        let cp = match forced.or(from_cp) {
            Some(c) => c,
            None => {
                bail!("{}", tr!("缺少 [file] encoding（用 --encoding 指定写入编码）", "missing [file] encoding (give the output encoding with --encoding)"))
            }
        };
        let bytes = |k: &str| doc.hex(k);
        let count: usize = ranged(doc.int("file", "vars")?, "[file] vars")?;
        if count > MAX_VARS {
            bail!("{}", trf!("[file] vars = {count} 超出上限（最多 {MAX_VARS}）", "[file] vars = {count} exceeds limit (at most {MAX_VARS})"));
        }
        // 导出时列了全部变量，缺一个、写两遍都报错。
        let table = doc.root.get("vars").and_then(|v| v.as_table()).context(tr!("缺少 [vars]", "missing [vars]"))?;
        let mut found: Vec<Option<i32>> = vec![None; count];
        for (k, v) in table {
            let at = format!("[vars] {k}");
            let i = names.var_index(k).with_context(|| trf!("{at}：未知变量名（可写作 v123）", "{at}: unknown variable name (you can write v123)"))?;
            let max = count.saturating_sub(1);
            let slot = found.get_mut(i).with_context(|| trf!("{at}：编号 {i} 超出 0～{max}", "{at}: index {i} is outside 0-{max}"))?;
            if slot.replace(ranged(int(v, &at)?, &at)?).is_some() {
                bail!("{}", trf!("{at}：变量 {i} 写了两遍", "{at}: variable {i} is given twice"));
            }
        }
        let vars = found
            .into_iter()
            .enumerate()
            .map(|(i, v)| v.with_context(|| trf!("[vars] 缺少 {}（#{i}）", "[vars] is missing {} (#{i})", names.var(i))))
            .collect::<Result<Vec<i32>>>()?;
        let saved = doc.value("history", "saved")?.as_bool().context(tr!("[history] saved 应为 true / false", "[history] saved should be true / false"))?;
        doc.check_keys("history", if saved { &["saved", "formats"] } else { &["saved"] })?;
        let history = if saved {
            let list = doc.value("history", "formats")?.as_array().context(tr!("[history] formats 应为数组", "[history] formats should be an array"))?;
            Some(list.iter().map(|v| ranged(int(v, "[history] formats")?, "[history] formats")).collect::<Result<_>>()?)
        } else {
            None
        };
        Ok(Self {
            seed: ranged(doc.int("file", "seed")?, "[file] seed")?,
            title: encode_str(doc.string("info", "title")?, from_cp, cp, true, "[info] title")?,
            description: encode_str(doc.string("info", "description")?, from_cp, cp, true, "[info] description")?,
            extra1: bytes("extra1")?,
            script: ranged(doc.int("position", "script")?, "[position] script")?,
            point: ranged(doc.int("position", "point")?, "[position] point")?,
            vars,
            extra2: bytes("extra2")?,
            history,
            extra3: bytes("extra3")?,
            tail: doc.tail()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let mut vars = vec![0; 512]; // 引擎的脚本变量个数
        vars[3] = 7;
        vars[500] = -2;
        let s = SaveData {
            seed: 0x1234,
            title: b"title".to_vec(),
            description: Vec::new(),
            extra1: Vec::new(),
            script: 920,
            point: 5,
            vars,
            extra2: Vec::new(),
            history: Some(vec![1, 2, 3]),
            extra3: Vec::new(),
            tail: Vec::new(),
        };
        let bytes = s.build();
        assert_eq!(bytes.len(), 32 + 4 + 4 + 7 + 4 + 2056 + 4 + 16);
        assert_eq!(SaveData::parse(&bytes).unwrap(), s);
        let names = Names::default();
        assert_eq!(SaveData::from_toml(&s.to_toml("save0001_01.dat", Codepage::Cp932, &names), &names).unwrap(), s);
        // 文件头不符、TOML 里少一个变量 / 写两遍 / 没有 [vars] / 没有 encoding：报错。
        let mut bad = bytes.clone();
        bad[0] ^= 1;
        assert!(SaveData::parse(&bad).is_err());
        let text = s.to_toml("save0001_01.dat", Codepage::Cp932, &names);
        for cut in ["v3 = 7", "encoding = "] {
            let without: String = text.lines().filter(|l| !l.starts_with(cut)).map(|l| format!("{l}\n")).collect();
            assert!(SaveData::from_toml(&without, &names).is_err(), "{cut}");
        }
        assert!(SaveData::from_toml(&text.replace("v3 = 7", "v3 = 7\nv03 = 7"), &names).is_err());
        assert!(SaveData::from_toml(&text.replace("[vars]", "[other]"), &names).is_err());
        let none = SaveData { history: None, ..s };
        assert_eq!(SaveData::parse(&none.build()).unwrap(), none);
        assert_eq!(SaveData::from_toml(&none.to_toml("a.dat", Codepage::Cp932, &names), &names).unwrap(), none);
    }
}
