//! `ysbin` 里脚本以外的数据表：命令定义（YSCM）、错误信息（YSER）、脚本清单（YSTL）、标签（YSLB）、
//! 变量（YSVR）、脚本统计（YSTD）、设置（YSCF）。
//!
//! 依据（555 版 exe）：YSCM 0x4628D0、YSTD 0x463178、YSTL 0x463424、YSCF 0x463770、YSLB 0x463CDC、
//! YSER 0x46BFD8、YSVR 0x451118。个别字段有没有随版本定（[`Version`]），没有核实过的版本报错。
//!
//! 文本形式是 TOML，读回后逐字节相同（导出时就核对，不同的不给文本，只能当二进制处理）。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use vnab_core::encoding::{self, Codepage};

use crate::expr;
use crate::io::{Reader, crc32, hex, murmur2, unhex};
use crate::version::Version;

/// 一个形参。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Param {
    pub name: String,
    /// 取值方式（0x421A49）：0 数值、1 字符串、2 不求值的原始数据，其余由命令自己处理。
    pub kind: u8,
    /// 合法性检查的种类。
    pub rule: u8,
}

/// 一个命令。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub name: String,
    #[serde(default)]
    pub params: Vec<Param>,
}

/// 命令定义表（ysc.ybn）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Commands {
    pub list: Vec<Command>,
}

impl Commands {
    pub fn parse(b: &[u8]) -> Result<Self> {
        match Table::parse(b, Codepage::Cp932)? {
            Table::Commands { commands, .. } => Ok(Self { list: commands }),
            _ => bail!("{}", tr!("不是命令定义表", "not a command table")),
        }
    }

    pub fn name(&self, op: u8) -> Option<&str> {
        self.list.get(usize::from(op)).map(|c| c.name.as_str())
    }

    pub fn op(&self, name: &str) -> Option<u8> {
        self.list.iter().position(|c| c.name == name).and_then(|i| u8::try_from(i).ok())
    }

    pub fn param(&self, op: u8, id: u8) -> Option<&Param> {
        self.list.get(usize::from(op))?.params.get(usize::from(id))
    }
}

/// 一个脚本（yst_list.ybn）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ScriptFile {
    pub id: u32,
    pub path: String,
    /// 源文件的时间。
    pub stamp: u64,
    pub fields: [u32; 2],
    /// 运行时标志（老版本没有）。
    #[serde(default)]
    pub flags: Option<u32>,
}

/// 一个标签（ysl.ybn）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Label {
    pub name: String,
    pub instruction: u32,
    pub script: u16,
    pub if_depth: u8,
    pub loop_depth: u8,
}

/// 一个变量（ysv.ybn）。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variable {
    pub id: u16,
    pub scope: u8,
    #[serde(default)]
    pub storage: Option<u8>,
    pub script: u16,
    /// 1 整数、2 浮点、3 字符串，其余没有初值。
    #[serde(rename = "type")]
    pub ty: u8,
    #[serde(default)]
    pub dims: Vec<u32>,
    /// 初值：整数、浮点的位、或表达式（[`expr`] 的写法）。
    #[serde(default)]
    pub init: Option<String>,
}

/// 设置（yscfg.ybn）。
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Config {
    pub reserved: [u32; 2],
    pub width: u32,
    pub height: u32,
    pub window: u32,
    /// 找图片时依次试的扩展名（[`IMAGE_EXTS`] 的下标 + 1，0 = 不用）。
    pub image_order: [u8; 8],
    /// 找声音时依次试的扩展名（[`SOUND_EXTS`]）。
    pub sound_order: [u8; 4],
    /// 其余选项：老版本 6 个，新版本 9 个（第 6 个是“开发时先找散文件”，第 7 个是“发行后先找散文件”；引擎的 0x463770）。
    pub options: Vec<u32>,
    pub title: String,
}

/// 图片扩展名的编号（0x43F7C8）。
pub const IMAGE_EXTS: [&str; 6] = ["png", "bmp", "jpg", "gif", "psb", "webp"];
/// 声音扩展名的编号。
pub const SOUND_EXTS: [&str; 2] = ["ogg", "wav"];

/// 编号 → 扩展名；0 是不用，没有的编号报错。
fn exts(order: &[u8], names: &[&'static str]) -> Result<Vec<&'static str>> {
    let one = |n: &u8| {
        names.get(usize::from(*n) - 1).copied().with_context(|| trf!("yscfg.ybn 中的扩展名编号 {n} 无法识别", "unknown extension number {n} in yscfg.ybn"))
    };
    order.iter().filter(|n| **n != 0).map(one).collect()
}

impl Config {
    /// 图片依次试的扩展名。
    pub fn image_exts(&self) -> Result<Vec<&'static str>> {
        exts(&self.image_order, &IMAGE_EXTS)
    }

    pub fn sound_exts(&self) -> Result<Vec<&'static str>> {
        exts(&self.sound_order, &SOUND_EXTS)
    }

    /// 散文件是不是比封包优先（0x4404E9）：发行版（封包里有 yscfg.ybn）看 `byte_834310`，开发时看 `byte_83430C`；
    /// 老版本没有这两个选项，总是先找散文件（[`Version::loose_always`]）。
    pub(crate) fn loose_first_for(&self, version: u32, release: bool) -> Result<bool> {
        // 474: 0x457130/0x45713C set the same two flags used by 0x43C371.
        if version != Version::MEDIA_ONLY && Version::of(version)?.loose_always() {
            return Ok(true);
        }
        let n = if release { 7 } else { 6 };
        Ok(*self.options.get(n).with_context(|| trf!("yscfg.ybn 没有第 {n} 个选项", "yscfg.ybn has no option {n}"))? != 0)
    }
}

