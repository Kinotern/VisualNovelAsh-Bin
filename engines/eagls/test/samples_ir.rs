//! 样本游戏（`VNAB_EAGLS_SAMPLES`，只读）：脚本封包里的每个脚本都能转成 IR（引擎无法解析的列出来）；语句的字节区间按顺序、
//! 不重叠，落在正文里，中间只剩引擎跳过的空白；`$标签` 的个数和由正文生成的标签表一致；三个节拼起来正好是解密后的整个文件。

use super::*;

#[test]
#[ignore = "需要样本游戏（VNAB_EAGLS_SAMPLES）"]
fn samples_convert_to_ir() {
    let (mut scripts, mut instructions, mut refused) = (0usize, 0usize, Vec::new());
    for root in crate::samples::games() {
        let game = crate::game::Game::open(Some(root.clone()), None, None).unwrap();
        let Some(idx) = game.archive_of(crate::ini::Category::Script) else { continue };
        let arc = game.open_archive(&idx).unwrap();
        for (i, e) in arc.index.entries.iter().enumerate() {
            let raw = arc.read(i).unwrap();
            let s = Script::parse(raw, &game.keys.data).unwrap();
            let ir = match s.to_ir_with(Codepage::Cp932) {
                Ok(ir) => ir,
                Err(err) => {
                    refused.push(format!("{}/{}: {err:#}", idx.display(), e.name));
                    continue;
                }
            };
            let body = &s.body;
            let mut at = HEADER;
            for ins in &ir.instructions {
                let from = ins.span.offset as usize;
                assert!(from >= at && ins.span.size > 0, "{}/{} #{}", idx.display(), e.name, ins.id);
                let gap = &body[at - HEADER..from - HEADER];
                assert!(gap.iter().all(|c| matches!(c, b'\t' | b'\n' | b'\r' | b' ')), "{}/{}: {gap:?}", idx.display(), e.name);
                at = from + ins.span.size as usize;
                assert!(at <= HEADER + body.len());
            }
            assert!(body[at - HEADER..].iter().all(|c| matches!(c, b'\t' | b'\n' | b'\r' | b' ')));
            let labels = ir.instructions.iter().filter(|i| i.opcode.operation == Operation::Data(DataOperation::Record)).count();
            assert_eq!(labels, crate::script::labels_in(body).len(), "{}/{}", idx.display(), e.name);
            assert_eq!(ir.sections.iter().map(|x| x.raw.len()).sum::<usize>(), raw.len(), "{}/{}", idx.display(), e.name);
            assert_eq!(ir.sections[0].raw, raw[..HEADER]);
            scripts += 1;
            instructions += ir.instructions.len();
        }
    }
    for r in &refused {
        eprintln!("引擎无法解析：{r}");
    }
    eprintln!("{scripts} 个脚本、{instructions} 条指令；有引擎无法解析的语句的 {} 个", refused.len());
    assert!(scripts > 1000);
}
