//! TJS2 字节码（`TJS2100\0`）的反汇编和汇编。文件见 [`File`]，文本的写法：
//!
//! ```text
//! .tjs2 100
//! .top @0
//!
//! toplevel @0 "startup.tjs" frame=5
//!     12  const %2, "data.xp3"
//!     12  calld %0, %-2."addPath"(%2)
//!     40  jf L14
//!         inc %1
//! L14:
//!         srv %0
//!         ret
//!
//! function @1 "onClick" parent=@0 args=2 reserve=2 frame=9
//!     .property "x" @3
//! ```
//!
//! - 每个对象一段：种类（`toplevel`、`function`、`expr`、`property`、`setter`、`getter`、`class`、`super`）、
//!   编号、名字、各字段；等于缺省值（`parent`、`setter`、`getter`、`super`、`collapse` 是 -1，其余是 0）的不写。
//! - 行首的数是源码位置（字符偏移；一处有几个时用逗号），没有的不写；不合规律的整张表写成 `.source 代码位置:源码位置 …`。
//! - 寄存器 `%n`（-1 是 this，-2 是 this 代理，-3 起是参数）；`%2."name"` 是对象的成员，`%2.%3` 是下标。
//! - 常量直接写：`void`、`null`、`"字串"`、`123`、`1.5`、`<% 01 FF %>`、`@5`（对象）、`gen@5`。整数不是用最短的类型
//!   存的写成 `5:i32`；不寻常的浮点数写 `0r` 加 16 位十六进制；认不出的写 `raw(类型, 序号)`。
//! - 参数表：`(%1, %2)`、`(...)`（原样转交）、`{%1, *%2, *}`（带展开的）。跳转目标是标号，不在指令开头的写 `.+3`。
//! - 认不出的指令从那里起写成 `.word`。
//! - `.define`：编译器把函数、类的登记指令挪到对象的开头，常量却在源码里定义的地方进数据表；挪过的在那里写 `.define`，
//!   每个依次对应开头的一项登记。没有 `.define` 就是没有错开。
//! - `.super L3 …`：父类取值的入口；`.property "名字" @n`：类的成员。
//!
//! 常量池按对象的顺序（名字、数据表、成员）去重排列，数据表按指令里出现的顺序排列（与最近 20 项相同的重用）——编译器
//! 就是这么做的，所以不写出来；不合规律的文件写出 `.pool`（整个常量池）、`.data`（这个对象的数据表），
//! 不是第一个相同项的引用后面加 `#池序号`、`[数据表序号]`。改了的常量找不到就补在末尾。
//!
//! 参考引擎源码 tjsByteCodeLoader.cpp、tjsInterCodeGen.cpp 和 vnlens 的 `vnlens-script/src/krkr`（MIT）。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};

use crate::io::Reader;
use crate::tjs::compile::{CallArgs, Ins, Konst, Operand as Arg2};

pub const MAGIC: &[u8; 8] = b"TJS2100\0";

/// 数据表重用时往回看几项。
const WINDOW: usize = 20;

/// 引用数据类型的编号。
const VOID: i16 = 0;
const NULL: i16 = 1;
const OBJECT: i16 = 2;
const STRING: i16 = 3;
const OCTET: i16 = 4;
const REAL: i16 = 5;
const GENERATOR: i16 = 10;

/// 文件里常量池的顺序：（类型，一项的字节数；0 是不定长）。
const POOLS: [(i16, usize); 7] = [(6, 1), (7, 2), (8, 4), (9, 8), (REAL, 8), (STRING, 0), (OCTET, 0)];

/// 对象头的字段（在文件里的顺序，去掉名字和种类）。
const FIELDS: [(&str, i32); 10] =
    [("parent", -1), ("vars", 0), ("reserve", 0), ("frame", 0), ("args", 0), ("unnamed", 0), ("collapse", -1), ("setter", -1), ("getter", -1), ("super", -1)];

/// 写成 `@n` 的字段。
const LINKS: [&str; 4] = ["parent", "setter", "getter", "super"];

/// 对象的种类。
const KINDS: [&str; 8] = ["toplevel", "function", "expr", "property", "setter", "getter", "class", "super"];

/// 常量池里的一项。整数、浮点数存原来的位（整数符号扩展到 64 位）。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Lit {
    Bits(u64),
    Text(Vec<u16>),
    Bytes(Vec<u8>),
}

/// 按类型分的常量池（下标是类型 - 3）。
type Pools = [Vec<Lit>; 7];

fn slot(kind: i16) -> Option<usize> {
    usize::try_from(kind).ok()?.checked_sub(3).filter(|&i| i < 7)
}

fn pool_of(pools: &Pools, kind: i16) -> &[Lit] {
    slot(kind).and_then(|i| pools.get(i)).map_or(&[], Vec::as_slice)
}

/// 一个对象：函数、类、属性等。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Object {
    name: i32,
    kind: i32,
    /// [`FIELDS`] 的值。
    fields: [i32; 10],
    /// （代码位置，源码位置）。
    source: Vec<(u32, i32)>,
    code: Vec<i16>,
    /// （类型，池序号）。
    data: Vec<(i16, i16)>,
    supers: Vec<i32>,
    /// （名字的池序号，对象）。
    properties: Vec<(i32, i32)>,
}

/// 整个文件。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct File {
    top: i32,
    pools: Pools,
    objects: Vec<Object>,
}

/// 是不是 TJS2 字节码。
pub fn is_tjs2(head: &[u8]) -> bool {
    head.starts_with(MAGIC)
}

/// 读数组：个数，再逐项。
fn array<'a, T>(r: &mut Reader<'a>, width: usize, mut f: impl FnMut(&mut Reader<'a>) -> Result<T>) -> Result<Vec<T>> {
    let n = r.size()?;
    let b = r.take(n.checked_mul(width).context(tr!("数组太长", "array too long"))?)?;
    let mut r = Reader::new(b);
    (0..n).map(|_| f(&mut r)).collect()
}

fn chunk<'a>(r: &mut Reader<'a>, tag: &[u8; 4]) -> Result<&'a [u8]> {
    ensure!(&r.array::<4>()? == tag, "{}", trf!("TJS2 的 {} 段不对", "bad TJS2 chunk {}", String::from_utf8_lossy(tag)));
    let n = r.size()?.checked_sub(8).context(tr!("TJS2 的段长度不对", "bad TJS2 chunk length"))?;
    r.take(n)
}

fn header<'a>(bytes: &'a [u8]) -> Result<Reader<'a>> {
    let mut r = Reader::new(bytes);
    ensure!(&r.array::<8>()? == MAGIC, "{}", tr!("不是 TJS2 字节码", "not TJS2 bytecode"));
    let n = r.size()?;
    ensure!(n == bytes.len(), "{}", trf!("TJS2 记的文件长度是 {n}，实有 {}", "TJS2 file length is {n}, got {}", bytes.len()));
    Ok(r)
}

fn read_pools(b: &[u8]) -> Result<Pools> {
    let mut r = Reader::new(b);
    let mut pools = Pools::default();
    for (kind, width) in POOLS {
        let list: Vec<Lit> = match kind {
            STRING | OCTET => {
                let n = r.size()?;
                let mut list = Vec::new();
                for _ in 0..n {
                    list.push(if kind == STRING { Lit::Text(array(&mut r, 2, Reader::u16)?) } else { Lit::Bytes(array(&mut r, 1, Reader::u8)?) });
                    r.align4()?;
                }
                list
            }
            _ => array(&mut r, width, |r| {
                Ok(Lit::Bits(match kind {
                    6 => i64::from(r.u8()? as i8) as u64,
                    7 => i64::from(r.i16()?) as u64,
                    8 => i64::from(r.u32()? as i32) as u64,
                    _ => r.u64()?,
                }))
            })?,
        };
        if let Some(p) = slot(kind).and_then(|i| pools.get_mut(i)) {
            *p = list;
        }
        r.align4()?;
    }
    ensure!(r.remaining() == 0, "{}", tr!("TJS2 的常量区后面有多余的数据", "trailing data in the TJS2 constant area"));
    Ok(pools)
}

impl Object {
    fn read(b: &[u8]) -> Result<Self> {
        let mut r = Reader::new(b);
        let mut o = Self::default();
        let int = |r: &mut Reader<'_>| -> Result<i32> { Ok(r.u32()? as i32) };
        for i in 0..12 {
            let v = int(&mut r)?;
            match i {
                1 => o.name = v,
                2 => o.kind = v,
                _ => {
                    if let Some(f) = o.fields.get_mut(if i == 0 { 0 } else { i - 2 }) {
                        *f = v;
                    }
                }
            }
        }
        let n = r.size()?;
        let b = r.take(n.checked_mul(8).context(tr!("数组太长", "array too long"))?)?;
        let (code, src) = b.split_at(n * 4);
        let (mut code, mut src) = (Reader::new(code), Reader::new(src));
        for _ in 0..n {
            o.source.push((code.u32()?, int(&mut src)?));
        }
        o.code = array(&mut r, 2, Reader::i16)?;
        r.align4()?;
        o.data = array(&mut r, 4, |r| Ok((r.i16()?, r.i16()?)))?;
        o.supers = array(&mut r, 4, int)?;
        o.properties = array(&mut r, 8, |r| Ok((int(r)?, int(r)?)))?;
        ensure!(r.remaining() == 0, "{}", tr!("TJS2 的对象后面有多余的数据", "trailing data in a TJS2 object"));
        Ok(o)
    }

    fn build(&self) -> Result<Vec<u8>> {
        let mut b = Vec::new();
        let [parent, rest @ ..] = self.fields;
        [parent, self.name, self.kind].into_iter().chain(rest).for_each(|v| b.extend(v.to_le_bytes()));
        put_len(&mut b, self.source.len())?;
        self.source.iter().for_each(|s| b.extend(s.0.to_le_bytes()));
        self.source.iter().for_each(|s| b.extend(s.1.to_le_bytes()));
        put_len(&mut b, self.code.len())?;
        self.code.iter().for_each(|v| b.extend(v.to_le_bytes()));
        pad(&mut b);
        put_len(&mut b, self.data.len())?;
        self.data.iter().for_each(|(k, v)| [k, v].iter().for_each(|v| b.extend(v.to_le_bytes())));
        put_len(&mut b, self.supers.len())?;
        self.supers.iter().for_each(|v| b.extend(v.to_le_bytes()));
        put_len(&mut b, self.properties.len())?;
        self.properties.iter().for_each(|(n, v)| [n, v].iter().for_each(|v| b.extend(v.to_le_bytes())));
        Ok(b)
    }

    /// 名字、数据表、成员按顺序引用的常量：（类型，池序号）。
    fn refs(&self) -> impl Iterator<Item = (i16, i32)> {
        let data = self.data.iter().map(|&(k, i)| (k, i32::from(i)));
        std::iter::once((STRING, self.name)).chain(data).chain(self.properties.iter().map(|p| (STRING, p.0)))
    }
}

fn put_len(b: &mut Vec<u8>, n: usize) -> Result<()> {
    b.extend(u32::try_from(n)?.to_le_bytes());
    Ok(())
}

fn pad(b: &mut Vec<u8>) {
    b.resize(b.len().next_multiple_of(4), 0);
}

impl File {
    fn read(bytes: &[u8]) -> Result<Self> {
        let mut r = header(bytes)?;
        let pools = read_pools(chunk(&mut r, b"DATA")?)?;
        let b = chunk(&mut r, b"OBJS")?;
        ensure!(r.remaining() == 0, "{}", tr!("TJS2 文件末尾有多余的数据", "trailing data in the TJS2 file"));
        let mut r = Reader::new(b);
        let mut f = Self { top: r.u32()? as i32, pools, objects: Vec::new() };
        for _ in 0..r.u32()? {
            ensure!(&r.array::<4>()? == b"TJS2", "{}", tr!("TJS2 的对象记号不对", "bad TJS2 object tag"));
            let n = r.size()?;
            f.objects.push(Object::read(r.take(n)?)?);
        }
        ensure!(r.remaining() == 0, "{}", tr!("TJS2 的对象区后面有多余的数据", "trailing data in the TJS2 object area"));
        Ok(f)
    }

