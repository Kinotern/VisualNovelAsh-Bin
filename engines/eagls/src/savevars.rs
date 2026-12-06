//! 存档状态块里的变量和设置：整型 / 字符串变量表；全局存档里还有设置项、玩家的姓名和已读标志；存档槽里有存档时间。
//! 导出成 TOML 给人改，改完写回状态块（别的字节一个不动）。依据是引擎的反汇编。
//!
//! 状态块是引擎内存里一段全局变量的原样拷贝。变量表是开放定址的哈希表，行格式各代相同：
//!
//! ```text
//! 整型变量表的一行   468 字节：使用标志(1) 名字(+1 起，0 结尾) 100 个 i32（+0x44 起）
//! 字符串变量表的一行 320 字节：使用标志(1) 名字(+1 起，64 字节) 值（+0x41 起，0 结尾）
//! ```
//!
//! 两种表的大小和排法分两类：
//!
//! | | 老的几代 | 最新一代 |
//! |---|---|---|
//! | 整型表 | 997 行，后面跟一个 u32（最大探测次数） | 2999 行，后面没有 |
//! | 字符串表 | 97 行（全局存档分配了 997 行的地方，只用前 97 行），后面跟最大探测次数 | 307 行，后面没有 |
//! | 哈希 | 二次探测 | `h = (96h + c − 32) mod (行数 − 29)` 起线性探测 |
//!
//! 是哪一类不看版本号，看变量的位置：最新一代的变量一定落在它的哈希值起往后的位置上，而且表比 997 行长；
//! 用这一条认得出来就是最新一代，否则是老的几代。
//!
//! 全局存档：整型表（`@` 变量）从 +0x4CC 起，接着字符串表（`@` 变量），再接着是设置项（下面叫 S）：
//! `:EffectSpeedFlg`、`:MesSpeed`、音量、`:OptionNum0–9`……；S 之后是玩家的姓、名（各 32 字节）、名字格式表（50 × 4128 字节），
//! 紧接着已读标志（10 万个字节，下标是正文的 `&编号`）。最老的一代设置项短 8 个字节（姓名在 S+0xF4，新的在 S+0xFC），
//! 它的状态块正好在已读标志后结束，靠这个分。
//! 存档槽：开头 16 字节是存档时间（`SYSTEMTIME`），整型表（`_` 变量）从 +0x18 起，接着字符串表。
//!
//! 只能改已有变量的值；表里没有的变量不能加（要按引擎的哈希放位置、更新探测次数，没有必要）。

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use crate::text::{self, Codepage};

const INT_ROW: usize = 468;
const INT_NAME: usize = 63;
const INT_VALUES: usize = 0x44;
/// 每个整型变量的项数。
pub const INT_SLOTS: usize = 100;
const STR_ROW: usize = 320;
const STR_NAME: usize = 64;
const STR_VALUE: usize = 255;
const NAME_LEN: usize = 32;
/// 名字格式表：50 项 × (名字 32 + 格式 4096)。
const FORMATS: usize = 50 * 4128;
const READ_LEN: usize = 100_000;

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// 0 结尾的变量名：可打印的 ASCII。
fn name_at(b: &[u8], at: usize, len: usize) -> Option<String> {
    let field = b.get(at..at + len)?;
    let end = field.iter().position(|&c| c == 0)?;
    (end > 0 && field[..end].iter().all(|c| c.is_ascii_graphic())).then(|| String::from_utf8_lossy(&field[..end]).into_owned())
}

/// 变量表的两类排法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Family {
    /// 老的几代：整型 997 行、字符串 97 行，表后各有一个最大探测次数。
    Probed,
    /// 最新一代：整型 2999 行、字符串 307 行，线性探测，表后没有别的字段。
    Linear,
}

/// 最新一代的哈希起点。
fn linear_hash(name: &str, rows: usize) -> usize {
    let m = (rows - 29) as i64;
    name.to_ascii_lowercase().bytes().fold(0i64, |h, c| (96 * h + i64::from(c) - 32).rem_euclid(m)) as usize
}

/// 一张变量表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Table {
    pub start: usize,
    pub rows: usize,
    pub row: usize,
    /// 表后面跟着的字段（最大探测次数）的长度；下一段从它之后开始。
    pub trailer: usize,
}

impl Table {
    pub fn end(&self) -> usize {
        self.start + self.rows * self.row + self.trailer
    }

