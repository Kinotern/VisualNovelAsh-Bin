//! YSTB 脚本（`ysbin\yst%05d.ybn`）的二进制层。
//!
//! ```text
//! 头 32 字节：'YSTB'  u32 版本  u32 指令数  u32 四段长度（指令 / 参数 / 数据 / 行号）  u32 保留
//! 指令：u8 命令  u8 参数个数  u16 标志
//! 参数：u16 形参序号  u8 值类型  u8 赋值运算  u32 长度  u32 偏移（在数据段里）
//! 行号：每条指令一个 u32（源文件里的行）
//! ```
//!
//! 四段各自从头用 4 字节密钥循环异或；密钥 = 产品名的 CRC32，高字节在前。
//! 依据：555 版 exe 0x450A1D（读脚本）、0x468A6C（密钥）、0x421A49（取参数）；494 版 0x452299、0x46327C；482 版 0x450724、0x461528。

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::{self, Codepage};

use crate::asm;
use crate::io::{Reader, crc32, hex, u32_at};
use crate::tables::Commands;

pub const MAGIC: &[u8; 4] = b"YSTB";
const HEADER: usize = 32;

/// 脚本的 4 字节密钥。
pub type Key = [u8; 4];

/// 一条指令。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inst {
    pub op: u8,
    pub argc: u8,
    pub flags: u16,
}

/// 一个参数（12 字节）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Arg {
    /// 形参序号（命令表里第几个参数；RETURNCODE 的会超过 255）。
    pub id: u16,
    /// 值类型：1 整数、2 浮点、3 字符串（0x4683F8 按它选求值函数）。
    pub ty: u8,
    /// LET 的赋值运算等。
    pub oper: u8,
    pub len: u32,
    pub off: u32,
}

impl Arg {
    pub fn from_bytes(a: &[u8; 12]) -> Self {
        Self {
            id: u16::from_le_bytes([a[0], a[1]]),
            ty: a[2],
            oper: a[3],
            len: u32::from_le_bytes([a[4], a[5], a[6], a[7]]),
            off: u32::from_le_bytes([a[8], a[9], a[10], a[11]]),
        }
    }
}

/// 一个脚本。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Script {
    pub version: u32,
    pub reserved: u32,
    pub insts: Vec<Inst>,
    pub args: Vec<Arg>,
    pub data: Vec<u8>,
    pub lines: Vec<u32>,
}

/// 四段的范围（查过长度都匹配）。
fn sections(b: &[u8]) -> Result<[std::ops::Range<usize>; 4]> {
    ensure!(b.get(..4) == Some(MAGIC), "{}", tr!("不是 YSTB 脚本", "not a YSTB script"));
    let mut r = Reader::new(b);
    r.take(8)?;
    let count = r.size()?;
    let mut at = HEADER;
    let mut out: [std::ops::Range<usize>; 4] = Default::default();
    for s in &mut out {
        let end = at.checked_add(r.size()?).filter(|&e| e <= b.len()).context(tr!("脚本的段超出了文件", "a script section runs past the file"))?;
        *s = at..end;
        at = end;
    }
    ensure!(at == b.len(), "{}", tr!("脚本各段加起来不是整个文件", "script sections do not cover the file"));
    let [code, args, _, lines] = &out;
    ensure!(
        code.len() == count * 4 && lines.len() == count * 4 && args.len().is_multiple_of(12),
        "{}",
        tr!("脚本的指令 / 参数 / 行号个数不匹配", "script instruction / argument / line counts disagree")
    );
    Ok(out)
}

/// 各段循环异或（加密、解密是同一个操作）。
fn crypt(b: &mut [u8], key: Key) -> Result<()> {
    for s in sections(b)? {
        for (v, k) in b.get_mut(s).unwrap_or_default().iter_mut().zip(key.iter().cycle()) {
            *v ^= k;
        }
    }
    Ok(())
}

/// 是不是 YSTB（只看头）。
pub fn is_ystb(b: &[u8]) -> bool {
    b.get(..4) == Some(MAGIC)
}

