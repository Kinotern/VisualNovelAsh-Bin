//! KCS 宿主调用（`native 编号`）：编号 → 作用名，以及从游戏 exe 里导出宿主函数表。
//!
//! 引擎按编号到 exe 里的函数地址表取函数（0x2B 指令的处理函数读 VM 的 +0x38）：普通脚本、动作脚本（`mot` 类别）、
//! 粒子脚本（`ptcl` 类别）各一张，粒子还有新旧两张（程序版本 2.0 用后面一张）。表里只有地址，没有名字，以空指针结束。
//! 作用名（`natives.toml`）是按 KatzeSystem2 对 2.6.1.90 的核对起的，不是原名，也没有对着每个 exe 的函数核对过：
//! 只用在反汇编注释和导出的 natives.toml 里，参数字节数和记录对不上的另外标明；不参与回编。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail, ensure};

/// 宿主函数表的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Table {
    Ordinary,
    Motion,
    Particle,
}

impl Table {
    pub const ALL: [Table; 3] = [Table::Ordinary, Table::Motion, Table::Particle];

    /// 按脚本所在的类别认：`kcs` 普通、`mot` 动作、`ptcl` 粒子（引擎取脚本时写死的类别名，原版 cs2.exe `0x420251` / `0x4824CC` / `0x472D65`
    /// 等处）。别的类别里的不知道用哪张，是 None。
    pub fn for_category(cat: &str) -> Option<Self> {
        match cat.to_ascii_lowercase().as_str() {
            "kcs" => Some(Table::Ordinary),
            "mot" => Some(Table::Motion),
            "ptcl" => Some(Table::Particle),
            _ => None,
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Table::Ordinary => "ordinary",
            Table::Motion => "motion",
            Table::Particle => "particle",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Table::Ordinary => tr!("普通脚本", "ordinary scripts"),
            Table::Motion => tr!("动作脚本（mot 类别）", "motion scripts (mot category)"),
            Table::Particle => tr!("粒子脚本（ptcl 类别）", "particle scripts (ptcl category)"),
        }
    }
}

/// 一个编号的记录：作用名（中英双语）与已知的参数字节数（空 = 没统计到调用）。
#[derive(Debug, Clone)]
pub struct Known {
    pub name: String,
    pub en: String,
    pub args: Vec<u32>,
}

impl Known {
    pub fn shown(&self) -> &str {
        if vnab_core::i18n::zh() { &self.name } else { &self.en }
    }
}

type Names = HashMap<(Table, u32), Known>;

fn parse_names(src: &str) -> Result<Names> {
    let doc: toml::Table = toml::from_str(src)?;
    let mut out = HashMap::new();
    for t in Table::ALL {
        let entries = doc.get(t.key()).and_then(toml::Value::as_table).with_context(|| t.key())?;
        for (id, v) in entries {
            let at = || format!("{}.{id}", t.key());
            let v = v.as_table().with_context(at)?;
            let name = v.get("name").and_then(toml::Value::as_str).with_context(at)?.to_owned();
            let en = match v.get("en") {
                Some(e) => e.as_str().with_context(at)?.to_owned(),
                None => name.clone(),
            };
            let args = match v.get("args") {
                None => Vec::new(),
                Some(a) => {
                    a.as_array().with_context(at)?.iter().map(|x| x.as_integer().and_then(|x| u32::try_from(x).ok()).with_context(at)).collect::<Result<_>>()?
                }
            };
            out.insert((t, id.parse::<u32>().with_context(at)?), Known { name, en, args });
        }
    }
    Ok(out)
}

/// 内置的作用名（编译进来的，写坏了单元测试会报）。
fn names() -> Result<&'static Names> {
    static T: OnceLock<Result<Names, String>> = OnceLock::new();
    match T.get_or_init(|| parse_names(include_str!("natives.toml")).map_err(|e| format!("{e:#}"))) {
        Ok(n) => Ok(n),
        Err(e) => bail!("natives.toml: {e}"),
    }
}