    /// 已用的各行：(位置, 名字)。名字不正常的行当作没用。
    fn used<'a>(&self, block: &'a [u8], name_len: usize) -> impl Iterator<Item = (usize, usize, String)> + 'a {
        let t = *self;
        (0..t.rows).filter_map(move |r| {
            let at = t.start + r * t.row;
            if at + t.row > block.len() || block[at] == 0 {
                return None;
            }
            Some((r, at, name_at(block, at + 1, name_len)?))
        })
    }
}

/// 状态块的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    /// 全局存档：`@` 变量、设置项、玩家姓名、已读标志。
    Global,
    /// 存档槽：存档时间、`_` 变量。
    Slot,
}

/// 核实过的状态块：(种类, 大小, 变量表的排法)。全局：old 0x10AFCC、g2 0x10AFE0、g3 0x10AFE4、g1 0x1B9D9C；
/// 存档槽：old 0xE4D90、g2 0x152528、g3 0x152550、g1 0x248BE8（各代 exe 存档函数的 memcpy 长度，逆向笔记 §9.5）。
pub const KNOWN: [(Area, usize, Family); 8] = [
    (Area::Global, 0x10AFCC, Family::Probed),
    (Area::Global, 0x10AFE0, Family::Probed),
    (Area::Global, 0x10AFE4, Family::Probed),
    (Area::Global, 0x1B9D9C, Family::Linear),
    (Area::Slot, 0xE4D90, Family::Probed),
    (Area::Slot, 0x152528, Family::Probed),
    (Area::Slot, 0x152550, Family::Probed),
    (Area::Slot, 0x248BE8, Family::Linear),
];

/// 设置项：名字和相对 S 的位置（老一代 / 新的几代）。都是 i32。
const SETTINGS: [(&str, usize, usize); 11] = [
    (":EffectSpeedFlg", 0x08, 0x08),
    (":MesSpeed", 0x14, 0x14),
    (":SelectEndFlg", 0x24, 0x24),
    (":MouseAutoMoveFlg", 0x54, 0x54),
    ("SoundOn", 0x58, 0x64),
    ("Volume0", 0x5C, 0x68),
    ("Volume1", 0x60, 0x6C),
    ("Volume2", 0x64, 0x70),
    ("Volume3", 0x68, 0x74),
    (":GameCount", 0xE8, 0xF4),
    (":SystemMenuFlg", 0xF0, 0xF8),
];
/// `:OptionNum0–9` 的位置（老一代 / 新的几代）。
const OPTIONS: (usize, usize) = (0xB8, 0xC4);
/// 玩家的姓相对 S 的位置（老一代 / 新的几代）；名紧跟在后面，再后面是名字格式表、已读标志。
const PREFIX: (usize, usize) = (0xF4, 0xFC);

/// 一个状态块里找到的各段。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Layout {
    pub family: Family,
    pub ints: Table,
    pub strings: Table,
    /// 全局存档：设置项的起点、是不是最老的一代（设置项短 8 字节）。
    pub settings: Option<(usize, bool)>,
    /// 全局存档：姓、名的位置。
    pub player: Option<(usize, usize)>,
    /// 全局存档：已读标志的位置。
    pub read: Option<usize>,
}

impl Layout {
    fn tables(area: Area, family: Family) -> (Table, Table) {
        let start = match area {
            Area::Global => 0x4CC,
            Area::Slot => 0x18,
        };
        match family {
            Family::Probed => {
                let ints = Table { start, rows: 997, row: INT_ROW, trailer: 4 };
                // 全局的字符串表分配了 997 行的地方，只用前 97 行。
                let rows = if area == Area::Global { 997 } else { 97 };
                (ints, Table { start: ints.end(), rows, row: STR_ROW, trailer: 4 })
            }
            Family::Linear => {
                let ints = Table { start, rows: 2999, row: INT_ROW, trailer: 0 };
                (ints, Table { start: ints.end(), rows: 307, row: STR_ROW, trailer: 0 })
            }
        }
    }