    fn build(&self) -> Result<Vec<u8>> {
        let mut data = Vec::new();
        for (kind, width) in POOLS {
            let list = pool_of(&self.pools, kind);
            put_len(&mut data, list.len())?;
            for l in list {
                match l {
                    Lit::Bits(v) => data.extend(v.to_le_bytes().get(..width).unwrap_or_default()),
                    Lit::Text(u) => {
                        put_len(&mut data, u.len())?;
                        u.iter().for_each(|u| data.extend(u.to_le_bytes()));
                        pad(&mut data);
                    }
                    Lit::Bytes(b) => {
                        put_len(&mut data, b.len())?;
                        data.extend(b);
                        pad(&mut data);
                    }
                }
            }
            pad(&mut data);
        }
        let mut objs = self.top.to_le_bytes().to_vec();
        put_len(&mut objs, self.objects.len())?;
        for o in &self.objects {
            let b = o.build()?;
            objs.extend(b"TJS2");
            put_len(&mut objs, b.len())?;
            objs.extend(b);
        }
        let mut out = MAGIC.to_vec();
        put_len(&mut out, 12 + 16 + data.len() + objs.len())?;
        for (tag, b) in [(b"DATA", data), (b"OBJS", objs)] {
            out.extend(tag);
            put_len(&mut out, b.len() + 8)?;
            out.extend(b);
        }
        Ok(out)
    }

    /// 常量池是按规范顺序排的、引用全是第一个相同项吗。
    fn canonical(&self) -> bool {
        let mut p = Pool::default();
        for o in &self.objects {
            for (kind, i) in o.refs() {
                // 越界的原样写（raw），不进池。
                if let Some(l) = usize::try_from(i).ok().and_then(|i| pool_of(&self.pools, kind).get(i))
                    && p.put(kind, l, None).ok() != usize::try_from(i).ok()
                {
                    return false;
                }
            }
        }
        p.list == self.pools
    }
}

/// 建常量池。
#[derive(Debug, Default)]
struct Pool {
    list: Pools,
    first: HashMap<(i16, Lit), usize>,
}

impl Pool {
    /// `.pool` 里的一项。
    fn push(&mut self, kind: i16, l: &Lit) -> Result<usize> {
        let p = slot(kind).and_then(|i| self.list.get_mut(i)).context(tr!("不是常量", "not a constant"))?;
        p.push(l.clone());
        let i = p.len() - 1;
        self.first.entry((kind, l.clone())).or_insert(i);
        Ok(i)
    }

    /// 一项的序号：`hint` 处的相同就用它，没有就补上。
    fn put(&mut self, kind: i16, l: &Lit, hint: Option<usize>) -> Result<usize> {
        if let Some(h) = hint.filter(|&h| pool_of(&self.list, kind).get(h) == Some(l)) {
            return Ok(h);
        }
        match self.first.get(&(kind, l.clone())) {
            Some(&i) => Ok(i),
            None => self.push(kind, l),
        }
    }

    /// 文本里的常量的（类型，序号）。
    fn bind(&mut self, c: &Const) -> Result<(i16, i32)> {
        Ok(match c {
            Const::Index(k, i) => (*k, i32::from(*i)),
            Const::Lit(k, l, h) => (*k, i32::try_from(self.put(*k, l, *h)?)?),
        })
    }

    fn name(&mut self, c: &Const) -> Result<i32> {
        let (kind, i) = self.bind(c)?;
        ensure!(kind == STRING, "{}", tr!("名字应当是字串", "a name must be a string"));
        Ok(i)
    }
}

/// 常量池里的全部字串。
pub fn strings(bytes: &[u8]) -> Result<Vec<String>> {
    let pools = read_pools(chunk(&mut header(bytes)?, b"DATA")?)?;
    let text = |l: &Lit| if let Lit::Text(u) = l { Some(String::from_utf16_lossy(u)) } else { None };
    Ok(pool_of(&pools, STRING).iter().filter_map(text).collect())
}

// ───────────────────────────── 指令 ─────────────────────────────

/// 一条指令的写法。`sig` 每个字母一项：r 寄存器，n 数，c 常量，d `%对象.常量`，i `%对象.%下标`，j 跳转，a 参数表。
#[derive(Debug)]
struct Op {
    name: String,
    sig: &'static str,
}

static OPS: LazyLock<Vec<Op>> = LazyLock::new(|| {
    let mut list: Vec<Op> = Vec::new();
    let mut put = |names: &str, sig: &'static str| names.split(' ').for_each(|n| list.push(Op { name: n.to_owned(), sig }));
    put("nop", "");
    put("const", "rc");
    put("cp", "rr");
    put("cl", "r");
    put("ccl", "rn");
    put("tt tf", "r");
    put("ceq cdeq clt cgt", "rr");
    put("setf setnf lnot", "r");
    put("nf", "");
    put("jf jnf jmp", "j");
    for (n, d, i, p) in [("inc", "incpd", "incpi", "incp"), ("dec", "decpd", "decpi", "decp")] {
        put(n, "r");
        put(d, "rd");
        put(i, "ri");
        put(p, "rr");
    }
    for n in ["lor", "land", "bor", "bxor", "band", "sar", "sal", "sr", "add", "sub", "mod", "div", "idiv", "mul"] {
        for (tail, sig) in [("", "rr"), ("pd", "rdr"), ("pi", "rir"), ("p", "rrr")] {
            put(&format!("{n}{tail}"), sig);
        }
    }
    put("bnot typeof", "r");
    put("typeofd", "rd");
    put("typeofi", "ri");
    put("eval eexp", "r");
    put("chkins", "rr");
    put("asc chr num chs inv chkinv int real str octet", "r");
    put("call", "rra");
    put("calld", "rda");
    put("calli", "ria");
    put("new", "rra");
    put("gpd", "rd");
    put("spd spde spdeh", "dr");
    put("gpi", "ri");
    put("spi spie", "ir");
    put("gpds", "rd");
    put("spds", "dr");
    put("gpis", "ri");
    put("spis", "ir");
    put("setp getp", "rr");
    put("deld", "rd");
    put("deli", "ri");
    put("srv", "r");
    put("ret", "");
    put("entry", "jr");
    put("extry", "");
    put("throw", "r");
    put("chgthis", "rr");
    put("global", "r");
    put("addci", "rr");
    put("regmember debugger", "");
    list
});

static CODES: LazyLock<HashMap<&'static str, i16>> =
    LazyLock::new(|| OPS.iter().enumerate().filter_map(|(i, o)| Some((o.name.as_str(), i16::try_from(i).ok()?))).collect());

fn op(code: i16) -> Option<&'static Op> {
    OPS.get(usize::try_from(code).ok()?)
}

/// 开头一条指令占几个字；认不出、不完整的是 None。
fn width(code: &[i16]) -> Option<usize> {
    let o = op(*code.first()?)?;
    let mut n = 1;
    for c in o.sig.chars() {
        n += match c {
            'd' | 'i' => 2,
            'a' => match *code.get(n)? {
                -1 => 1,
                -2 => 2 + usize::try_from(*code.get(n + 1)?).ok()? * 2,
                k => 1 + usize::try_from(k).ok()?,
            },
            _ => 1,
        };
    }
    (n <= code.len()).then_some(n)
}

/// 指令的起点（认不出的从那里起一字一条）。
fn starts(code: &[i16]) -> Vec<usize> {
    let (mut at, mut out, mut known) = (0, Vec::new(), true);
    while at < code.len() {
        out.push(at);
        let w = if known { code.get(at..).and_then(width) } else { None };
        known = w.is_some();
        at += w.unwrap_or(1);
    }
    out
}

// ───────────────────────────── 反汇编 ─────────────────────────────

/// 字串字面值。
fn quote(u: &[u16]) -> String {
    let mut o = String::with_capacity(u.len() + 2);
    o.push('"');
    for c in char::decode_utf16(u.iter().copied()) {
        let _ = match c {
            Ok('"') => write!(o, "\\\""),
            Ok('\\') => write!(o, "\\\\"),
            Ok('\n') => write!(o, "\\n"),
            Ok('\r') => write!(o, "\\r"),
            Ok('\t') => write!(o, "\\t"),
            // 看不见、会打乱排版的。
            Ok(c) if c.is_control() || matches!(c, '\u{200B}'..='\u{200F}' | '\u{2028}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}') => {
                write!(o, "\\u{{{:X}}}", c as u32)
            }
            Ok(c) => write!(o, "{c}"),
            Err(e) => write!(o, "\\u{{{:X}}}", e.unpaired_surrogate()),
        };
    }
    o.push('"');
    o
}

/// 能放下的最短的整数类型。
fn int_kind(v: i64) -> i16 {
    match v {
        -0x80..=0x7F => 6,
        -0x8000..=0x7FFF => 7,
        -0x8000_0000..=0x7FFF_FFFF => 8,
        _ => 9,
    }
}

const INTS: [&str; 4] = ["i8", "i16", "i32", "i64"];

/// 常量的字面值。
fn literal(kind: i16, l: &Lit) -> String {
    match l {
        Lit::Text(u) => quote(u),
        Lit::Bytes(b) => {
            b.iter().fold("<%".to_owned(), |mut s, b| {
                let _ = write!(s, " {b:02X}");
                s
            }) + " %>"
        }
        Lit::Bits(v) if kind == REAL => {
            let f = f64::from_bits(*v);
            let s = format!("{f:?}");
            if f.is_finite() && s.contains(['.', 'e']) { s } else { format!("0r{v:016X}") }
        }
        Lit::Bits(v) => {
            let v = *v as i64;
            if int_kind(v) == kind { v.to_string() } else { format!("{v}:{}", INTS.get((kind - 6) as usize).copied().unwrap_or_default()) }
        }
    }
}

/// 反汇编用到的。
struct Writer<'a> {
    file: &'a File,
    /// 每一项是不是第一个相同项；不是的话要写 `#序号`。
    later: BTreeSet<(i16, usize)>,
}

