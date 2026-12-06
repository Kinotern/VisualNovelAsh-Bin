//! `secret.ini`：CG 鉴赏与回想的解锁标记。
//!
//! ```text
//! u32 n, u8[n]   CG 标记（Start.exe 4979E0）
//! u32 m, u8[m]   回想标记（498100）
//! ```
//!
//! 每个标记一字节：已解锁 = params 密钥第 base+i 字节（0 当作 FF，越界取模），未解锁 = 0。
//! CG 的 base 是 0，回想的 base 是密钥长度的一半（480390）。
//! CG 标记的顺序：按 `thumbnails` 逐个取第一个字符串，在 `pattern.groups` 里找同名组
//! （不分大小写，取第一个），把组里的图案编号依次排下来；没有同名组的缩略图跳过，不占标记（45BCA0）。回想标记对应 `scene_names`。
//! 引擎按自己算出的个数读标记（498100）：文件里个数少的，后面的当未解锁；多的会读串，这里报错。

use crate::io::hex;
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{Doc, key_byte, quote};
use crate::params::Params;
use vnab_core::log::noun;

/// 文件内容（按文件自己的个数解析，任何字节都能原样写回）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Secret {
    pub cg: Vec<u8>,
    pub scene: Vec<u8>,
    /// 两段之后多出来的字节（正常文件没有）。
    pub tail: Vec<u8>,
}

impl Secret {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut at = 0;
        let mut list = |what: &str| -> Result<Vec<u8>> {
            let n = bytes.get(at..at + 4).with_context(|| trf!("{what}个数被截断", "{what} count is truncated"))?;
            let n = u32::from_le_bytes([n[0], n[1], n[2], n[3]]) as usize;
            let body = bytes.get(at + 4..at + 4 + n).with_context(|| {
                tr!(format!("{what}标记应有 {n} 个，文件不够长"), format!("{what} should have {n} {}, but the file is too short", noun(n, "flags")))
            })?;
            at += 4 + n;
            Ok(body.to_vec())
        };
        let cg = list(tr!("CG ", "CG"))?;
        let scene = list(tr!("回想", "scene"))?;
        Ok(Self { cg, scene, tail: bytes[at..].to_vec() })
    }

    pub fn build(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(8 + self.cg.len() + self.scene.len() + self.tail.len());
        for list in [&self.cg, &self.scene] {
            out.extend((list.len() as u32).to_le_bytes());
            out.extend(list);
        }
        out.extend(&self.tail);
        out
    }
}

/// 一个标记的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flag {
    Off,
    On,
    /// 既不是 0 也不是对应密钥字节（游戏读到会当作未解锁）。
    Raw(u8),
}

/// 一条 CG 标记的说明。
#[derive(Debug, Clone)]
pub struct CgRecord {
    /// 所属缩略图组（thumbnails 的名字，如 cg01）。
    pub group: String,
    /// pattern 图案编号。
    pub id: u32,
    /// 图案用到的文件（图层名），给人看的。
    pub label: String,
}

/// 由 params.dat 推出的标记表。
#[derive(Debug, Clone)]
pub struct Layout {
    pub key: Vec<u8>,
    pub cg: Vec<CgRecord>,
    /// 缩略图组 → 鉴赏分类名（regist_cg），如 cg01 → 心菜。
    pub group_owner: HashMap<String, String>,
    pub scenes: Vec<String>,
    pub scene_base: usize,
}

fn stem(name: &str) -> &str {
    let name = name.rsplit(['\\', '/', ':']).next().unwrap_or(name);
    name.rsplit_once('.').map_or(name, |(s, _)| s)
}

impl Layout {
    pub fn new(p: &Params) -> Result<Self> {
        let key = p.link_key().context(tr!("secret.ini 用 params 密钥编码标记", "secret.ini encodes its flags with the params key"))?;
        let mut by_name: HashMap<String, usize> = HashMap::with_capacity(p.pattern.groups.len());
        for (i, g) in p.pattern.groups.iter().enumerate() {
            by_name.entry(g.name.to_ascii_lowercase()).or_insert(i);
        }
        let mut cg = Vec::new();
        for t in &p.system.thumbnails {
            let name = &t.strings[0];
            // 引擎找不到同名组时组是空的，一个标记都不占。
            let Some(&gi) = by_name.get(&name.to_ascii_lowercase()) else { continue };
            let group = &p.pattern.groups[gi];
            for &id in &group.items {
                // 标记的说明（给人看的）：图案编号越界的照写编号。
                let label = match p.pattern.layer_sets.get(id as usize) {
                    Some(set) => set
                        .iter()
                        .map(|&i| p.pattern.items.get(i as usize).map_or_else(|| format!("#{i}?"), |it| stem(&it.name).to_owned()))
                        .collect::<Vec<_>>()
                        .join(" + "),
                    None => trf!("（没有图层组 {id}）", "(no layer set {id})"),
                };
                cg.push(CgRecord { group: name.clone(), id, label });
            }
        }
        let mut group_owner = HashMap::new();
        for c in &p.system.regist_cg {
            for it in &c.items {
                group_owner.entry(it.name.to_lowercase()).or_insert_with(|| c.name.clone());
            }
        }
        Ok(Self { scene_base: key.len() / 2, key, cg, group_owner, scenes: p.system.scene_names.clone() })
    }

