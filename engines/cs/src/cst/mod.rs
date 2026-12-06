//! CST 剧本（CatScene）：一个场景的全部正文、说话人和命令，按记录顺序存放。
//!
//! 文件：
//! ```text
//! 偏移  类型      内容
//! 0     [u8; 8]   "CatScene"
//! 8     u32       压缩长度（0 = 未压缩）
//! 12    u32       解压长度
//! 16    …         zlib 数据
//! ```
//! 解压后：
//! ```text
//! 0     u32       脚本长度（= 解压长度 − 16）
//! 4     u32       输入组数 n
//! 8     u32       记录偏移表的位置（相对 16，= 8n）
//! 12    u32       文本池的位置（相对 16）
//! 16    n × (u32 记录数, u32 首条记录)      输入组
//!       m × u32                              每条记录在文本池里的偏移
//!       m × (u8 01, u8 类型, 文本, u8 00)   记录
//! ```
//! 记录类型：`02` 等待输入、`03` 换页、`20` 正文、`21` 说话人、`30` 命令、`F0`/`F1` 调试用的源文件名 / 行号。
//! 输入组把记录按“点一次鼠标”切开：每条 `02`/`03` 结束一组，末尾剩下的记录另成一组。引擎照文件里的表用
//! （原版 cs2.exe `0x5B9CB0`），这个切法是编译器的习惯，所以只在原文件正是这样切、文本池里的记录首尾相接时才重建，
//! 不是的改了就报错（没改的原样）。
//! 场景之间、选项之间的跳转写在命令里（`next 场景`、`1 场景 选项文字`），文件本身没有标签表。

pub(crate) mod disasm;
mod text;

pub use text::{Choice, Imported, choices, export_text, import_text, tokens};

use anyhow::{Context, Result, bail, ensure};

use crate::fes::{deflate, unpack};
use crate::io::{Reader, Writer};
use crate::text::{Codepage, decode, encode};

const MAGIC: &[u8; 8] = b"CatScene";

pub const INPUT: u8 = 0x02;
pub const PAGE: u8 = 0x03;
pub const MESSAGE: u8 = 0x20;
pub const NAME: u8 = 0x21;
pub const COMMAND: u8 = 0x30;
pub const DEBUG_FILE: u8 = 0xF0;
pub const DEBUG_LINE: u8 = 0xF1;

pub fn is_cst(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

/// 一条记录。文本都是无损解码的（见 `crate::text`），编码回去与原字节相同。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Record {
    Input,
    Page,
    Message(String),
    Name(String),
    Command(String),
    /// 调试信息：`kind` 为 `F0`（源文件名）或 `F1`（源行号）。
    Debug {
        kind: u8,
        text: String,
    },
    /// 其他类型，以及带文本的 `02`/`03`。
    Other {
        kind: u8,
        text: String,
    },
}

impl Record {
    /// 按类型归类；`02`/`03` 只有文本为空时才是 `Input`/`Page`。
    pub fn new(kind: u8, text: String) -> Self {
        match kind {
            INPUT if text.is_empty() => Self::Input,
            PAGE if text.is_empty() => Self::Page,
            MESSAGE => Self::Message(text),
            NAME => Self::Name(text),
            COMMAND => Self::Command(text),
            DEBUG_FILE | DEBUG_LINE => Self::Debug { kind, text },
            _ => Self::Other { kind, text },
        }
    }

    pub fn kind(&self) -> u8 {
        match self {
            Self::Input => INPUT,
            Self::Page => PAGE,
            Self::Message(_) => MESSAGE,
            Self::Name(_) => NAME,
            Self::Command(_) => COMMAND,
            Self::Debug { kind, .. } | Self::Other { kind, .. } => *kind,
        }
    }

    pub fn text(&self) -> &str {
        match self {
            Self::Input | Self::Page => "",
            Self::Message(t) | Self::Name(t) | Self::Command(t) | Self::Debug { text: t, .. } | Self::Other { text: t, .. } => t,
        }
    }

    /// 是否结束一个输入组。
    fn ends_group(kind: u8) -> bool {
        matches!(kind, INPUT | PAGE)
    }
}

#[derive(Debug, Clone)]
pub struct Scene {
    pub records: Vec<Record>,
    pub codepage: Codepage,
    original: Option<Original>,
}