impl Writer<'_> {
    fn pool(&self, kind: i16, i: i32) -> Option<String> {
        let i = usize::try_from(i).ok()?;
        let s = literal(kind, pool_of(&self.file.pools, kind).get(i)?);
        Some(if self.later.contains(&(kind, i)) { format!("{s}#{i}") } else { s })
    }

    /// 名字：字串、`-`（没有）或 `raw(3, n)`。
    fn name(&self, i: i32) -> String {
        self.pool(STRING, i).unwrap_or_else(|| if i == -1 { "-".to_owned() } else { format!("raw({STRING}, {i})") })
    }

    /// 数据表里的一项。
    fn constant(&self, (kind, i): (i16, i16)) -> String {
        match (kind, i) {
            (VOID, 0) => "void".to_owned(),
            (NULL, 0) => "null".to_owned(),
            (OBJECT, _) => format!("@{i}"),
            (GENERATOR, _) => format!("gen@{i}"),
            _ => self.pool(kind, i32::from(i)).unwrap_or_else(|| format!("raw({kind}, {i})")),
        }
    }

    /// 对象是什么，写在注释里。
    fn describe(&self, i: i32) -> Option<String> {
        let o = self.file.objects.get(usize::try_from(i).ok()?)?;
        let name = if o.name < 0 { String::new() } else { format!(" {}", self.name(o.name)) };
        Some(format!("{}{name}", kind_name(o.kind)))
    }

    fn object(&self, index: usize, o: &Object, out: &mut String) {
        let _ = write!(out, "\n{} @{index} {}", kind_name(o.kind), self.name(o.name));
        for ((n, default), v) in FIELDS.iter().zip(o.fields) {
            if v != *default {
                let _ = if LINKS.contains(n) { write!(out, " {n}=@{v}") } else { write!(out, " {n}={v}") };
            }
        }
        if let Some(d) = self.describe(o.fields[0]) {
            let _ = write!(out, " ; {d}");
        }
        out.push('\n');
        for &(n, v) in &o.properties {
            let _ = write!(out, "    .property {} @{v}", self.name(n));
            out.push_str(&self.describe(v).map(|d| format!(" ; {d}\n")).unwrap_or_else(|| "\n".to_owned()));
        }
        let starts = starts(&o.code);
        let layout = layout(o, &starts);
        if layout == Layout::Listed {
            if o.data.is_empty() {
                out.push_str("    .data\n");
            }
            o.data.iter().for_each(|&d| {
                let _ = writeln!(out, "    .data {}", self.constant(d));
            });
        }
        // 源码位置按代码顺序、都在指令开头的写在行首。
        let edges: BTreeSet<usize> = starts.iter().copied().chain([o.code.len()]).collect();
        let inline = o.source.is_sorted_by_key(|s| s.0) && o.source.iter().all(|s| (s.0 as usize) < o.code.len() && edges.contains(&(s.0 as usize)));
        let mut lines: BTreeMap<usize, String> = BTreeMap::new();
        if inline {
            for (at, src) in &o.source {
                let s = lines.entry(*at as usize).or_default();
                let _ = if s.is_empty() { write!(s, "{src}") } else { write!(s, ",{src}") };
            }
        } else {
            out.push_str("    .source");
            o.source.iter().for_each(|(at, src)| {
                let _ = write!(out, " {at}:{src}");
            });
            out.push('\n');
        }
        let mut targets = BTreeSet::new();
        if !o.supers.is_empty() {
            out.push_str("    .super");
            for &s in &o.supers {
                match usize::try_from(s).ok().filter(|s| edges.contains(s)) {
                    Some(at) => {
                        targets.insert(at);
                        let _ = write!(out, " L{at}");
                    }
                    None => {
                        let _ = write!(out, " {s}");
                    }
                }
            }
            out.push('\n');
        }
        let target = |at: usize, delta: i16| at.checked_add_signed(isize::from(delta)).filter(|t| edges.contains(t));
        let known = |at: usize| o.code.get(at..).and_then(width);
        for &at in &starts {
            if known(at).is_some()
                && let Some([c, delta, ..]) = o.code.get(at..)
                && op(*c).is_some_and(|o| o.sig.starts_with('j'))
            {
                targets.extend(target(at, *delta));
            }
        }
        let mut defines: BTreeMap<usize, Vec<i32>> = BTreeMap::new();
        if let Layout::Deferred(list) = &layout {
            list.iter().for_each(|(at, object)| defines.entry(*at).or_default().push(*object));
        }
        let define = |at: usize, out: &mut String| {
            for &object in defines.get(&at).into_iter().flatten() {
                let _ = writeln!(out, "        .define ; {}", self.describe(object).unwrap_or_else(|| format!("@{object}")));
            }
        };
        let mut raw = false;
        for &at in &starts {
            define(at, out);
            if targets.contains(&at) {
                let _ = writeln!(out, "L{at}:");
            }
            let w = if raw { None } else { known(at) };
            raw = w.is_none();
            let _ = write!(out, "{:>6}  ", lines.get(&at).map_or("", String::as_str));
            let text = match w.and_then(|w| o.code.get(at..at + w)) {
                Some(words) => self.inst(words, &o.data, |d| target(at, d)),
                None => format!(".word {}", o.code.get(at).copied().unwrap_or_default()),
            };
            out.push_str(&text);
            out.push('\n');
        }
        define(o.code.len(), out);
        if targets.contains(&o.code.len()) {
            let _ = writeln!(out, "L{}:", o.code.len());
        }
    }

    fn inst(&self, words: &[i16], data: &[(i16, i16)], target: impl Fn(i16) -> Option<usize>) -> String {
        let mut it = words.iter().copied();
        let mut next = || it.next().unwrap_or_default();
        let Some(o) = op(next()) else { return String::new() };
        let mut note = None;
        let mut constant = |i: i16| {
            let found = usize::try_from(i).ok().and_then(|i| Some((i, *data.get(i)?)));
            let Some((i, d)) = found else { return format!("[{i}]") };
            if matches!(d.0, OBJECT | GENERATOR) {
                note = self.describe(i32::from(d.1));
            }
            let s = self.constant(d);
            if data.iter().position(|x| *x == d) == Some(i) { s } else { format!("{s}[{i}]") }
        };
        let mut s = o.name.clone();
        for (n, c) in o.sig.chars().enumerate() {
            if c != 'a' {
                s.push_str(if n == 0 { " " } else { ", " });
            }
            let _ = match c {
                'r' => write!(s, "%{}", next()),
                'n' => write!(s, "{}", next()),
                'c' => write!(s, "{}", constant(next())),
                'd' => write!(s, "%{}.{}", next(), constant(next())),
                'i' => write!(s, "%{}.%{}", next(), next()),
                'j' => {
                    let d = next();
                    match target(d) {
                        Some(t) => write!(s, "L{t}"),
                        None => write!(s, ".{d:+}"),
                    }
                }
                _ => {
                    let (n, mut list) = (next(), Vec::new());
                    match n {
                        -1 => write!(s, "(...)"),
                        -2 => {
                            for _ in 0..next() {
                                list.push(match (next(), next()) {
                                    (0, v) => format!("%{v}"),
                                    (1, v) => format!("*%{v}"),
                                    (2, 0) => "*".to_owned(),
                                    (t, v) => format!("{t}:{v}"),
                                });
                            }
                            write!(s, "{{{}}}", list.join(", "))
                        }
                        n => {
                            list.extend((0..n).map(|_| format!("%{}", next())));
                            write!(s, "({})", list.join(", "))
                        }
                    }
                }
            };
        }
        if let Some(n) = note {
            let _ = write!(s, " ; {n}");
        }
        s
    }
}

fn kind_name(kind: i32) -> String {
    let known = usize::try_from(kind).ok().and_then(|k| KINDS.get(k));
    known.map_or_else(|| format!("context{kind}"), |k| (*k).to_owned())
}

/// 指令里引用常量的字：（位置，指令的位置），按顺序。一条指令最多一个。
fn const_words(code: &[i16], starts: &[usize]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    for &at in starts {
        let Some(o) = code.get(at..).filter(|c| width(c).is_some()).and_then(|c| op(*c.first()?)) else { continue };
        let mut n = at + 1;
        for c in o.sig.chars() {
            match c {
                'c' => out.push((n, at)),
                'd' => out.push((n + 1, at)),
                _ => {}
            }
            n += if matches!(c, 'd' | 'i') { 2 } else { 1 };
        }
    }
    out
}

/// 开头连着的登记：`const %1, @5`、可有可无的 `chgthis %1, %-1`、`spds %-1."name", %1`，每项是代码里的范围。
/// `object`：那个位置的字引用的是对象。
fn registrations(code: &[i16], starts: &[usize], object: impl Fn(usize) -> bool) -> Vec<std::ops::Range<usize>> {
    let name = |n: usize| starts.get(n).and_then(|&at| op(*code.get(at)?)).map_or("", |o| o.name.as_str());
    let unit = |n: usize| {
        if name(n) != "const" || !starts.get(n).is_some_and(|at| object(at + 2)) {
            return None;
        }
        let last = if name(n + 1) == "chgthis" { n + 2 } else { n + 1 };
        matches!(name(last), "spd" | "spds").then_some(last + 1)
    };
    let mut out = Vec::new();
    let mut n = (0..starts.len()).find(|&n| unit(n).is_some()).unwrap_or(starts.len());
    while let Some(next) = unit(n) {
        out.push(starts.get(n).copied().unwrap_or_default()..starts.get(next).copied().unwrap_or(code.len()));
        n = next;
    }
    out
}

/// 数据表的排法。
#[derive(Debug, PartialEq, Eq)]
enum Layout {
    /// 按指令里出现的顺序。
    Natural,
    /// 登记的常量挪到后面：每项登记在哪条指令前进数据表（末尾是代码长度）、登记的对象。
    Deferred(Vec<(usize, i32)>),
    /// 没有规律。
    Listed,
}

fn layout(o: &Object, starts: &[usize]) -> Layout {
    let uses = const_words(&o.code, starts);
    let mut want = Vec::with_capacity(uses.len());
    for &(word, at) in &uses {
        // 数据表序号越界。
        let i = o.code.get(word).and_then(|&i| usize::try_from(i).ok()).unwrap_or(usize::MAX);
        let Some(&d) = o.data.get(i) else { return Layout::Listed };
        want.push((word, at, d, i));
    }
    let mut t = Vec::new();
    if want.iter().all(|&(_, _, d, i)| reuse(&mut t, &d) == i) && t == o.data {
        return Layout::Natural;
    }
    let units = registrations(&o.code, starts, |word| want.iter().any(|w| w.0 == word && w.2.0 == OBJECT));
    let (mut t, mut defines) = (Vec::new(), Vec::new());
    let mut pending = units.iter();
    // 在 `at` 前登记下一项：它的对象正是数据表的下一项才行。
    let mut define = |t: &mut Vec<(i16, i16)>, at: usize| -> Option<bool> {
        let unit = pending.as_slice().first()?;
        let mut list = want.iter().filter(|w| unit.contains(&w.0));
        let first = list.clone().next()?.2;
        if o.data.get(t.len()) != Some(&first) {
            return None;
        }
        pending.next();
        defines.push((at, i32::from(first.1)));
        Some(list.all(|&(_, _, d, i)| reuse(t, &d) == i))
    };
    for &(word, at, d, i) in &want {
        if units.iter().any(|u| u.contains(&word)) {
            continue;
        }
        // 源码里在哪登记的看不出来（语句中间也一样）：能晚就晚。
        while position(&t, &d) != i {
            if define(&mut t, at) != Some(true) {
                return Layout::Listed;
            }
        }
        reuse(&mut t, &d);
    }
    while define(&mut t, o.code.len()) == Some(true) {}
    if t == o.data && defines.len() == units.len() { Layout::Deferred(defines) } else { Layout::Listed }
}

/// 编译器往数据表里放一项会放在哪：与最近的相同就重用，否则在末尾。
fn position<T: PartialEq>(t: &[T], d: &T) -> usize {
    let from = t.len().saturating_sub(WINDOW);
    t.get(from..).unwrap_or_default().iter().rposition(|x| x == d).map_or(t.len(), |i| from + i)
}

fn reuse<T: PartialEq + Clone>(t: &mut Vec<T>, d: &T) -> usize {
    let i = position(t, d);
    if i == t.len() {
        t.push(d.clone());
    }
    i
}

/// 字节码 → 文本。汇编不回原样就报错。
pub fn disassemble(bytes: &[u8]) -> Result<String> {
    let f = File::read(bytes)?;
    let mut out = String::with_capacity(bytes.len() * 3);
    let _ = writeln!(out, ".tjs2 100\n.top @{}", f.top);
    let mut w = Writer { file: &f, later: BTreeSet::new() };
    for (kind, _) in POOLS {
        let mut seen = std::collections::HashSet::new();
        let list = pool_of(&f.pools, kind).iter().enumerate();
        w.later.extend(list.filter(|(_, l)| !seen.insert(*l)).map(|(i, _)| (kind, i)));
    }
    if !f.canonical() {
        out.push('\n');
        for (kind, _) in POOLS {
            for l in pool_of(&f.pools, kind) {
                let _ = writeln!(out, ".pool {}", literal(kind, l));
            }
        }
    }
    for (i, o) in f.objects.iter().enumerate() {
        w.object(i, o, &mut out);
    }
    let back = assemble(&out).context(tr!("反汇编的文本汇编不回去", "the disassembly cannot be assembled back"))?;
    ensure!(back == bytes, "{}", tr!("反汇编的文本汇编回来与原文件不同", "the disassembly does not assemble back to the original file"));
    Ok(out)
}