    fn flag(&self, byte: u8, index: usize) -> Flag {
        match byte {
            0 => Flag::Off,
            b if b == key_byte(&self.key, index) => Flag::On,
            b => Flag::Raw(b),
        }
    }

    pub fn cg_flag(&self, s: &Secret, i: usize) -> Flag {
        self.flag(s.cg[i], i)
    }

    pub fn scene_flag(&self, s: &Secret, i: usize) -> Flag {
        self.flag(s.scene[i], self.scene_base + i)
    }

    fn encode(&self, flag: Flag, index: usize) -> u8 {
        match flag {
            Flag::Off => 0,
            Flag::On => key_byte(&self.key, index),
            Flag::Raw(b) => b,
        }
    }

    /// 全部解锁。
    pub fn unlock_all(&self, s: &mut Secret) {
        for i in 0..s.cg.len() {
            s.cg[i] = key_byte(&self.key, i);
        }
        for i in 0..s.scene.len() {
            s.scene[i] = key_byte(&self.key, self.scene_base + i);
        }
    }

    /// (已解锁, 总数)：CG、回想。
    pub fn counts(&self, s: &Secret) -> ((usize, usize), (usize, usize)) {
        let cg = (0..s.cg.len()).filter(|&i| self.cg_flag(s, i) == Flag::On).count();
        let sc = (0..s.scene.len()).filter(|&i| self.scene_flag(s, i) == Flag::On).count();
        ((cg, s.cg.len()), (sc, s.scene.len()))
    }

    /// 文件里的标记不能比 params.dat 的多（多了引擎也会读串，标记不匹配是哪张）。
    fn check(&self, cg: usize, scene: usize) -> Result<()> {
        if cg > self.cg.len() || scene > self.scenes.len() {
            bail!(
                "{}",
                trf!(
                    "文件里有 CG {cg} 个、回想 {scene} 个标记，params.dat 只有 {} / {} 个：不是同一个版本",
                    "the file has {cg} CG and {scene} scene flags, params.dat has only {} / {}: different versions",
                    self.cg.len(),
                    self.scenes.len()
                )
            );
        }
        Ok(())
    }

    /// 第 i 个 CG 标记的 (组名, 键)。键在组内唯一：图案编号，重复时加 #序号。
    fn cg_keys(&self, count: usize) -> Vec<(String, String)> {
        let mut seen: HashMap<(String, String), usize> = HashMap::new();
        self.cg
            .iter()
            .take(count)
            .map(|r| {
                let (group, key) = (r.group.clone(), r.id.to_string());
                let n = seen.entry((group.clone(), key.clone())).or_default();
                *n += 1;
                let key = if *n > 1 { format!("{key}#{n}") } else { key };
                (group, key)
            })
            .collect()
    }

    /// 第 i 个回想标记的键：场景名，重复或缺名时用 #序号。
    fn scene_keys(&self, count: usize) -> Vec<String> {
        let mut seen: HashMap<String, usize> = HashMap::new();
        (0..count)
            .map(|i| match self.scenes.get(i).filter(|n| !n.is_empty()) {
                Some(name) => {
                    let n = seen.entry(name.clone()).or_default();
                    *n += 1;
                    if *n > 1 { format!("{name}#{n}") } else { name.clone() }
                }
                None => format!("#{i}"),
            })
            .collect()
    }

