//! CatSystem2 存档：`save%04d.dat`（存档槽，名字是引擎定的）和游戏脚本另存的全局数据（如 `savegen.dat`、`dic.dat`）都是“CSS 容器”。
//!
//! ```text
//! 0x00 "CSS\0"   0x04 u32 压缩长度   0x08 u32 有效长度（解压后）   0x0C u32 标签（创建容器的脚本给的值）
//! 0x10 zlib 流 → 记录序列：{ u32 编号, u32 长度, 正文[长度] } 紧挨着，没有对齐
//! ```
//! 没有加密、校验和、版本号；引擎（cs2.exe 0x52BAA0）只检查签名，解压结果也不检查。同一编号可以重复，取第一条。
//! 有的记录是嵌套容器的快照：16 字节 { u32 保留（原内存地址）, u32 容量, u32 有效长度, u32 标签 } + 记录序列（不压缩）。
//! 存档时间不在文件里，是文件的修改时间。
//!
//! 标签和各编号的意思由每个游戏的系统脚本决定（KCS 里的 native 240 / 242 / 244 …，编号常常是算出来的），文件里没有种类标记，
//! 所以不猜：默认每条记录都写十六进制。知道某条是什么的，用 `save export` 的 `--text`、`--vars`、`--nested` 指定（[`Shapes`]），
//! 内容和指定的对不上就报错。
//! 导出成 TOML；没改过的导入后与原文件逐字节相同。

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::{Read, Write as _};

use anyhow::{Context, Result, bail, ensure};
use flate2::Compression;
use flate2::write::ZlibEncoder;
use toml::{Table, Value};

use crate::text::{self, Codepage};
use crate::vpath::Flags;

const MAGIC: &[u8; 4] = b"CSS\0";
/// 解压后的有效长度上限（防损坏文件或压缩炸弹 OOM）。
const MAX_SAVE_BYTES: usize = 128 << 20;
/// 单个数值变量区最多变量数（4 字节 × 4M = 16 MiB）。
const MAX_VARS: usize = 4 << 20;

pub fn is_save(b: &[u8]) -> bool {
    b.len() >= 16 && b.starts_with(MAGIC)
}

/// 不读整文件，只看长度 ≥ 16 且前 4 字节是 `"CSS\0"`。
pub fn is_save_file(path: &std::path::Path) -> Result<bool> {
    let mut f = std::fs::File::open(path).with_context(|| trf!("无法打开 {}", "cannot open {}", path.display()))?;
    if f.metadata().with_context(|| path.display().to_string())?.len() < 16 {
        return Ok(false);
    }
    let mut head = [0u8; 4];
    Ok(f.read_exact(&mut head).is_ok() && head == *MAGIC)
}

/// 一条记录。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub id: u32,
    pub body: Vec<u8>,
}

type OriginalSave = (Vec<Record>, u32, Vec<u8>, Vec<u8>);

/// CSS 容器。
#[derive(Debug, Clone)]
pub struct Save {
    pub tag: u32,
    pub records: Vec<Record>,
    /// 解压出来比有效长度多的部分（有的引擎版本按整个容量压缩，后面是 0）：写回时原样补上。
    pub padding: Vec<u8>,
    original: Option<OriginalSave>,
}

/// 用户指定的记录写法。记录用编号路径指：`512`，嵌套容器里的是 `7/3`。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shapes {
    /// 以 NUL 结尾的字符串。
    pub text: BTreeSet<String>,
    /// 数值变量区：记录 → `<flag>` 里的区名（`local0`）。
    pub vars: BTreeMap<String, String>,
    /// 嵌套容器。
    pub nested: BTreeSet<String>,
}

impl Shapes {
    /// 命令行的写法：`--text 512`、`--vars 1024=local0`、`--nested 7`。
    pub fn parse(text: &[String], vars: &[String], nested: &[String]) -> Result<Self> {
        let mut s = Shapes::default();
        for t in text {
            s.text.insert(path(t)?);
        }
        for v in vars {
            let (id, region) = v.split_once('=').with_context(|| trf!("--vars 要写成 编号=区名：{v}", "--vars is written id=region: {v}"))?;
            s.vars.insert(path(id)?, region.trim().to_owned());
        }
        for n in nested {
            s.nested.insert(path(n)?);
        }
        for p in s.text.iter().chain(s.vars.keys()).chain(&s.nested) {
            let n = usize::from(s.text.contains(p)) + usize::from(s.vars.contains_key(p)) + usize::from(s.nested.contains(p));
            ensure!(n == 1, "{}", trf!("记录 {p} 指定了几种写法", "record {p} is given several shapes"));
        }
        Ok(s)
    }
}