/// 一张表。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Table {
    Commands { version: u32, reserved: u32, commands: Vec<Command>, messages: Vec<String>, keys: Vec<u8> },
    Errors { version: u32, reserved: u32, errors: Vec<(u32, String)> },
    Stats { version: u32, variables: u32, texts: u32 },
    Scripts { version: u32, scripts: Vec<ScriptFile> },
    Labels { version: u32, labels: Vec<Label> },
    Variables { version: u32, variables: Vec<Variable> },
    Config { version: u32, config: Config },
}

/// 表的文件头（前 4 字节）和中文名。
pub const KINDS: [(&[u8; 4], &str, &str); 7] = [
    (b"YSCM", "命令定义", "command definitions"),
    (b"YSER", "错误信息", "error messages"),
    (b"YSTD", "脚本统计", "script statistics"),
    (b"YSTL", "脚本清单", "script list"),
    (b"YSLB", "标签", "labels"),
    (b"YSVR", "变量", "variables"),
    (b"YSCF", "设置", "configuration"),
];

/// 认得的表：返回说明。
pub fn describe(b: &[u8]) -> Option<&'static str> {
    KINDS.iter().find(|(m, ..)| b.get(..4) == Some(m.as_slice())).map(|(_, zh, en)| tr!(*zh, *en))
}

/// 引擎启动时往 YSCM 后面读的系统错误信息条数。
const MESSAGES: usize = 37;

fn s(b: &[u8], cp: Codepage) -> String {
    encoding::decode(b, cp)
}

/// 标签名的哈希：新版本 MurmurHash2，老版本 CRC32。
fn label_hash(name: &[u8], version: &Version) -> u32 {
    if version.murmur { murmur2(name) } else { crc32(name) }
}

/// 哈希从小到大排好的标签 → 256 个桶：高字节是 b 的第一个标签的序号（引擎的 0x463CDC 照它二分）。
fn buckets(hashes: &[u32]) -> Vec<u32> {
    (0..256u32).map(|b| hashes.partition_point(|h| h >> 24 < b) as u32).collect()
}

fn head(r: &mut Reader<'_>) -> Result<u32> {
    r.take(4)?;
    r.u32()
}