/// 一个编号的作用名，和本游戏用到的参数字节数比对的结果。
pub enum Label<'a> {
    /// 用到的参数字节数都在记录里。
    Name(&'a str),
    /// 记录里没有参数字节数，没法比对。
    Unchecked(&'a str),
    /// 参数字节数不匹配：引擎版本不同，这个编号的接口可能变过。
    Differs {
        name: &'a str,
        expected: &'a [u32],
    },
    Unknown,
}

/// `args`：这个编号在本游戏里的参数字节数（全部），要都匹配才算。
pub fn label(t: Table, id: u32, args: &[u32]) -> Result<Label<'static>> {
    Ok(match names()?.get(&(t, id)) {
        None => Label::Unknown,
        Some(k) if k.args.is_empty() || args.is_empty() => Label::Unchecked(k.shown()),
        Some(k) if args.iter().all(|a| k.args.contains(a)) => Label::Name(k.shown()),
        Some(k) => Label::Differs { name: k.shown(), expected: &k.args },
    })
}

// ---------------------------------------------------------------- exe 里的表

/// 从 exe 里找到的一张表：起始地址（虚拟地址）与每项的函数地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExeTable {
    pub table: Table,
    /// 粒子表有新旧两张：新的那张是程序版本 `2.0` 的脚本用的（旧表为 None）。
    pub variant: Option<&'static str>,
    pub address: u32,
    pub entries: Vec<u32>,
}

struct Section {
    va: u32,
    size: u32,
    raw: u32,
    raw_size: u32,
    exec: bool,
}

struct Pe<'a> {
    b: &'a [u8],
    base: u32,
    sections: Vec<Section>,
}

impl<'a> Pe<'a> {
    fn parse(b: &'a [u8]) -> Result<Self> {
        let u16_at = |o: usize| crate::io::u16_at(b, o).context(tr!("PE 结构不完整", "truncated PE structure"));
        let u32_at = |o: usize| crate::io::u32_at(b, o).context(tr!("PE 结构不完整", "truncated PE structure"));
        ensure!(b.starts_with(b"MZ"), "{}", tr!("不是 exe（缺少 MZ）", "not an exe (missing MZ)"));
        let pe = u32_at(0x3C)? as usize;
        ensure!(b.get(pe..pe + 4) == Some(b"PE\0\0"), "{}", tr!("不是 PE 文件", "not a PE file"));
        let n = usize::from(u16_at(pe + 6)?);
        let opt = usize::from(u16_at(pe + 20)?);
        ensure!(u16_at(pe + 24)? == 0x10B, "{}", tr!("只支持 32 位 exe", "only 32-bit executables are supported"));
        let base = u32_at(pe + 24 + 28)?;
        let mut sections = Vec::new();
        for i in 0..n {
            let o = pe + 24 + opt + 40 * i;
            sections.push(Section {
                size: u32_at(o + 8)?,
                va: u32_at(o + 12)?,
                raw_size: u32_at(o + 16)?,
                raw: u32_at(o + 20)?,
                exec: u32_at(o + 36)? & 0x2000_0000 != 0,
            });
        }
        Ok(Self { b, base, sections })
    }

    fn is_code(&self, va: u32) -> bool {
        let r = va.wrapping_sub(self.base);
        self.sections.iter().any(|s| s.exec && r >= s.va && r - s.va < s.size)
    }

    /// 数据段里一个虚拟地址处的 4 字节。
    fn data_u32(&self, va: u32) -> Option<u32> {
        let r = va.wrapping_sub(self.base);
        let s = self.sections.iter().find(|s| !s.exec && r >= s.va && r - s.va < s.raw_size)?;
        crate::io::u32_at(self.b, (s.raw + (r - s.va)) as usize)
    }

    /// 从 `va` 起的代码地址，到第一个空指针为止；中间有不是代码地址的不是表。
    fn pointers(&self, va: u32) -> Option<Vec<u32>> {
        let mut out = Vec::new();
        loop {
            match self.data_u32(va.checked_add(4 * out.len() as u32)?)? {
                0 => return (!out.is_empty()).then_some(out),
                v if self.is_code(v) => out.push(v),
                _ => return None,
            }
        }
    }
}