/// 编号路径，各段写成十进制（输入可以是 0x 十六进制）。
fn path(s: &str) -> Result<String> {
    let one = |p: &str| -> Result<String> {
        let p = p.trim();
        let v = match p.strip_prefix("0x") {
            Some(h) => u32::from_str_radix(h, 16).ok(),
            None => p.parse().ok(),
        };
        v.map(|v| v.to_string()).with_context(|| trf!("“{s}”不是记录编号", "\"{s}\" is not a record id"))
    };
    Ok(s.split('/').map(one).collect::<Result<Vec<_>>>()?.join("/"))
}

impl Save {
    pub fn parse(b: &[u8]) -> Result<Self> {
        ensure!(is_save(b), "{}", tr!("不是 CatSystem2 存档（缺少 CSS 签名）", "not a CatSystem2 save (missing the CSS signature)"));
        let u = |at: usize| crate::io::u32_at(b, at).context(tr!("存档头不完整", "truncated save header"));
        let (packed, used, tag) = (u(4)? as usize, u(8)? as usize, u(12)?);
        ensure!(used <= MAX_SAVE_BYTES, "{}", trf!("存档有效长度 {used} 过大", "save used length {used} is too large"));
        let data = &b[16..b.len().min(16 + packed)];
        // 引擎不检查解压结果：截断、校验和错的流也照用已经解出来的部分。
        let mut raw = Vec::with_capacity(used.min(1 << 20));
        let _ = flate2::read::ZlibDecoder::new(data).take((MAX_SAVE_BYTES + 1) as u64).read_to_end(&mut raw);
        ensure!(raw.len() <= MAX_SAVE_BYTES, "{}", tr!("存档解压后过大", "decompressed save is too large"));
        ensure!(
            raw.len() >= used,
            "{}",
            tr!(
                format!("解压只得到 {} 字节，比有效长度 {used} 少", raw.len()),
                format!("decompressed only {} {}, fewer than the used length {used}", raw.len(), vnab_core::log::noun(raw.len(), "bytes"))
            )
        );
        let records = parse_records(&raw[..used])?;
        let padding = raw[used..].to_vec();
        Ok(Self { tag, original: Some((records.clone(), tag, padding.clone(), b.to_vec())), records, padding })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        if let Some((recs, tag, pad, bytes)) = &self.original
            && *recs == self.records
            && *tag == self.tag
            && *pad == self.padding
        {
            return Ok(bytes.clone());
        }
        let mut body = records_bytes(&self.records);
        let used = u32::try_from(body.len()).context(tr!("存档超过 4 GiB", "save exceeds 4 GiB"))?;
        body.extend(&self.padding);
        // 引擎用 zlib 9 级压缩（cs2.exe 0x52B7D0）。
        let mut z = ZlibEncoder::new(Vec::new(), Compression::new(9));
        z.write_all(&body)?;
        let packed = z.finish()?;
        let mut out = Vec::with_capacity(16 + packed.len());
        out.extend(MAGIC);
        out.extend(u32::try_from(packed.len()).context(tr!("存档超过 4 GiB", "save exceeds 4 GiB"))?.to_le_bytes());
        out.extend(used.to_le_bytes());
        out.extend(self.tag.to_le_bytes());
        out.extend(packed);
        Ok(out)
    }

    /// 第一条编号为 `id` 的记录（引擎也是取第一条）。
    pub fn record(&self, id: u32) -> Option<&Record> {
        self.records.iter().find(|r| r.id == id)
    }