    /// 找出各段。排法按状态块的大小查核实过的四代 exe（[`KNOWN`]，逆向笔记 §10.5.1）；不是这几种大小的是 `None`
    /// （这一版 exe 的结构没有核实）。最新一代另外按引擎的哈希核对每个变量的位置，不匹配也是 `None`。
    pub fn find(block: &[u8], area: Area) -> Option<Self> {
        let family = KNOWN.iter().find(|k| k.0 == area && k.1 == block.len())?.2;
        if family == Family::Linear {
            let (ints, strings) = Self::tables(area, Family::Linear);
            let fits = |t: &Table, len: usize| t.used(block, len).all(|(r, _, name)| r >= linear_hash(&name, t.rows));
            if !(fits(&ints, INT_NAME) && fits(&strings, STR_NAME)) {
                return None;
            }
        }
        let (ints, strings) = Self::tables(area, family);
        if block.len() < strings.end() {
            return None;
        }
        let mut out = Layout { family, ints, strings, settings: None, player: None, read: None };
        if area == Area::Global {
            let s = strings.end();
            // 最老的一代：状态块正好在已读标志后结束。
            let oldest = s + PREFIX.0 + 2 * NAME_LEN + FORMATS + READ_LEN == block.len();
            let prefix = s + if oldest { PREFIX.0 } else { PREFIX.1 };
            let read = prefix + 2 * NAME_LEN + FORMATS;
            if block.len() < read + READ_LEN {
                return None;
            }
            out.settings = Some((s, oldest));
            out.player = Some((prefix, prefix + NAME_LEN));
            out.read = Some(read);
        }
        Some(out)
    }
}

/// 0 结尾的字符串字段 → 文本。
fn field_text(b: &[u8], cp: Codepage) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    text::decode(&b[..end], cp)
}

/// TOML 里的字符串写法（基本字符串，转义反斜杠、引号和控制字符）。
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// 已读的编号写成区间：`0-12, 15, 20-31`。
fn ranges(flags: &[u8]) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut i = 0;
    while i < flags.len() {
        if flags[i] == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < flags.len() && flags[i] != 0 {
            i += 1;
        }
        out.push(if i - 1 == start { start.to_string() } else { format!("{start}-{}", i - 1) });
    }
    out.join(", ")
}

fn parse_ranges(text: &str, len: usize) -> Result<Vec<u8>> {
    let mut out = vec![0u8; len];
    for part in text.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (a, b) = part.split_once('-').unwrap_or((part, part));
        let (a, b): (usize, usize) = (a.trim().parse().with_context(|| part.to_owned())?, b.trim().parse().with_context(|| part.to_owned())?);
        ensure!(a <= b && b < len, "{}", trf!("已读编号 {part} 超出范围（0–{}）", "read id {part} is out of range (0–{})", len - 1));
        out[a..=b].fill(1);
    }
    Ok(out)
}

/// 设置项：(名字, 位置, 项数)。
fn settings(layout: &Layout) -> Vec<(String, usize, usize)> {
    let Some((s, oldest)) = layout.settings else { return Vec::new() };
    let pick = |pair: (usize, usize)| if oldest { pair.0 } else { pair.1 };
    let mut out: Vec<(String, usize, usize)> = SETTINGS.iter().map(|(name, a, b)| ((*name).to_owned(), s + pick((*a, *b)), 1)).collect();
    out.push((":OptionNum".to_owned(), s + pick(OPTIONS), 10));
    out
}

