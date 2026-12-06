//! 测试用：手工拼一个最小的 32 位 PE（一段代码、一段只读数据、一张导入表）。
//! 各引擎的单元测试拿它造“引擎 exe”，看 [`super::names`] 读得出写死的文件名。

/// 一个参数：字符串常量（`true` 是 UTF-16LE），或常数。
#[derive(Debug, Clone)]
pub enum Arg<'a> {
    Str(&'a str, bool),
    K(u32),
}

/// 调一次导入函数（stdcall，参数从左往右写，从右往左压）。
#[derive(Debug, Clone)]
pub struct Call<'a> {
    pub dll: &'a str,
    pub func: &'a str,
    pub args: Vec<Arg<'a>>,
}

impl<'a> Call<'a> {
    /// `CreateFileA` / `CreateFileW` 打开 `name`；`disposition` 3 是 `OPEN_EXISTING`（读），2 是 `CREATE_ALWAYS`（写）。
    #[must_use]
    pub fn open(name: &'a str, wide: bool, disposition: u32) -> Self {
        let func = if wide { "CreateFileW" } else { "CreateFileA" };
        let args = vec![Arg::Str(name, wide), Arg::K(0x8000_0000), Arg::K(1), Arg::K(0), Arg::K(disposition), Arg::K(0x80), Arg::K(0)];
        Call { dll: "KERNEL32.dll", func, args }
    }
}

const BASE: u32 = 0x40_0000;
const TEXT: u32 = 0x1000;
const RDATA: u32 = 0x2000;

fn align(v: usize, a: usize) -> usize {
    v.div_ceil(a) * a
}

/// 拼好的只读数据：字符串的地址、导入的 IAT 项。
struct Rdata {
    bytes: Vec<u8>,
    strings: Vec<u32>,
    slots: Vec<(String, u32)>,
    desc: usize,
    dlls: usize,
}

impl Rdata {
    fn slot(&self, func: &str) -> u32 {
        self.slots.iter().find(|x| x.0 == func).map_or(0, |x| x.1)
    }
}

fn rdata(strings: &[(&str, bool)], imports: &[(&str, &str)], extra: &[&[u8]]) -> Rdata {
    let mut rd: Vec<u8> = vec![0; 4];
    let mut at = Vec::new();
    for (s, wide) in strings {
        at.push(BASE + RDATA + rd.len() as u32);
        if *wide {
            for u in s.encode_utf16() {
                rd.extend(u.to_le_bytes());
            }
            rd.extend([0, 0]);
        } else {
            rd.extend(s.as_bytes());
            rd.push(0);
        }
        while !rd.len().is_multiple_of(4) {
            rd.push(0);
        }
    }
    for e in extra {
        rd.extend(*e);
        rd.push(0);
    }
    while !rd.len().is_multiple_of(4) {
        rd.push(0);
    }
    let mut dlls: Vec<(&str, Vec<&str>)> = Vec::new();
    for &(dll, func) in imports {
        match dlls.iter_mut().find(|d| d.0 == dll) {
            Some(d) if !d.1.contains(&func) => d.1.push(func),
            Some(_) => {}
            None => dlls.push((dll, vec![func])),
        }
    }
    let desc = rd.len();
    rd.resize(desc + 20 * (dlls.len() + 1), 0);
    let mut slots = Vec::new();
    for (k, (dll, funcs)) in dlls.iter().enumerate() {
        let ilt = rd.len();
        rd.resize(ilt + 4 * (funcs.len() + 1), 0);
        let iat = rd.len();
        rd.resize(iat + 4 * (funcs.len() + 1), 0);
        for (j, f) in funcs.iter().enumerate() {
            let hint = RDATA + rd.len() as u32;
            rd.extend([0, 0]);
            rd.extend(f.as_bytes());
            rd.push(0);
            if !rd.len().is_multiple_of(2) {
                rd.push(0);
            }
            rd[ilt + 4 * j..ilt + 4 * j + 4].copy_from_slice(&hint.to_le_bytes());
            rd[iat + 4 * j..iat + 4 * j + 4].copy_from_slice(&hint.to_le_bytes());
            slots.push(((*f).to_owned(), BASE + RDATA + (iat + 4 * j) as u32));
        }
        let name = RDATA + rd.len() as u32;
        rd.extend(dll.as_bytes());
        rd.push(0);
        let d = desc + 20 * k;
        rd[d..d + 4].copy_from_slice(&(RDATA + ilt as u32).to_le_bytes());
        rd[d + 12..d + 16].copy_from_slice(&name.to_le_bytes());
        rd[d + 16..d + 20].copy_from_slice(&(RDATA + iat as u32).to_le_bytes());
    }
    // 入口的指针（数据里指向代码的值：没有人直接调用的入口也当函数分析）。
    rd[0..4].copy_from_slice(&(BASE + TEXT).to_le_bytes());
    Rdata { bytes: rd, strings: at, slots, desc, dlls: dlls.len() }
}