/// 一个对象（给反编译用）。
#[derive(Debug, Clone)]
pub struct Body {
    pub name: String,
    /// [`KINDS`] 的序号。
    pub kind: i32,
    /// 没有的是 -1，其余字段同 [`FIELDS`]。
    pub parent: i32,
    pub args: usize,
    pub unnamed: i32,
    pub collapse: i32,
    pub setter: i32,
    pub getter: i32,
    pub ins: Vec<Ins>,
    /// （名字，对象）。
    pub properties: Vec<(String, usize)>,
    /// 登记的先后：（在第几条指令前，对象）；没有错开的是 None。
    pub defines: Option<Vec<(usize, usize)>>,
}

/// 各对象的指令，和顶层是第几个。
pub fn bodies(bytes: &[u8]) -> Result<(usize, Vec<Body>)> {
    let f = File::read(bytes)?;
    let string = |i: i32| -> Result<String> {
        match usize::try_from(i).ok().and_then(|i| pool_of(&f.pools, STRING).get(i)) {
            Some(Lit::Text(u)) => String::from_utf16(u).ok().context(tr!("字串不是合法的 UTF-16", "the string is not valid UTF-16")),
            _ => bail!("{}", trf!("字串序号 {i} 越界", "string index {i} out of range")),
        }
    };
    let index = |i: i32| usize::try_from(i).ok().filter(|i| *i < f.objects.len()).with_context(|| trf!("对象序号 {i} 越界", "object index {i} out of range"));
    let konst = |(kind, i): (i16, i16)| -> Result<Konst> {
        let at = || {
            usize::try_from(i).ok().and_then(|i| pool_of(&f.pools, kind).get(i)).with_context(|| trf!("常量序号 {i} 越界", "constant index {i} out of range"))
        };
        Ok(match kind {
            VOID => Konst::Void,
            NULL => Konst::Null,
            OBJECT => Konst::Object(index(i32::from(i))?),
            STRING => Konst::Str(string(i32::from(i))?),
            OCTET => match at()? {
                Lit::Bytes(b) => Konst::Octet(b.clone()),
                _ => bail!("{}", tr!("常量的类型不对", "bad constant type")),
            },
            _ => match at()? {
                Lit::Bits(v) if kind == REAL => Konst::Real(*v),
                Lit::Bits(v) if slot(kind).is_some() => Konst::Int(*v as i64),
                _ => bail!("{}", trf!("未知的常量类型 {kind}", "unknown constant type {kind}")),
            },
        })
    };
    let mut out = Vec::new();
    for o in &f.objects {
        let starts = starts(&o.code);
        let number: HashMap<usize, usize> = starts.iter().copied().chain([o.code.len()]).zip(0..).collect();
        let mut ins = Vec::with_capacity(starts.len());
        for &at in &starts {
            let words = o.code.get(at..).unwrap_or_default();
            let (n, p) =
                width(words).zip(words.first().and_then(|c| op(*c))).with_context(|| trf!("代码 {at} 处的指令无法识别", "unknown instruction at {at}"))?;
            let mut it = words.iter().copied().take(n).skip(1);
            let mut next = || i32::from(it.next().unwrap_or_default());
            let data = |i: i32| -> Result<Konst> {
                let d = usize::try_from(i).ok().and_then(|i| o.data.get(i)).with_context(|| trf!("数据表序号 {i} 越界", "data index {i} out of range"))?;
                konst(*d)
            };
            let mut args = Vec::new();
            for c in p.sig.chars() {
                match c {
                    'r' => args.push(Arg2::Reg(next())),
                    'n' => args.push(Arg2::Num(next())),
                    'c' => args.push(Arg2::Const(data(next())?)),
                    'd' => {
                        args.push(Arg2::Reg(next()));
                        args.push(Arg2::Const(data(next())?));
                    }
                    'i' => {
                        args.push(Arg2::Reg(next()));
                        args.push(Arg2::Reg(next()));
                    }
                    'j' => {
                        let t = at
                            .checked_add_signed(next() as isize)
                            .and_then(|t| number.get(&t))
                            .with_context(|| trf!("代码 {at} 处跳到指令中间", "jump into an instruction at {at}"))?;
                        args.push(Arg2::Target(*t));
                    }
                    _ => args.push(Arg2::Args(match next() {
                        -1 => CallArgs::Omit,
                        -2 => {
                            let n = next();
                            CallArgs::Expand((0..n).map(|_| (next(), next())).collect())
                        }
                        n => CallArgs::List((0..n).map(|_| next()).collect()),
                    })),
                }
            }
            ins.push(Ins { op: p.name.as_str(), args });
        }
        let defines = match layout(o, &starts) {
            Layout::Deferred(list) => {
                let place = |at: usize| number.get(&at).copied().unwrap_or(starts.len());
                Some(list.into_iter().map(|(at, x)| Ok((place(at), index(x)?))).collect::<Result<_>>()?)
            }
            _ => None,
        };
        let [parent, _, _, _, args, unnamed, collapse, setter, getter, _] = o.fields;
        out.push(Body {
            name: if o.name < 0 { String::new() } else { string(o.name)? },
            kind: o.kind,
            parent,
            args: usize::try_from(args)?,
            unnamed,
            collapse,
            setter,
            getter,
            ins,
            properties: o.properties.iter().map(|&(n, v)| Ok((string(n)?, index(v)?))).collect::<Result<_>>()?,
            defines,
        });
    }
    Ok((index(f.top)?, out))
}

/// 指令的一个操作数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operand {
    Register(i16),
    Number(i16),
    /// 常量的字面值（反汇编的写法）；引用对象的是 `@n`。
    Constant(String),
    /// 跳转目标：对象代码里的位置（按字）。
    Target(usize),
    /// 参数表。
    Arguments(String),
}

/// 一条指令（给 IR 用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub object: usize,
    /// 在对象代码里的位置、长度（按字）。
    pub at: usize,
    pub len: usize,
    /// 在文件里的位置（按字节）。
    pub offset: usize,
    pub code: i16,
    /// 认不出的是 None。
    pub mnemonic: Option<&'static str>,
    pub source: Option<i32>,
    pub operands: Vec<Operand>,
}

/// 一个对象：种类、名字、指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unit {
    pub kind: String,
    pub name: String,
    pub rows: Vec<Row>,
}

/// 各对象的指令。
pub fn units(bytes: &[u8]) -> Result<Vec<Unit>> {
    let f = File::read(bytes)?;
    let w = Writer { file: &f, later: BTreeSet::new() };
    let size_at = |at: usize| bytes.get(at..).and_then(|b| b.first_chunk::<4>()).map_or(0, |b| u32::from_le_bytes(*b) as usize);
    // 对象区：文件头 12 字节、DATA 段（长度含段头）、OBJS 段头 8 字节、顶层对象和个数 8 字节。
    let mut at = 12 + size_at(16) + 16;
    let mut out = Vec::new();
    for (object, o) in f.objects.iter().enumerate() {
        // 记号、长度、12 个字段、源码位置表、代码的个数。
        let code_at = at + 8 + 48 + 4 + o.source.len() * 8 + 4;
        at += 8 + size_at(at + 4);
        let lines: BTreeMap<usize, i32> = o.source.iter().rev().map(|s| (s.0 as usize, s.1)).collect();
        let mut raw = false;
        let mut rows = Vec::new();
        for pos in starts(&o.code) {
            let width = if raw { None } else { o.code.get(pos..).and_then(width) };
            raw = width.is_none();
            let words = o.code.get(pos..pos + width.unwrap_or(1)).unwrap_or_default();
            let code = words.first().copied().unwrap_or_default();
            let known = width.and_then(|_| op(code));
            rows.push(Row {
                object,
                at: pos,
                len: words.len(),
                offset: code_at + pos * 2,
                code,
                mnemonic: known.map(|o| o.name.as_str()),
                source: lines.get(&pos).copied(),
                operands: known.map(|k| w.operands(k, words, &o.data, pos)).unwrap_or_default(),
            });
        }
        out.push(Unit { kind: kind_name(o.kind), name: if o.name < 0 { String::new() } else { w.name(o.name) }, rows });
    }
    Ok(out)
}

impl Writer<'_> {
    fn operands(&self, o: &Op, words: &[i16], data: &[(i16, i16)], at: usize) -> Vec<Operand> {
        let mut it = words.iter().copied().skip(1);
        let mut next = || it.next().unwrap_or_default();
        let constant = |i: i16| {
            let found = usize::try_from(i).ok().and_then(|i| data.get(i));
            Operand::Constant(found.map_or_else(|| format!("[{i}]"), |d| self.constant(*d)))
        };
        let mut out = Vec::new();
        for c in o.sig.chars() {
            match c {
                'r' => out.push(Operand::Register(next())),
                'n' => out.push(Operand::Number(next())),
                'c' => out.push(constant(next())),
                'd' => {
                    out.push(Operand::Register(next()));
                    out.push(constant(next()));
                }
                'i' => {
                    out.push(Operand::Register(next()));
                    out.push(Operand::Register(next()));
                }
                'j' => {
                    let d = next();
                    out.push(at.checked_add_signed(isize::from(d)).map_or(Operand::Number(d), Operand::Target));
                }
                _ => {
                    let n = next();
                    let mut list: Vec<String> = Vec::new();
                    match n {
                        -1 => list.push("...".to_owned()),
                        -2 => {
                            for _ in 0..next() {
                                let (kind, value) = (next(), next());
                                list.push(format!("{kind}:%{value}"));
                            }
                        }
                        n => {
                            for _ in 0..n {
                                list.push(format!("%{}", next()));
                            }
                        }
                    }
                    out.push(Operand::Arguments(list.join(", ")));
                }
            }
        }
        out
    }
}

// ───────────────────────────── 汇编 ─────────────────────────────

/// 一行的读取位置。
struct Cur<'a> {
    s: &'a str,
}

impl<'a> Cur<'a> {
    fn skip(&mut self) {
        self.s = self.s.trim_start();
    }

    fn eat(&mut self, t: &str) -> bool {
        self.skip();
        match self.s.strip_prefix(t) {
            Some(r) => {
                self.s = r;
                true
            }
            None => false,
        }
    }

    fn expect(&mut self, t: &str) -> Result<()> {
        ensure!(self.eat(t), "{}", trf!("“{}”处应当是“{t}”", "expected \"{t}\" at \"{}\"", self.s));
        Ok(())
    }