/// 导出成 TOML。`title` 写在开头的说明里；字符串按 `cp` 解码（命令行的读取编码，auto 时从游戏里试出来），记在 `encoding` 里。
pub fn export(block: &[u8], layout: &Layout, title: &str, cp: Codepage) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "#! {}", trf!("vnab 存档变量：{title}", "vnab save variables: {title}"));
    let _ = writeln!(
        out,
        "#! {}",
        tr!(
            "改这里的值再 save import；只能改已有的变量。整型变量每个 100 项（下标 0–99），这里列到最后一个不是 0 的为止。",
            "edit the values and run save import; only existing variables can be changed. Each integer variable has 100 slots (0–99), listed up to the last non-zero one."
        )
    );
    let family = match layout.family {
        Family::Probed => tr!("变量表：整型 997 行、字符串 97 行（老的几代）", "variable tables: 997 integer / 97 string rows (older generations)"),
        Family::Linear => tr!("变量表：整型 2999 行、字符串 307 行（最新一代）", "variable tables: 2999 integer / 307 string rows (newest generation)"),
    };
    let _ = writeln!(out, "#! {family}");
    if layout.settings.is_none() && block.len() >= 16 {
        // 存档槽：开头是存档时间（SYSTEMTIME：年、月、星期、日、时、分、秒、毫秒，各 u16）。
        let w = |k: usize| u16::from_le_bytes([block[k * 2], block[k * 2 + 1]]);
        let _ = writeln!(
            out,
            "#! {}",
            trf!("存档时间：{}-{:02}-{:02} {:02}:{:02}:{:02}", "saved at {}-{:02}-{:02} {:02}:{:02}:{:02}", w(0), w(1), w(3), w(4), w(5), w(6))
        );
    }
    let _ = writeln!(out, "encoding = {}", quote(cp.name()));
    out.push_str("\n[int]\n");
    for (_, at, name) in layout.ints.used(block, INT_NAME) {
        let values: Vec<i32> = (0..INT_SLOTS).map(|k| le32(block, at + INT_VALUES + k * 4) as i32).collect();
        let last = values.iter().rposition(|&v| v != 0).map_or(0, |p| p + 1);
        let list: Vec<String> = values[..last.max(1)].iter().map(i32::to_string).collect();
        let _ = writeln!(out, "{} = [{}]", quote(&name), list.join(", "));
    }
    out.push_str("\n[string]\n");
    for (_, at, name) in layout.strings.used(block, STR_NAME) {
        let _ = writeln!(out, "{} = {}", quote(&name), quote(&field_text(&block[at + 1 + STR_NAME..at + STR_ROW], cp)));
    }
    let list = settings(layout);
    if !list.is_empty() {
        let _ = writeln!(
            out,
            "\n[system]\n#! {}",
            tr!(
                "设置项和系统变量（Volume0–3 是四个音量，SoundOn 是声音开关）",
                "settings and system variables (Volume0–3 are the four volumes, SoundOn the sound switch)"
            )
        );
        for (name, at, n) in &list {
            let values: Vec<String> = (0..*n).map(|k| (le32(block, at + k * 4) as i32).to_string()).collect();
            let _ = writeln!(out, "{} = {}", quote(name), if *n == 1 { values[0].clone() } else { format!("[{}]", values.join(", ")) });
        }
    }
    if let Some((p, s)) = layout.player {
        let _ = writeln!(out, "\n[player]\n#! {}", tr!("玩家的姓、名（各最多 31 字节）", "the player's family / given name (31 bytes each at most)"));
        let _ = writeln!(out, "prefix = {}", quote(&field_text(&block[p..p + NAME_LEN], cp)));
        let _ = writeln!(out, "suffix = {}", quote(&field_text(&block[s..s + NAME_LEN], cp)));
    }
    if let Some(r) = layout.read {
        let _ =
            writeln!(out, "\n[read]\n#! {}", tr!("已读的正文编号（&编号），区间写法，如 0-120, 133", "ids of read messages (&id) as ranges, e.g. 0-120, 133"));
        let _ = writeln!(out, "ids = {}", quote(&ranges(&block[r..r + READ_LEN])));
    }
    out
}

/// 导出时记下的 `encoding`（字符串的编码）：必填，没写报错（按现行格式读，不猜）。
pub fn encoding_of(doc: &toml::Table) -> Result<&str> {
    doc.get("encoding")
        .and_then(|v| v.as_str())
        .context(tr!("缺少 encoding（导出时写的字符串编码）：重新导出", "encoding is missing (the string encoding written on export): export again"))
}

/// 把改过的 TOML 写回状态块。返回改了几处。
pub fn import(block: &mut [u8], layout: &Layout, text_in: &str) -> Result<usize> {
    import_with(block, layout, text_in, None)
}