fn image(mut code: Vec<u8>, rd: Rdata) -> Vec<u8> {
    let Rdata { bytes: mut rd, desc, dlls, .. } = rd;
    let (text_raw, rdata_raw) = (align(code.len(), 0x200), align(rd.len(), 0x200));
    let mut b = vec![0u8; 0x200];
    {
        let mut put = |at: usize, v: &[u8]| b[at..at + v.len()].copy_from_slice(v);
        put(0, b"MZ");
        put(0x3C, &0x40u32.to_le_bytes());
        put(0x40, b"PE\0\0");
        put(0x44, &0x14Cu16.to_le_bytes());
        put(0x46, &2u16.to_le_bytes());
        put(0x54, &0xE0u16.to_le_bytes());
        put(0x56, &0x0102u16.to_le_bytes());
        let o = 0x58;
        put(o, &0x10Bu16.to_le_bytes());
        put(o + 16, &TEXT.to_le_bytes());
        put(o + 28, &BASE.to_le_bytes());
        put(o + 32, &0x1000u32.to_le_bytes());
        put(o + 36, &0x200u32.to_le_bytes());
        put(o + 56, &(RDATA + align(rd.len(), 0x1000) as u32).to_le_bytes());
        put(o + 60, &0x200u32.to_le_bytes());
        put(o + 68, &2u16.to_le_bytes());
        put(o + 92, &16u32.to_le_bytes());
        put(o + 96 + 8, &(RDATA + desc as u32).to_le_bytes());
        put(o + 96 + 12, &(20 * (dlls as u32 + 1)).to_le_bytes());
    }
    let sec = |b: &mut Vec<u8>, at: usize, name: &[u8], va: u32, size: usize, raw: usize, flags: u32| {
        b[at..at + name.len()].copy_from_slice(name);
        b[at + 8..at + 12].copy_from_slice(&(size as u32).to_le_bytes());
        b[at + 12..at + 16].copy_from_slice(&va.to_le_bytes());
        b[at + 16..at + 20].copy_from_slice(&(align(size, 0x200) as u32).to_le_bytes());
        b[at + 20..at + 24].copy_from_slice(&(raw as u32).to_le_bytes());
        b[at + 36..at + 40].copy_from_slice(&flags.to_le_bytes());
    };
    sec(&mut b, 0x138, b".text", TEXT, code.len(), 0x200, 0x6000_0020);
    sec(&mut b, 0x160, b".rdata", RDATA, rd.len(), 0x200 + text_raw, 0x4000_0040);
    code.resize(text_raw, 0xCC);
    rd.resize(rdata_raw, 0);
    b.extend(code);
    b.extend(rd);
    b
}

fn push(code: &mut Vec<u8>, v: u32) {
    code.push(0x68);
    code.extend(v.to_le_bytes());
}

