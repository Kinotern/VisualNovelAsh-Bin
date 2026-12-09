//! cglist.dat：CG 鉴赏的分组与差分表（`config.int/cglist.dat`）。
//!
//! ```text
//! 0x00 u32 未知 ×2（实测为 0）
//! 0x08 u32 组数
//! 0x0C 起每组：
//!   u32 到下一组的相对偏移（= 72 + 64 × 差分数；最后一组是 0）
//!   组名[64]（NUL 填充）
//!   u32 差分数
//!   差分数 × 字段[64]：如 "eb01,1,1,2,1,1"
//! 末尾若干 0 字节（典型为 12 字节）
//! ```
//! 差分字段：第一项是底图名，后面第 k 项（k 从 0 数）是第 k 层的图号，对应图片
//! `底图名_` + k 个 `0` + 图号（`eb01,1,1,2` → `eb01_1`、`eb01_01`、`eb01_002`），`0` 表示这一层不用。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use toml::{Table, Value};

use crate::io::{Reader, Writer};
use crate::text::{self, Codepage};

const FIELD: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgList {
    pub unknown: [u32; 2],
    pub groups: Vec<Group>,
    /// 文件末尾的 0 字节数。
    pub padding: usize,
}

/// 一组 CG（鉴赏画面的一格）。字段原样是 CP932 字节，`cp` 换算见 [`CgList::groups`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: Vec<u8>,
    pub variants: Vec<Vec<u8>>,
}

/// 给 CG 查看器用的组：名字和每个差分的图层组合。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgGroup {
    pub name: String,
    pub variants: Vec<CgVariant>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CgVariant {
    /// 原字段文字，如 `eb01,1,1,2,1,1`。
    pub text: String,
    /// 底图名（字段第一项）。
    pub base: String,
    /// 用到的层：(层号 k, 图号)，按层号从下到上。
    pub layers: Vec<(usize, String)>,
}

impl CgVariant {
    pub(crate) fn parse(text: String) -> Self {
        let mut it = text.split(',');
        let base = it.next().unwrap_or_default().trim().to_owned();
        let layers = it.enumerate().map(|(k, c)| (k, c.trim().to_owned())).filter(|(_, c)| !c.is_empty() && c != "0").collect();
        Self { text, base, layers }
    }

    /// 图片名（不带扩展名）：单张 CG 直接用 `base`；分槽 CG 按各槽生成图层名。
    /// 查看器列其他尺寸时可把 `base` 换成对应图层组的名字。
    pub fn files_with(&self, base: &str) -> Vec<String> {
        if self.layers.is_empty() && !self.text.contains(',') {
            return (!base.is_empty()).then(|| base.to_owned()).into_iter().collect();
        }
        self.layers.iter().map(|(k, code)| format!("{base}_{}{code}", "0".repeat(*k))).collect()
    }
}

fn fixed(s: &[u8]) -> &[u8] {
    &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]
}