/// 找出 exe 里的宿主函数表。依据是引擎装载脚本时的写法（原版 cs2.exe）：
///
/// * 把表的地址写进 VM 的 +0x38：`mov dword ptr [reg+38h], 表`（0x4536D9、0x4595A2、0x4595B7、0x5AB7BF）；表以空指针结束；
/// * 粒子脚本按程序版本选：`cmp 版本, 20000h` + 条件跳转，两边各写一张（0x459592）；
/// * 动作脚本先数一遍表有几项：`mov eax, 表` 再逐项比 0（0x5AB714）；
/// * 剩下的一张是普通脚本的。
///
/// 正好匹配这四张才给，否则报错。
pub fn exe_tables(exe: &[u8]) -> Result<Vec<ExeTable>> {
    let pe = Pe::parse(exe)?;
    // (指令的文件位置, 表地址, 表)
    let mut stores: Vec<(usize, u32, Vec<u32>)> = Vec::new();
    let mut versions: Vec<usize> = Vec::new();
    let mut counted: Vec<u32> = Vec::new();
    for s in pe.sections.iter().filter(|s| s.exec) {
        let from = s.raw as usize;
        let to = (from + s.raw_size as usize).min(exe.len());
        for at in from..to {
            let u = |o: usize| crate::io::u32_at(exe, at + o);
            match &exe[at..to.min(at + 3)] {
                // mov dword ptr [reg+38h], imm32（reg = esp 时另有一个字节，不是这种）
                [0xC7, modrm, 0x38] if (0x40..=0x47).contains(modrm) && *modrm != 0x44 => {
                    if let Some(va) = u(3)
                        && !pe.is_code(va)
                        && let Some(p) = pe.pointers(va)
                    {
                        stores.push((at, va, p));
                    }
                }
                // cmp reg, 20000h
                [0x81, 0xF8..=0xFF, _] if u(2) == Some(0x2_0000) => versions.push(at + 6),
                [0x3D, _, _] if u(1) == Some(0x2_0000) => versions.push(at + 5),
                // mov eax, imm32
                [0xB8, _, _] => counted.extend(u(1)),
                _ => {}
            }
        }
    }
    let mut out = Vec::new();
    // 粒子：比较之后的条件跳转，跳过去的一边和不跳的一边各有一条写表。
    let mut particle: Vec<(u32, u32)> = Vec::new();
    for at in versions {
        let (Some(&jcc), Some(&rel)) = (exe.get(at), exe.get(at + 1)) else { continue };
        if !matches!(jcc, 0x74 | 0x75) {
            continue;
        }
        let next = at + 2;
        let Some(target) = next.checked_add_signed(isize::from(rel as i8)).filter(|&t| t > next) else { continue };
        let first = |from: usize, to: usize| stores.iter().find(|s| s.0 >= from && s.0 < to).map(|s| s.1);
        // 跳转目标处的写表紧跟在目标后面（先取一次 VM 指针）。
        if let (Some(a), Some(b)) = (first(next, target), first(target, target + 16)) {
            particle.push(if jcc == 0x74 { (a, b) } else { (b, a) });
        }
    }
    let missing = || tr!("exe 里宿主函数表的写法和已知的引擎不同，无法识别", "the exe sets up its host function tables differently from the known engine");
    let [(old, new)] = particle.as_slice() else { bail!("{}", missing()) };
    let mut rest: Vec<u32> = stores.iter().map(|s| s.1).filter(|a| a != old && a != new).collect();
    rest.sort_unstable();
    rest.dedup();
    let (motion, ordinary): (Vec<u32>, Vec<u32>) = rest.into_iter().partition(|a| counted.contains(a));
    let ([motion], [ordinary]) = (motion.as_slice(), ordinary.as_slice()) else { bail!("{}", missing()) };
    for (table, variant, address) in
        [(Table::Ordinary, None, *ordinary), (Table::Particle, None, *old), (Table::Particle, Some("2.0"), *new), (Table::Motion, None, *motion)]
    {
        let entries = pe.pointers(address).with_context(missing)?;
        out.push(ExeTable { table, variant, address, entries });
    }
    Ok(out)
}