impl Script {
    pub fn parse(raw: &[u8], key: Key) -> Result<Self> {
        let [code, args, data, lines] = sections(raw)?;
        let mut b = raw.to_vec();
        crypt(&mut b, key)?;
        let part = |s: std::ops::Range<usize>| b.get(s).unwrap_or_default();
        let insts: Vec<Inst> = part(code).as_chunks::<4>().0.iter().map(|c| Inst { op: c[0], argc: c[1], flags: u16::from_le_bytes([c[2], c[3]]) }).collect();
        let args: Vec<Arg> = part(args).as_chunks::<12>().0.iter().map(Arg::from_bytes).collect();
        let want: usize = insts.iter().map(|i| usize::from(i.argc)).sum();
        ensure!(want == args.len(), "{}", tr!("脚本密钥不对（参数个数不匹配）", "wrong script key (argument counts disagree)"));
        Ok(Self {
            version: u32_at(raw, 4).context(tr!("脚本的头不完整", "truncated script header"))?,
            reserved: u32_at(raw, 28).context(tr!("脚本的头不完整", "truncated script header"))?,
            insts,
            args,
            data: part(data).to_vec(),
            lines: part(lines).as_chunks::<4>().0.iter().map(|v| u32::from_le_bytes(*v)).collect(),
        })
    }

    pub fn build(&self, key: Key) -> Result<Vec<u8>> {
        ensure!(self.lines.len() == self.insts.len(), "{}", tr!("行号和指令个数不同", "line and instruction counts differ"));
        let want: usize = self.insts.iter().map(|i| usize::from(i.argc)).sum();
        ensure!(want == self.args.len(), "{}", tr!("参数个数不匹配", "argument counts disagree"));
        let mut out = MAGIC.to_vec();
        let put = |out: &mut Vec<u8>, v: usize| -> Result<()> {
            out.extend(u32::try_from(v)?.to_le_bytes());
            Ok(())
        };
        out.extend(self.version.to_le_bytes());
        put(&mut out, self.insts.len())?;
        for n in [self.insts.len() * 4, self.args.len() * 12, self.data.len(), self.lines.len() * 4] {
            put(&mut out, n)?;
        }
        out.extend(self.reserved.to_le_bytes());
        for i in &self.insts {
            out.extend([i.op, i.argc]);
            out.extend(i.flags.to_le_bytes());
        }
        for a in &self.args {
            out.extend(a.id.to_le_bytes());
            out.extend([a.ty, a.oper]);
            out.extend(a.len.to_le_bytes());
            out.extend(a.off.to_le_bytes());
        }
        out.extend(&self.data);
        self.lines.iter().for_each(|l| out.extend(l.to_le_bytes()));
        crypt(&mut out, key)?;
        Ok(out)
    }

    /// 每条指令和它的参数（连同第一个参数的序号）。
    pub fn each(&self) -> impl Iterator<Item = (usize, &Inst, usize, &[Arg])> {
        let mut at = 0usize;
        self.insts.iter().enumerate().map(move |(i, inst)| {
            let first = at;
            at += usize::from(inst.argc);
            (i, inst, first, self.args.get(first..at).unwrap_or_default())
        })
    }

    /// 参数的数据（长度、偏移越界时是 None）。
    pub fn value(&self, a: &Arg) -> Option<&[u8]> {
        let start = a.off as usize;
        self.data.get(start..start.checked_add(a.len as usize)?)
    }
}

/// 用这个密钥解出来的脚本对不对：命令都在命令表里（`commands` 个），参数个数匹配，有数据的参数都在数据段里。
fn parse_and_fit(b: &[u8], key: Key, commands: &Commands) -> Option<Script> {
    let s = Script::parse(b, key).ok()?;
    let ok = s.each().all(|(_, i, _, args)| {
        let Some(name) = commands.name(i.op) else { return false };
        args.iter().enumerate().all(|(n, a)| !asm::has_data(name, n, a) || s.value(a).is_some())
    });
    ok.then_some(s)
}

#[cfg(test)]
fn fits(b: &[u8], key: Key, commands: &Commands) -> bool {
    parse_and_fit(b, key, commands).is_some()
}

/// 密钥对全部脚本都成立（并行核对）。
#[cfg(test)]
pub fn verify(scripts: &[&[u8]], key: Key, commands: &Commands) -> bool {
    use rayon::prelude::*;
    scripts.par_iter().all(|b| fits(b, key, commands))
}