/// 原文件：记录没变时 `build` 直接交回它（压缩数据、输入组、文本池的排布都不动）。
#[derive(Debug, Clone)]
struct Original {
    file: Vec<u8>,
    raw: Vec<(u8, Vec<u8>)>,
    compressed: bool,
    /// 原文件不能按规则重建的原因（输入组的切法不同、文本池有别的内容）。
    odd: Option<String>,
}

impl Scene {
    /// 有解不出的字节（不是场景编码的字符）时是第一处的转义。
    pub fn undecodable(&self) -> Option<String> {
        self.records.iter().find_map(|r| crate::text::undecodable(r.text(), self.codepage))
    }

    /// 全部解不出的字节的转义（编码警告数处数用）。
    pub fn undecodable_all(&self) -> Vec<String> {
        self.records.iter().flat_map(|r| crate::text::undecodable_all(r.text(), self.codepage)).collect()
    }

    /// 换写回编码：记录里按旧编码转义的字节先换回字符（见 [`text::recode`](crate::text::recode)），之后 `build` 按新编码写。
    pub fn recode(&mut self, cp: Codepage) -> Result<()> {
        let from = self.codepage;
        for r in &mut self.records {
            *r = Record::new(r.kind(), crate::text::recode(r.text(), from, cp)?);
        }
        self.codepage = cp;
        Ok(())
    }

    /// 新建场景（没有原文件，`build` 总是重新生成）。
    pub fn new(records: Vec<Record>, codepage: Codepage) -> Self {
        Self { records, codepage, original: None }
    }

    pub fn parse(bytes: &[u8]) -> Result<Self> {
        Self::parse_with(bytes, Codepage::Cp932)
    }

    /// 按读取编码解析；`auto` 时拿全部记录的原字节试（[`crate::text::Read::resolve`]）。
    pub fn parse_read(bytes: &[u8], read: crate::text::Read) -> Result<Self> {
        if let crate::text::Read::Given(cp) = read {
            return Self::parse_with(bytes, cp);
        }
        let mut s = Self::parse_with(bytes, Codepage::Cp932)?;
        let samples: Vec<&[u8]> = s.original.iter().flat_map(|o| o.raw.iter().map(|(_, b)| b.as_slice())).collect();
        let cp = read.resolve(&samples)?;
        if cp != Codepage::Cp932 {
            s.recode_from_raw(cp);
        }
        Ok(s)
    }

    /// 按 `cp` 重新解原字节（解析时的编码不对）。
    fn recode_from_raw(&mut self, cp: Codepage) {
        if let Some(o) = &self.original {
            self.records = o.raw.iter().map(|(k, b)| Record::new(*k, decode(b, cp))).collect();
        }
        self.codepage = cp;
    }

    pub fn parse_with(bytes: &[u8], codepage: Codepage) -> Result<Self> {
        let mut r = Reader::new(bytes);
        ensure!(r.take(8).ok() == Some(MAGIC.as_slice()), "{}", tr!("不是 CST 文件（缺少 CatScene 签名）", "not a CST file (missing CatScene signature)"));
        let packed = r.u32()? as usize;
        let size = r.u32()? as usize;
        let payload = unpack(r.rest(), packed, size).context(tr!("CST 正文", "CST body"))?;
        let (raw, odd) = read_payload(&payload)?;
        let records = raw.iter().map(|(k, b)| Record::new(*k, decode(b, codepage))).collect();
        Ok(Self { records, codepage, original: Some(Original { file: bytes.to_vec(), raw, compressed: packed != 0, odd }) })
    }

    /// 生成解压后的 CST 正文（供 IR 导出直接复用，避免无谓的 zlib 压缩再解压）。
    pub(crate) fn payload(&self) -> Result<Vec<u8>> {
        let mut raw = Vec::with_capacity(self.records.len());
        for (i, rec) in self.records.iter().enumerate() {
            let bytes = encode(rec.text(), self.codepage).with_context(|| trf!("第 {i} 条记录", "record {i}"))?;
            ensure!(!bytes.contains(&0), "{}", trf!("第 {i} 条记录含 NUL 字节", "record {i} contains a NUL byte"));
            raw.push((rec.kind(), bytes));
        }
        if let Some(o) = &self.original
            && o.raw == raw
        {
            if o.odd.is_none() {
                return write_payload(&raw);
            }
            let mut r = Reader::new(&o.file);
            r.seek(8)?;
            let packed = r.u32()? as usize;
            let size = r.u32()? as usize;
            return unpack(r.rest(), packed, size).context(tr!("CST 正文", "CST body"));
        }
        if let Some(why) = self.original.as_ref().and_then(|o| o.odd.as_ref()) {
            bail!("{}", trf!("这个剧本改了就写不回：{why}", "this scene cannot be rebuilt after changes: {why}"));
        }
        write_payload(&raw)
    }