impl CgList {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let unknown = [r.u32()?, r.u32()?];
        let count = r.count_u32(72)?;
        let mut groups = Vec::with_capacity(count);
        for i in 0..count {
            let at = r.pos();
            let next = r.u32()? as usize;
            let name = r.take(FIELD)?;
            let n = r.count_u32(FIELD)?;
            let mut variants = Vec::with_capacity(n);
            for _ in 0..n {
                variants.push(r.take(FIELD)?);
            }
            let size = 72 + FIELD * n;
            ensure!(
                next == if i + 1 == count { 0 } else { size },
                "{}",
                trf!("第 {} 组（0x{at:X}）的偏移 {next} 与长度 {size} 不符", "group {} (0x{at:X}) has offset {next}, but its size is {size}", i + 1)
            );
            // 字段在 NUL 之后必须全是 0，否则改写会丢数据。
            for f in std::iter::once(name).chain(variants.iter().copied()) {
                ensure!(
                    f[fixed(f).len()..].iter().all(|&b| b == 0),
                    "{}",
                    trf!("第 {} 组的字段在 NUL 之后还有数据", "a field of group {} has data after its NUL", i + 1)
                );
            }
            groups.push(Group { name: fixed(name).to_vec(), variants: variants.iter().map(|f| fixed(f).to_vec()).collect() });
        }
        let tail = r.rest();
        ensure!(tail.iter().all(|&b| b == 0), "{}", tr!("文件末尾有非零数据", "the file has nonzero data at the end"));
        Ok(Self { unknown, groups, padding: tail.len() })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        w.u32(self.unknown[0]);
        w.u32(self.unknown[1]);
        w.len_u32(self.groups.len(), tr!("组数", "group count"))?;
        let field = |w: &mut Writer, s: &[u8]| -> Result<()> {
            ensure!(
                s.len() < FIELD && !s.contains(&0),
                "{}",
                tr!(
                    format!("字段 {} 字节，最多 {} 字节且不能含 NUL", s.len(), FIELD - 1),
                    format!("a field is {} {}; at most {} bytes without NUL", s.len(), vnab_core::log::noun(s.len(), "bytes"), FIELD - 1)
                )
            );
            w.bytes(s);
            w.bytes(&[0; FIELD][s.len()..]);
            Ok(())
        };
        for (i, g) in self.groups.iter().enumerate() {
            let size = 72 + FIELD * g.variants.len();
            w.len_u32(if i + 1 == self.groups.len() { 0 } else { size }, tr!("组长度", "group size"))?;
            field(&mut w, &g.name)?;
            w.len_u32(g.variants.len(), tr!("差分数", "variant count"))?;
            for v in &g.variants {
                field(&mut w, v)?;
            }
        }
        w.bytes(&vec![0; self.padding]);
        Ok(w.finish())
    }

    /// 解码后的分组与图层组合（CG 查看器用）。
    pub fn groups(&self, cp: Codepage) -> Vec<CgGroup> {
        self.groups
            .iter()
            .map(|g| CgGroup { name: text::decode(&g.name, cp), variants: g.variants.iter().map(|v| CgVariant::parse(text::decode(v, cp))).collect() })
            .collect()
    }

    pub fn to_toml(&self, source: &str, cp: Codepage) -> String {
        let q = |s: &[u8]| Value::String(text::decode(s, cp)).to_string();
        let mut out = String::new();
        let _ = writeln!(out, "{}", trf!("#! {source} —— CG 鉴赏分组表（vnab 导出）", "#! {source} — CG gallery group table (exported by vnab)"));
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 每个 [[group]] 是鉴赏画面的一格。差分写成 \"底图,层0,层1,…\"：第 k 层的图片是 底图_ + k 个 0 + 图号，0 表示不用这一层。\n#! 字段最多 63 字节。可以增删组和差分。\n",
                "#! Each [[group]] is one gallery slot. Variants are \"base,layer0,layer1,…\": layer k is the image base_ + k zeros + code; 0 means the layer is unused.\n#! Fields hold at most 63 bytes. Groups and variants can be added or removed.\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"cglist\"  # {}", tr!("文件种类", "file kind"));
        let _ = writeln!(out, "encoding = \"{}\"  # {}", cp.name(), tr!("字符串的编码", "encoding of strings"));
        let _ = writeln!(out, "unknown = [{}, {}]  # {}", self.unknown[0], self.unknown[1], tr!("文件头两个未知 u32", "two unknown u32 in the header"));
        let _ = writeln!(out, "padding = {}  # {}", self.padding, tr!("文件末尾的 0 字节数", "number of zero bytes at the end of the file"));
        for g in &self.groups {
            let _ = writeln!(out, "\n[[group]]\nname = {}\nvariants = [", q(&g.name));
            for v in &g.variants {
                let _ = writeln!(out, "  {},", q(v));
            }
            out.push_str("]\n");
        }
        out
    }

    pub fn from_toml(src: &str) -> Result<Self> {
        let doc: Table = toml::from_str(src).context(tr!("TOML 语法错误", "TOML syntax error"))?;
        let file = doc.get("file").and_then(Value::as_table).context(tr!("缺少 [file]", "missing [file]"))?;
        let name = file.get("encoding").and_then(Value::as_str).context(tr!("[file] 缺少 encoding（重新导出）", "[file] has no encoding (export again)"))?;
        let cp = Codepage::parse(name)?;
        let int = |v: Option<&Value>, what: &str| -> Result<i64> {
            v.and_then(Value::as_integer).with_context(|| trf!("{what} 应为整数", "{what} should be an integer"))
        };
        let unknown =
            file.get("unknown").and_then(Value::as_array).filter(|a| a.len() == 2).context(tr!("unknown 应为两个整数", "unknown should be two integers"))?;
        let unknown = [u32::try_from(int(unknown.first(), "unknown")?)?, u32::try_from(int(unknown.get(1), "unknown")?)?];
        let padding = usize::try_from(int(file.get("padding"), "padding")?)?;
        let str_of = |v: &Value, what: &str| -> Result<Vec<u8>> {
            text::to_bytes(v.as_str().with_context(|| trf!("{what} 应为字符串", "{what} should be a string"))?, cp)
        };
        let groups = match doc.get("group") {
            None => bail!("{}", tr!("没有 [[group]]", "no [[group]]")),
            Some(v) => v
                .as_array()
                .context(tr!("group 应为数组", "group should be an array"))?
                .iter()
                .enumerate()
                .map(|(i, g)| -> Result<Group> {
                    let at = format!("group[{i}]");
                    let name = str_of(g.get("name").with_context(|| trf!("{at} 缺少 name", "{at} is missing name"))?, &at)?;
                    let variants =
                        g.get("variants").and_then(Value::as_array).with_context(|| trf!("{at}.variants 应为数组", "{at}.variants should be an array"))?;
                    Ok(Group { name, variants: variants.iter().map(|v| str_of(v, &at)).collect::<Result<_>>()? })
                })
                .collect::<Result<_>>()?,
        };
        Ok(Self { unknown, groups, padding })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> CgList {
        let g = |name: &str, vs: &[&str]| Group { name: name.into(), variants: vs.iter().map(|v| v.as_bytes().to_vec()).collect() };
        CgList { unknown: [0, 0], groups: vec![g("eb01", &["eb01,1,1,2", "eb01,1,0,a"]), g("ed03_opt", &["ed03,2"])], padding: 12 }
    }

    #[test]
    fn round_trip() {
        let c = sample();
        let bytes = c.build().unwrap();
        assert_eq!(CgList::parse(&bytes).unwrap(), c);
        let text = c.to_toml("cglist.dat", Codepage::Cp932);
        assert_eq!(CgList::from_toml(&text).unwrap().build().unwrap(), bytes);
        assert!(CgList::from_toml(&text.replace("encoding = ", "x = ")).is_err());
        let edited = text.replace("  \"ed03,2\",\n", "  \"ed03,2\",\n  \"ed03,1,1\",\n");
        let e = CgList::parse(&CgList::from_toml(&edited).unwrap().build().unwrap()).unwrap();
        assert_eq!(e.groups[1].variants.len(), 2);
        let gs = e.groups(Codepage::Cp932);
        assert_eq!(gs[0].variants[0].files_with("eb01"), ["eb01_1", "eb01_01", "eb01_002"]);
        assert_eq!(gs[0].variants[1].files_with("eb01L"), ["eb01L_1", "eb01L_00a"]);
        assert_eq!(gs[1].variants[0].base, "ed03");
    }

    /// 实际样本测试（不在默认测试里跑）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn real_samples() {
        let bytes = crate::samples::member("config.int", "cglist.dat");
        let images: std::collections::HashSet<String> = crate::samples::names("image.int").into_iter().map(|n| n.to_ascii_lowercase()).collect();
        let c = CgList::parse(&bytes).unwrap();
        assert_eq!(c.build().unwrap(), bytes);
        let text = c.to_toml("cglist.dat", Codepage::Cp932);
        assert_eq!(CgList::from_toml(&text).unwrap().build().unwrap(), bytes);
        // 每个差分用到的图片都应该在 image.int 里。
        let (mut files, mut missing) = (0, Vec::new());
        for g in c.groups(Codepage::Cp932) {
            for v in &g.variants {
                for f in v.files_with(&v.base) {
                    files += 1;
                    if !images.contains(&format!("{f}.hg3").to_ascii_lowercase()) {
                        missing.push(f);
                    }
                }
            }
        }
        let variants: usize = c.groups.iter().map(|g| g.variants.len()).sum();
        println!(
            "{} groups, {variants} variants, {files} layer files, missing {missing:?}\n{}",
            c.groups.len(),
            text.lines().take(20).collect::<Vec<_>>().join("\n")
        );
    }
}