    /// 导出成 TOML（`name` 是文件名，写进注释；`flags` 是游戏 startup.xml 的变量区；`shapes` 是用户指定的写法）。
    /// 指定的记录不在、内容和指定的写法不匹配都报错。
    pub fn to_toml(&self, name: &str, cp: Codepage, flags: &[Flags], shapes: &Shapes) -> Result<String> {
        let mut out = String::new();
        let _ =
            writeln!(out, "{}", trf!("#! {name} —— CatSystem2 存档（CSS 容器，vnab 导出）", "#! {name} — CatSystem2 save (CSS container, exported by vnab)"));
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 每个 [[record]] 是一条记录，按文件里的顺序。hex = 原样字节；用 save export 的 --text / --vars / --nested 指定的：\n\
                 #! text = 以 NUL 结尾的字符串（raw 是整条原来的字节，改了文字就在原地写，长度不变）；vars = 数值变量区（只列非 0 的，键是变量号）；\n\
                 #! records = 嵌套容器。改完用 save import 写回（写到工作目录的 save\\out 里，不动原存档）。\n",
                "#! Each [[record]] is one record, in file order. hex = raw bytes; those given by --text / --vars / --nested of save export:\n\
                 #! text = a NUL-terminated string (raw holds the whole record; edited text is written in place, the length stays); vars = a numeric variable block\n\
                 #! (non-zero entries only, keyed by variable number); records = a nested container. Write back with save import (into the work folder's save\\out).\n"
            )
        );
        let _ = writeln!(out, "tag = 0x{:X}", self.tag);
        let _ = writeln!(out, "encoding = \"{}\"  # {}", cp.name(), tr!("字符串的编码（写回也按它）", "string encoding (also used to write back)"));
        let _ = writeln!(out, "padding = \"{}\"", crate::io::hex(&self.padding));
        let mut used = BTreeSet::new();
        write_records(&mut out, &self.records, flags, shapes, "record", "", cp, &mut used)?;
        for p in shapes.text.iter().chain(shapes.vars.keys()).chain(&shapes.nested) {
            ensure!(used.contains(p), "{}", trf!("存档里没有编号 {p} 的记录", "the save has no record {p}"));
        }
        Ok(out)
    }

    /// 按 `shapes` 取出待解码的字符串原字节（给 `auto` 编码探测用，避免反复整份导出 TOML）。
    pub fn text_samples(&self, shapes: &Shapes) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        if !shapes.text.is_empty() {
            collect_text_samples(&self.records, shapes, "", &mut out)?;
        }
        Ok(out)
    }

    pub fn from_toml(orig: &[u8], src: &str) -> Result<Self> {
        let doc: Table = toml::from_str(src).context(tr!("TOML 语法错误", "TOML syntax error"))?;
        check_keys(&doc, &["tag", "encoding", "padding", "record"], tr!("顶层", "top level"))?;
        let mut s = Save::parse(orig)?;
        s.tag = int(doc.get("tag").context(tr!("缺少 tag", "missing tag"))?)?;
        let padding = doc.get("padding").and_then(Value::as_str).context(tr!("缺少 padding（重新导出）", "missing padding (export again)"))?;
        s.padding = crate::io::unhex(padding)?;
        let cp = doc.get("encoding").and_then(Value::as_str).context(tr!("缺少 encoding（重新导出）", "missing encoding (export again)"))?;
        s.records = read_records(doc.get("record").context(tr!("没有 [[record]]", "no [[record]]"))?, Codepage::parse(cp)?)?;
        Ok(s)
    }
}

fn check_keys(table: &Table, allowed: &[&str], at: &str) -> Result<()> {
    for k in table.keys() {
        ensure!(allowed.contains(&k.as_str()), "{}", trf!("{at} 包含未知键“{k}”", "{at} has an unknown key \"{k}\""));
    }
    Ok(())
}

fn collect_text_samples(recs: &[Record], shapes: &Shapes, ids: &str, out: &mut Vec<Vec<u8>>) -> Result<()> {
    for r in recs {
        let at = if ids.is_empty() { r.id.to_string() } else { format!("{ids}/{}", r.id) };
        if shapes.text.contains(&at) {
            let (s, tail) = cstr(&r.body);
            ensure!(tail.is_some(), "{}", trf!("记录 {at} 里没有 NUL，不是字符串", "record {at} has no NUL; it is not a string"));
            out.push(s.to_vec());
        } else if shapes.nested.contains(&at) {
            let (_, inner) = nested(&r.body).with_context(|| trf!("记录 {at}", "record {at}"))?;
            collect_text_samples(&inner, shapes, &at, out)?;
        }
    }
    Ok(())
}

