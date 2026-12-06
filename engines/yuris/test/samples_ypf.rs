//! 样本：每个封包的索引都能定下唯一的布局、写回逐字节相同；成员能解压、校验对。

use crate::samples;
use crate::ypf::{Archive, repair_block};

#[test]
#[ignore = "需要样本游戏（VNAB_YURIS_SAMPLES）"]
fn indexes_and_members() {
    for g in samples::games() {
        for p in samples::archives(&g) {
            let a = Archive::open(&p).unwrap();
            let n = a.index.entries.len();
            let head = a.index.build().unwrap();
            let mut file = std::fs::File::open(&p).unwrap();
            let mut raw = vec![0u8; head.len()];
            std::io::Read::read_exact(&mut file, &mut raw).unwrap();
            assert_eq!(raw, head, "{}", p.display());
            let (mut repair, mut none, mut other, mut bad, mut verified) = (0, 0, 0, 0, 0);
            let step = (n / 200).max(1);
            let mut kinds = std::collections::BTreeMap::new();
            for i in 0..n {
                let e = a.entry(i).unwrap();
                *kinds.entry((e.kind, crate::game::ext_of(e.path()), e.packed)).or_insert(0usize) += 1;
            }
            for i in (0..n).step_by(step) {
                let t = a.tail(i).unwrap();
                if t.is_empty() {
                    none += 1;
                } else if t == repair_block(a.stored(i).unwrap()) {
                    repair += 1;
                } else {
                    other += 1;
                }
                if a.verify(i).unwrap() {
                    verified += 1;
                }
                if let Err(e) = a.read(i) {
                    bad += 1;
                    println!("{e:#}");
                }
            }
            println!(
                "{} v{:X} {n} {:?} {:?} verified {verified} repair {repair} none {none} other {other} bad {bad}",
                p.display(),
                a.index.version,
                a.index.layout,
                a.codec
            );
            println!("   {kinds:?}");
            assert_eq!(bad, 0);
        }
    }
}