/// 拼出程序：代码依次做 `calls`，最后 `ret`；`extra` 原样放进只读数据（引擎的标志串之类）。
#[must_use]
pub fn exe(calls: &[Call<'_>], extra: &[&[u8]]) -> Vec<u8> {
    let strings: Vec<(&str, bool)> = calls.iter().flat_map(|c| &c.args).filter_map(|a| if let Arg::Str(s, w) = a { Some((*s, *w)) } else { None }).collect();
    let imports: Vec<(&str, &str)> = calls.iter().map(|c| (c.dll, c.func)).collect();
    let rd = rdata(&strings, &imports, extra);
    let mut code = Vec::new();
    let mut s = rd.strings.iter();
    for c in calls {
        let vals: Vec<u32> = c.args.iter().map(|a| if let Arg::K(k) = a { *k } else { s.next().copied().unwrap_or_default() }).collect();
        for v in vals.iter().rev() {
            push(&mut code, *v);
        }
        code.extend([0xFF, 0x15]);
        code.extend(rd.slot(c.func).to_le_bytes());
    }
    code.push(0xC3);
    image(code, rd)
}

/// 拼出程序：每个名字交给同一个包装函数（`open(name)`：`CreateFileA(name, GENERIC_READ, …, OPEN_EXISTING, …)`，
/// `ret 4`），看名字经过包装函数也找得到。
#[must_use]
pub fn exe_wrapped(names: &[&str], extra: &[&[u8]]) -> Vec<u8> {
    let strings: Vec<(&str, bool)> = names.iter().map(|n| (*n, false)).collect();
    let rd = rdata(&strings, &[("KERNEL32.dll", "CreateFileA")], extra);
    let mut code = Vec::new();
    // 入口：push 名字; call 包装（包装在入口之后，先占好位置再回填）。
    let mut fix = Vec::new();
    for &va in &rd.strings {
        push(&mut code, va);
        code.push(0xE8);
        fix.push(code.len());
        code.extend([0; 4]);
    }
    code.push(0xC3);
    while !code.len().is_multiple_of(16) {
        code.push(0xCC);
    }
    let wrapper = code.len();
    for v in [0, 0x80, 3, 0, 1, 0x8000_0000] {
        push(&mut code, v);
    }
    // push dword ptr [esp+1Ch]（压了 6 个之后的第一个参数）。
    code.extend([0xFF, 0x74, 0x24, 0x1C]);
    code.extend([0xFF, 0x15]);
    code.extend(rd.slot("CreateFileA").to_le_bytes());
    code.extend([0xC2, 0x04, 0x00]);
    for at in fix {
        let rel = (wrapper as i32) - (at as i32 + 4);
        code[at..at + 4].copy_from_slice(&rel.to_le_bytes());
    }
    image(code, rd)
}

/// 可执行节在文件里是空的程序（UPX、MPRESS 那样运行时才解压）。
#[must_use]
pub fn packed() -> Vec<u8> {
    let mut b = exe(&[Call::open("a.txt", false, 3)], &[]);
    // .text 的 SizeOfRawData 改成 0。
    b[0x138 + 16..0x138 + 20].copy_from_slice(&0u32.to_le_bytes());
    b
}

/// 拼出程序：入口先调一个函数（它调 `RaiseException`；`noreturn` 时后面紧跟 `int3`，不返回；否则 `ret`），
/// 再 `CreateFileA(name, …)`。不返回的函数之后的代码走不到，名字不算。
#[must_use]
pub fn exe_after_call(name: &str, noreturn: bool) -> Vec<u8> {
    let rd = rdata(&[(name, false)], &[("KERNEL32.dll", "RaiseException"), ("KERNEL32.dll", "CreateFileA")], &[]);
    let mut code = Vec::new();
    code.push(0xE8);
    let fix = code.len();
    code.extend([0; 4]);
    for v in [0, 0x80, 3, 0, 1, 0x8000_0000, rd.strings[0]] {
        push(&mut code, v);
    }
    code.extend([0xFF, 0x15]);
    code.extend(rd.slot("CreateFileA").to_le_bytes());
    code.push(0xC3);
    while !code.len().is_multiple_of(16) {
        code.push(0xCC);
    }
    let thrower = code.len();
    for v in [0, 0, 0, 0xE06D_7363] {
        push(&mut code, v);
    }
    code.extend([0xFF, 0x15]);
    code.extend(rd.slot("RaiseException").to_le_bytes());
    code.push(if noreturn { 0xCC } else { 0xC3 });
    let rel = (thrower as i32) - (fix as i32 + 4);
    code[fix..fix + 4].copy_from_slice(&rel.to_le_bytes());
    image(code, rd)
}