    /// 生成 CST。记录编码后与原文件完全相同时返回原文件；否则重排文本池、按 `02`/`03` 重建输入组并重新压缩。
    pub fn build(&self) -> Result<Vec<u8>> {
        let mut raw = Vec::with_capacity(self.records.len());
        for (i, rec) in self.records.iter().enumerate() {
            let bytes = encode(rec.text(), self.codepage).with_context(|| trf!("第 {i} 条记录", "record {i}"))?;
            ensure!(!bytes.contains(&0), "{}", trf!("第 {i} 条记录含 NUL 字节", "record {i} contains a NUL byte"));
            raw.push((rec.kind(), bytes));
        }
        if let Some(o) = &self.original
            && o.raw == raw
        {
            return Ok(o.file.clone());
        }
        if let Some(why) = self.original.as_ref().and_then(|o| o.odd.as_ref()) {
            bail!("{}", trf!("这个剧本改了就写不回：{why}", "this scene cannot be rebuilt after changes: {why}"));
        }
        let payload = write_payload(&raw)?;
        let compressed = self.original.as_ref().is_none_or(|o| o.compressed);
        let body = if compressed { deflate(&payload) } else { payload.clone() };
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.len_u32(if compressed { body.len() } else { 0 }, tr!("压缩长度", "compressed size"))?;
        w.len_u32(payload.len(), tr!("解压长度", "uncompressed size"))?;
        w.bytes(&body);
        Ok(w.finish())
    }

    /// 输入组（首条记录, 记录数），按当前记录推出，与 `build` 写出的一致。
    pub fn groups(&self) -> Vec<(usize, usize)> {
        groups(self.records.iter().map(Record::kind))
    }
}

fn groups(kinds: impl Iterator<Item = u8>) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut start, mut n) = (0, 0);
    for (i, k) in kinds.enumerate() {
        n = i + 1;
        if Record::ends_group(k) {
            out.push((start, n - start));
            start = n;
        }
    }
    if start < n {
        out.push((start, n - start));
    }
    out
}

/// 一条记录：类型、文本字节。
type Raw = (u8, Vec<u8>);

/// 解压后的数据 → 记录列表，和不能按规则重建的原因（没有是 None）。
fn read_payload(payload: &[u8]) -> Result<(Vec<Raw>, Option<String>)> {
    let mut r = Reader::new(payload);
    let length = r.u32()? as usize;
    let group_count = r.u32()? as usize;
    let offsets_at = r.u32()? as usize;
    let pool_at = r.u32()? as usize;
    let script = r.rest();
    ensure!(length == script.len(), "{}", trf!("脚本长度 {length} 与实际 {} 不符", "script length {length} does not match actual {}", script.len()));
    ensure!(
        group_count.checked_mul(8) == Some(offsets_at) && offsets_at <= pool_at && pool_at <= script.len() && (pool_at - offsets_at).is_multiple_of(4),
        "{}",
        tr!("CST 表头的输入组 / 偏移表 / 文本池位置不一致", "CST header table positions are inconsistent")
    );
    let count = (pool_at - offsets_at) / 4;
    let pool = &script[pool_at..];
    let mut offsets = Reader::new(&script[offsets_at..pool_at]);
    let mut out = Vec::with_capacity(count);
    let (mut next, mut odd) = (0usize, None);
    for i in 0..count {
        let at = offsets.u32()? as usize;
        let rec = pool.get(at..).with_context(|| trf!("第 {i} 条记录（文本池 0x{at:X}）越界", "record {i} (pool 0x{at:X}) is out of range"))?;
        if at != next {
            odd.get_or_insert_with(|| trf!("第 {i} 条记录不是接在上一条后面的", "record {i} does not follow the previous one"));
        }
        let [1, kind, rest @ ..] = rec else {
            bail!("{}", trf!("第 {i} 条记录（文本池 0x{at:X}）不是以 01 开头", "record {i} (pool 0x{at:X}) does not start with 01"))
        };
        let Some(end) = rest.iter().position(|&b| b == 0) else {
            bail!("{}", trf!("第 {i} 条记录缺少结尾 NUL", "record {i} is missing its NUL terminator"))
        };
        out.push((*kind, rest[..end].to_vec()));
        next = at + end + 3;
    }
    if next != pool.len() {
        odd.get_or_insert_with(|| tr!("文本池里有没引用到的内容", "the text pool has unreferenced data").to_owned());
    }
    let expected = groups(out.iter().map(|(k, _)| *k));
    let mut stored = Vec::with_capacity(group_count);
    let mut g = Reader::new(&script[..offsets_at]);
    for i in 0..group_count {
        let (n, start) = (g.u32()? as usize, g.u32()? as usize);
        ensure!(start.checked_add(n).is_some_and(|e| e <= count), "{}", trf!("第 {i} 个输入组越界", "input group {i} is out of range"));
        stored.push((start, n));
    }
    if stored != expected {
        odd.get_or_insert_with(|| tr!("输入组不是按“等待输入 / 换页结束一组”切的", "the input groups are not cut at each input / page record").to_owned());
    }
    Ok((out, odd))
}

