//! 样本：脚本密钥、脚本与数据表的文本往返。

use std::collections::BTreeMap;

use vnab_core::encoding::Codepage;

use crate::asm;
use crate::samples;
use crate::script::{self, Script};
use crate::tables::{Commands, Table};
use crate::ypf::Archive;

/// 一个封包里的 ybn：(名字, 内容)。
pub fn ybns(a: &Archive) -> Vec<(String, Vec<u8>)> {
    (0..a.index.entries.len())
        .filter(|&i| crate::game::ext_of(a.entry(i).unwrap().path()) == "ybn")
        .map(|i| (a.entry(i).unwrap().path().to_owned(), a.read(i).unwrap()))
        .collect()
}

#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn scripts_and_tables_round_trip() {
    for g in samples::games() {
        let products = crate::exe::products(&g).unwrap();
        for p in samples::archives(&g) {
            let files = ybns(&Archive::open(&p).unwrap());
            if files.is_empty() {
                continue;
            }
            let scripts: Vec<&[u8]> = files.iter().map(|f| f.1.as_slice()).filter(|b| script::is_ystb(b)).collect();
            let cp = Codepage::Cp932;
            let commands = files.iter().find(|f| f.1.starts_with(b"YSCM")).map(|f| Commands::parse(&f.1).unwrap()).unwrap();
            let key = script::find_key(&scripts, &commands, None, &products).unwrap();
            // 从脚本里读出来的和 exe 里的一样。
            assert_eq!(script::find_key(&scripts, &commands, None, &[]).unwrap(), key);
            let mut odd: BTreeMap<String, usize> = BTreeMap::new();
            let mut lines = 0;
            for (name, b) in &files {
                if script::is_ystb(b) {
                    let s = Script::parse(b, key).unwrap();
                    let text = asm::disassemble(&s, cp, &asm::Env::new(&commands)).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                    let back = asm::assemble(&text, &commands).unwrap();
                    assert_eq!(back.script.build(key).unwrap(), *b, "{name}");
                    lines += text.lines().count();
                    for l in text.lines() {
                        for k in ["rpn[", "hex{", "raw{", "@@", "none{"] {
                            if l.contains(k) && !l.contains('|') {
                                let n = odd.entry(k.to_owned()).or_default();
                                *n += 1;
                                if *n <= 3 {
                                    println!("  {name}: {}", l.chars().take(200).collect::<String>());
                                }
                            }
                        }
                    }
                } else {
                    let t = Table::parse(b, cp).unwrap_or_else(|e| panic!("{name}: {e:#}"));
                    assert_eq!(t.build(cp).unwrap(), *b, "{name}");
                    assert_eq!(Table::compile(&t.to_text(cp), None).unwrap(), *b, "{name}");
                    if let Table::Config { config, .. } = &t {
                        println!("  {config:?}");
                    }
                }
            }
            println!("{} scripts {} lines {lines} key {key:02X?} products {products:?} odd {odd:?}", p.display(), scripts.len());
        }
    }
}