    /// 一串符合条件的字符。
    fn take(&mut self, f: impl Fn(char) -> bool) -> &'a str {
        self.skip();
        let n = self.s.find(|c| !f(c)).unwrap_or(self.s.len());
        let (a, b) = self.s.split_at(n);
        self.s = b;
        a
    }

    fn word(&mut self) -> &'a str {
        self.take(|c| c.is_alphanumeric() || c == '_')
    }

    fn int<T: std::str::FromStr>(&mut self) -> Result<T> {
        let at = self.s;
        let digits = self.take(|c| c.is_ascii_digit() || matches!(c, '-' | '+'));
        digits.parse().ok().with_context(|| trf!("“{at}”处应当是一个数（或者数太大）", "expected a number at \"{at}\" (or it is out of range)"))
    }

    /// 没有更多内容（后面可以是注释）。
    fn done(&mut self) -> bool {
        self.skip();
        self.s.is_empty() || self.s.starts_with(';')
    }

    fn end(&mut self) -> Result<()> {
        ensure!(self.done(), "{}", trf!("多余的内容“{}”", "unexpected \"{}\"", self.s));
        Ok(())
    }

    fn reg(&mut self) -> Result<i16> {
        self.expect("%")?;
        self.int()
    }

    /// 引号后面的字串。
    fn string(&mut self) -> Result<Vec<u16>> {
        let mut out = Vec::new();
        let mut buf = [0u16; 2];
        let mut it = self.s.chars();
        loop {
            let c = match it.next().context(tr!("字串没有结尾的引号", "unterminated string"))? {
                '"' => break,
                '\\' => match it.next().unwrap_or_default() {
                    'n' => '\n',
                    'r' => '\r',
                    't' => '\t',
                    'u' => {
                        let (digits, rest) = it
                            .as_str()
                            .strip_prefix('{')
                            .and_then(|s| s.split_once('}'))
                            .context(tr!("\\u 后面应当是 {十六进制}", "expected {hex} after \\u"))?;
                        it = rest.chars();
                        let n = u32::from_str_radix(digits, 16).with_context(|| trf!("“{digits}”不是十六进制数", "\"{digits}\" is not hexadecimal"))?;
                        match (char::from_u32(n), u16::try_from(n)) {
                            (Some(c), _) => c,
                            (None, Ok(u)) => {
                                out.push(u);
                                continue;
                            }
                            _ => bail!("{}", trf!("没有字符 U+{n:X}", "no such character U+{n:X}")),
                        }
                    }
                    c @ ('"' | '\\') => c,
                    c => bail!("{}", trf!("未知转义 \\{c}", "unknown escape \\{c}")),
                },
                c => c,
            };
            out.extend_from_slice(c.encode_utf16(&mut buf));
        }
        self.s = it.as_str();
        Ok(out)
    }

    /// 常量。
    fn constant(&mut self) -> Result<Const> {
        self.skip();
        let at = self.s;
        let bad = || trf!("“{at}”处应当是一个常量", "expected a constant at \"{at}\"");
        let (kind, lit) = if self.eat("\"") {
            (STRING, Lit::Text(self.string()?))
        } else if self.eat("<%") {
            let (body, rest) = self.s.split_once("%>").context(tr!("<% 没有配对的 %>", "<% without %>"))?;
            self.s = rest;
            let b: Result<Vec<u8>, _> = body.split_whitespace().map(|h| u8::from_str_radix(h, 16)).collect();
            (OCTET, Lit::Bytes(b.with_context(bad)?))
        } else if self.eat("@") {
            return Ok(Const::Index(OBJECT, self.int()?));
        } else if self.eat("0r") {
            (REAL, Lit::Bits(u64::from_str_radix(self.take(|c| c.is_ascii_hexdigit()), 16).with_context(bad)?))
        } else if self.s.starts_with(|c: char| c.is_ascii_alphabetic()) {
            return Ok(match self.word() {
                "void" => Const::Index(VOID, 0),
                "null" => Const::Index(NULL, 0),
                "gen" if self.eat("@") => Const::Index(GENERATOR, self.int()?),
                "raw" => {
                    self.expect("(")?;
                    let kind = self.int()?;
                    self.expect(",")?;
                    let i = self.int()?;
                    self.expect(")")?;
                    Const::Index(kind, i)
                }
                _ => bail!("{}", bad()),
            });
        } else {
            let n = self.take(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e'));
            if n.contains(['.', 'e']) {
                (REAL, Lit::Bits(n.parse::<f64>().with_context(bad)?.to_bits()))
            } else {
                let v: i64 = n.parse().with_context(bad)?;
                let mut kind = int_kind(v);
                if self.s.starts_with(':') {
                    self.eat(":");
                    let w = self.word();
                    let k = INTS.iter().zip(6i16..).find(|(n, _)| **n == w).map(|x| x.1).filter(|&k| k >= kind);
                    kind = k.with_context(|| trf!("整数 {v} 的类型 {w} 不对", "bad type {w} for the integer {v}"))?;
                }
                (kind, Lit::Bits(v as u64))
            }
        };
        let hint = if self.s.starts_with('#') {
            self.eat("#");
            Some(self.int()?)
        } else {
            None
        };
        Ok(Const::Lit(kind, lit, hint))
    }
}

/// 文本里的常量。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Const {
    /// 池里的：类型、值、指定的序号。
    Lit(i16, Lit, Option<usize>),
    /// 其余：类型、序号原样。
    Index(i16, i16),
}

/// 指令里的一处常量引用。
#[derive(Debug)]
struct Use {
    /// 在代码里的哪个字。
    word: usize,
    value: Option<Const>,
    /// `[n]`。
    hint: Option<i16>,
}

/// 正在汇编的对象。
#[derive(Debug, Default)]
struct Build {
    object: Object,
    name: Option<Const>,
    data: Vec<Const>,
    /// 数据表是写出来的。
    explicit: bool,
    uses: Vec<Use>,
    /// `.define`：在第几个引用之前。
    defines: Vec<usize>,
    properties: Vec<(Option<Const>, i32)>,
    labels: HashMap<String, usize>,
    /// 待填的跳转：（字的位置，指令的位置，标号）。
    jumps: Vec<(usize, usize, String)>,
    /// 父类取值的入口：标号或数。
    supers: Vec<String>,
}

impl Build {
    /// 指令里的常量：数据表序号最后再定，先占一个字。
    fn constant(&mut self, c: &mut Cur<'_>) -> Result<()> {
        let value = if c.eat("[") { None } else { Some(c.constant()?) };
        let mut hint = None;
        if value.is_none() || c.s.starts_with('[') {
            c.eat("[");
            hint = Some(c.int()?);
            c.expect("]")?;
        }
        self.uses.push(Use { word: self.object.code.len(), value, hint });
        self.object.code.push(0);
        Ok(())
    }

    /// 定各处引用的数据表序号。
    fn resolve(&mut self) -> Result<()> {
        let object = |word: usize| self.uses.iter().any(|u| u.word == word && matches!(u.value, Some(Const::Index(OBJECT, _))));
        let units = if self.defines.is_empty() { Vec::new() } else { registrations(&self.object.code, &starts(&self.object.code), object) };
        ensure!(
            self.defines.len() <= units.len(),
            "{}",
            trf!(".define 有 {} 个，开头的登记只有 {} 项", "{} .define but only {} registrations at the start", self.defines.len(), units.len())
        );
        // 引用进数据表的顺序。
        let unit_of = |u: &Use| units.iter().position(|r| r.contains(&u.word));
        let mut order: Vec<usize> = Vec::with_capacity(self.uses.len());
        let mut next = 0;
        let mut define = |order: &mut Vec<usize>| {
            order.extend((0..self.uses.len()).filter(|&i| self.uses.get(i).and_then(unit_of) == Some(next)));
            next += 1;
        };
        for (i, u) in self.uses.iter().enumerate() {
            self.defines.iter().filter(|&&d| d == i).for_each(|_| define(&mut order));
            if unit_of(u).is_none() {
                order.push(i);
            }
        }
        // 写在最后的，和没有写 .define 的。
        units.iter().for_each(|_| define(&mut order));
        for u in order.into_iter().filter_map(|i| self.uses.get(i)) {
            let i = match (&u.value, u.hint) {
                (None, h) => h.unwrap_or_default(),
                (Some(v), h) => {
                    let i = if self.explicit {
                        let hinted = h.and_then(|h| usize::try_from(h).ok()).filter(|&h| self.data.get(h) == Some(v));
                        hinted.or_else(|| self.data.iter().position(|x| x == v)).unwrap_or_else(|| {
                            self.data.push(v.clone());
                            self.data.len() - 1
                        })
                    } else {
                        reuse(&mut self.data, v)
                    };
                    i16::try_from(i).ok().context(tr!("这个对象的常量太多", "too many constants in this object"))?
                }
            };
            if let Some(w) = self.object.code.get_mut(u.word) {
                *w = i;
            }
        }
        Ok(())
    }

    fn inst(&mut self, name: &str, c: &mut Cur<'_>) -> Result<()> {
        let at = self.object.code.len();
        let code = *CODES.get(name).with_context(|| trf!("没有指令 {name}", "no such instruction {name}"))?;
        self.object.code.push(code);
        for (n, k) in op(code).map_or("", |o| o.sig).chars().enumerate() {
            if n > 0 && k != 'a' {
                c.expect(",")?;
            }
            match k {
                'r' => self.object.code.push(c.reg()?),
                'n' => self.object.code.push(c.int()?),
                'c' => self.constant(c)?,
                'd' | 'i' => {
                    self.object.code.push(c.reg()?);
                    c.expect(".")?;
                    if k == 'd' { self.constant(c)? } else { self.object.code.push(c.reg()?) }
                }
                'j' => {
                    let d = if c.eat(".") {
                        c.int()?
                    } else {
                        self.jumps.push((self.object.code.len(), at, label(c)?.to_owned()));
                        0
                    };
                    self.object.code.push(d);
                }
                _ => self.args(c)?,
            }
        }
        Ok(())
    }

    fn args(&mut self, c: &mut Cur<'_>) -> Result<()> {
        let expanded = c.eat("{");
        if !expanded {
            c.expect("(")?;
            if c.eat("...") {
                self.object.code.push(-1);
                return c.expect(")");
            }
        }
        let close = if expanded { "}" } else { ")" };
        let (mut list, mut n) = (Vec::new(), 0usize);
        while !c.eat(close) {
            if n > 0 {
                c.expect(",")?;
            }
            n += 1;
            if !expanded {
                list.push(c.reg()?);
                continue;
            }
            c.skip();
            list.extend(if c.s.starts_with('%') {
                [0, c.reg()?]
            } else if c.eat("*") {
                if c.s.starts_with('%') { [1, c.reg()?] } else { [2, 0] }
            } else {
                let t = c.int()?;
                c.expect(":")?;
                [t, c.int()?]
            });
        }
        let n = i16::try_from(n).ok().context(tr!("参数太多", "too many arguments"))?;
        if expanded {
            self.object.code.push(-2);
        }
        self.object.code.push(n);
        self.object.code.extend(list);
        Ok(())
    }

    /// 填标号。
    fn link(&mut self) -> Result<()> {
        let find = |l: &str| self.labels.get(l).copied().with_context(|| trf!("没有标号 {l}", "no such label {l}"));
        for (word, at, l) in &self.jumps {
            let d = find(l)? as i64 - *at as i64;
            let d = i16::try_from(d).ok().with_context(|| trf!("跳到 {l} 太远", "the jump to {l} is too far"))?;
            if let Some(w) = self.object.code.get_mut(*word) {
                *w = d;
            }
        }
        for s in &self.supers {
            let v = if s.starts_with(|c: char| c.is_ascii_digit() || c == '-') { s.parse()? } else { i32::try_from(find(s)?)? };
            self.object.supers.push(v);
        }
        Ok(())
    }

    /// 常量进池：名字、数据表、成员这个顺序就是池的顺序。
    fn bind(mut self, pool: &mut Pool) -> Result<Object> {
        self.object.name = self.name.as_ref().map_or(Ok(-1), |c| pool.name(c))?;
        for c in &self.data {
            let (k, i) = pool.bind(c)?;
            self.object.data.push((k, i16::try_from(i).ok().context(tr!("一类常量最多 32768 个", "at most 32768 constants of one type"))?));
        }
        for (n, v) in &self.properties {
            let n = n.as_ref().map_or(Ok(-1), |c| pool.name(c))?;
            self.object.properties.push((n, *v));
        }
        Ok(self.object)
    }
}

fn label<'a>(c: &mut Cur<'a>) -> Result<&'a str> {
    let at = c.s;
    let l = c.word();
    ensure!(l.starts_with(|c: char| c.is_alphabetic() || c == '_'), "{}", trf!("“{at}”处应当是标号", "expected a label at \"{at}\""));
    Ok(l)
}

/// 名字：常量或 `-`（没有）。
fn name(c: &mut Cur<'_>) -> Result<Option<Const>> {
    if c.eat("-") { Ok(None) } else { c.constant().map(Some) }
}

#[derive(Debug, Default)]
struct Assembler {
    file: File,
    pool: Pool,
    builds: Vec<Build>,
}

