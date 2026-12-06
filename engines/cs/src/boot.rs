//! 开始游戏时进入的剧本（移植包的 `entry`），照引擎和游戏脚本的启动办法找：
//!
//! 1. startup.xml 的 `<SCRIPT><start>` 是引擎启动时执行的系统脚本（如 `kcs.int/main.kcs`）。
//! 2. 系统脚本用 `native 592`（读 XML 的整数）读 `sysstr/boot`：剧本解释器 sscript“从头开始”时装载的剧本名放在第几号字符串变量
//!    （如 `config.int/adv.xml` 注释“sscript 開始ファイル名”，值 200；sscript 的 fn_10C77 装载 `$str<这个号>`）。
//!    XML 是系统脚本用 `native 590`（打开 XML）打开的常量路径；几个 XML 里有 `sysstr/boot` 而值不同时报错。
//! 3. 画面脚本（FES）、剧本命令里给这个字符串变量赋常量的 `strvar <号> <剧本名>`（如 ttlflow.fes 的“はじめから”
//!    `strvar 200 KY_01`）。带格式参数的（`strvar 200 rc_%03d …`，回想）不是常量，不算。
//!
//! 唯一一个才认；没有、不止一个都报错，用 `--entry` 指定。

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::kcs::{Operand, Script};
use crate::merged::Merged;
use crate::text::Codepage;
use crate::vpath::Table;

const OPEN_XML: u32 = 590;
const XML_INT: u32 = 592;
const BOOT_KEY: &str = "sysstr/boot";

/// 第 2 步：剧本名所在的字符串变量号。
pub fn boot_var(root: &Path, table: &Table, cp: Codepage) -> Result<u32> {
    let start = table.start.as_deref().context(tr!("startup.xml 没有 <SCRIPT><start>（启动脚本）", "startup.xml has no <SCRIPT><start> (start script)"))?;
    let bytes = crate::tables::TablePaths::read(root, table, start)?;
    let s = Script::parse(&bytes).with_context(|| start.to_owned())?;
    let (key_read, xmls) = xml_reads(&s, cp).with_context(|| start.to_owned())?;
    ensure!(
        key_read,
        "{}",
        trf!("启动脚本 {start} 没有读 {BOOT_KEY}（起始剧本的变量号）", "the start script {start} does not read {BOOT_KEY} (the starting scene's variable)")
    );
    let mut found: BTreeSet<u32> = BTreeSet::new();
    for path in &xmls {
        let doc = crate::xml::parse(&crate::tables::TablePaths::read(root, table, path)?).with_context(|| path.clone())?;
        if let Some(e) = doc.at(&["sysstr", "boot"])? {
            found
                .insert(e.text.parse().ok().with_context(|| trf!("{path} 的 {BOOT_KEY}“{}”不是数字", "{BOOT_KEY} in {path}: \"{}\" is not a number", e.text))?);
        }
    }
    let list: Vec<u32> = found.into_iter().collect();
    match list.as_slice() {
        [v] => Ok(*v),
        [] => bail!(
            "{}",
            trf!(
                "启动脚本 {start} 打开的 XML（{}）里都没有 {BOOT_KEY}",
                "none of the XML files opened by the start script {start} ({}) has {BOOT_KEY}",
                xmls.join(", ")
            )
        ),
        _ => {
            let list: Vec<String> = list.iter().map(u32::to_string).collect();
            let list = list.join(tr!("，", ", "));
            bail!("{}", trf!("几个 XML 的 {BOOT_KEY} 不同：{list}", "the XML files give different {BOOT_KEY}: {list}"))
        }
    }
}