/// 并行核对并解出全部脚本（一次并行解析同时完成密钥校验与脚本解包，避免重复解密解析）。
pub fn verify_and_parse(scripts: &[(u32, Vec<u8>)], key: Key, commands: &Commands) -> Option<Vec<(u32, Script)>> {
    use rayon::prelude::*;
    scripts.par_iter().map(|(id, b)| parse_and_fit(b, key, commands).map(|s| (*id, s))).collect()
}

/// 从脚本里直接读出密钥：编译器从头排数据，第一个参数的偏移字段总是 0，密文就是密钥本身（参数段每 12 字节一个，偏移正好在密钥的周期上）。
/// 每个脚本读出来的都要一样。
fn known_plaintext(scripts: &[&[u8]]) -> Result<Key> {
    let mut found: Option<Key> = None;
    for b in scripts {
        let [_, args, _, _] = sections(b)?;
        let Some(k) = b.get(args).and_then(|a| a.get(8..12)).and_then(|k| Key::try_from(k).ok()) else { continue };
        ensure!(
            found.is_none_or(|f| f == k),
            "{}",
            tr!(
                "无法读取脚本密钥（脚本被改过）：用 --product 写明产品名",
                "cannot read the script key (the scripts were modified); give the product name with --product"
            )
        );
        found = Some(k);
    }
    found.context(tr!("没有能用来读密钥的脚本", "no script to read the key from"))
}

/// 脚本的密钥：指定的产品名 > 引擎 exe 里的产品名 > 从脚本里读（exe 压缩过、读不出产品名时）。都要用全部脚本核对。
#[cfg(test)]
pub fn find_key(scripts: &[&[u8]], commands: &Commands, given: Option<&[u8]>, products: &[(String, Vec<u8>)]) -> Result<Key> {
    let check = |key: Key, what: &str| -> Result<Key> {
        ensure!(verify(scripts, key, commands), "{}", trf!("脚本密钥 {}（{what}）不匹配脚本", "script key {} ({what}) does not fit the scripts", hex(&key)));
        Ok(key)
    };
    if let Some(name) = given {
        return check(key_of_product(name), &trf!("产品名“{}”", "product name \"{}\"", name_text(name)));
    }
    if products.is_empty() {
        return check(known_plaintext(scripts)?, tr!("从脚本里读出来的", "read from the scripts"));
    }
    let mut keys: Vec<Key> = products.iter().map(|p| key_of_product(&p.1)).collect();
    keys.sort_unstable();
    keys.dedup();
    let names = || products.iter().map(|(f, n)| format!("{f}: {}", name_text(n))).collect::<Vec<_>>().join(tr!("，", ", "));
    match keys.iter().filter(|k| verify(scripts, **k, commands)).collect::<Vec<_>>().as_slice() {
        [one] => Ok(**one),
        [] => bail!(
            "{}",
            trf!(
                "exe 里的产品名（{}）算出的密钥不匹配脚本：用 --product 写明产品名",
                "the keys of the product names in the executables ({}) do not fit the scripts; give the product name with --product",
                names()
            )
        ),
        _ => bail!("{}", trf!("exe 里有几个产品名都匹配（{}）：用 --product 写明产品名", "several product names fit ({}); give one with --product", names())),
    }
}