impl Table {
    pub fn parse(b: &[u8], cp: Codepage) -> Result<Self> {
        let mut r = Reader::new(b);
        let t = match b.get(..4) {
            Some(b"YSCM") => {
                let version = head(&mut r)?;
                let (count, reserved) = (r.size()?, r.u32()?);
                let mut commands = Vec::new();
                for _ in 0..count {
                    let name = s(r.cstr()?, cp);
                    let n = r.u8()?;
                    let params = (0..n).map(|_| Ok(Param { name: s(r.cstr()?, cp), kind: r.u8()?, rule: r.u8()? })).collect::<Result<Vec<_>>>()?;
                    commands.push(Command { name, params });
                }
                let messages = (0..MESSAGES).map(|_| Ok(s(r.cstr()?, cp))).collect::<Result<Vec<_>>>()?;
                let keys = r.take(256)?.to_vec();
                Table::Commands { version, reserved, commands, messages, keys }
            }
            Some(b"YSER") => {
                let version = head(&mut r)?;
                let (count, reserved) = (r.size()?, r.u32()?);
                let errors = (0..count).map(|_| Ok((r.u32()?, s(r.cstr()?, cp)))).collect::<Result<Vec<_>>>()?;
                Table::Errors { version, reserved, errors }
            }
            Some(b"YSTD") => Table::Stats { version: head(&mut r)?, variables: r.u32()?, texts: r.u32()? },
            Some(b"YSTL") => {
                let version = head(&mut r)?;
                let wide = Version::script_list_flags(version)?;
                let count = r.size()?;
                let scripts = (0..count)
                    .map(|_| {
                        let id = r.u32()?;
                        let n = r.size()?;
                        let path = s(r.take(n)?, cp);
                        Ok(ScriptFile { id, path, stamp: r.u64()?, fields: [r.u32()?, r.u32()?], flags: if wide { Some(r.u32()?) } else { None } })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Table::Scripts { version, scripts }
            }
            Some(b"YSLB") => {
                let version = head(&mut r)?;
                let v = Version::of(version)?;
                let count = r.size()?;
                let given = (0..256).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
                let mut labels = Vec::new();
                let mut hashes = Vec::new();
                for _ in 0..count {
                    let n = r.u8()?;
                    let raw = r.take(usize::from(n))?;
                    let hash = r.u32()?;
                    let name = s(raw, cp);
                    ensure!(hash == label_hash(raw, v), "{}", trf!("标签 {name} 的哈希不对", "bad hash of label {name}"));
                    hashes.push(hash);
                    labels.push(Label { name, instruction: r.u32()?, script: r.u16()?, if_depth: r.u8()?, loop_depth: r.u8()? });
                }
                ensure!(
                    hashes.is_sorted() && given == buckets(&hashes),
                    "{}",
                    tr!("标签表没有按哈希排好，或者桶不对", "the labels are not sorted by hash, or the buckets are wrong")
                );
                Table::Labels { version, labels }
            }
            Some(b"YSVR") => {
                let version = head(&mut r)?;
                let wide = Version::of(version)?.storage;
                let count = r.u16()?;
                let variables = (0..count)
                    .map(|_| {
                        let scope = r.u8()?;
                        let storage = if wide { Some(r.u8()?) } else { None };
                        let (script, id, ty, dims) = (r.u16()?, r.u16()?, r.u8()?, r.u8()?);
                        let dims = (0..dims).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
                        let init = match ty {
                            1 => Some((r.u64()? as i64).to_string()),
                            2 => Some(format!("0x{:016X}", r.u64()?)),
                            3 => {
                                let n = r.u16()?;
                                Some(expr::to_text(r.take(usize::from(n))?, cp))
                            }
                            _ => None,
                        };
                        Ok(Variable { id, scope, storage, script, ty, dims, init })
                    })
                    .collect::<Result<Vec<_>>>()?;
                Table::Variables { version, variables }
            }
            Some(b"YSCF") => {
                let version = head(&mut r)?;
                let count = Version::config_options(version)?;
                let reserved = [r.u32()?, r.u32()?];
                let (width, height, window) = (r.u32()?, r.u32()?, r.u32()?);
                let (mut image_order, mut sound_order) = ([0u8; 8], [0u8; 4]);
                image_order.copy_from_slice(r.take(8)?);
                sound_order.copy_from_slice(r.take(4)?);
                let options = (0..count).map(|_| r.u32()).collect::<Result<Vec<_>>>()?;
                let n = r.u16()?;
                let title = s(r.take(usize::from(n))?, cp);
                Table::Config { version, config: Config { reserved, width, height, window, image_order, sound_order, options, title } }
            }
            _ => bail!("{}", tr!("未知的数据表", "unknown table")),
        };
        ensure!(r.remaining() == 0, "{}", tr!("表没有正好读完", "the table is not read exactly"));
        Ok(t)
    }

    pub fn build(&self, cp: Codepage) -> Result<Vec<u8>> {
        self.build_as(cp, cp)
    }

    /// `cp` 是给人看的文字（错误信息、标题）的编码；命令名、形参名、标签名、脚本路径、变量初值是引擎和脚本按字节用的，用 `names`。
    fn build_as(&self, cp: Codepage, names: Codepage) -> Result<Vec<u8>> {
        let mut o: Vec<u8> = Vec::new();
        let enc = |t: &str| encoding::encode(t, cp);
        let name = |t: &str| encoding::encode(t, names);
        let u = |o: &mut Vec<u8>, v: u32| o.extend(v.to_le_bytes());
        let n = |v: usize| u32::try_from(v).context(tr!("太多了", "too many"));
        let cstr = |o: &mut Vec<u8>, bytes: &[u8]| -> Result<()> {
            ensure!(!bytes.contains(&0), "{}", tr!("以 0 结尾的字符串里不能包含 NUL（\\0）字节", "a NUL-terminated string must not contain a NUL (\\0) byte"));
            o.extend_from_slice(bytes);
            o.push(0);
            Ok(())
        };
        match self {
            Table::Commands { version, reserved, commands, messages, keys } => {
                o.extend(b"YSCM");
                u(&mut o, *version);
                u(&mut o, n(commands.len())?);
                u(&mut o, *reserved);
                for c in commands {
                    cstr(&mut o, &name(&c.name)?)?;
                    o.push(u8::try_from(c.params.len())?);
                    for p in &c.params {
                        cstr(&mut o, &name(&p.name)?)?;
                        o.extend([p.kind, p.rule]);
                    }
                }
                ensure!(
                    messages.len() == MESSAGES && keys.len() == 256,
                    "{}",
                    tr!("系统信息要 37 条、键表要 256 字节", "37 messages and a 256-byte key map are required")
                );
                for m in messages {
                    cstr(&mut o, &enc(m)?)?;
                }
                o.extend(keys);
            }
            Table::Errors { version, reserved, errors } => {
                o.extend(b"YSER");
                u(&mut o, *version);
                u(&mut o, n(errors.len())?);
                u(&mut o, *reserved);
                for (code, text) in errors {
                    u(&mut o, *code);
                    cstr(&mut o, &enc(text)?)?;
                }
            }
            Table::Stats { version, variables, texts } => {
                o.extend(b"YSTD");
                for v in [version, variables, texts] {
                    u(&mut o, *v);
                }
            }
            Table::Scripts { version, scripts } => {
                let flags = Version::script_list_flags(*version)?;
                o.extend(b"YSTL");
                u(&mut o, *version);
                u(&mut o, n(scripts.len())?);
                for x in scripts {
                    let path = name(&x.path)?;
                    ensure!(
                        x.flags.is_some() == flags,
                        "{}",
                        trf!("脚本 {}：flags 和版本 {version} 不匹配", "script {}: flags do not match version {version}", x.path)
                    );
                    u(&mut o, x.id);
                    u(&mut o, n(path.len())?);
                    o.extend(path);
                    o.extend(x.stamp.to_le_bytes());
                    x.fields.iter().for_each(|f| u(&mut o, *f));
                    x.flags.iter().for_each(|f| u(&mut o, *f));
                }
            }
            Table::Labels { version, labels } => {
                let v = Version::of(*version)?;
                let mut sorted = Vec::with_capacity(labels.len());
                for l in labels {
                    let n = name(&l.name)?;
                    sorted.push((label_hash(&n, v), n, l));
                }
                sorted.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
                if let Some(w) = sorted.windows(2).find(|w| matches!(w, [a, b] if a.1 == b.1)) {
                    bail!("{}", trf!("标签 {} 重复", "duplicate label {}", w.first().map(|x| x.2.name.as_str()).unwrap_or_default()));
                }
                o.extend(b"YSLB");
                u(&mut o, *version);
                u(&mut o, n(labels.len())?);
                let hashes: Vec<u32> = sorted.iter().map(|x| x.0).collect();
                buckets(&hashes).iter().for_each(|b| u(&mut o, *b));
                for (hash, n, l) in &sorted {
                    o.push(u8::try_from(n.len())?);
                    o.extend(n);
                    u(&mut o, *hash);
                    u(&mut o, l.instruction);
                    o.extend(l.script.to_le_bytes());
                    o.extend([l.if_depth, l.loop_depth]);
                }
            }
            Table::Variables { version, variables } => {
                let storage = Version::of(*version)?.storage;
                o.extend(b"YSVR");
                u(&mut o, *version);
                o.extend(u16::try_from(variables.len())?.to_le_bytes());
                for v in variables {
                    ensure!(
                        v.storage.is_some() == storage,
                        "{}",
                        trf!("变量 {}：storage 和版本 {version} 不匹配", "variable {}: storage does not match version {version}", v.id)
                    );
                    o.push(v.scope);
                    o.extend(v.storage);
                    o.extend(v.script.to_le_bytes());
                    o.extend(v.id.to_le_bytes());
                    o.extend([v.ty, u8::try_from(v.dims.len())?]);
                    v.dims.iter().for_each(|d| u(&mut o, *d));
                    let init = || v.init.as_deref().with_context(|| trf!("变量 {} 没有初值", "variable {} has no initial value", v.id));
                    match v.ty {
                        1 => o.extend(init()?.parse::<i64>().context(tr!("整数初值不对", "bad integer"))?.to_le_bytes()),
                        2 => {
                            let t = init()?.trim_start_matches("0x");
                            o.extend(
                                u64::from_str_radix(t, 16)
                                    .context(tr!("浮点初值要写成位（0x…）", "a float initial value is written as bits (0x...)"))?
                                    .to_le_bytes(),
                            );
                        }
                        3 => {
                            let e = expr::from_text(init()?, names)?;
                            o.extend(u16::try_from(e.len())?.to_le_bytes());
                            o.extend(e);
                        }
                        _ => {}
                    }
                }
            }
            Table::Config { version, config: c } => {
                let want = Version::config_options(*version)?;
                ensure!(c.options.len() == want, "{}", trf!("options 要 {want} 个", "{want} options are required"));
                o.extend(b"YSCF");
                u(&mut o, *version);
                c.reserved.iter().for_each(|v| u(&mut o, *v));
                for v in [c.width, c.height, c.window] {
                    u(&mut o, v);
                }
                o.extend(c.image_order);
                o.extend(c.sound_order);
                c.options.iter().for_each(|v| u(&mut o, *v));
                let title = enc(&c.title)?;
                o.extend(u16::try_from(title.len())?.to_le_bytes());
                o.extend(title);
            }
        }
        Ok(o)
    }

    /// TOML 文本（可改，[`from_text`] 读回）。
    pub fn to_text(&self, cp: Codepage) -> String {
        let q = |t: &str| toml::Value::String(t.to_owned()).to_string();
        let mut o = String::new();
        let mut begin = |kind: &str, version: u32| {
            let _ = writeln!(o, "table = \"{kind}\"\nversion = {version}\nencoding = \"{}\"", cp.name());
        };
        match self {
            Table::Commands { version, reserved, commands, messages, keys } => {
                begin("YSCM", *version);
                let _ = writeln!(o, "reserved = {reserved}\n# 键表：256 字节\nkeys = \"{}\"\nmessages = [", hex(keys));
                for m in messages {
                    let _ = writeln!(o, "  {},", q(m));
                }
                let _ = writeln!(o, "]\n# kind：0 数值、1 字符串、2 原始数据；rule：合法性检查的种类。命令的编号就是在这里的顺序（从 0 数）。");
                for c in commands {
                    let _ = write!(o, "\n[[command]]\nname = {}\n", q(&c.name));
                    if !c.params.is_empty() {
                        o.push_str("params = [\n");
                        for p in &c.params {
                            let _ = writeln!(o, "  {{ name = {}, kind = {}, rule = {} }},", q(&p.name), p.kind, p.rule);
                        }
                        o.push_str("]\n");
                    }
                }
            }
            Table::Errors { version, reserved, errors } => {
                begin("YSER", *version);
                let _ = writeln!(o, "reserved = {reserved}\nerrors = [");
                for (c, t) in errors {
                    let _ = writeln!(o, "  [{c}, {}],", q(t));
                }
                o.push_str("]\n");
            }
            Table::Stats { version, variables, texts } => {
                begin("YSTD", *version);
                let _ = writeln!(o, "variables = {variables}\ntexts = {texts}");
            }
            Table::Scripts { version, scripts } => {
                begin("YSTL", *version);
                o.push_str("scripts = [\n");
                for x in scripts {
                    let flags = x.flags.map_or_else(String::new, |f| format!(", flags = {f}"));
                    // TOML 的整数是 i64：时间按十六进制写。
                    let _ = writeln!(
                        o,
                        "  {{ id = {}, path = {}, stamp = \"0x{:016X}\", fields = [{}, {}]{flags} }},",
                        x.id,
                        q(&x.path),
                        x.stamp,
                        x.fields[0],
                        x.fields[1]
                    );
                }
                o.push_str("]\n");
            }
            Table::Labels { version, labels } => {
                begin("YSLB", *version);
                o.push_str("labels = [\n");
                for l in labels {
                    let _ = writeln!(
                        o,
                        "  {{ name = {}, script = {}, instruction = {}, if_depth = {}, loop_depth = {} }},",
                        q(&l.name),
                        l.script,
                        l.instruction,
                        l.if_depth,
                        l.loop_depth
                    );
                }
                o.push_str("]\n");
            }
            Table::Variables { version, variables } => {
                begin("YSVR", *version);
                o.push_str("variables = [\n");
                for v in variables {
                    let storage = v.storage.map_or_else(String::new, |x| format!(", storage = {x}"));
                    let dims: Vec<String> = v.dims.iter().map(u32::to_string).collect();
                    let dims = if dims.is_empty() { String::new() } else { format!(", dims = [{}]", dims.join(", ")) };
                    let init = v.init.as_deref().map_or_else(String::new, |i| format!(", init = {}", q(i)));
                    let _ = writeln!(o, "  {{ id = {}, scope = {}{storage}, script = {}, type = {}{dims}{init} }},", v.id, v.scope, v.script, v.ty);
                }
                o.push_str("]\n");
            }
            Table::Config { version, config: c } => {
                begin("YSCF", *version);
                let list = |v: &[u8]| v.iter().map(u8::to_string).collect::<Vec<_>>().join(", ");
                let opts: Vec<String> = c.options.iter().map(u32::to_string).collect();
                let _ = writeln!(o, "reserved = [{}, {}]\nwidth = {}\nheight = {}\nwindow = {}", c.reserved[0], c.reserved[1], c.width, c.height, c.window);
                let _ = writeln!(o, "#! 找图片 / 声音时依次试的扩展名：1 png 2 bmp 3 jpg 4 gif 5 psb 6 webp；1 ogg 2 wav");
                let _ = writeln!(o, "image_order = [{}]\nsound_order = [{}]", list(&c.image_order), list(&c.sound_order));
                let _ = writeln!(o, "options = [{}]\ntitle = {}", opts.join(", "), q(&c.title));
            }
        }
        o
    }

    /// 读回 [`to_text`] 的文本 → 文件内容；`write` 指定写回编码（None = 文本里写的），只换给人看的文字。
    pub fn compile(text: &str, write: Option<Codepage>) -> Result<Vec<u8>> {
        let (mut t, read) = Self::from_text(text)?;
        let to = write.unwrap_or(read);
        if to != read {
            t.recode(read, to)?;
        }
        t.build_as(to, read)
    }

    /// 读回 [`to_text`] 的文本（按表类型严格校验字段，拒绝无关或未知字段）。
    pub fn from_text(text: &str) -> Result<(Self, Codepage)> {
        let mut raw: toml::Table = toml::from_str(text).context(tr!("表的文本格式不对", "bad table text"))?;
        let kind = raw
            .remove("table")
            .and_then(|v| match v {
                toml::Value::String(s) => Some(s),
                _ => None,
            })
            .context(tr!("缺少 table", "table missing"))?;
        let val = toml::Value::Table(raw);
        let bad = || tr!("表的文本格式不对", "bad table text");
        let (t, enc) = match kind.as_str() {
            "YSCM" => {
                let f: CommandsFile = val.try_into().with_context(bad)?;
                (Table::Commands { version: f.version, reserved: f.reserved, commands: f.command, messages: f.messages, keys: unhex(&f.keys)? }, f.encoding)
            }
            "YSER" => {
                let f: ErrorsFile = val.try_into().with_context(bad)?;
                (Table::Errors { version: f.version, reserved: f.reserved, errors: f.errors }, f.encoding)
            }
            "YSTD" => {
                let f: StatsFile = val.try_into().with_context(bad)?;
                (Table::Stats { version: f.version, variables: f.variables, texts: f.texts }, f.encoding)
            }
            "YSTL" => {
                let f: ScriptsFile = val.try_into().with_context(bad)?;
                let scripts = f
                    .scripts
                    .into_iter()
                    .map(|x| {
                        let stamp = u64::from_str_radix(x.stamp.trim_start_matches("0x"), 16).context(tr!("时间不对", "bad stamp"))?;
                        Ok(ScriptFile { id: x.id, path: x.path, stamp, fields: x.fields, flags: x.flags })
                    })
                    .collect::<Result<_>>()?;
                (Table::Scripts { version: f.version, scripts }, f.encoding)
            }
            "YSLB" => {
                let f: LabelsFile = val.try_into().with_context(bad)?;
                (Table::Labels { version: f.version, labels: f.labels }, f.encoding)
            }
            "YSVR" => {
                let f: VariablesFile = val.try_into().with_context(bad)?;
                (Table::Variables { version: f.version, variables: f.variables }, f.encoding)
            }
            "YSCF" => {
                let f: ConfigFile = val.try_into().with_context(bad)?;
                let config = Config {
                    reserved: f.reserved,
                    width: f.width,
                    height: f.height,
                    window: f.window,
                    image_order: f.image_order,
                    sound_order: f.sound_order,
                    options: f.options,
                    title: f.title,
                };
                (Table::Config { version: f.version, config }, f.encoding)
            }
            k => bail!("{}", trf!("未知的表 {k}", "unknown table {k}")),
        };
        Ok((t, Codepage::parse(&enc)?))
    }

    /// 换编码：给人看的文字里有解不出的字节就报错；编码表示不了的双份码点换成字符。
    fn recode(&mut self, from: Codepage, to: Codepage) -> Result<()> {
        let fix = |t: &mut String| -> Result<()> {
            *t = encoding::recode(t, from, to)?;
            ensure!(!crate::chars::undecodable(t), "{}", trf!("“{t}” 里有不是 {} 的字节", "\"{t}\" has bytes that are not {}", from.name()));
            Ok(())
        };
        match self {
            Table::Commands { messages, .. } => messages.iter_mut().try_for_each(fix),
            Table::Errors { errors, .. } => errors.iter_mut().try_for_each(|(_, t)| fix(t)),
            Table::Config { config, .. } => fix(&mut config.title),
            Table::Scripts { .. } | Table::Labels { .. } | Table::Variables { .. } | Table::Stats { .. } => Ok(()),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptText {
    id: u32,
    path: String,
    stamp: String,
    fields: [u32; 2],
    flags: Option<u32>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CommandsFile {
    version: u32,
    encoding: String,
    reserved: u32,
    keys: String,
    messages: Vec<String>,
    command: Vec<Command>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ErrorsFile {
    version: u32,
    encoding: String,
    reserved: u32,
    errors: Vec<(u32, String)>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StatsFile {
    version: u32,
    encoding: String,
    variables: u32,
    texts: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScriptsFile {
    version: u32,
    encoding: String,
    scripts: Vec<ScriptText>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LabelsFile {
    version: u32,
    encoding: String,
    labels: Vec<Label>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VariablesFile {
    version: u32,
    encoding: String,
    variables: Vec<Variable>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfigFile {
    version: u32,
    encoding: String,
    reserved: [u32; 2],
    width: u32,
    height: u32,
    window: u32,
    image_order: [u8; 8],
    sound_order: [u8; 4],
    options: Vec<u32>,
    title: String,
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 测试用的命令表：编号和 494 版的几个主要命令一致。
    pub fn commands() -> Vec<Command> {
        let p = |name: &str, kind| Param { name: name.to_owned(), kind, rule: 1 };
        let names = [
            "",
            "ELSE",
            "IF",
            "IFEND",
            "LOOP",
            "LOOPEND",
            "LET",
            "GOSUB",
            "GO",
            "WORD",
            "_",
            "RETURNCODE",
            "END",
            "INT",
            "STR",
            "SOUND",
            "DIALOG",
            "CGACT",
            "PLUG",
            "RETURN",
            "VARACT",
        ];
        names
            .iter()
            .map(|n| Command {
                name: (*n).to_owned(),
                params: match *n {
                    "GOSUB" => {
                        let mut v = vec![p("#", 1)];
                        let more = |base: &str| (1..=8).map(|n| if n == 1 { base.to_owned() } else { format!("{base}{n}") }).collect::<Vec<_>>();
                        v.extend(more("PINT").iter().map(|n| p(n, 0)));
                        v.extend(more("PSTR").iter().map(|n| p(n, 1)));
                        v
                    }
                    "GO" => vec![p("#", 1)],
                    "WORD" => vec![p("", 2)],
                    "_" => vec![p("", 1)],
                    "LET" => vec![p("", 0), p("", 0)],
                    "IF" | "ELSE" => vec![p("", 0)],
                    "LOOP" | "INT" | "STR" => vec![p("SET", 0)],
                    "SOUND" => vec![p("ID", 1), p("FILE", 1), p("LOOP", 0)],
                    "DIALOG" => vec![p("STR", 1)],
                    "CGACT" => vec![p("ID", 1), p("SETSTR", 1), p("TEXT", 0)],
                    "PLUG" => vec![p("NAME", 1)],
                    "RETURN" => vec![p("RINT", 0), p("RSTR", 1)],
                    "VARACT" => vec![p("SET", 0), p("LET", 0), p("COPY", 0), p("LOWER", 0)],
                    _ => Vec::new(),
                },
            })
            .collect()
    }

    pub fn samples() -> Vec<Table> {
        let label = |n: &str| Label { name: n.to_owned(), instruction: 5, script: 2, if_depth: 0, loop_depth: 1 };
        vec![
            Table::Commands { version: 555, reserved: 0, commands: commands(), messages: vec!["エラー\"x\"\n".to_owned(); 37], keys: (0..=255).collect() },
            Table::Errors { version: 555, reserved: 1, errors: vec![(0, "無し".into()), (900, "ファイル\\が".into())] },
            Table::Stats { version: 494, variables: 3000, texts: 7 },
            Table::Scripts {
                version: 494,
                scripts: vec![ScriptFile { id: 1, path: "userscript\\a.yst".into(), stamp: u64::MAX - 3, fields: [1, u32::MAX], flags: Some(3) }],
            },
            Table::Scripts { version: 455, scripts: vec![ScriptFile { id: 1, path: "b".into(), stamp: 9, fields: [1, 2], flags: None }] },
            Table::Labels { version: 555, labels: vec![label("es.SND"), label("ラベル")] },
            Table::Labels { version: 462, labels: vec![label("ラベル"), label("es.SND")] },
            Table::Variables {
                version: 555,
                variables: vec![
                    Variable { id: 1000, scope: 1, storage: Some(2), script: 3, ty: 1, dims: vec![4, 5], init: Some("-9".into()) },
                    Variable { id: 1001, scope: 1, storage: Some(0), script: 3, ty: 2, dims: vec![], init: Some("0x3FF8000000000000".into()) },
                    Variable { id: 1002, scope: 1, storage: Some(0), script: 3, ty: 3, dims: vec![], init: Some("\"あ\"".into()) },
                    Variable { id: 1003, scope: 1, storage: Some(0), script: 3, ty: 0, dims: vec![], init: None },
                ],
            },
            Table::Config {
                version: 555,
                config: Config {
                    reserved: [0, 0],
                    width: 1280,
                    height: 720,
                    window: 1,
                    image_order: [1, 6, 2, 3, 0, 0, 0, 0],
                    sound_order: [1, 2, 0, 0],
                    options: vec![1, 0, 0, 0, 0, 0, 0, 1, 0],
                    title: "タイトル".into(),
                },
            },
        ]
    }

    #[test]
    fn ystl_474_reads_wide_records_without_a_runtime_profile() -> Result<()> {
        let cp = Codepage::Cp932;
        let mut raw = b"YSTL".to_vec();
        raw.extend(474u32.to_le_bytes());
        raw.extend(2u32.to_le_bytes());
        for (id, path, flags) in [(1u32, &b"a.yst"[..], 1u32), (7, &b"scripts/b.yst"[..], 0x102)] {
            raw.extend(id.to_le_bytes());
            raw.extend((path.len() as u32).to_le_bytes());
            raw.extend(path);
            raw.extend([0; 16]); // Timestamp and two fields before the final flag.
            raw.extend(flags.to_le_bytes());
        }
        let table = Table::parse(&raw, cp)?;
        let Table::Scripts { version, scripts } = &table else { unreachable!() };
        assert_eq!(*version, 474);
        assert_eq!((scripts[1].id, scripts[1].path.as_str(), scripts[1].flags), (7, "scripts/b.yst", Some(0x102)));
        assert_eq!(Table::compile(&table.to_text(cp), None)?, raw);
        assert!(Table::parse(&raw[..raw.len() - 1], cp).is_err());
        raw.push(0);
        assert!(Table::parse(&raw, cp).is_err());
        assert!(Version::of(474).is_err());
        Ok(())
    }

    #[test]
    fn tables_round_trip() {
        for t in samples() {
            let b = t.build(Codepage::Cp932).unwrap();
            assert_eq!(Table::parse(&b, Codepage::Cp932).unwrap(), t);
            let text = t.to_text(Codepage::Cp932);
            let (back, cp) = Table::from_text(&text).unwrap_or_else(|e| panic!("{e:#}\n{text}"));
            assert_eq!((&back, cp), (&t, Codepage::Cp932));
            assert_eq!(back.build(cp).unwrap(), b);
            assert!(describe(&b).is_some());
            for n in 0..b.len() {
                assert!(Table::parse(&b[..n], Codepage::Cp932).is_err(), "{n}");
            }
            // 没有核实过的版本不猜。
            if matches!(t, Table::Scripts { .. } | Table::Labels { .. } | Table::Variables { .. } | Table::Config { .. }) {
                let mut other = b.clone();
                other[4..8].copy_from_slice(&300u32.to_le_bytes());
                assert!(Table::parse(&other, Codepage::Cp932).is_err());
            }
        }
        let Table::Config { config, .. } = samples().pop().unwrap() else { panic!() };
        assert_eq!(config.image_exts().unwrap(), ["png", "webp", "bmp", "jpg"]);
        assert!(config.loose_first_for(555, true).unwrap() && !config.loose_first_for(555, false).unwrap() && config.loose_first_for(455, true).unwrap());
        assert!(config.loose_first_for(474, true).unwrap() && !config.loose_first_for(474, false).unwrap());
        assert_eq!(config.sound_exts().unwrap(), ["ogg", "wav"]);
        let bad = Config { image_order: [7, 0, 0, 0, 0, 0, 0, 0], options: Vec::new(), ..config };
        assert!(bad.image_exts().is_err() && bad.loose_first_for(555, true).is_err());
    }

    #[test]
    fn incomplete_texts_are_refused() {
        let cp = Codepage::Cp932;
        for t in samples() {
            let text = t.to_text(cp);
            for key in ["reserved = ", "keys = ", "options = ", "title = ", "encoding = ", "version = "] {
                let cut: String = text.lines().filter(|l| !l.starts_with(key)).map(|l| format!("{l}\n")).collect();
                assert!(cut == text || Table::compile(&cut, None).is_err(), "{key}");
            }
            assert!(Table::compile(&format!("nothing = 1\n{text}"), None).is_err());
        }
        for (table, body) in [("YSER", "reserved = 0\n"), ("YSTL", ""), ("YSLB", ""), ("YSCM", "reserved = 0\nkeys = \"\"\n")] {
            assert!(Table::compile(&format!("table = \"{table}\"\nversion = 555\nencoding = \"cp932\"\n{body}"), None).is_err(), "{table}");
        }
        // 按表类型严格拒绝其他表的无关字段与嵌套未知字段。
        let ystd = Table::Stats { version: 555, variables: 1, texts: 2 }.to_text(cp);
        assert!(Table::from_text(&format!("{ystd}title = \"extra\"\n")).is_err());
        assert!(Table::from_text(&format!("{ystd}labels = []\n")).is_err());
        let yscf = samples().pop().unwrap().to_text(cp);
        assert!(Table::from_text(&format!("{yscf}texts = 1\n")).is_err());
        let yslb = samples()[5].to_text(cp);
        assert!(Table::from_text(&yslb.replacen("loop_depth = 1", "loop_depth = 1, extra = 1", 1)).is_err());
    }

    /// 换编码只换给人看的文字；命令名、形参名、标签名、路径的字节不动。内嵌 `\0` 报错。
    #[test]
    fn names_keep_their_bytes() {
        let cp = Codepage::Cp932;
        for t in samples() {
            let new = Table::compile(&t.to_text(cp), Some(Codepage::Gbk)).unwrap();
            let same = new == t.build(cp).unwrap();
            assert_eq!(same, !matches!(t, Table::Commands { .. } | Table::Errors { .. } | Table::Config { .. }), "{t:?}");
        }
        // YSCM 命令名和形参名用原 names 代码页（cp932），messages 用目标编码（gbk）。
        let yscm = Table::Commands {
            version: 555,
            reserved: 0,
            commands: vec![Command { name: "命令あ".into(), params: vec![Param { name: "引数い".into(), kind: 1, rule: 0 }] }],
            messages: vec!["エラー".to_owned(); 37],
            keys: (0..=255).collect(),
        };
        let compiled = Table::compile(&yscm.to_text(cp), Some(Codepage::Gbk)).unwrap();
        let cmd_cp932 = encoding::encode("命令あ", Codepage::Cp932).unwrap();
        let param_cp932 = encoding::encode("引数い", Codepage::Cp932).unwrap();
        let msg_gbk = encoding::encode("エラー", Codepage::Gbk).unwrap();
        assert!(compiled.windows(cmd_cp932.len()).any(|w| w == cmd_cp932));
        assert!(compiled.windows(param_cp932.len()).any(|w| w == param_cp932));
        assert!(compiled.windows(msg_gbk.len()).any(|w| w == msg_gbk));
        // cstr 拒绝内嵌 `\0`。
        let nul_cmd = Table::Commands {
            version: 555,
            reserved: 0,
            commands: vec![Command { name: "A\0B".into(), params: vec![] }],
            messages: vec!["ok".to_owned(); 37],
            keys: vec![0; 256],
        };
        assert!(nul_cmd.build(cp).is_err());
        let nul_err = Table::Errors { version: 555, reserved: 0, errors: vec![(1, "x\0y".into())] };
        assert!(nul_err.build(cp).is_err());
        let Table::Labels { mut labels, .. } = samples()[5].clone() else { panic!() };
        labels.push(Label { name: "a".into(), ..labels[0].clone() });
        let b = Table::Labels { version: 555, labels: labels.clone() }.build(cp).unwrap();
        let Table::Labels { labels: back, .. } = Table::parse(&b, cp).unwrap() else { panic!() };
        assert_eq!(back.len(), 3);
        let mut broken = b.clone();
        *broken.last_mut().unwrap() ^= 1;
        assert!(Table::parse(&broken, cp).is_ok());
        broken[12] = 1;
        assert!(Table::parse(&broken, cp).is_err());
        labels.push(labels[0].clone());
        assert!(Table::Labels { version: 555, labels }.build(cp).is_err());
    }
}