/// 同 [`import`]；`write` 给了就按它写回字符串（不管 TOML 里 `encoding` 写的是什么）。
pub fn import_with(block: &mut [u8], layout: &Layout, text_in: &str, write: Option<Codepage>) -> Result<usize> {
    let doc: toml::Table = text_in.parse().context(tr!("TOML 格式不对", "malformed TOML"))?;
    if let Some(k) = doc.keys().find(|k| !matches!(k.as_str(), "encoding" | "int" | "string" | "system" | "player" | "read")) {
        bail!("{}", trf!("TOML 里有未知节 {k}", "unknown section {k} in the TOML"));
    }
    let declared = Codepage::parse(encoding_of(&doc)?)?;
    let cp = write.unwrap_or(declared);
    // 段写成了别的类型（不是表）：报错，不当没写。
    let table = |key: &str| -> Result<Option<&toml::Table>> {
        match doc.get(key) {
            None => Ok(None),
            Some(v) => v.as_table().map(Some).with_context(|| trf!("[{key}] 应该是一个表", "[{key}] must be a table")),
        }
    };
    let mut changed = 0;
    let mut put = |block: &mut [u8], at: usize, bytes: &[u8]| {
        if block[at..at + bytes.len()] != *bytes {
            block[at..at + bytes.len()].copy_from_slice(bytes);
            changed += 1;
        }
    };
    let ints_of = |value: &toml::Value, name: &str, max: usize| -> Result<Vec<u8>> {
        let list: Vec<toml::Value> = match value {
            toml::Value::Array(a) => a.clone(),
            v => vec![v.clone()],
        };
        ensure!(list.len() <= max, "{}", tr!(format!("{name} 最多 {max} 项"), format!("{name} has at most {max} {}", vnab_core::log::noun(max, "slots"))));
        let mut bytes = vec![0u8; max * 4];
        for (k, v) in list.iter().enumerate() {
            let v = v.as_integer().with_context(|| trf!("{name} 的第 {k} 项不是整数", "slot {k} of {name} is not an integer"))?;
            let v = i32::try_from(v).with_context(|| trf!("{name} 的第 {k} 项超出 32 位整数", "slot {k} of {name} does not fit in 32 bits"))?;
            bytes[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        Ok(bytes)
    };
    if let Some(t) = table("int")? {
        let mut ints: HashMap<String, usize> = HashMap::new();
        for (_, at, name) in layout.ints.used(block, INT_NAME) {
            ints.entry(name).or_insert(at);
        }
        for (name, value) in t {
            let &at = ints.get(name).with_context(|| trf!("存档里没有整型变量 {name}", "no integer variable {name} in the save"))?;
            let bytes = ints_of(value, name, INT_SLOTS)?;
            put(block, at + INT_VALUES, &bytes);
        }
    }
    let field = |s: &str, len: usize, what: &str| -> Result<Vec<u8>> {
        let mut b = if cp == declared { text::encode(s, cp)? } else { text::encode(&text::recode(s, declared, cp)?, cp)? };
        ensure!(b.len() < len, "{}", trf!("{what} 太长（最多 {} 字节）", "{what} is too long ({} bytes at most)", len - 1));
        b.resize(len, 0);
        Ok(b)
    };
    if let Some(t) = table("string")? {
        let mut strings: HashMap<String, usize> = HashMap::new();
        for (_, at, name) in layout.strings.used(block, STR_NAME) {
            strings.entry(name).or_insert(at);
        }
        for (name, value) in t {
            let &at = strings.get(name).with_context(|| trf!("存档里没有字符串变量 {name}", "no string variable {name} in the save"))?;
            let value = value.as_str().with_context(|| trf!("{name} 应该是字符串", "{name} must be a string"))?;
            let start = at + 1 + STR_NAME;
            // 值没变且编码没变就不动（0 结尾之后的旧字节原样留着）。
            if cp != declared || field_text(&block[start..start + STR_VALUE], declared) != value {
                let bytes = field(value, STR_VALUE, name)?;
                put(block, start, &bytes);
            }
        }
    }
    let nowhere = |what: &str| trf!("这个状态块里没有 [{what}]（只有全局存档有）", "this state block has no [{what}] (only the global save has it)");
    if let Some(t) = table("system")? {
        if layout.settings.is_none() {
            bail!("{}", nowhere("system"));
        }
        let list: HashMap<String, (usize, usize)> = settings(layout).into_iter().map(|(k, at, n)| (k, (at, n))).collect();
        for (name, value) in t {
            let &(at, n) = list.get(name).with_context(|| trf!("没有设置项 {name}", "no setting {name}"))?;
            let bytes = ints_of(value, name, n)?;
            put(block, at, &bytes);
        }
    }
    if let Some(t) = table("player")? {
        let (p, s) = layout.player.with_context(|| nowhere("player"))?;
        if let Some(k) = t.keys().find(|k| !matches!(k.as_str(), "prefix" | "suffix")) {
            bail!("{}", trf!("[player] 里有未知键 {k}", "unknown key {k} in [player]"));
        }
        for (key, at) in [("prefix", p), ("suffix", s)] {
            let Some(v) = t.get(key) else { continue };
            let v = v.as_str().with_context(|| trf!("player.{key} 应该是字符串", "player.{key} must be a string"))?;
            if cp != declared || field_text(&block[at..at + NAME_LEN], declared) != v {
                let bytes = field(v, NAME_LEN, key)?;
                put(block, at, &bytes);
            }
        }
    }
    if let Some(t) = table("read")? {
        let r = layout.read.with_context(|| nowhere("read"))?;
        if let Some(k) = t.keys().find(|k| k.as_str() != "ids") {
            bail!("{}", trf!("[read] 里有未知键 {k}", "unknown key {k} in [read]"));
        }
        if let Some(ids) = t.get("ids") {
            let ids = ids.as_str().context(tr!("read.ids 应该是字符串", "read.ids must be a string"))?;
            let flags = parse_ranges(ids, READ_LEN)?;
            put(block, r, &flags);
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_int(b: &mut [u8], t: &Table, r: usize, name: &str, vals: &[i32]) {
        let at = t.start + r * INT_ROW;
        b[at] = 1;
        b[at + 1..at + 1 + name.len()].copy_from_slice(name.as_bytes());
        for (k, v) in vals.iter().enumerate() {
            b[at + INT_VALUES + k * 4..][..4].copy_from_slice(&v.to_le_bytes());
        }
    }

    /// 老的几代的全局存档：整型 997 行、字符串 997 行（用 97），后面是设置项、姓名、格式表、已读标志，之后还有 12 字节。
    fn probed_block() -> Vec<u8> {
        let (ints, strings) = Layout::tables(Area::Global, Family::Probed);
        let s = strings.end();
        let mut b = vec![0u8; s + PREFIX.1 + 2 * NAME_LEN + FORMATS + READ_LEN + 12];
        put_int(&mut b, &ints, 3, "@flag", &[1, 0, -5]);
        put_int(&mut b, &ints, 500, "@count", &[7]);
        let at = strings.start + 10 * STR_ROW;
        b[at] = 1;
        b[at + 1..at + 6].copy_from_slice(b"@name");
        let v = text::encode("あいう", Codepage::Cp932).unwrap();
        b[at + 1 + STR_NAME..][..v.len()].copy_from_slice(&v);
        b[s + 0x14..][..4].copy_from_slice(&50i32.to_le_bytes());
        b[s + PREFIX.1..][..2].copy_from_slice(b"Yu");
        let read = s + PREFIX.1 + 2 * NAME_LEN + FORMATS;
        b[read..][..3].copy_from_slice(&[1, 1, 1]);
        b[read + 10] = 1;
        b
    }

    #[test]
    fn export_and_import() {
        let mut b = probed_block();
        let layout = Layout::find(&b, Area::Global).unwrap();
        assert_eq!(layout.family, Family::Probed);
        let text = export(&b, &layout, "t", Codepage::Cp932);
        assert!(text.contains("\"@flag\" = [1, 0, -5]") && text.contains("\"@count\" = [7]") && text.contains("\":MesSpeed\" = 50"), "{text}");
        assert!(text.contains("\"@name\" = \"あいう\"") && text.contains("prefix = \"Yu\"") && text.contains("ids = \"0-2, 10\""), "{text}");
        // 原样写回：一个字节都不变。
        let before = b.clone();
        assert_eq!(import(&mut b, &layout, &text).unwrap(), 0);
        assert_eq!(b, before);
        // 没有 encoding（按现行格式必填）：报错。
        assert!(import(&mut b, &layout, &text.replace("encoding = \"cp932\"", "")).is_err());
        // 改几处。
        let edited = text
            .replace("[1, 0, -5]", "[1, 0, -5, 0, 9]")
            .replace("あいう", "新")
            .replace("0-2, 10", "0-3")
            .replace("prefix = \"Yu\"", "prefix = \"Kei\"")
            .replace("\":MesSpeed\" = 50", "\":MesSpeed\" = 80");
        assert_eq!(import(&mut b, &layout, &edited).unwrap(), 5);
        let again = export(&b, &layout, "t", Codepage::Cp932);
        assert!(
            again.contains("[1, 0, -5, 0, 9]")
                && again.contains("\"新\"")
                && again.contains("ids = \"0-3\"")
                && again.contains("\"Kei\"")
                && again.contains("= 80"),
            "{again}"
        );
        // 没有的变量、太长的名字、坏的区间、认不得的段都报错。
        assert!(import(&mut b, &layout, "[int]\n\"@nope\" = [1]\n").is_err());
        assert!(import(&mut b, &layout, &format!("[player]\nprefix = \"{}\"\n", "x".repeat(40))).is_err());
        assert!(import(&mut b, &layout, "[read]\nids = \"5-2\"\n").is_err());
        assert!(import(&mut b, &layout, "[what]\nx = 1\n").is_err());
    }

    /// 最新一代：变量落在哈希值起往后、表比 997 行长，认成线性探测的排法。
    #[test]
    fn finds_linear_family() {
        let (ints, strings) = Layout::tables(Area::Slot, Family::Linear);
        let mut b = vec![0u8; 0x248BE8];
        let name = "_sq_flag";
        let h = linear_hash(name, 2999);
        assert!(h >= 997, "这个名字的哈希值应该超过 997，测试才有意义：{h}");
        put_int(&mut b, &ints, h, name, &[4]);
        let layout = Layout::find(&b, Area::Slot).unwrap();
        assert_eq!((layout.family, layout.ints.rows, layout.strings.rows), (Family::Linear, 2999, 307));
        assert!(export(&b, &layout, "t", Codepage::Cp932).contains("\"_sq_flag\" = [4]"));
        // 放在哈希值前面：引擎的线性探测不会放在那里，核对不过。
        let mut c = vec![0u8; 0x248BE8];
        put_int(&mut c, &ints, h - 1, name, &[4]);
        assert!(Layout::find(&c, Area::Slot).is_none());
        // 没核实过的大小：没有排法。
        assert!(Layout::find(&vec![0u8; strings.end() + 64], Area::Slot).is_none());
        let _ = strings;
        // 严格拒绝未知键与存档槽上的空 [system]。
        assert!(import(&mut b, &layout, "encoding = \"cp932\"\n[system]\n").is_err());
        let mut g = probed_block();
        let gl = Layout::find(&g, Area::Global).unwrap();
        assert!(import(&mut g, &gl, "encoding = \"cp932\"\n[player]\nunknown = \"x\"\n").is_err());
        assert!(import(&mut g, &gl, "encoding = \"cp932\"\n[read]\nextra = \"0\"\n").is_err());
        // 写回编码覆盖生效。
        let txt = export(&g, &gl, "t", Codepage::Cp932);
        assert!(import_with(&mut g, &gl, &txt.replace("あいう", "测试"), Some(Codepage::Gbk)).unwrap() > 0);
        assert!(export(&g, &gl, "t", Codepage::Gbk).contains("\"@name\" = \"测试\""));
    }

    /// 样本里的存档：每个状态块都认得出排法，导出再原样写回逐字节不变。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_roundtrip() {
        let key = crate::crypt::Keys::default().index;
        let mut n = 0;
        for game in crate::samples::games() {
            for p in crate::samples::find(&game, "sav") {
                let kind = crate::save::kind_of(&crate::game::file_name(&p));
                let s = crate::save::Save::parse(&std::fs::read(&p).unwrap(), &key, kind).unwrap();
                let area = if s.kind() == crate::save::Kind::Global { Area::Global } else { Area::Slot };
                for b in &s.blocks {
                    let Some(layout) = Layout::find(&b.data, area) else {
                        println!("{}：状态块 0x{:X} 字节，这一版没有核实过的排法", p.display(), b.data.len());
                        continue;
                    };
                    let text = export(&b.data, &layout, "t", Codepage::Cp932);
                    let mut copy = b.data.clone();
                    assert_eq!(import(&mut copy, &layout, &text).unwrap(), 0, "{}", p.display());
                    assert_eq!(copy, b.data);
                    let ints = layout.ints.used(&b.data, INT_NAME).count();
                    let strs = layout.strings.used(&b.data, STR_NAME).count();
                    println!(
                        "{} {:?} {:?}: 整型 {ints} 个、字符串 {strs} 个、设置 {}、姓名 {}、已读 {}",
                        p.file_name().unwrap().to_string_lossy(),
                        area,
                        layout.family,
                        layout.settings.is_some(),
                        layout.player.is_some(),
                        layout.read.is_some()
                    );
                    n += 1;
                }
            }
        }
        assert!(n > 0);
    }
}