fn parse_records(mut b: &[u8]) -> Result<Vec<Record>> {
    let mut out = Vec::new();
    while !b.is_empty() {
        ensure!(b.len() >= 8, "{}", tr!("记录头不完整", "truncated record header"));
        let id = u32::from_le_bytes(b[..4].try_into()?);
        let len = u32::from_le_bytes(b[4..8].try_into()?) as usize;
        ensure!(b.len() - 8 >= len, "{}", trf!("记录 {id} 的长度 {len} 超出容器", "record {id}: length {len} runs past the container"));
        out.push(Record { id, body: b[8..8 + len].to_vec() });
        b = &b[8 + len..];
    }
    Ok(out)
}

fn records_bytes(recs: &[Record]) -> Vec<u8> {
    let mut out = Vec::new();
    for r in recs {
        out.extend(r.id.to_le_bytes());
        out.extend((r.body.len() as u32).to_le_bytes());
        out.extend(&r.body);
    }
    out
}

/// 到第一个 NUL 为止的字节 + NUL 之后剩下的（没有 NUL 时返回 None）。
fn cstr(b: &[u8]) -> (&[u8], Option<&[u8]>) {
    match b.iter().position(|&c| c == 0) {
        Some(i) => (&b[..i], Some(&b[i + 1..])),
        None => (b, None),
    }
}

#[allow(clippy::too_many_arguments)]
fn write_records(
    out: &mut String, recs: &[Record], flags: &[Flags], shapes: &Shapes, toml_path: &str, ids: &str, cp: Codepage, used: &mut BTreeSet<String>,
) -> Result<()> {
    for r in recs {
        let at = if ids.is_empty() { r.id.to_string() } else { format!("{ids}/{}", r.id) };
        let _ = writeln!(out, "\n[[{toml_path}]]");
        let id = if r.id >= 0x1000 { format!("0x{:X}", r.id) } else { r.id.to_string() };
        let _ = writeln!(out, "id = {id}  # {} {}", r.body.len(), tr!("字节".to_owned(), vnab_core::log::noun(r.body.len(), "bytes")));
        if shapes.text.contains(&at) {
            let (s, tail) = cstr(&r.body);
            ensure!(tail.is_some(), "{}", trf!("记录 {at} 里没有 NUL，不是字符串", "record {at} has no NUL; it is not a string"));
            let _ = writeln!(out, "text = {}", toml_str(&text::decode(s, cp)));
            let _ = writeln!(out, "raw = \"{}\"", crate::io::hex(&r.body));
            used.insert(at);
        } else if let Some(region) = shapes.vars.get(&at) {
            let f = flags
                .iter()
                .find(|f| f.name.eq_ignore_ascii_case(region))
                .with_context(|| trf!("startup.xml 的 <flag> 里没有 {region}", "startup.xml <flag> has no {region}"))?;
            ensure!(
                r.body.len() as u64 == u64::from(f.count) * 4,
                "{}",
                tr!(
                    format!("记录 {at} 有 {} 字节，变量区 {region} 是 {} 个 4 字节", r.body.len(), f.count),
                    format!("record {at} is {} {}, but region {region} is {} × 4 bytes", r.body.len(), vnab_core::log::noun(r.body.len(), "bytes"), f.count)
                )
            );
            let vals: Vec<i32> = r.body.as_chunks::<4>().0.iter().map(|c| i32::from_le_bytes(*c)).collect();
            let _ = writeln!(out, "first = {}  # {} {}", f.start, f.name, tr!("的第一个变量号", "first variable number"));
            let _ = writeln!(out, "count = {}", vals.len());
            let set: Vec<String> = vals.iter().enumerate().filter(|(_, v)| **v != 0).map(|(i, v)| format!("{} = {v}", f.start as usize + i)).collect();
            let _ = writeln!(out, "vars = {{ {} }}", set.join(", "));
            used.insert(at);
        } else if shapes.nested.contains(&at) {
            let (head, inner) = nested(&r.body).with_context(|| trf!("记录 {at}", "record {at}"))?;
            let _ = writeln!(
                out,
                "nested = [0x{:X}, 0x{:X}, {}, 0x{:X}]  # {}",
                head[0],
                head[1],
                head[2],
                head[3],
                tr!("保留, 容量, 有效长度, 标签", "reserved, capacity, used length, tag")
            );
            write_records(out, &inner, flags, shapes, &format!("{toml_path}.records"), &at, cp, used)?;
            used.insert(at);
        } else {
            let _ = writeln!(out, "hex = \"{}\"", crate::io::hex(&r.body));
        }
    }
    Ok(())
}