    /// 导出成可读 TOML。
    pub fn to_toml(&self, s: &Secret, source: &str) -> Result<String> {
        self.check(s.cg.len(), s.scene.len())?;
        let ((cg_on, cg_n), (sc_on, sc_n)) = self.counts(s);
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}",
            trf!("#! {source} —— CG 鉴赏 / 回想解锁标记（vnab 导出）", "#! {source} — CG gallery / scene replay unlock flags (exported by vnab)")
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 改完用 vnab params save import 写回；想全部解锁可直接用 vnab params save unlock。",
                "#! Write back with vnab params save import after editing; to unlock everything just use vnab params save unlock."
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 值：true = 已解锁，false = 未解锁；0x.. 是无法解析含义的原始字节（游戏当作未解锁），原样保留。",
                "#! Values: true = unlocked, false = locked; 0x.. is a raw byte with unknown meaning (the game treats it as locked), kept as is."
            )
        );
        let _ = writeln!(
            out,
            "{}",
            trf!("#! CG 已解锁 {cg_on} / {cg_n}，回想已解锁 {sc_on} / {sc_n}\n", "#! CG unlocked {cg_on} / {cg_n}, scenes unlocked {sc_on} / {sc_n}\n")
        );
        let _ = writeln!(out, "[file]");
        let _ = writeln!(out, "kind = \"secret\"  # {}", tr!("文件种类，回写时据此识别", "file kind, used to identify it on write-back"));
        let _ = writeln!(out, "cg = {cg_n}  # {}", tr!("CG 标记个数（按文件）", "number of CG flags (from the file)"));
        let _ = writeln!(out, "scene = {sc_n}  # {}", tr!("回想标记个数（按文件）", "number of scene flags (from the file)"));
        if !s.tail.is_empty() {
            let _ = writeln!(out, "tail = {}  # {}", quote(&hex(&s.tail)), tr!("文件末尾多出的字节", "extra bytes at the end of the file"));
        }
        if self.cg.len() != cg_n || self.scenes.len() != sc_n {
            let (pc, ps) = (self.cg.len(), self.scenes.len());
            let _ = writeln!(
                out,
                "{}",
                tr!(
                    format!("#! 注意：params 里 CG {pc} 个、回想 {ps} 个，与文件不一致（存档可能来自别的版本）"),
                    format!(
                        "#! Note: params has {pc} {} and {ps} {}, which does not match the file (the save may come from another version)",
                        noun(pc, "CGs"),
                        noun(ps, "scenes")
                    )
                )
            );
        }
        let value = |f: Flag| match f {
            Flag::Off => "false".to_owned(),
            Flag::On => "true".to_owned(),
            Flag::Raw(b) => format!("0x{b:02X}"),
        };
        let mut current = None;
        for (i, (group, key)) in self.cg_keys(cg_n).into_iter().enumerate() {
            if current.as_ref() != Some(&group) {
                let owner = self.group_owner.get(&group.to_lowercase()).map(|o| format!("  # {}", super::comment(o))).unwrap_or_default();
                let _ = writeln!(out, "\n[cg.{}]{owner}", quote(&group));
                current = Some(group);
            }
            let label = self.cg.get(i).map(|r| r.label.as_str()).filter(|l| !l.is_empty());
            let comment = label.map(|l| format!("  # {}", super::comment(l))).unwrap_or_default();
            let _ = writeln!(out, "{} = {}{comment}", super::key(&key), value(self.cg_flag(s, i)));
        }
        let _ = writeln!(out, "\n[scene]");
        for (i, key) in self.scene_keys(sc_n).into_iter().enumerate() {
            let _ = writeln!(out, "{} = {}  # {i}", super::key(&key), value(self.scene_flag(s, i)));
        }
        Ok(out)
    }

    /// 从 TOML 读回。个数取 `[file]`，每个标记按导出时的键查找，缺一个或多余未知键都报错。
    pub fn from_toml(&self, text: &str) -> Result<Secret> {
        let doc = Doc::parse(text)?;
        doc.check_sections(&["file", "cg", "scene"])?;
        doc.check_keys("file", &["kind", "cg", "scene", "tail"])?;
        let count = |k: &str| -> Result<usize> {
            let v = doc.int("file", k)?;
            usize::try_from(v).with_context(|| trf!("[file] {k} = {v} 不对", "[file] {k} = {v} is invalid"))
        };
        let (cg_n, sc_n) = (count("cg")?, count("scene")?);
        self.check(cg_n, sc_n)?;
        let tail = doc.tail()?;
        let parse = |v: &toml::Value, at: &str| -> Result<Flag> {
            Ok(match v {
                toml::Value::Boolean(false) => Flag::Off,
                toml::Value::Boolean(true) => Flag::On,
                toml::Value::Integer(n) if (0..=255).contains(n) => Flag::Raw(*n as u8),
                other => bail!(
                    "{}",
                    trf!("{at} 的值应为 true / false 或 0～255 的整数，实际是 {other}", "{at} should be true / false or an integer 0-255, got {other}")
                ),
            })
        };
        let cg_keys = self.cg_keys(cg_n);
        let cg_table = match doc.root.get("cg") {
            Some(v) => Some(v.as_table().context(tr!("[cg] 应为表", "[cg] should be a table"))?),
            None => None,
        };
        if let Some(t) = cg_table {
            let expected: HashSet<(&str, &str)> = cg_keys.iter().map(|(g, k)| (g.as_str(), k.as_str())).collect();
            for (group, v) in t {
                let gt = v.as_table().with_context(|| trf!("[cg.{group}] 应为表", "[cg.{group}] should be a table"))?;
                for k in gt.keys() {
                    if !expected.contains(&(group.as_str(), k.as_str())) {
                        bail!("{}", trf!("[cg.{group}] 包含未知键 {k}", "[cg.{group}] has unknown key {k}"));
                    }
                }
            }
        }
        let mut cg = Vec::with_capacity(cg_n);
        for (i, (group, key)) in cg_keys.iter().enumerate() {
            let at = format!("[cg.{group}] {key}");
            let v = cg_table.and_then(|t| t.get(group)).and_then(|g| g.get(key)).with_context(|| trf!("缺少 {at}", "missing {at}"))?;
            cg.push(self.encode(parse(v, &at)?, i));
        }
        let sc_keys = self.scene_keys(sc_n);
        let sc_table = match doc.root.get("scene") {
            Some(v) => Some(v.as_table().context(tr!("[scene] 应为表", "[scene] should be a table"))?),
            None => None,
        };
        if let Some(t) = sc_table {
            let expected: HashSet<&str> = sc_keys.iter().map(String::as_str).collect();
            for k in t.keys() {
                if !expected.contains(k.as_str()) {
                    bail!("{}", trf!("[scene] 包含未知键 {k}", "[scene] has unknown key {k}"));
                }
            }
        }
        let mut scene = Vec::with_capacity(sc_n);
        for (i, key) in sc_keys.iter().enumerate() {
            let at = format!("[scene] {key}");
            let v = sc_table.and_then(|t| t.get(key)).with_context(|| trf!("缺少 {at}", "missing {at}"))?;
            scene.push(self.encode(parse(v, &at)?, self.scene_base + i));
        }
        Ok(Secret { cg, scene, tail })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout() -> Layout {
        Layout {
            key: vec![0x10, 0x00, 0x30, 0x40],
            cg: vec![
                CgRecord { group: "cg01".into(), id: 5, label: "ev01a".into() },
                CgRecord { group: "cg01".into(), id: 5, label: "ev01b".into() },
                CgRecord { group: "cg02".into(), id: 9, label: String::new() },
            ],
            group_owner: HashMap::from([("cg01".to_owned(), "心菜".to_owned())]),
            scenes: vec!["シーン①".into(), "シーン①".into()],
            scene_base: 2,
        }
    }

    #[test]
    fn round_trip() {
        let l = layout();
        // CG：开、关、原始字节 7；回想：开（密钥第 2 字节 0x30）、开（第 3 字节 0x40）；外加尾部一字节。
        let s = Secret { cg: vec![0x10, 0, 7], scene: vec![0x30, 0x40], tail: vec![0xAA] };
        let bytes = s.build();
        assert_eq!(Secret::parse(&bytes).unwrap(), s);
        let text = l.to_toml(&s, "secret.ini").unwrap();
        assert!(text.contains("\"5#2\" = false"));
        assert!(text.contains("\"シーン①#2\" = true"));
        assert_eq!(l.from_toml(&text).unwrap(), s);
        let mut all = s.clone();
        l.unlock_all(&mut all);
        assert_eq!(all.cg, vec![0x10, 0xFF, 0x30]); // 第 2 字节密钥是 0 → FF
        assert_eq!(l.counts(&all), ((3, 3), (2, 2)));
    }

    /// 文件里的标记比 params.dat 少：照读（后面的引擎当未解锁）；多了不匹配是哪张，报错。
    #[test]
    fn counts_must_fit() {
        let l = layout();
        let few = Secret { cg: vec![0x10], scene: vec![], tail: vec![] };
        assert_eq!(l.from_toml(&l.to_toml(&few, "secret.ini").unwrap()).unwrap(), few);
        for many in [Secret { cg: vec![0; 4], scene: vec![0], tail: vec![] }, Secret { cg: vec![0], scene: vec![0; 3], tail: vec![] }] {
            assert!(l.to_toml(&many, "secret.ini").is_err());
        }
        assert!(l.from_toml("[file]\nkind = \"secret\"\ncg = 4\nscene = 0\n").is_err());
    }
}