impl Assembler {
    fn line(&mut self, text: &str) -> Result<()> {
        let mut c = Cur { s: text };
        if c.done() {
            return Ok(());
        }
        if c.s.starts_with('.') {
            return self.directive(&mut c);
        }
        // 行首的源码位置。
        let mut source: Vec<i32> = Vec::new();
        if c.s.starts_with(|c: char| c.is_ascii_digit() || c == '-') {
            source.push(c.int()?);
            while c.eat(",") {
                source.push(c.int()?);
            }
        }
        if !source.is_empty() {
            let b = self.current()?;
            let at = u32::try_from(b.object.code.len())?;
            b.object.source.extend(source.iter().map(|&s| (at, s)));
            c.skip();
            if c.s.starts_with('.') {
                return self.directive(&mut c);
            }
        }
        let word = c.word();
        if c.s.starts_with(':') {
            c.eat(":");
            let b = self.current()?;
            let at = b.object.code.len();
            ensure!(b.labels.insert(word.to_owned(), at).is_none(), "{}", trf!("标号 {word} 重复了", "duplicate label {word}"));
            return c.end();
        }
        if source.is_empty() && c.s.starts_with(" @") {
            return self.begin(word, &mut c);
        }
        self.current()?.inst(word, &mut c)?;
        c.end()
    }

    fn current(&mut self) -> Result<&mut Build> {
        self.builds.last_mut().context(tr!("这一行不在任何对象里", "this line is outside any object"))
    }

    /// 对象的开头。
    fn begin(&mut self, kind: &str, c: &mut Cur<'_>) -> Result<()> {
        let known = KINDS.iter().position(|k| *k == kind).and_then(|k| i32::try_from(k).ok());
        let kind = known.or_else(|| kind.strip_prefix("context")?.parse().ok()).with_context(|| trf!("没有对象种类 {kind}", "no such object kind {kind}"))?;
        c.expect("@")?;
        let i: usize = c.int()?;
        ensure!(i == self.builds.len(), "{}", trf!("对象的编号应当是 @{}", "this object must be @{}", self.builds.len()));
        let mut b = Build { name: name(c)?, ..Build::default() };
        b.object.kind = kind;
        b.object.fields = FIELDS.map(|f| f.1);
        while !c.done() {
            let w = c.word();
            let f = FIELDS.iter().position(|f| f.0 == w).and_then(|i| b.object.fields.get_mut(i));
            let f = f.with_context(|| trf!("对象没有字段 {w}", "objects have no field {w}"))?;
            c.expect("=")?;
            c.eat("@");
            *f = c.int()?;
        }
        self.builds.push(b);
        Ok(())
    }

    fn directive(&mut self, c: &mut Cur<'_>) -> Result<()> {
        c.expect(".")?;
        match c.word() {
            "tjs2" => {
                let v: u32 = c.int()?;
                ensure!(v == 100, "{}", trf!("TJS2 的版本 {v} 不支持", "TJS2 version {v} is not supported"));
            }
            "top" => {
                c.expect("@")?;
                self.file.top = c.int()?;
            }
            "pool" => match c.constant()? {
                Const::Lit(k, l, _) => {
                    self.pool.push(k, &l)?;
                }
                Const::Index(..) => bail!("{}", tr!("不是常量", "not a constant")),
            },
            "data" => {
                let d = if c.done() { None } else { Some(c.constant()?) };
                let b = self.current()?;
                b.explicit = true;
                b.data.extend(d);
            }
            "define" => {
                let b = self.current()?;
                b.defines.push(b.uses.len());
            }
            "word" => {
                let v = c.int()?;
                self.current()?.object.code.push(v);
            }
            "property" => {
                let n = name(c)?;
                c.expect("@")?;
                let v = c.int()?;
                self.current()?.properties.push((n, v));
            }
            "super" => {
                while !c.done() {
                    let s = c.take(|c| !c.is_whitespace() && c != ';').to_owned();
                    self.current()?.supers.push(s);
                }
            }
            "source" => {
                while !c.done() {
                    let at = c.int()?;
                    c.expect(":")?;
                    let src = c.int()?;
                    self.current()?.object.source.push((at, src));
                }
            }
            w => bail!("{}", trf!("没有指示 .{w}", "no such directive .{w}")),
        }
        c.end()
    }
}

/// 文本 → 字节码。
pub fn assemble(text: &str) -> Result<Vec<u8>> {
    let mut a = Assembler::default();
    for (n, line) in text.trim_start_matches('\u{FEFF}').lines().enumerate() {
        a.line(line).with_context(|| trf!("第 {} 行：{line}", "line {}: {line}", n + 1))?;
    }
    for (i, mut b) in a.builds.into_iter().enumerate() {
        let cx = || trf!("对象 @{i}", "object @{i}");
        b.resolve().and_then(|()| b.link()).with_context(cx)?;
        a.file.objects.push(b.bind(&mut a.pool).with_context(cx)?);
    }
    a.file.pools = a.pool.list;
    a.file.build()
}

fn konst_to_const(k: &Konst) -> Result<Const> {
    Ok(match k {
        Konst::Void => Const::Index(VOID, 0),
        Konst::Null => Const::Index(NULL, 0),
        Konst::Object(i) => Const::Index(OBJECT, i16::try_from(*i).ok().context(tr!("对象数量超限", "too many objects"))?),
        Konst::Int(v) => Const::Lit(int_kind(*v), Lit::Bits(*v as u64), None),
        Konst::Real(bits) => Const::Lit(REAL, Lit::Bits(*bits), None),
        Konst::Str(s) => Const::Lit(STRING, Lit::Text(s.encode_utf16().collect()), None),
        Konst::Octet(b) => Const::Lit(OCTET, Lit::Bytes(b.clone()), None),
    })
}

/// 已编译的各对象（[`Body`]）→ `TJS2100\0` 字节码。
pub fn build_bodies(top: usize, bodies: &[Body]) -> Result<Vec<u8>> {
    let mut file = File { top: i32::try_from(top).ok().context(tr!("顶层对象序号越界", "top object index out of range"))?, ..File::default() };
    let mut pool = Pool::default();
    for (idx, body) in bodies.iter().enumerate() {
        let cx = || trf!("编译对象 @{idx}（{}）", "compiling object @{idx} ({})", body.name);
        let mut b =
            Build { name: (!body.name.is_empty()).then(|| Const::Lit(STRING, Lit::Text(body.name.encode_utf16().collect()), None)), ..Build::default() };
        b.object.kind = body.kind;
        b.object.fields = FIELDS.map(|f| f.1);
        b.object.fields[0] = body.parent;
        b.object.fields[4] = i32::try_from(body.args).ok().context(tr!("参数过多", "too many parameters"))?;
        b.object.fields[5] = body.unnamed;
        b.object.fields[6] = body.collapse;
        b.object.fields[7] = body.setter;
        b.object.fields[8] = body.getter;
        if body.kind == 6
            && let Some(sup) = bodies.iter().position(|x| x.kind == 7 && x.parent == idx as i32)
        {
            b.object.fields[9] = i32::try_from(sup).ok().context(tr!("父类对象序号越界", "super object index out of range"))?;
        }
        let mut max_pos: i32 = -1;
        let mut min_neg: i32 = -2;
        let mut touch_reg = |r: i32| {
            if r >= 0 {
                max_pos = max_pos.max(r);
            } else if r <= -3 {
                min_neg = min_neg.min(r);
            }
        };
        let mut ins_starts: Vec<usize> = Vec::with_capacity(body.ins.len() + 1);
        let mut jump_patches: Vec<(usize, usize, usize)> = Vec::new();
        for ins in &body.ins {
            let at = b.object.code.len();
            ins_starts.push(at);
            let code = *CODES.get(ins.op).with_context(|| trf!("没有指令 {}", "no such instruction {}", ins.op))?;
            let sig = op(code).map_or("", |o| o.sig);
            b.object.code.push(code);
            let mut it = ins.args.iter();
            let reg_i16 = |a: Option<&Arg2>, touch: &mut dyn FnMut(i32)| -> Result<i16> {
                match a {
                    Some(Arg2::Reg(r)) => {
                        touch(*r);
                        i16::try_from(*r).ok().context(tr!("寄存器序号超限", "register index out of range"))
                    }
                    _ => bail!("{}", trf!("指令 {} 缺少寄存器操作数", "instruction {} missing register operand", ins.op)),
                }
            };
            let push_const = |b: &mut Build, a: Option<&Arg2>| -> Result<()> {
                match a {
                    Some(Arg2::Const(k)) => {
                        let c = konst_to_const(k)?;
                        b.uses.push(Use { word: b.object.code.len(), value: Some(c), hint: None });
                        b.object.code.push(0);
                        Ok(())
                    }
                    _ => bail!("{}", trf!("指令 {} 缺少常量操作数", "instruction {} missing constant operand", ins.op)),
                }
            };
            for ch in sig.chars() {
                match ch {
                    'r' => {
                        let r = reg_i16(it.next(), &mut touch_reg)?;
                        b.object.code.push(r);
                    }
                    'n' => match it.next() {
                        Some(Arg2::Num(n)) => {
                            b.object.code.push(i16::try_from(*n).ok().context(tr!("立即数超限", "immediate out of range"))?);
                        }
                        _ => bail!("{}", trf!("指令 {} 缺少立即数操作数", "instruction {} missing numeric operand", ins.op)),
                    },
                    'c' => push_const(&mut b, it.next())?,
                    'd' => {
                        let r = reg_i16(it.next(), &mut touch_reg)?;
                        b.object.code.push(r);
                        push_const(&mut b, it.next())?;
                    }
                    'i' => {
                        let r1 = reg_i16(it.next(), &mut touch_reg)?;
                        let r2 = reg_i16(it.next(), &mut touch_reg)?;
                        b.object.code.push(r1);
                        b.object.code.push(r2);
                    }
                    'j' => match it.next() {
                        Some(Arg2::Target(t)) => {
                            jump_patches.push((b.object.code.len(), at, *t));
                            b.object.code.push(0);
                        }
                        _ => bail!("{}", trf!("指令 {} 缺少跳转目标", "instruction {} missing jump target", ins.op)),
                    },
                    _ => match it.next() {
                        Some(Arg2::Args(CallArgs::Omit)) => b.object.code.push(-1),
                        Some(Arg2::Args(CallArgs::Expand(list))) => {
                            let n = i16::try_from(list.len()).ok().context(tr!("参数过多", "too many arguments"))?;
                            b.object.code.push(-2);
                            b.object.code.push(n);
                            for &(kind, r) in list {
                                if kind == 0 || kind == 1 {
                                    touch_reg(r);
                                }
                                b.object.code.push(i16::try_from(kind).ok().context(tr!("参数类型超限", "argument kind out of range"))?);
                                b.object.code.push(i16::try_from(r).ok().context(tr!("寄存器序号超限", "register index out of range"))?);
                            }
                        }
                        Some(Arg2::Args(CallArgs::List(list))) => {
                            let n = i16::try_from(list.len()).ok().context(tr!("参数过多", "too many arguments"))?;
                            b.object.code.push(n);
                            for &r in list {
                                touch_reg(r);
                                b.object.code.push(i16::try_from(r).ok().context(tr!("寄存器序号超限", "register index out of range"))?);
                            }
                        }
                        _ => bail!("{}", trf!("指令 {} 缺少参数列表", "instruction {} missing argument list", ins.op)),
                    },
                }
            }
        }
        ins_starts.push(b.object.code.len());
        for (word, at, target) in jump_patches {
            let dest = *ins_starts.get(target).with_context(|| trf!("跳转目标 {target} 越界", "jump target {target} out of range"))?;
            let d = i16::try_from(dest as i64 - at as i64).ok().context(tr!("跳转距离超限", "jump distance out of range"))?;
            if let Some(w) = b.object.code.get_mut(word) {
                *w = d;
            }
        }
        // 计算局部变量槽数、保留槽数与临时寄存器帧数。
        // TJS2 虚拟机进入任意可执行对象时都会无条件写入 `ra[-1]`（this）与 `ra[-2]`（thisproxy），
        // 即使 `vars == 0` 也必须设置 `reserve = 2`，否则会越界写寄存器区导致 Access Violation。
        if !body.ins.is_empty() {
            let local_slots = (-(min_neg + 2)).max(i32::try_from(body.args).unwrap_or(0)).max(0);
            b.object.fields[1] = local_slots;
            b.object.fields[2] = 2;
            b.object.fields[3] = (max_pos + 1).max(1);
        }
        if body.kind == 7 && !body.ins.is_empty() {
            b.object.supers.push(0);
            for (k, ins) in body.ins.iter().enumerate() {
                if ins.op == "nop"
                    && k + 1 < body.ins.len()
                    && let Some(&next_word) = ins_starts.get(k + 1)
                {
                    b.object.supers.push(i32::try_from(next_word)?);
                }
            }
        }
        for (prop_name, prop_obj) in &body.properties {
            let n = (!prop_name.is_empty()).then(|| Const::Lit(STRING, Lit::Text(prop_name.encode_utf16().collect()), None));
            let obj = i32::try_from(*prop_obj).ok().context(tr!("属性对象序号越界", "property object index out of range"))?;
            b.properties.push((n, obj));
        }
        b.resolve().with_context(cx)?;
        file.objects.push(b.bind(&mut pool).with_context(cx)?);
    }
    file.pools = pool.list;
    file.build()
}