/// 嵌套快照：16 字节头 + 记录（有效长度正好到末尾）；不是这样的报错。
fn nested(b: &[u8]) -> Result<([u32; 4], Vec<Record>)> {
    let bad = || tr!("不是嵌套容器", "not a nested container");
    let mut head = [0u32; 4];
    for (i, h) in head.iter_mut().enumerate() {
        *h = crate::io::u32_at(b, i * 4).with_context(bad)?;
    }
    ensure!(head[2] as usize == b.len() - 16, "{}", bad());
    Ok((head, parse_records(&b[16..]).with_context(bad)?))
}

fn read_records(v: &Value, cp: Codepage) -> Result<Vec<Record>> {
    let list = v.as_array().context(tr!("record 要写成 [[record]]", "record must be written as [[record]]"))?;
    list.iter()
        .enumerate()
        .map(|(i, r)| {
            let t = r.as_table().context(tr!("record 要写成 [[record]]", "record must be written as [[record]]"))?;
            let id = int(t.get("id").with_context(|| trf!("第 {} 条记录缺少 id", "record {} is missing id", i + 1))?)?;
            let at = trf!("记录 {id}", "record {id}");
            let body = if let Some(s) = t.get("text") {
                check_keys(t, &["id", "text", "raw"], &at)?;
                let raw =
                    t.get("raw").and_then(Value::as_str).with_context(|| trf!("记录 {id} 缺少 raw（重新导出）", "record {id} has no raw (export again)"))?;
                let mut b = crate::io::unhex(raw)?;
                let new = text::encode(s.as_str().context("text")?, cp).with_context(|| trf!("记录 {id}", "record {id}"))?;
                let old = cstr(&b).0.len();
                // 没改的照原字节；改了就在原地写：记录的长度是脚本定的，不变。
                if new != b[..old] {
                    let new = text::to_bytes(s.as_str().context("text")?, cp).with_context(|| trf!("记录 {id}", "record {id}"))?;
                    ensure!(
                        new.len() < b.len() && !new.contains(&0),
                        "{}",
                        tr!(
                            format!("记录 {id} 的文字编码后 {} 字节，这条记录最多放 {} 字节", new.len(), b.len().saturating_sub(1)),
                            format!(
                                "the text of record {id} is {} {} when encoded; the record holds at most {}",
                                new.len(),
                                vnab_core::log::noun(new.len(), "bytes"),
                                b.len().saturating_sub(1)
                            )
                        )
                    );
                    b[..new.len()].copy_from_slice(&new);
                    b[new.len()] = 0;
                }
                b
            } else if let Some(vars) = t.get("vars") {
                check_keys(t, &["id", "first", "count", "vars"], &at)?;
                let first = int(t.get("first").context("first")?)?;
                let count = int(t.get("count").context("count")?)? as usize;
                ensure!(count <= MAX_VARS, "{}", trf!("记录 {id} 的变量数 {count} 过大", "record {id}: variable count {count} is too large"));
                let mut vals = vec![0i32; count];
                for (k, v) in vars.as_table().context("vars")? {
                    let n: u32 = k.parse().with_context(|| trf!("变量号“{k}”不是数字", "variable number \"{k}\" is not a number"))?;
                    ensure!(count > 0, "{}", trf!("记录 {id}：变量区为空，不能写变量 {n}", "record {id}: variable region is empty, cannot set variable {n}"));
                    let slot = n.checked_sub(first).map(|s| s as usize).filter(|&s| s < count);
                    let slot = slot.with_context(|| {
                        trf!("记录 {id}：变量 {n} 不在 {first}–{} 之间", "record {id}: variable {n} is outside {first}–{}", first as usize + count - 1)
                    })?;
                    let v = v.as_integer().with_context(|| trf!("变量 {n} 的值不是整数", "the value of variable {n} is not an integer"))?;
                    vals[slot] =
                        i32::try_from(v).with_context(|| trf!("变量 {n} 的值 {v} 超出 32 位", "the value {v} of variable {n} does not fit in 32 bits"))?;
                }
                vals.iter().flat_map(|v| v.to_le_bytes()).collect()
            } else if let Some(h) = t.get("nested") {
                check_keys(t, &["id", "nested", "records"], &at)?;
                let h = h.as_array().filter(|a| a.len() == 4).context(tr!("nested 要写 4 个数", "nested takes 4 numbers"))?;
                let head = h.iter().map(int).collect::<Result<Vec<u32>>>()?;
                let inner = t.get("records").with_context(|| trf!("记录 {id} 缺少 records", "record {id} has no records"))?;
                let inner = records_bytes(&read_records(inner, cp)?);
                let mut b = Vec::with_capacity(16 + inner.len());
                b.extend(head[0].to_le_bytes());
                b.extend(head[1].to_le_bytes());
                // 有效长度按内容重算。
                b.extend((inner.len() as u32).to_le_bytes());
                b.extend(head[3].to_le_bytes());
                b.extend(inner);
                b
            } else if let Some(h) = t.get("hex") {
                check_keys(t, &["id", "hex"], &at)?;
                crate::io::unhex(h.as_str().context("hex")?)?
            } else {
                bail!("{}", trf!("记录 {id} 没有 text / vars / nested / hex", "record {id} has no text / vars / nested / hex"))
            };
            Ok(Record { id, body })
        })
        .collect()
}