fn write_payload(raw: &[(u8, Vec<u8>)]) -> Result<Vec<u8>> {
    let groups = groups(raw.iter().map(|(k, _)| *k));
    let mut pool = Writer::new();
    let mut offsets = Writer::new();
    for (kind, bytes) in raw {
        offsets.len_u32(pool.len(), tr!("文本池偏移", "pool offset"))?;
        pool.bytes(&[1, *kind]);
        pool.bytes(bytes);
        pool.u8(0);
    }
    let mut w = Writer::new();
    w.len_u32(groups.len() * 8 + offsets.len() + pool.len(), tr!("脚本长度", "script length"))?;
    w.len_u32(groups.len(), tr!("输入组数", "input group count"))?;
    w.len_u32(groups.len() * 8, tr!("偏移表位置", "offset table position"))?;
    w.len_u32(groups.len() * 8 + offsets.len(), tr!("文本池位置", "pool position"))?;
    for (start, n) in groups {
        w.len_u32(n, tr!("组内记录数", "group record count"))?;
        w.len_u32(start, tr!("组首记录", "group start"))?;
    }
    w.bytes(&offsets.finish());
    w.bytes(&pool.finish());
    Ok(w.finish())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn sample() -> Vec<u8> {
        let recs = vec![
            Record::Command("#100 = 4 ".into()),
            Record::Command("bg 0 bg10a_19".into()),
            Record::Name("久司朗".into()),
            Record::Message("「[能力/ギフト]だ」\\@".into()),
            Record::Input,
            Record::Message("\\n続きの行。".into()),
            Record::Input,
            Record::Name("姫乃＠少女".into()),
            Record::Message("「久司朗」".into()),
            Record::Page,
            Record::Command("fselect 18".into()),
            Record::Command("1 HD_06Ha 光理にかけたい".into()),
            Record::Command("2 HD_06Hb 光理の中に出したい".into()),
            Record::Name("久司朗".into()),
            Record::Message("……。".into()),
            Record::Debug { kind: DEBUG_LINE, text: "120".into() },
            Record::Other { kind: INPUT, text: "x".into() },
            Record::Command("next HD_07".into()),
        ];
        Scene::new(recs, Codepage::Cp932).build().unwrap()
    }

    #[test]
    fn roundtrip() {
        let file = sample();
        assert!(is_cst(&file));
        let mut s = Scene::parse(&file).unwrap();
        assert_eq!(s.records.len(), 18);
        assert_eq!(s.groups(), vec![(0, 5), (5, 2), (7, 3), (10, 7), (17, 1)]);
        assert_eq!(s.build().unwrap(), file);
        // 改正文：重建后能读回，其余记录不变。
        s.records[5] = Record::Message("\\n改めた行。".into());
        let out = s.build().unwrap();
        let back = Scene::parse(&out).unwrap();
        assert_eq!(back.records, s.records);
        // 删记录：输入组跟着重建。
        s.records.remove(4);
        let back = Scene::parse(&s.build().unwrap()).unwrap();
        assert_eq!(back.groups(), vec![(0, 6), (6, 3), (9, 7), (16, 1)]);
        // 输入组的切法不同、文本池有别的内容：没改的原样写回，改了报错。
        for grow in [false, true] {
            let mut raw = write_payload(&[(MESSAGE, b"a".to_vec()), (INPUT, Vec::new()), (MESSAGE, b"b".to_vec())]).unwrap();
            if grow {
                raw.push(7);
                let n = u32::from_le_bytes(raw[..4].try_into().unwrap()) + 1;
                raw[..4].copy_from_slice(&n.to_le_bytes());
            } else {
                raw[16..20].copy_from_slice(&1u32.to_le_bytes());
            }
            let mut file = MAGIC.to_vec();
            file.extend(0u32.to_le_bytes());
            file.extend((raw.len() as u32).to_le_bytes());
            file.extend(&raw);
            let mut s = Scene::parse(&file).unwrap();
            assert_eq!(s.build().unwrap(), file);
            s.records[0] = Record::Message("c".into());
            assert!(s.build().is_err());
        }
        // GBK 译本。
        s.codepage = Codepage::Gbk;
        s.records[3] = Record::Message("「能力」".into());
        let back = Scene::parse_with(&s.build().unwrap(), Codepage::Gbk).unwrap();
        assert_eq!(back.records[3], Record::Message("「能力」".into()));
    }

    /// 样本：游戏文字编码自动检测与脚本 `auto` 解析验证。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_auto_encoding() {
        let dir = crate::samples::dir();
        assert_eq!(crate::game::text_codepage(&dir).unwrap(), Codepage::Cp932);
        for (member, file) in crate::samples::members("scene.int").into_iter().filter(|(m, _)| m.to_ascii_lowercase().ends_with(".cst")).take(40) {
            let s = Scene::parse_read(&file, crate::text::Read::Auto(Some(&dir))).unwrap();
            assert_eq!(s.codepage, Codepage::Cp932, "{member}");
        }
    }

    /// 样本全部 CST：解析 → 生成、反汇编 → 回编、◇◆ 原样导入都逐字节相同；改一条正文和一个选项后能读回。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_all_cst() {
        let (mut files, mut records, mut same_zlib, mut edited) = (0, 0, 0, 0);
        let mut scenes = Vec::new();
        for (member, file) in crate::samples::members("scene.int") {
            let Some((name, ext)) = member.rsplit_once('.') else { continue };
            if !ext.eq_ignore_ascii_case("cst") {
                continue;
            }
            let name = name.to_owned();
            let scene = Scene::parse(&file).unwrap();
            assert_eq!(scene.build().unwrap(), file, "{name} build");
            let text = scene.disasm();
            assert_eq!(Scene::asm(&file, &text).unwrap(), file, "{name} asm");
            // 强制重建（不走“没变就交回原文件”）：记录不变，输入组与原文件相同。
            let rebuilt = Scene::new(scene.records.clone(), Codepage::Cp932).build().unwrap();
            let orig_payload = unpack(
                &file[16..],
                u32::from_le_bytes(file[8..12].try_into().unwrap()) as usize,
                u32::from_le_bytes(file[12..16].try_into().unwrap()) as usize,
            )
            .unwrap();
            let new_payload = unpack(&rebuilt[16..], u32::from_le_bytes(rebuilt[8..12].try_into().unwrap()) as usize, orig_payload.len()).unwrap();
            assert_eq!(new_payload, orig_payload, "{name} payload");
            same_zlib += usize::from(rebuilt == file);
            // 改一条正文和一个选项（有的话）。
            let mut s = scene.clone();
            if let Some(m) = s.records.iter_mut().find(|r| matches!(r, Record::Message(_))) {
                *m = Record::Message("「テスト」".into());
            }
            if let Some((i, c)) = text::choices(&s.records).unwrap().into_iter().next() {
                let prefix = s.records[i].text()[..c.text.start].to_owned();
                s.records[i] = Record::Command(format!("{prefix}選択肢"));
                edited += 1;
            }
            let back = Scene::parse(&s.build().unwrap()).unwrap();
            assert_eq!(back.records, s.records, "{name} edit");
            files += 1;
            records += scene.records.len();
            scenes.push((name, scene));
        }
        // ◇◆：每个剧本导出、原样导入，都得到原文件。
        let (mut entries, mut bytes) = (0, 0);
        for (name, s) in &mut scenes {
            let original = s.build().unwrap();
            let text = export_text(s).unwrap();
            bytes += text.len();
            let stats = import_text(s, &text).unwrap();
            assert!(stats.changed == 0, "{name} {stats:?}");
            entries += stats.names + stats.choices + stats.messages;
            assert_eq!(s.build().unwrap(), original, "{name} text");
        }
        println!("CST: {files} files, {records} records, {entries} text entries ({bytes} bytes); zlib identical {same_zlib}; choice edits {edited}");
        assert_eq!(files, 352);
    }
}