/// 验证脚本密钥并返回并行解好的全部脚本（按指定产品名 > 引擎 exe 产品名 > `YS_BIN/#148` 授权密钥 > 脚本明文推导的顺序核对）。
pub fn find_key_and_parse_with_license(
    scripts: &[(u32, Vec<u8>)], commands: &Commands, given: Option<&[u8]>, products: &[(String, Vec<u8>)], license_keys: &[(String, Key)],
) -> Result<(Key, Vec<(u32, Script)>)> {
    let check = |key: Key, what: &str| -> Result<(Key, Vec<(u32, Script)>)> {
        let parsed = verify_and_parse(scripts, key, commands)
            .with_context(|| trf!("脚本密钥 {}（{what}）不匹配脚本", "script key {} ({what}) does not fit the scripts", hex(&key)))?;
        Ok((key, parsed))
    };
    if let Some(name) = given {
        return check(key_of_product(name), &trf!("产品名“{}”", "product name \"{}\"", name_text(name)));
    }
    if products.is_empty() && license_keys.is_empty() {
        let refs: Vec<&[u8]> = scripts.iter().map(|s| s.1.as_slice()).collect();
        return check(known_plaintext(&refs)?, tr!("从脚本里读出来的", "read from the scripts"));
    }
    let mut keys: Vec<Key> = products.iter().map(|p| key_of_product(&p.1)).chain(license_keys.iter().map(|(_, k)| *k)).collect();
    keys.sort_unstable();
    keys.dedup();
    let names = || {
        products
            .iter()
            .map(|(f, n)| format!("{f}: {}", name_text(n)))
            .chain(license_keys.iter().map(|(f, k)| format!("{f} (YS_BIN/#148): {}", hex(k))))
            .collect::<Vec<_>>()
            .join(tr!("，", ", "))
    };
    let mut matched: Option<(Key, Vec<(u32, Script)>)> = None;
    for k in keys {
        if let Some(parsed) = verify_and_parse(scripts, k, commands) {
            if matched.is_some() {
                bail!(
                    "{}",
                    trf!("exe 里有几个密钥候选都匹配（{}）：用 --product 写明产品名", "several exe key candidates fit ({}); give one with --product", names())
                );
            }
            matched = Some((k, parsed));
        }
    }
    matched.with_context(|| {
        trf!(
            "exe 里的产品名 / 授权资源（{}）算出的密钥不匹配脚本：用 --product 写明产品名",
            "the keys from executable product names / license resources ({}) do not fit the scripts; give the product name with --product",
            names()
        )
    })
}

/// 产品名的文字（显示用）。
pub fn name_text(name: &[u8]) -> String {
    encoding::decode(name, Codepage::Cp932)
}

/// 产品名 → 密钥（0x468A6C）。
pub fn key_of_product(name: &[u8]) -> Key {
    crc32(name).to_be_bytes()
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn sample() -> Script {
        let insts = vec![Inst { op: 44, argc: 2, flags: 0 }, Inst { op: 106, argc: 1, flags: 0 }, Inst { op: 79, argc: 0, flags: 0 }];
        let args =
            vec![Arg { id: 0, ty: 3, oper: 0, len: 4, off: 0 }, Arg { id: 1, ty: 1, oper: 0, len: 4, off: 4 }, Arg { id: 0, ty: 0, oper: 0, len: 2, off: 8 }];
        Script { version: 555, reserved: 0, insts, args, data: b"M\x02\0\"\x42\x01\0\x05\x82\xa0"[..10].to_vec(), lines: vec![3, 4, 9] }
    }

    #[test]
    fn round_trip_and_key() {
        let key = key_of_product(b"some product");
        let raw = sample().build(key).unwrap();
        assert_eq!(Script::parse(&raw, key).unwrap(), sample());
        assert_eq!(Script::parse(&raw, key).unwrap().build(key).unwrap(), raw);
        let mut wrong = key;
        wrong[1] ^= 1;
        assert!(Script::parse(&raw, wrong).is_err());
    }

    #[test]
    fn keys_are_taken_from_products_and_checked() {
        let commands = asm::tests::commands();
        let key = key_of_product(b"some product");
        let s = asm::assemble(asm::tests::TEXT, &commands).unwrap().script;
        let raw = s.build(key).unwrap();
        let list = [raw.as_slice()];
        let exe = |n: &[u8]| ("a.exe".to_owned(), n.to_vec());
        let find = |given: Option<&[u8]>, exes: &[(String, Vec<u8>)]| find_key(&list, &commands, given, exes);
        assert_eq!(find(Some(b"some product"), &[]).unwrap(), key);
        assert_eq!(find(None, &[exe(b"other"), exe(b"some product")]).unwrap(), key);
        // exe 读不出来：从脚本里读。
        assert_eq!(find(None, &[]).unwrap(), key);
        assert!(find(Some(b"other"), &[]).is_err() && find(None, &[exe(b"other")]).is_err());
        // 脚本的第一个参数被挪到了别处：读不出来就报错。
        let mut moved = s;
        moved.args[0].off = 3;
        let raw = moved.build(key).unwrap();
        assert!(find_key(&[&raw], &commands, None, &[]).is_err());
        assert_eq!(find_key(&[&raw], &commands, Some(b"some product"), &[]).unwrap(), key);
    }
}