/// TJS2 字节码结构与寄存器帧安全审查摘要。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BytecodeAudit {
    pub objects: usize,
    pub executable_objects: usize,
    pub total_words: usize,
    pub min_reserve: i32,
}

/// 严格校验 `TJS2100\0` 字节码的结构、常量池索引、跳转边界与寄存器帧分配（防止 `reserve < 2` 等越界崩溃）。
pub fn validate_bytecode(bytes: &[u8]) -> Result<BytecodeAudit> {
    let f = File::read(bytes)?;
    let nobj = f.objects.len();
    ensure!(nobj > 0, "{}", tr!("TJS2 字节码不含任何对象", "TJS2 bytecode contains no objects"));
    usize::try_from(f.top).ok().filter(|&i| i < nobj).with_context(|| trf!("TJS2 顶层对象序号 {} 越界", "TJS2 top object index {} out of range", f.top))?;
    let str_len = pool_of(&f.pools, STRING).len();
    let mut executable_objects = 0usize;
    let mut total_words = 0usize;
    let mut min_reserve = i32::MAX;

    let check_obj_link = |idx: usize, field: &str, v: i32| -> Result<()> {
        if v != -1 {
            ensure!(
                usize::try_from(v).is_ok_and(|u| u < nobj),
                "{}",
                trf!("TJS2 对象 @{idx} 的 {field}={v} 越界（共 {nobj} 个对象）", "TJS2 object @{idx} has out-of-range {field}={v} ({nobj} objects)")
            );
        }
        Ok(())
    };

    for (idx, o) in f.objects.iter().enumerate() {
        ensure!(
            usize::try_from(o.kind).is_ok_and(|k| k < KINDS.len()),
            "{}",
            trf!("TJS2 对象 @{idx} 种类 {} 无效", "TJS2 object @{idx} has invalid kind {}", o.kind)
        );
        if o.name >= 0 {
            ensure!(
                usize::try_from(o.name).is_ok_and(|u| u < str_len),
                "{}",
                trf!("TJS2 对象 @{idx} 名称索引 {} 越界", "TJS2 object @{idx} name index {} out of range", o.name)
            );
        }
        let [parent, vars, reserve, frame, args, _unnamed, _collapse, setter, getter, sup] = o.fields;
        check_obj_link(idx, "parent", parent)?;
        check_obj_link(idx, "setter", setter)?;
        check_obj_link(idx, "getter", getter)?;
        check_obj_link(idx, "super", sup)?;
        for &(pn, pv) in &o.properties {
            ensure!(
                usize::try_from(pn).is_ok_and(|u| u < str_len) && usize::try_from(pv).is_ok_and(|u| u < nobj),
                "{}",
                trf!("TJS2 对象 @{idx} 的属性表索引越界", "TJS2 object @{idx} has out-of-range property entry")
            );
        }
        for (di, &(dk, dv)) in o.data.iter().enumerate() {
            match dk {
                VOID | NULL => {}
                OBJECT | GENERATOR => {
                    ensure!(
                        usize::try_from(dv).is_ok_and(|u| u < nobj),
                        "{}",
                        trf!("TJS2 对象 @{idx} data[{di}] 对象序号 {dv} 越界", "TJS2 object @{idx} data[{di}] object index {dv} out of range")
                    );
                }
                _ => {
                    let plen = pool_of(&f.pools, dk).len();
                    ensure!(
                        usize::try_from(dv).is_ok_and(|u| u < plen),
                        "{}",
                        trf!("TJS2 对象 @{idx} data[{di}] 常量池({dk})序号 {dv} 越界", "TJS2 object @{idx} data[{di}] pool({dk}) index {dv} out of range")
                    );
                }
            }
        }
        if o.code.is_empty() {
            continue;
        }
        executable_objects += 1;
        total_words += o.code.len();
        min_reserve = min_reserve.min(reserve);
        ensure!(
            reserve >= 2,
            "{}",
            trf!(
                "TJS2 对象 @{idx} 的 reserve={reserve} 小于 2（运行时写入 this/thisproxy 将越界崩溃）",
                "TJS2 object @{idx} has reserve={reserve} < 2 (runtime write to this/thisproxy would crash)"
            )
        );
        ensure!(
            vars >= 0 && args >= 0 && frame >= 0 && vars >= args,
            "{}",
            trf!(
                "TJS2 对象 @{idx} 寄存器头无效（vars={vars}, args={args}, frame={frame}）",
                "TJS2 object @{idx} has invalid register header (vars={vars}, args={args}, frame={frame})"
            )
        );
        let ins_starts = starts(&o.code);
        let valid_targets: std::collections::HashSet<usize> = ins_starts.iter().copied().chain([o.code.len()]).collect();
        let mut max_pos: i32 = -1;
        let mut min_neg: i32 = -2;
        let mut touch_reg = |r: i32| {
            if r >= 0 {
                max_pos = max_pos.max(r);
            } else if r <= -3 {
                min_neg = min_neg.min(r);
            }
        };
        for &at in &ins_starts {
            let words = o.code.get(at..).unwrap_or_default();
            let (w, p) = width(words)
                .zip(words.first().and_then(|c| op(*c)))
                .with_context(|| trf!("TJS2 对象 @{idx} 偏移 {at} 存在未知指令", "TJS2 object @{idx} unknown instruction at {at}"))?;
            ensure!(at + w <= o.code.len(), "{}", trf!("TJS2 对象 @{idx} 指令在偏移 {at} 截断", "TJS2 object @{idx} truncated instruction at {at}"));
            let mut it = words.iter().copied().take(w).skip(1);
            let mut next = || i32::from(it.next().unwrap_or_default());
            for ch in p.sig.chars() {
                match ch {
                    'r' => touch_reg(next()),
                    'n' => {
                        let _ = next();
                    }
                    'c' => {
                        let di = next();
                        ensure!(
                            usize::try_from(di).is_ok_and(|u| u < o.data.len()),
                            "{}",
                            trf!("TJS2 对象 @{idx} 偏移 {at} 引用越界常量 data[{di}]", "TJS2 object @{idx} references out-of-range data[{di}] at {at}")
                        );
                    }
                    'd' => {
                        touch_reg(next());
                        let di = next();
                        ensure!(
                            usize::try_from(di).is_ok_and(|u| u < o.data.len()),
                            "{}",
                            trf!("TJS2 对象 @{idx} 偏移 {at} 引用越界常量 data[{di}]", "TJS2 object @{idx} references out-of-range data[{di}] at {at}")
                        );
                    }
                    'i' => {
                        touch_reg(next());
                        touch_reg(next());
                    }
                    'j' => {
                        let delta = next();
                        let dst = at.checked_add_signed(delta as isize);
                        ensure!(
                            dst.is_some_and(|t| valid_targets.contains(&t)),
                            "{}",
                            trf!("TJS2 对象 @{idx} 偏移 {at} 跳转目标无效（delta={delta}）", "TJS2 object @{idx} invalid jump target at {at} (delta={delta})")
                        );
                    }
                    _ => match next() {
                        -1 => {}
                        -2 => {
                            let cnt = next();
                            ensure!(cnt >= 0, "{}", trf!("TJS2 对象 @{idx} 展开参数个数为负", "TJS2 object @{idx} negative expand arg count"));
                            for _ in 0..cnt {
                                let k = next();
                                let r = next();
                                if k == 0 || k == 1 {
                                    touch_reg(r);
                                }
                            }
                        }
                        cnt => {
                            ensure!(cnt >= 0, "{}", trf!("TJS2 对象 @{idx} 参数个数为负", "TJS2 object @{idx} negative arg count"));
                            for _ in 0..cnt {
                                touch_reg(next());
                            }
                        }
                    },
                }
            }
        }
        let need_vars = (-(min_neg + 2)).max(args).max(0);
        ensure!(
            vars >= need_vars,
            "{}",
            trf!("TJS2 对象 @{idx} 局部变量槽不足（vars={vars} < 需要 {need_vars}）", "TJS2 object @{idx} vars={vars} < required {need_vars}")
        );
        let need_frame = max_pos.max(0);
        ensure!(
            frame >= need_frame,
            "{}",
            trf!("TJS2 对象 @{idx} 临时寄存器帧不足（frame={frame} < 需要 {need_frame}）", "TJS2 object @{idx} frame={frame} < required {need_frame}")
        );
    }
    Ok(BytecodeAudit { objects: nobj, executable_objects, total_words, min_reserve: if executable_objects > 0 { min_reserve } else { 0 } })
}

/// 字节码顺序求值抽取出的字串拼接结果：完整拼接串、动态空位模板 `(前缀, 后缀)` 与 `const` 短 `_后缀`。
pub(crate) struct ConcatPatterns {
    pub exact: Vec<String>,
    pub holes: Vec<(String, String)>,
    pub word_tails: Vec<String>,
}