/// 脚本里有没有读 `sysstr/boot` 的常量，`native 590` 打开的常量路径。
fn xml_reads(s: &Script, cp: Codepage) -> Result<(bool, Vec<String>)> {
    let insns = crate::kcs::decode_all(&s.code)?;
    let imm = |a: &Operand| (a.flag == Operand::IMM).then_some(a.value);
    let text = |addr: u32| s.strings.iter().find(|x| x.address == addr).map(|x| crate::text::decode(&x.bytes, cp));
    let pushed = |k: usize| k.checked_sub(1).and_then(|p| insns.get(p)).filter(|p| p.op == 0x25).and_then(|p| imm(&p.args[0])).and_then(text);
    let mut key = false;
    let mut paths: Vec<String> = Vec::new();
    for (k, i) in insns.iter().enumerate() {
        if i.op != 0x2B {
            continue;
        }
        match imm(&i.args[0]) {
            Some(OPEN_XML) => {
                if let Some(p) = pushed(k).filter(|p| p.contains(['/', '\\']))
                    && !paths.contains(&p)
                {
                    paths.push(p);
                }
            }
            Some(XML_INT) => {
                // 参数里任何一个压进去的常量是 sysstr/boot 都算（键是最后一个参数，就在 native 前面）。
                key |= pushed(k).is_some_and(|t| t == BOOT_KEY);
            }
            _ => {}
        }
    }
    Ok((key, paths))
}

/// 第 3 步：一个脚本（FES 原文，或剧本命令）里给 `$str<var>` 赋的常量。
pub fn assigned(src: &str, var: u32, out: &mut BTreeSet<String>) {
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
        let w = crate::tables::words(crate::gallery::strip_condition(t));
        if let [cmd, n, value] = w.as_slice()
            && cmd.eq_ignore_ascii_case("strvar")
            && n.parse::<u32>().is_ok_and(|n| n == var)
            && !value.contains(['%', '$', '#', '@', '\\'])
        {
            out.insert(value.clone());
        }
    }
}

/// 全部 FES、剧本命令里给 `$str<var>` 赋的常量。
pub fn candidates(merged: &Merged, cp: Codepage, var: u32, scenes: &[(&crate::merged::File, crate::cst::Scene)]) -> Result<BTreeSet<String>> {
    let mut out = BTreeSet::new();
    for f in merged.files.iter().filter(|f| !f.extra && f.ext() == "fes") {
        let b = f.read()?;
        if crate::fes::is_fes(&b) {
            assigned(&crate::fes::Fes::parse_with(&b, cp).with_context(|| f.source())?.text, var, &mut out);
        }
    }
    for (_, s) in scenes {
        for r in &s.records {
            if let crate::cst::Record::Command(c) = r {
                assigned(c, var, &mut out);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constant_assignments_only() {
        let fes = "#START_BEGIN\r\n    strvar 200 KY_01\r\n    strvar 201 other\r\n; strvar 200 commented\r\n/* strvar 200 c2 */\r\n\
                   if ($1==1) strvar 200 \"Q_02\"\r\n    strvar 200 rc_%03d (\\10)*100\r\n    strvar 200 $str5\r\n    STRVAR 200 KY_01\r\n";
        let mut out = BTreeSet::new();
        assigned(fes, 200, &mut out);
        assert_eq!(out.into_iter().collect::<Vec<_>>(), ["KY_01", "Q_02"]);
    }

    fn kcs(body: &str) -> Script {
        let orig = {
            let mut b = b"KCS\0".to_vec();
            let packed = crate::kcs::deflate(&[0x3Bu8]);
            for v in [2u32, 0, 0x34, 1, 0x35, 0, 0, 0x20, 0x400, 0x35, 0, 64] {
                b.extend(v.to_le_bytes());
            }
            b.extend(packed);
            b
        };
        let src = format!(".kcs version=0.0 storage=0x20 stack=0x400 capacity=64 encoding=cp932\nentry:\n{body}    halt\n");
        Script::parse(&Script::asm(&orig, &src).unwrap()).unwrap()
    }

    #[test]
    fn xml_paths_and_key() {
        let s = kcs("    native590(\"config.int/adv.xml\")\n    native592(1, 0, \"sysstr/boot\")\n    native590(\"config.int/adv.xml\")\n");
        assert_eq!(xml_reads(&s, Codepage::Cp932).unwrap(), (true, vec!["config.int/adv.xml".to_owned()]));
        let s = kcs("    native590(\"config.int/vram.xml\")\n    native592(1, 0, \"vram/x\")\n");
        assert_eq!(xml_reads(&s, Codepage::Cp932).unwrap(), (false, vec!["config.int/vram.xml".to_owned()]));
    }
}