fn int(v: &Value) -> Result<u32> {
    let i = v.as_integer().with_context(|| trf!("{v} 不是整数", "{v} is not an integer"))?;
    u32::try_from(i).or_else(|_| i32::try_from(i).map(|x| x as u32)).with_context(|| trf!("{i} 超出 32 位", "{i} does not fit in 32 bits"))
}

fn toml_str(s: &str) -> String {
    Value::String(s.to_owned()).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Save {
        let comment = {
            let mut b = text::encode("「やはり、３００票ずつで無効選挙か」", Codepage::Cp932).unwrap();
            b.extend([0, 0xCD, 0xCD, 0xCD]);
            b
        };
        let mut vars = vec![0u8; 2048];
        vars[12 * 4..12 * 4 + 4].copy_from_slice(&5i32.to_le_bytes());
        vars[511 * 4..511 * 4 + 4].copy_from_slice(&(-1i32).to_le_bytes());
        let inner = records_bytes(&[Record { id: 3, body: vec![1, 2, 3] }]);
        let mut nested = Vec::new();
        for v in [0x1234_5678u32, 0x80000, inner.len() as u32, 9] {
            nested.extend(v.to_le_bytes());
        }
        nested.extend(&inner);
        Save {
            tag: 0x40000,
            records: vec![
                Record { id: 512, body: comment },
                Record { id: 1024, body: vars },
                Record { id: 7, body: nested },
                Record { id: 256, body: b"HG-2\x0c\0\0\0".to_vec() },
                Record { id: 0x1000_0000, body: vec![0; 156] },
                Record { id: 512, body: b"dup\0".to_vec() },
            ],
            padding: Vec::new(),
            original: None,
        }
    }

    fn flags() -> Vec<Flags> {
        let f = |name: &str, start, count| Flags { name: name.into(), start, count };
        vec![f("local0", 0, 512), f("local1", 1024, 1024), f("global0", 512, 512)]
    }

    fn shapes() -> Shapes {
        let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        Shapes::parse(&v(&["512"]), &v(&["1024=local0"]), &v(&["0x7"])).unwrap()
    }

    #[test]
    fn round_trip_through_toml() {
        let mut s = sample();
        s.records.pop();
        let bytes = s.build().unwrap();
        assert!(is_save(&bytes));
        let s = Save::parse(&bytes).unwrap();
        assert_eq!(s.records, sample().records[..5]);
        // 没指定写法：全部十六进制，什么都不猜。
        let plain = s.to_toml("save0000.dat", Codepage::Cp932, &flags(), &Shapes::default()).unwrap();
        assert!(
            !plain.contains("\ntext =") && !plain.contains("\nvars =") && !plain.contains("\nnested =") && plain.matches("\nhex =").count() == 5,
            "{plain}"
        );
        assert_eq!(Save::from_toml(&bytes, &plain).unwrap().build().unwrap(), bytes);
        // 指定了的按指定写。
        let t = s.to_toml("save0000.dat", Codepage::Cp932, &flags(), &shapes()).unwrap();
        assert!(t.contains("vars = { 12 = 5, 511 = -1 }") && t.contains("「やはり、") && t.contains("[[record.records]]"), "{t}");
        let back = Save::from_toml(&bytes, &t).unwrap();
        assert_eq!(back.records, s.records);
        assert_eq!(back.build().unwrap(), bytes, "没改的写回逐字节相同");
        // 改一个变量：只有那 4 个字节变。
        let e = Save::from_toml(&bytes, &t.replace("vars = { 12 = 5,", "vars = { 12 = 6,")).unwrap();
        let again = Save::parse(&e.build().unwrap()).unwrap();
        assert_eq!(i32::from_le_bytes(again.record(1024).unwrap().body[48..52].try_into().unwrap()), 6);
        assert_eq!(again.records.len(), s.records.len());
        // 改文字：原地写，长度不变；放不下报错。
        let e = Save::from_toml(&bytes, &t.replace("「やはり、３００票ずつで無効選挙か」", "短い")).unwrap();
        let (old, new) = (&s.record(512).unwrap().body, &e.record(512).unwrap().body);
        assert_eq!((new.len(), &new[..5], &new[5..]), (old.len(), &b"\x92\x5a\x82\xa2\0"[..], &old[5..]));
        assert!(Save::from_toml(&bytes, &t.replace("「やはり、", "「やはり、とても長い長い文章")).is_err());
        // 变量值超出 32 位、缺的项报错，不当成 0。
        assert!(Save::from_toml(&bytes, &t.replace("12 = 5", "12 = 5000000000")).is_err());
        for (from, to) in [("encoding = ", "x = "), ("padding = ", "y = "), ("raw = ", "z = "), ("[[record]]", "[[rec]]")] {
            assert!(Save::from_toml(&bytes, &t.replace(from, to)).is_err(), "{from}");
        }
    }

    /// 指定的写法和内容不匹配、记录不在、写法冲突：报错。
    #[test]
    fn shapes_are_checked() {
        let s = sample();
        let toml = |text: &[&str], vars: &[&str], nested: &[&str]| {
            let v = |l: &[&str]| l.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
            s.to_toml("x", Codepage::Cp932, &flags(), &Shapes::parse(&v(text), &v(vars), &v(nested))?)
        };
        assert!(toml(&["512"], &[], &[]).is_ok());
        assert!(toml(&["999"], &[], &[]).is_err(), "没有这条记录");
        assert!(toml(&[], &["1024=nope"], &[]).is_err(), "没有这个区");
        assert!(toml(&[], &["1024=local1"], &[]).is_err(), "大小不对");
        assert!(toml(&[], &[], &["1024"]).is_err(), "不是嵌套容器");
        assert!(toml(&["7"], &[], &["7"]).is_err(), "两种写法");
        assert!(toml(&["7/3"], &[], &["7"]).is_err(), "里面那条没有 NUL");
        assert!(toml(&["x"], &[], &[]).is_err());
    }

    #[test]
    fn tolerant_like_the_engine() {
        // 解压后比有效长度长（按容量压缩的版本）：多的部分保留。
        let mut s = sample();
        s.padding = vec![0; 100];
        let b = s.build().unwrap();
        let p = Save::parse(&b).unwrap();
        assert_eq!(p.padding.len(), 100);
        assert!(Save::parse(b"CSS\0\0\0\0\0\x10\0\0\0\0\0\0\0").is_err());
        // 快路径比对 padding：改了 padding 必须重压，不能返回原字节。
        let mut modified = Save::parse(&b).unwrap();
        modified.padding.clear();
        assert_ne!(modified.build().unwrap(), b);
        // 严格拒绝未知 TOML 键。
        let t = sample().to_toml("save0000.dat", Codepage::Cp932, &flags(), &shapes()).unwrap();
        assert!(Save::from_toml(&sample().build().unwrap(), &format!("extra = 1\n{t}")).is_err());
        assert!(Save::from_toml(&sample().build().unwrap(), &t.replace("id = 1024", "id = 1024\nfoo = 1")).is_err());
        // count == 0 不下溢，且报错。
        let zero_vars = "encoding = \"cp932\"\npadding = 0\n[[record]]\nraw = 1024\nvars = { 0 = 1 }\n";
        let empty_rec = Save { tag: 0, records: vec![Record { id: 1024, body: Vec::new() }], padding: Vec::new(), original: None }.build().unwrap();
        assert!(Save::from_toml(&empty_rec, zero_vars).is_err());
    }
}