/// 字节码里按顺序拼出来的完整字串、动态拼接模板 `(前缀, 后缀)` 与 `const` 载入的短 `_后缀` 字面值：
/// 寄存器里放着字串常量（`const`、`cp` 搬过去的），`add` 把两个已知字串接起来；当 `add` 的一侧是已知字串、
/// 另一侧是未知变量时，记为 `(前缀, 后缀)` 空位模板（例如 `"k2compat_" + string arg0 + ".tjs"` 只在表达式结束时
/// 产出最终模板 `("k2compat_", ".tjs")`，`"file_edit" + v` 产出 `("file_edit", "")`）；只跟顺序执行的一段，
/// 跳转的目标、跳转、调用、`new`、换对象时全部刷出并清空。同时只从 `const` 指令收集 `_` 开头的短字串字面值
/// （跳过属性/方法名），供 Hxv4 跨文件匹配（所有候选均经哈希核对）。
pub(crate) fn concat_patterns(bytes: &[u8]) -> Result<ConcatPatterns> {
    #[derive(Clone)]
    enum Val {
        Exact(String),
        Hole(String, String),
    }
    let bad_char = |c: char| {
        c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | ';' | '=' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '*' | '?' | '<' | '>' | ',' | ':')
    };
    let fit_prefix = |s: &str| s.len() <= 128 && !s.chars().any(bad_char);
    let fit_leaf = |s: &str| s.len() <= 64 && !s.chars().any(|c| bad_char(c) || matches!(c, '/' | '\\'));
    let is_word_tail =
        |s: &str| s.starts_with('_') && (2..=16).contains(&s.len()) && !s.contains("__") && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_');
    let mut exact = BTreeSet::new();
    let mut holes = BTreeSet::new();
    let mut word_tails = BTreeSet::new();
    let mut record_hole = |v: Val| {
        if let Val::Hole(p, s) = v {
            let leaf_p = p.rsplit(['/', '\\']).next().unwrap_or(&p);
            if (!leaf_p.is_empty() || !s.is_empty()) && fit_leaf(leaf_p) && fit_leaf(&s) {
                holes.insert((leaf_p.to_owned(), s));
            }
        }
    };
    let flush_all = |regs: &mut BTreeMap<i16, Val>, record: &mut dyn FnMut(Val)| {
        for (_, v) in std::mem::take(regs) {
            record(v);
        }
    };
    for u in units(bytes)? {
        let targets: BTreeSet<usize> =
            u.rows.iter().flat_map(|r| &r.operands).filter_map(|o| if let Operand::Target(t) = o { Some(*t) } else { None }).collect();
        let mut regs: BTreeMap<i16, Val> = BTreeMap::new();
        for r in &u.rows {
            if targets.contains(&r.at) {
                flush_all(&mut regs, &mut record_hole);
            }
            let reg = |i: usize| if let Some(Operand::Register(v)) = r.operands.get(i) { Some(*v) } else { None };
            match r.mnemonic.unwrap_or_default() {
                "const" => {
                    let Some(dst) = reg(0) else { continue };
                    if let Some(old) = regs.remove(&dst) {
                        record_hole(old);
                    }
                    if let Some(Operand::Constant(c)) = r.operands.get(1)
                        && let Some(s) = unquote(c)
                    {
                        if is_word_tail(&s) {
                            word_tails.insert(s.clone());
                        }
                        regs.insert(dst, Val::Exact(s));
                    }
                }
                "cp" => {
                    if let (Some(dst), Some(src)) = (reg(0), reg(1)) {
                        if let Some(old) = regs.remove(&dst) {
                            record_hole(old);
                        }
                        if let Some(v) = regs.get(&src).cloned() {
                            regs.insert(dst, v);
                        }
                    }
                }
                // `str` 转字串不改变已知字串常量或空位模板。
                "str" => {}
                "add" => {
                    if let (Some(dst), Some(src)) = (reg(0), reg(1)) {
                        let right = regs.get(&src).cloned();
                        let left = regs.remove(&dst);
                        let next = match (left, right) {
                            (Some(Val::Exact(mut l)), Some(Val::Exact(r))) => {
                                l.push_str(&r);
                                exact.insert(l.clone());
                                Some(Val::Exact(l))
                            }
                            (Some(Val::Exact(l)), None) if !l.is_empty() && fit_prefix(&l) => Some(Val::Hole(l, String::new())),
                            (None, Some(Val::Exact(r))) if !r.is_empty() && fit_leaf(&r) => Some(Val::Hole(String::new(), r)),
                            (Some(Val::Hole(p, mut s)), Some(Val::Exact(r))) if fit_leaf(&r) && s.len() + r.len() <= 64 => {
                                s.push_str(&r);
                                Some(Val::Hole(p, s))
                            }
                            (Some(Val::Exact(mut l)), Some(Val::Hole(p, s))) if fit_prefix(&l) && l.len() + p.len() <= 128 => {
                                l.push_str(&p);
                                Some(Val::Hole(l, s))
                            }
                            (Some(old @ Val::Hole(..)), _) => {
                                record_hole(old);
                                None
                            }
                            _ => None,
                        };
                        if let Some(v) = next {
                            regs.insert(dst, v);
                        }
                    }
                }
                "jf" | "jnf" | "jmp" | "call" | "calld" | "calli" | "new" | "ccl" => flush_all(&mut regs, &mut record_hole),
                // 只读寄存器的：比较、设标志、写属性。
                "nop" | "tt" | "tf" | "ceq" | "cdeq" | "clt" | "cgt" | "nf" | "spd" | "spde" | "spdeh" | "spi" | "spie" | "spds" | "spis" => {}
                _ => {
                    if let Some(dst) = reg(0)
                        && let Some(old) = regs.remove(&dst)
                    {
                        record_hole(old);
                    }
                }
            }
        }
        flush_all(&mut regs, &mut record_hole);
    }
    Ok(ConcatPatterns { exact: exact.into_iter().collect(), holes: holes.into_iter().collect(), word_tails: word_tails.into_iter().collect() })
}

/// [`quote`] 的反过来：反汇编里的字串字面值 → 字串；不是字串的 None。
fn unquote(lit: &str) -> Option<String> {
    let body = lit.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(body.len());
    let mut chars = body.chars();
    while let Some(c) = chars.next() {
        if c != char::from(92u8) {
            out.push(c);
            continue;
        }
        match chars.next()? {
            'n' => out.push('\n'),
            'r' => out.push('\r'),
            't' => out.push('\t'),
            'u' => {
                let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                out.push(char::from_u32(u32::from_str_radix(&hex, 16).ok()?)?);
            }
            // 引号、反斜杠本身。
            c => out.push(c),
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = r##".tjs2 100
.top @0

toplevel @0 "startup.tjs" frame=5
     0  const %2, "data\u{0}\"\\n𠮷\u{D800}x"
        const %3, "#;[n] %1."
 12,14  calld %0, %-2."addPath"(%2, %3)
        call %0, %1(...)
        new %1, %2{%1, *%2, *, 2:5}
        const %1, @2 ; function
        const %1, gen@1 ; class "A"
        const %1, void
    40  jf L59
        const %1, 5
        const %1, 5:i32
        const %1, -128
        const %1, 300
        const %1, 70000
        const %1, -5000000000
L59:
        const %1, 1.5
        const %1, 0r7FF8000000000001
        const %1, -0.0
        const %1, <% 01 FF %>
        const %1, <% %>
        gpd %1, %2.5
        spie %1.%2, %3
        addpd %1, %2."addPath", %3
        ccl %1, 4
        entry L59, %5
        jmp .+900
        srv %0
        ret

class @1 "A" parent=@0 collapse=0 super=@2 ; toplevel "startup.tjs"
    .property "b" @2 ; function
    .super L2 L0
L0:
        global %1
L2:
        ret

function @2 - args=2 unnamed=3
    .source 5:9 0:-1
        ret
"##;

    /// 顺序执行的一段里，字串寄存器 `add` 起来的结果；跳转目标、调用之后忘掉，不拼。
    #[test]
    fn string_concatenations() {
        let text = r##".tjs2 100
.top @0

toplevel @0 "a.tjs" frame=5
        const %1, "image/"
        const %2, "bg01"
        add %1, %2
        const %3, ".png"
        cp %4, %1
        add %4, %3
        call %0, %1(...)
        const %2, "x"
        add %1, %2
        const %1, "voice/"
        jf L9
        const %2, "y"
L9:
        add %1, %2
        ret
"##;
        let b = assemble(text).unwrap();
        assert_eq!(concat_patterns(&b).unwrap().exact, ["image/bg01", "image/bg01.png"]);
        // 动态空位拼接：`"k2compat_" + string arg0 + ".tjs"`。
        let dyn_text = r##".tjs2 100
.top @0

function @0 "require" args=1 frame=5
        const %1, "k2compat_"
        cp %2, %-3
        str %2
        add %1, %2
        const %3, ".tjs"
        add %1, %3
        ret
"##;
        let db = assemble(dyn_text).unwrap();
        let pat = concat_patterns(&db).unwrap();
        assert_eq!(pat.holes, [("k2compat_".to_owned(), ".tjs".to_owned())]);
        assert_eq!(unquote(r#""a\"b\\c\n\u{41}""#).as_deref(), Some("a\"b\\c\nA"));
        assert_eq!(unquote("5"), None);
    }

    /// 汇编、反汇编、再汇编。
    fn round(text: &str) -> String {
        let b = assemble(text).unwrap();
        assert!(is_tjs2(&b));
        let t = disassemble(&b).unwrap();
        assert_eq!(assemble(&t).unwrap(), b);
        t
    }

    #[test]
    fn canonical_text() {
        let text = TEXT.replace("L108:\n", "");
        assert_eq!(round(&text), text);
        let b = assemble(&text).unwrap();
        assert_eq!(strings(&b).unwrap(), ["startup.tjs", "data\0\"\\n𠮷\u{FFFD}x", "#;[n] %1.", "addPath", "A", "b"]);
        assert!(disassemble(&b[..b.len() - 1]).is_err());
        // 改字串：长度变了，文件照样对得上。
        let longer = TEXT.replace("\"data", "\"更长的译文data").replace("\"b\"", "\"\"");
        assert_eq!(round(&longer), longer);
        // 插指令：标号重算。
        let more = round(&TEXT.replace("L59:\n", "nop\nL59:\n"));
        assert!(more.contains("L60:") && more.contains("jf L60") && more.contains("entry L60"));
    }

    /// 登记在开头、定义在后面。
    #[test]
    fn deferred_definitions() {
        let text = ".tjs2 100\n.top @0\n
toplevel @0 - frame=2
        const %1, @1 ; function \"f\"
        chgthis %1, %-1
        spds %-1.\"f\", %1
        const %1, @2 ; class \"C\"
        spds %-1.\"C\", %1
        cl %1
        const %1, \"first\"
        .define ; function \"f\"
        calld %0, %-2.\"f\"(%1)
        ret
        .define ; class \"C\"

function @1 \"f\"
        ret

class @2 \"C\"
        ret
";
        assert_eq!(round(text), text);
        assert_eq!(strings(&assemble(text).unwrap()).unwrap(), ["first", "f", "C"]);
        let edited = round(&text.replace("first", "译文"));
        assert_eq!(strings(&assemble(&edited).unwrap()).unwrap(), ["译文", "f", "C"]);
        assert!(assemble(&text.replace("        cl %1\n", "        .define\n")).is_err());
    }

    #[test]
    fn irregular_files() {
        let text = |s: &str| Lit::Text(s.encode_utf16().collect());
        let mut f = File { top: -1, ..File::default() };
        f.pools[0] = vec![text("x"), text("b"), text("x"), text("没用到")];
        f.pools[4] = vec![Lit::Bits(5)];
        f.objects = vec![Object {
            name: 2,
            kind: 9,
            fields: [7; 10],
            source: vec![(0, 1), (8, 2)],
            code: vec![1, 1, 2, 1, 1, 0, 1, 1, 3, 1, 1, 7, 15, 1, 103, 1, 2, 5, 17, 4, 200, 1, 2, 3],
            data: vec![(3, 0), (3, 1), (3, 2), (3, 0), (3, 40), (7, 0), (1, 3), (2, -1)],
            supers: vec![3, 1, -1, 24],
            properties: vec![(-1, 5), (2, 0)],
        }];
        let b = f.build().unwrap();
        let t = disassemble(&b).unwrap();
        for s in [
            ".pool \"没用到\"",
            "\ncontext9 @0 \"x\"#2 ",
            "    .data raw(3, 40)",
            "    .data 5:i16",
            "const %1, \"x\"#2\n",
            "const %1, \"x\"[3]",
            "const %1, @-1",
            "jf .+1",
            "jmp L22",
            ".word 200",
            ".super L3 1 -1 L24",
            "L24:",
            ".property - @5",
            ".source 0:1 8:2",
        ] {
            assert!(t.contains(s), "{s}\n{t}");
        }
        // 写出了常量池、数据表的也能改字串：补在末尾。
        let edited = round(&t.replace("const %1, \"x\"#2\n", "const %1, \"译文\"#2\n"));
        assert!(edited.contains(".pool \"译文\"") && edited.contains("const %1, \"译文\"\n") && edited.contains("context9 @0 \"x\"#2"));
    }

    #[test]
    fn mistakes() {
        let head = ".tjs2 100\n.top @0\nfunction @0 \"a\"\n";
        for s in ["jmp L9", "frob %1", "cp %1", "cp %1, %2 %3", "const %1, \"a", "cp %99999, %1", "L1:\nL1:", "const %1, 300:i8", "const %1, \"\\u{110000}\""] {
            assert!(assemble(&format!("{head}{s}\n")).is_err(), "{s}");
        }
        assert!(assemble("ret").is_err() && assemble(".tjs2 99").is_err() && assemble("function @1 -").is_err());
        assert!(round(&format!("{head}ret ; done\n")).contains("ret"));
        assert!(OPS.len() == 128 && CODES.len() == 128 && op(127).unwrap().name == "debugger" && op(99).unwrap().name == "call");
    }
}
