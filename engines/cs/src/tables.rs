//! 游戏的系统脚本写明的表：立绘配置（SET）、背景表（CSV）、CG 鉴赏表（cglist.dat）、名称表（CSV）各是哪个文件。
//!
//! 这些文件没有签名，哪个是哪种表由脚本怎么用它定：
//!
//! | 表 | 在哪里写 |
//! | --- | --- |
//! | 立绘配置 | FES 里类型是 `CHTABLE` / `CHTABLE2` 的对象（`#DEFINE` 定类型）的 `TABLE` 列（`#OBJECT`） |
//! | 背景表 | 同上，类型 `BGTABLE` / `BGTABLE2` |
//! | CG 鉴赏表 | FES 命令 `cgreg_init 存档 编号 表` |
//! | 名称表 | 普通 `kcs` 类别的 `native 633`（原版 cs2.exe `0x478430`，参数是路径）前一条压进去的字符串 |
//!
//! 类型名、命令名是引擎 exe 里的字符串。立绘、背景、名称表的路径互相冲突时报错；
//! `cgreg_init` 可指向多张独立鉴赏表，全部收集。路径不是常量时报错。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::Task;

use crate::kcs::{Operand, Script};
use crate::kinds::{self, Kind};
use crate::merged::{File as MergedFile, Merged, Src, normal};
use crate::text::{self, Codepage};
use crate::vpath::Table;

/// 装载名称表的 native 编号。
const LOAD_NAME_TABLE: u32 = 633;

/// 游戏脚本里写明的表格位置（`config.int/CharList.set` 这样的“封包/成员”）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TablePaths {
    pub charlist: Option<String>,
    pub bglist: Option<String>,
    pub cglist: Option<String>,
    /// 同一游戏可以有普通、动画、差分等多张独立 CG 鉴赏表。
    pub cglist_extra: Vec<String>,
    pub nametable: Option<String>,
}

/// 记下一种表的路径；和以前的不同就报错。
fn put(slot: &mut Option<String>, what: &str, path: &str) -> Result<()> {
    ensure!(path.contains(['/', '\\']), "{}", trf!("{what} 的路径“{path}”不是 封包/成员", "the path \"{path}\" of {what} is not archive/member"));
    match slot {
        Some(old) if normal(old) != normal(path) => {
            bail!("{}", trf!("脚本里的 {what} 有两个：{old}、{path}", "the scripts name two files for {what}: {old}, {path}"))
        }
        Some(_) => {}
        None => *slot = Some(path.to_owned()),
    }
    Ok(())
}

/// FES 一行的各段：空白分开，双引号里的不分。
pub(crate) fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur: Option<String> = None;
    let mut quoted = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => out.extend(cur.take()),
            c => cur.get_or_insert_default().push(c),
        }
    }
    out.extend(cur);
    out
}

impl TablePaths {
    fn add_cglist(&mut self, path: &str) -> Result<()> {
        ensure!(path.contains(['/', '\\']), "{}", trf!("CG 鉴赏表的路径“{path}”不是 封包/成员", "the CG table path \"{path}\" is not archive/member"));
        if self.cglist.as_deref().is_some_and(|p| normal(p) == normal(path)) || self.cglist_extra.iter().any(|p| normal(p) == normal(path)) {
            return Ok(());
        }
        if self.cglist.is_none() {
            self.cglist = Some(path.to_owned());
        } else {
            self.cglist_extra.push(path.to_owned());
        }
        Ok(())
    }