/// 游戏目录里的引擎 exe：引用剧本签名 `CatScene` 的（和识别引擎的依据相同），按名字排序。
pub fn engine_exes(root: &Path) -> Result<Vec<(PathBuf, Vec<u8>)>> {
    let mut out = Vec::new();
    for p in crate::int::game_exes(root)? {
        let b = crate::fsx::read(&p)?;
        if b.windows(8).any(|w| w == b"CatScene") {
            out.push((p, b));
        }
    }
    Ok(out)
}

/// 每个引擎 exe 的宿主函数表（认不出来的给原因）。
pub fn game_tables(root: &Path) -> Result<Vec<(PathBuf, Result<Vec<ExeTable>>)>> {
    Ok(engine_exes(root)?.into_iter().map(|(p, b)| (p, exe_tables(&b))).collect())
}

/// 核对游戏引擎 exe 的普通脚本宿主函数表是否覆盖指定 `native` 编号：
/// 存在引擎 exe 时要求至少能识别其宿主表且表长大于 `id`，防止引擎版本变更导致编号越界或静默误判；
/// 目录下没有引擎 exe（如独立样本测试）时跳过。
pub fn verify_ordinary_id(root: &Path, id: u32, purpose: &str) -> Result<()> {
    let exes = engine_exes(root)?;
    if exes.is_empty() {
        return Ok(());
    }
    let mut verified = false;
    let mut last_err = None;
    for (p, b) in exes {
        match exe_tables(&b) {
            Ok(tables) => {
                let ord = tables
                    .iter()
                    .find(|t| t.table == Table::Ordinary)
                    .with_context(|| trf!("{} 缺少普通脚本宿主函数表", "{} has no ordinary host function table", p.display()))?;
                ensure!(
                    (id as usize) < ord.entries.len(),
                    "{}",
                    trf!(
                        "{} 的普通脚本宿主表只有 {} 项，无法核对 native {id}（{purpose}），此引擎版本未核对",
                        "{}: ordinary host table has only {} entries; cannot verify native {id} ({purpose}) for this engine version",
                        p.display(),
                        ord.entries.len()
                    )
                );
                verified = true;
            }
            Err(e) => last_err = Some((p, e)),
        }
    }
    if !verified && let Some((p, e)) = last_err {
        return Err(e).with_context(|| {
            trf!(
                "无法从 {} 核对 native {id}（{purpose}），此引擎版本未核对",
                "cannot verify native {id} ({purpose}) from {}; this engine version is unverified",
                p.display()
            )
        });
    }
    Ok(())
}

/// 同一张表里共用一个函数的编号分组：编号 → 第一个用同一函数的编号（自己是第一个时为 None）。
pub fn aliases(entries: &[u32]) -> BTreeMap<usize, usize> {
    let mut first: HashMap<u32, usize> = HashMap::new();
    let mut out = BTreeMap::new();
    for (i, &f) in entries.iter().enumerate() {
        match first.get(&f) {
            Some(&j) => {
                out.insert(i, j);
            }
            None => {
                first.insert(f, i);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_load() {
        vnab_core::i18n::with_zh(true, || {
            assert!(matches!(label(Table::Ordinary, 13, &[8]).unwrap(), Label::Name("复制字符串")));
        });
        vnab_core::i18n::with_zh(false, || {
            assert!(matches!(label(Table::Ordinary, 13, &[8]).unwrap(), Label::Name("copy string")));
        });
        assert!(matches!(label(Table::Ordinary, 13, &[8, 12]).unwrap(), Label::Differs { .. }), "有一种不匹配就算不同");
        assert!(matches!(label(Table::Ordinary, 385, &[16]).unwrap(), Label::Differs { .. }));
        assert!(matches!(label(Table::Ordinary, 0, &[0]).unwrap(), Label::Unchecked(_)));
        assert!(matches!(label(Table::Motion, 1, &[4]).unwrap(), Label::Name("sin")));
        assert!(matches!(label(Table::Ordinary, 100_000, &[0]).unwrap(), Label::Unknown));
        assert_eq!(Table::for_category("MOT"), Some(Table::Motion));
        assert_eq!(Table::for_category("ptcl"), Some(Table::Particle));
        assert_eq!(Table::for_category("kcs"), Some(Table::Ordinary));
        assert_eq!(Table::for_category("update01"), None);
        assert!(parse_names("[ordinary]\n1 = { args = [4] }\n[motion]\n[particle]\n").is_err());
    }

    /// 一个小 PE：.text 里是四条写表，.data 里是四张表。
    fn small_pe(particle_jcc: u8) -> Vec<u8> {
        let (text, data) = (0x1000u32, 0x2000u32);
        let va = |t: u32| 0x40_0000 + data + t;
        let store = |t: u32| [&[0xC7u8, 0x40, 0x38][..], &va(t).to_le_bytes()].concat();
        let mut code = store(0x00); // 普通
        code.extend([0x81, 0xF9, 0, 0, 2, 0, particle_jcc, 9]); // cmp ecx, 20000h；跳过下面 9 字节
        code.extend(store(0x20));
        code.extend([0xEB, 0x07]);
        code.extend(store(0x40));
        code.extend([0xB8]);
        code.extend(va(0x60).to_le_bytes()); // mov eax, 动作表
        code.extend(store(0x60));
        code.resize(0x200, 0x90);
        let mut tables = vec![0u8; 0x200];
        for (t, n) in [(0x00usize, 3u32), (0x20, 1), (0x40, 2), (0x60, 1)] {
            for i in 0..n as usize {
                tables[t + 4 * i..t + 4 * i + 4].copy_from_slice(&(0x40_0000 + text + 0x10 * i as u32).to_le_bytes());
            }
        }
        let mut b = vec![0u8; 0x400];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x80u32.to_le_bytes());
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b[0x86..0x88].copy_from_slice(&2u16.to_le_bytes());
        b[0x94..0x96].copy_from_slice(&0xE0u16.to_le_bytes());
        b[0x98..0x9A].copy_from_slice(&0x10Bu16.to_le_bytes());
        b[0x98 + 28..0x98 + 32].copy_from_slice(&0x40_0000u32.to_le_bytes());
        for (i, (rva, raw, ch)) in [(text, 0x400u32, 0x6000_0020u32), (data, 0x600, 0xC000_0040)].into_iter().enumerate() {
            let o = 0x98 + 0xE0 + 40 * i;
            for (k, v) in [(8, 0x200), (12, rva), (16, 0x200), (20, raw), (36, ch)] {
                b[o + k..o + k + 4].copy_from_slice(&v.to_le_bytes());
            }
        }
        b.extend(code);
        b.extend(tables);
        b
    }

    #[test]
    fn tables_come_from_the_code() {
        let t = exe_tables(&small_pe(0x74)).unwrap();
        let got: Vec<_> = t.iter().map(|x| (x.table, x.variant, x.address - 0x40_2000, x.entries.len())).collect();
        assert_eq!(
            got,
            [(Table::Ordinary, None, 0, 3), (Table::Particle, None, 0x20, 1), (Table::Particle, Some("2.0"), 0x40, 2), (Table::Motion, None, 0x60, 1)]
        );
        // 条件反过来：两张粒子表对调。
        let t = exe_tables(&small_pe(0x75)).unwrap();
        assert_eq!(t.iter().find(|x| x.variant.is_some()).map(|x| x.entries.len()), Some(1));
        // 对不上已知写法：报错，不猜。
        assert!(exe_tables(&small_pe(0x90)).is_err());
        assert!(exe_tables(b"not an exe").is_err());
    }

    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_exe_tables() {
        let dir = crate::samples::dir();
        let exe = std::fs::read(dir.join("cs2.exe")).unwrap();
        let t = exe_tables(&exe).unwrap();
        let find = |k: Table, v: Option<&str>| t.iter().find(|x| x.table == k && x.variant == v).map(|x| (x.address, x.entries.len()));
        assert_eq!(find(Table::Ordinary, None), Some((0x760A78, 879)));
        assert_eq!(find(Table::Motion, None), Some((0x698FB0, 45)));
        assert_eq!(find(Table::Particle, None), Some((0x7596E0, 44)));
        assert_eq!(find(Table::Particle, Some("2.0")), Some((0x759798, 51)));
        for (p, t) in game_tables(&dir).unwrap() {
            println!("{}: {:?}", p.display(), t.map(|t| t.iter().map(|x| (x.table, x.variant, x.address, x.entries.len())).collect::<Vec<_>>()));
        }
    }
}