    /// 一个 FES 脚本（原文）。
    pub fn add_fes(&mut self, src: &str) -> Result<()> {
        // 对象名（去掉 `[n]`）→ 类型。
        let mut types: BTreeMap<String, String> = BTreeMap::new();
        let base = |n: &str| n.split('[').next().unwrap_or(n).to_lowercase();
        let mut section = String::new();
        let mut columns: Vec<String> = Vec::new();
        let mut comment = false;
        for line in src.lines() {
            let t = line.trim();
            if comment || t.starts_with("/*") {
                comment = !t.contains("*/");
                continue;
            }
            if t.is_empty() || t.starts_with(';') || t.starts_with("//") {
                continue;
            }
            if let Some(head) = t.strip_prefix('#') {
                let mut w = words(head).into_iter();
                section = w.next().unwrap_or_default().to_uppercase();
                columns = w.collect();
                continue;
            }
            let w = words(crate::gallery::strip_condition(t));
            let Some(first) = w.first() else { continue };
            match section.as_str() {
                "DEFINE" => {
                    if let Some(name) = w.get(1) {
                        types.insert(base(name), first.to_uppercase());
                    }
                }
                "OBJECT" => {
                    let Some(value) = columns.iter().position(|c| c.eq_ignore_ascii_case("TABLE")).and_then(|i| w.get(i + 1)) else { continue };
                    match types.get(&base(first)).map(String::as_str) {
                        Some("CHTABLE" | "CHTABLE2") => put(&mut self.charlist, tr!("立绘配置", "the sprite configuration"), value)?,
                        Some("BGTABLE" | "BGTABLE2") => put(&mut self.bglist, tr!("背景表", "the background table"), value)?,
                        _ => {}
                    }
                }
                _ if first.eq_ignore_ascii_case("cgreg_init") => {
                    let path = w.get(3).with_context(|| trf!("“{t}”不是 cgreg_init 存档 编号 表", "\"{t}\" is not cgreg_init save id table"))?;
                    self.add_cglist(path)?;
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// 一个 KCS 脚本。
    pub fn add_kcs(&mut self, s: &Script, cp: Codepage) -> Result<()> {
        let insns = crate::kcs::decode_all(&s.code)?;
        let imm = |a: &Operand| (a.flag == Operand::IMM).then_some(a.value);
        for (k, i) in insns.iter().enumerate() {
            if i.op != 0x2B || imm(&i.args[0]) != Some(LOAD_NAME_TABLE) {
                continue;
            }
            let path = k
                .checked_sub(1)
                .and_then(|p| insns.get(p))
                .filter(|p| p.op == 0x25)
                .and_then(|p| imm(&p.args[0]))
                .and_then(|a| s.strings.iter().find(|x| x.address == a))
                .with_context(|| {
                    trf!(
                        "0x{:X}：native {LOAD_NAME_TABLE}（装载名称表）的路径不是常量",
                        "0x{:X}: the path given to native {LOAD_NAME_TABLE} (load name table) is not a constant",
                        i.offset
                    )
                })?;
            put(&mut self.nametable, tr!("名称表", "the name table"), &text::decode(&path.bytes, cp))?;
        }
        Ok(())
    }

    fn merge(&mut self, other: &Self) -> Result<()> {
        if let Some(p) = &other.charlist {
            put(&mut self.charlist, tr!("立绘配置", "the sprite configuration"), p)?;
        }
        if let Some(p) = &other.bglist {
            put(&mut self.bglist, tr!("背景表", "the background table"), p)?;
        }
        if let Some(p) = &other.cglist {
            self.add_cglist(p)?;
        }
        for p in &other.cglist_extra {
            self.add_cglist(p)?;
        }
        if let Some(p) = &other.nametable {
            put(&mut self.nametable, tr!("名称表", "the name table"), p)?;
        }
        Ok(())
    }

    /// 游戏里引擎用得到的全部 FES、普通 `kcs` 类别脚本（并行扫描并按封包/散文件元数据缓存在本地缓存池）。
    pub fn of_game(merged: &Merged, cp: Codepage, task: &Task) -> Result<Self> {
        // 不同类别的 KCS 使用不同的 native 函数表；名称表只由普通 kcs 类别装载。
        let candidates: Vec<&MergedFile> =
            merged.files.iter().filter(|f| !f.extra && (f.ext() == "fes" || (f.ext() == "kcs" && f.ns.eq_ignore_ascii_case("kcs")))).collect();
        if candidates.is_empty() {
            return Ok(Self::default());
        }
        let cache_key = table_paths_cache_key(merged, &candidates, cp);
        if let Some(k) = cache_key.as_deref()
            && let Some(raw) = vnab_core::cache::read_bytes(TABLE_PATHS_CACHE_NS, k, TABLE_PATHS_CACHE_MAGIC)
            && let Some(cached) = decode_table_paths(&raw)
        {
            return Ok(cached);
        }
        let partials: Vec<Result<Self>> = candidates
            .par_iter()
            .map(|f| {
                task.check()?;
                let b = f.read()?;
                let mut part = Self::default();
                let r = if crate::fes::is_fes(&b) {
                    crate::fes::Fes::parse_with(&b, cp).and_then(|s| part.add_fes(&s.text))
                } else if crate::kcs::is_kcs(&b) {
                    Script::parse(&b).and_then(|s| part.add_kcs(&s, cp))
                } else {
                    Ok(())
                };
                r.with_context(|| f.source())?;
                Ok(part)
            })
            .collect();
        let mut out = Self::default();
        for (f, part) in candidates.iter().zip(partials) {
            let part = part?;
            out.merge(&part).with_context(|| f.source())?;
        }
        // 普通鉴赏表优先，其余按路径排序；不依赖封包成员的存放顺序。
        let mut cglists: Vec<String> = out.cglist.take().into_iter().chain(out.cglist_extra.drain(..)).collect();
        cglists.sort_by_key(|p| (!normal(p).ends_with("/cglist.dat"), normal(p)));
        out.cglist = cglists.first().cloned();
        out.cglist_extra = cglists.into_iter().skip(1).collect();
        if let Some(k) = cache_key.as_deref() {
            let _ = vnab_core::cache::write_bytes_for(TABLE_PATHS_CACHE_NS, k, TABLE_PATHS_CACHE_MAGIC, &encode_table_paths(&out), &merged.root);
        }
        Ok(out)
    }

    /// 读脚本里写的“封包/成员”：补丁包（只看成员名）、用这个封包的类别的散文件目录、封包。脚本写了而读不到就报错。
    pub fn read(root: &Path, table: &Table, path: &str) -> Result<Vec<u8>> {
        let (int, member) = path.split_once(['/', '\\']).with_context(|| path.to_owned())?;
        if let Some((a, i)) = crate::merged::Patches::open(root)?.find(member) {
            return a.read(i);
        }
        Self::read_disk_or_int(root, table, path, int, member, None)
    }

    /// 复用已建好的 [`Merged`] 读脚本里写的“封包/成员”，避免重复打开补丁包和目标封包。
    pub fn read_from_merged(merged: &Merged, root: &Path, table: &Table, path: &str) -> Result<Vec<u8>> {
        let (int, member) = path.split_once(['/', '\\']).with_context(|| path.to_owned())?;
        for a in &merged.patch_archives {
            if let Some(i) = a.find(member) {
                return a.read(i);
            }
        }
        Self::read_disk_or_int(root, table, path, int, member, Some(merged))
    }

    fn read_disk_or_int(root: &Path, table: &Table, path: &str, int: &str, member: &str, merged: Option<&Merged>) -> Result<Vec<u8>> {
        for c in table.categories.iter().filter(|c| c.int.eq_ignore_ascii_case(int) && !c.dir.is_empty()) {
            if let Some(b) = crate::game::read_if_exists(&root.join(&c.dir).join(member))? {
                return Ok(b);
            }
        }
        if let Some(merged) = merged {
            for f in &merged.files {
                if f.name.eq_ignore_ascii_case(member) {
                    if let crate::merged::Src::Member(a, i) = &f.src
                        && a.name().eq_ignore_ascii_case(int)
                    {
                        return a.read(*i);
                    }
                    for o in &f.over {
                        if let crate::merged::Src::Member(a, i) = o
                            && a.name().eq_ignore_ascii_case(int)
                        {
                            return a.read(*i);
                        }
                    }
                }
            }
        }
        let missing = || trf!("脚本里写的表 {path} 找不到", "the table {path} named by the scripts does not exist");
        let file = root.join(int);
        ensure!(file.is_file(), "{}", missing());
        let arc = crate::game::OpenInt::open(&file, crate::int::game_key(root)?)?;
        arc.read(arc.find(member).with_context(missing)?)
    }
}

const TABLE_PATHS_CACHE_NS: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::engine("cs", vnab_core::cache::kind::ANALYSIS);
const TABLE_PATHS_CACHE_MAGIC: &[u8; 8] = b"VCSTBL02";

fn table_paths_cache_key(merged: &Merged, candidates: &[&MergedFile], cp: Codepage) -> Option<String> {
    let mut files: BTreeSet<PathBuf> = BTreeSet::new();
    for f in candidates {
        match &f.src {
            Src::Loose(p) => {
                files.insert(p.clone());
            }
            Src::Member(a, _) => {
                files.insert(a.path.clone());
            }
        }
    }
    let mut stamp = vnab_core::cache::Stamp::new("cs-table-paths", 1);
    stamp.module();
    stamp.path(&merged.root);
    stamp.str(cp.name());
    for p in &files {
        if !stamp.file(p) {
            return None;
        }
    }
    stamp.u64(candidates.len() as u64);
    for f in candidates {
        stamp.str(&f.source());
    }
    Some(stamp.finish_hex())
}

fn encode_table_paths(t: &TablePaths) -> Vec<u8> {
    let mut out = Vec::new();
    let push_opt = |buf: &mut Vec<u8>, v: &Option<String>| match v {
        Some(s) => {
            buf.push(1);
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        }
        None => buf.push(0),
    };
    push_opt(&mut out, &t.charlist);
    push_opt(&mut out, &t.bglist);
    push_opt(&mut out, &t.cglist);
    push_opt(&mut out, &t.nametable);
    out.extend_from_slice(&(t.cglist_extra.len() as u32).to_le_bytes());
    for path in &t.cglist_extra {
        out.extend_from_slice(&(path.len() as u32).to_le_bytes());
        out.extend_from_slice(path.as_bytes());
    }
    out
}

fn decode_table_paths(mut raw: &[u8]) -> Option<TablePaths> {
    let take_opt = |r: &mut &[u8]| -> Option<Option<String>> {
        let (&tag, rest) = r.split_first()?;
        *r = rest;
        match tag {
            0 => Some(None),
            1 => {
                let (len_bytes, rest) = r.split_first_chunk::<8>()?;
                *r = rest;
                let n = usize::try_from(u64::from_le_bytes(*len_bytes)).ok()?;
                if n > r.len() {
                    return None;
                }
                let (head, rest) = r.split_at(n);
                *r = rest;
                Some(Some(std::str::from_utf8(head).ok()?.to_owned()))
            }
            _ => None,
        }
    };
    let charlist = take_opt(&mut raw)?;
    let bglist = take_opt(&mut raw)?;
    let cglist = take_opt(&mut raw)?;
    let nametable = take_opt(&mut raw)?;
    let (count, rest) = raw.split_first_chunk::<4>()?;
    raw = rest;
    let count = u32::from_le_bytes(*count) as usize;
    if count > raw.len() / 4 {
        return None;
    }
    let mut cglist_extra = Vec::with_capacity(count);
    for _ in 0..count {
        let (len, rest) = raw.split_first_chunk::<4>()?;
        let len = u32::from_le_bytes(*len) as usize;
        let path = rest.get(..len)?;
        cglist_extra.push(std::str::from_utf8(path).ok()?.to_owned());
        raw = &rest[len..];
    }
    raw.is_empty().then_some(TablePaths { charlist, bglist, cglist, cglist_extra, nametable })
}

static DETECTOR_CACHE: std::sync::Mutex<BTreeMap<PathBuf, Arc<Detector>>> = std::sync::Mutex::new(BTreeMap::new());

/// 认种类：先看内容签名（[`kinds::detect`]），没有签名的 SET、CG 鉴赏表看脚本里写的表格位置。
#[derive(Debug, Clone, Default)]
pub struct Detector {
    set: Option<(String, String)>,
    cglists: Vec<(String, String)>,
    patches: Vec<String>,
}

impl Detector {
    /// 没有游戏：只看签名。
    pub fn none() -> Self {
        Self::default()
    }

    fn cached(root: &Path) -> Option<Arc<Self>> {
        DETECTOR_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(root).cloned()
    }

    /// 游戏的（按目录缓存）。
    pub fn of_game(root: &Path) -> Result<Arc<Self>> {
        if let Some(d) = Self::cached(root) {
            return Ok(d);
        }
        let table = crate::game::load_vpaths(root)?;
        let task = Task::silent();
        let merged = Merged::build(root, &table, &task)?;
        Self::of_game_with_merged(root, &merged)
    }

    /// 复用已建好的 [`Merged`] 获取或构建 `Detector`（共享同一缓存，避免重复 `Merged::build`）。
    pub fn of_game_with_merged(root: &Path, merged: &Merged) -> Result<Arc<Self>> {
        if let Some(d) = Self::cached(root) {
            return Ok(d);
        }
        let task = Task::silent();
        let paths = TablePaths::of_game(merged, text::ENGINE, &task)?;
        let d = Arc::new(Self::new(&paths, merged.patches.clone()));
        DETECTOR_CACHE.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(root.to_path_buf(), d.clone());
        Ok(d)
    }

    fn new(paths: &TablePaths, patches: Vec<String>) -> Self {
        let split = |p: &str| p.split_once(['/', '\\']).map(|(i, m)| (i.to_lowercase(), normal(m)));
        let cglists = paths.cglist.iter().chain(&paths.cglist_extra).filter_map(|p| split(p)).collect();
        Self { set: paths.charlist.as_deref().and_then(split), cglists, patches }
    }

    /// 是否在脚本（FES）登记为无签名数据表（立绘 SET 或 CG 鉴赏表）。
    pub fn is_registered_table(&self, int: Option<&str>, member: &str) -> bool {
        let hit =
            |(i, m): &(String, String)| *m == normal(member) && int.is_some_and(|x| x.eq_ignore_ascii_case(i) || self.patches.contains(&x.to_lowercase()));
        self.set.as_ref().is_some_and(&hit) || self.cglists.iter().any(hit)
    }

    /// `int` 是成员所在的封包名（散文件是它的类别的封包；不知道是 None），`member` 是成员名。
    pub fn kind(&self, int: Option<&str>, member: &str, b: &[u8]) -> Kind {
        let kind = kinds::detect(member, b);
        if kind != Kind::Other {
            return kind;
        }
        let hit =
            |(i, m): &(String, String)| *m == normal(member) && int.is_some_and(|x| x.eq_ignore_ascii_case(i) || self.patches.contains(&x.to_lowercase()));
        if self.set.as_ref().is_some_and(&hit) {
            Kind::Set
        } else if self.cglists.iter().any(hit) {
            Kind::CgList
        } else {
            Kind::Other
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FES: &str = "#DEFINE\r\nCHTABLE2 chtable\r\nBGTABLE2 bg[2]\r\nIMAGE other\r\n#OBJECT POS PRI BTYPE TABLE\r\n\
        chtable 768,345 8 1 config.int/CharList.set\r\nbg[0] 128,65 5 1 config.int/BGList.csv\r\nother 1 2 3 x.int/no.set\r\n\
        #OBJECT POS\r\nchtable 1\r\n; chtable 1 2 3 a.int/b\r\n#START\r\nif ( #209 == (1+2) ) cgreg_init savegen.dat 0x50 config.int/cglist.dat\r\n";

    #[test]
    fn fes_tables_by_type_and_column() {
        let mut p = TablePaths::default();
        p.add_fes(FES).unwrap();
        assert_eq!(p.charlist.as_deref(), Some("config.int/CharList.set"));
        assert_eq!(p.bglist.as_deref(), Some("config.int/BGList.csv"));
        assert_eq!(p.cglist.as_deref(), Some("config.int/cglist.dat"));
        // 再出现同一个不重复（不分大小写）；不同 CG 表共同组成图库。
        p.add_fes(FES).unwrap();
        p.add_fes(&FES.replace("CharList", "CHARLIST")).unwrap();
        p.add_fes(&FES.replace("cglist.dat", "other.dat")).unwrap();
        p.add_fes(&FES.replace("cglist.dat", "third.dat")).unwrap();
        assert_eq!(p.cglist_extra, vec!["config.int/other.dat".to_owned(), "config.int/third.dat".to_owned()]);
        assert_eq!(decode_table_paths(&encode_table_paths(&p)), Some(p.clone()));
        let detector = Detector::new(&p, Vec::new());
        assert_eq!(detector.kind(Some("config.int"), "third.dat", b"xx"), Kind::CgList);
        assert!(p.clone().add_fes("#START\ncgreg_init a b\n").is_err());
        // 名字叫 chtable、类型不是的不算。
        let mut q = TablePaths::default();
        q.add_fes(&FES.replace("CHTABLE2", "IMAGE")).unwrap();
        assert_eq!(q.charlist, None);
    }

    #[test]
    fn kcs_name_table_must_be_constant() {
        let orig = {
            let mut b = b"KCS\0".to_vec();
            let code = [0x3Bu8];
            let packed = crate::kcs::deflate(&code);
            for v in [2u32, 0, 0x34, 1, 0x35, 0, 0, 0x20, 0x400, 0x35, 0, 64] {
                b.extend(v.to_le_bytes());
            }
            b.extend(packed);
            b
        };
        let script = |body: &str| {
            let src = format!(".kcs version=0.0 storage=0x20 stack=0x400 capacity=64 encoding=cp932\nentry:\n{body}    halt\n");
            Script::parse(&Script::asm(&orig, &src).unwrap()).unwrap()
        };
        let mut p = TablePaths::default();
        p.add_kcs(&script("    native633(\"config.int/nametable.csv\")\n"), Codepage::Cp932).unwrap();
        assert_eq!(p.nametable.as_deref(), Some("config.int/nametable.csv"));
        assert!(p.add_kcs(&script("    native633(u32[0x8])\n"), Codepage::Cp932).is_err());
        assert!(TablePaths::default().add_kcs(&script("    native633(5)\n"), Codepage::Cp932).is_err());
    }

    /// 没有签名的表按脚本里写的位置认，不看扩展名、不看像不像。
    #[test]
    fn kinds_by_location() {
        let mut p = TablePaths::default();
        p.add_fes(FES).unwrap();
        let d = Detector::new(&p, vec!["update01.int".into()]);
        assert_eq!(d.kind(Some("CONFIG.int"), "charlist.SET", b"xx"), Kind::Set);
        assert_eq!(d.kind(Some("update01.int"), "cglist.dat", b"xx"), Kind::CgList);
        assert_eq!(d.kind(Some("other.int"), "CharList.set", b"xx"), Kind::Other);
        assert_eq!(d.kind(None, "CharList.set", b"xx"), Kind::Other);
        assert_eq!(d.kind(Some("config.int"), "CharList.set", b"OggS"), Kind::Ogg);
        assert_eq!(Detector::none().kind(Some("config.int"), "x.csv", b"1,2"), Kind::Csv);
    }
}
