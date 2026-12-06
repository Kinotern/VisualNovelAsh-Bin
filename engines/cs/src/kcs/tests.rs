//! KCS 字节码反汇编、重定位回编与样本验证单元测试。

use super::*;
use crate::text::{self, Codepage};

/// 一个最小的原文件：只有 halt。
fn blank() -> Vec<u8> {
    let header = Header { version: 0, storage: 0x20, stack: 0x400, unknown_2c: 0, capacity: 2 };
    Script { header, code: vec![0x3B], strings: Vec::new(), original: None }.build().unwrap()
}

const SRC: &str = r#"
.kcs version=0.0 storage=0x20 stack=0x400 capacity=2 encoding=cp932
entry:
    call @fn_000C args=0
    halt
fn_000C:
    push "こんにちは"
    push i32(-4)
    add u32[0x8] f32(1.5)
    jz @L1
    native id=3 args=8
L1:
    case key=2 @entry
    return ret=4 args=0
.string 0x20 "こんにちは"
.string "未使用"
"#;

#[test]
fn assemble_and_round_trip() {
    let bytes = Script::asm(&blank(), SRC).unwrap();
    let s = Script::parse(&bytes).unwrap();
    assert_eq!(s.code[..6], [0x2A, 0x03, 0x0C, 0, 0, 0]);
    assert_eq!(s.strings.len(), 2);
    assert_eq!(s.strings[1].address, 0x20 + 10 + 2);
    assert_eq!(s.header.storage, 0x20 + 12 + 6 + 2);
    // 解压缓冲要放得下代码和字符串区：原来的容量不够就加到够。
    assert_eq!(s.header.capacity as usize, s.code.len() + s.table().unwrap().len());
    let text = s.disasm().unwrap();
    assert!(
        text.contains("push \"こんにちは\"@32")
            && text.contains("if not (g8 + 1.5) goto @L1")
            && text.contains("case key=2 @entry")
            && text.contains(".var u32 g8"),
        "{text}"
    );
    // 反汇编再回编：逐字节相同。
    assert_eq!(Script::asm(&bytes, &text).unwrap(), bytes);
    assert_eq!(s.build().unwrap(), bytes);
}

#[test]
fn insert_relocates() {
    let bytes = Script::asm(&blank(), SRC).unwrap();
    let text = Script::parse(&bytes).unwrap().disasm().unwrap();
    // 在入口处插一条 push 并新增一个字符串：后面的跳转目标都要后移 6 字节。
    let edited = text.replacen("entry:\n", "entry:\n    push \"新しい\"\n", 1);
    let s = Script::parse(&Script::asm(&bytes, &edited).unwrap()).unwrap();
    let (insns, _) = decode(&s.code);
    assert_eq!(insns[1].args[0].value, 0x0C + 6);
    let jz = insns.iter().find(|i| i.op == 0x27).unwrap();
    let case = insns.iter().find(|i| i.op == 0x34).unwrap();
    assert_eq!(jz.args[0].value as usize, case.offset);
    assert_eq!(case.args[1].value, 0, "@entry 仍是 0");
    let new = s.strings.iter().find(|x| x.bytes == text::encode("新しい", Codepage::Cp932).unwrap()).unwrap();
    assert_eq!(insns[0].args[0].value, new.address);
    assert_eq!(new.address, 0x20 + 12 + 6 + 2);
}

#[test]
fn undecodable_code_is_an_error() {
    let mut s = Script::parse(&blank()).unwrap();
    s.code = vec![0x3B, 0x3F, 1, 2];
    s.header.capacity = 64;
    let bytes = s.build().unwrap();
    let s = Script::parse(&bytes).unwrap();
    assert!(s.disasm().is_err() && s.to_ir().is_err());
    // 签名对、版本不认识：报错，不当成别的文件。
    let mut other = blank();
    other[4] = 3;
    assert!(is_kcs(&other) && Script::parse(&other).is_err());
}

#[test]
fn string_addresses_are_not_guessed() {
    let bytes = Script::asm(&blank(), SRC).unwrap();
    let s = Script::parse(&bytes).unwrap();
    let text = s.disasm().unwrap();
    // 改 .string 的文字而没改指令里的：报错；两处一起改：值还是那个地址。
    let one = text.replace(".string 32 \"こんにちは\"", ".string 32 \"さよなら\"");
    assert_ne!(one, text);
    assert!(Script::asm(&bytes, &one).is_err());
    let both = text.replace("こんにちは", "さよなら");
    let t = Script::parse(&Script::asm(&bytes, &both).unwrap()).unwrap();
    let pushed = |s: &Script| decode(&s.code).0.iter().find(|i| i.op == 0x25).map(|i| i.args[0].value);
    assert_eq!((pushed(&t), t.strings[0].address), (Some(32), 32));
    // 恰好等于地址的普通数：写数字的还是数字。
    let num = Script::parse(&Script::asm(&bytes, &text.replace("\"こんにちは\"@32", "32").replace(".string 32 \"こんにちは\"", ".string 32 \"ab\"")).unwrap());
    assert_eq!(pushed(&num.unwrap()), Some(32));
    // 去掉 @地址：换成新字符串，地址自动分配。
    let new = text.replace("\"こんにちは\"@32", "\"長い長い新しい文字列\"");
    let t = Script::parse(&Script::asm(&bytes, &new).unwrap()).unwrap();
    assert!(pushed(&t).is_some_and(|a| a > 32) && t.strings[0].address == 32);
}

/// `.kcs` 行的头部字段缺了、写了两次、用旧名字都报错，不照原文件补。
#[test]
fn missing_header_fields_are_errors() {
    let bytes = Script::asm(&blank(), SRC).unwrap();
    let text = Script::parse(&bytes).unwrap().disasm().unwrap();
    let line = text.lines().find(|l| l.starts_with(".kcs")).unwrap();
    for k in ["version=0.0", "storage=", "stack=", "capacity=", "encoding=cp932"] {
        let cut: Vec<&str> = line.split(' ').filter(|w| !w.starts_with(k)).collect();
        let edited = text.replace(line, &cut.join(" "));
        assert!(Script::asm(&bytes, &edited).is_err(), "{k}");
    }
    assert!(Script::asm(&bytes, &text.replace(line, &line.replace("version=", "mode="))).is_err());
    assert!(Script::asm(&bytes, &text.replace(line, &format!("{line} stack=0x400"))).is_err());
    let bad = format!("{}\n.string 0x20 \"abcdef\"\n.string 0x22 \"x\"\n", ".kcs version=0.0 storage=0x20 stack=0x400 capacity=2 encoding=cp932");
    assert!(Script::asm(&bytes, &bad).is_err(), "地址重叠");
}

/// 跳到指令中间的（写成数字）：插删指令就报错。
#[test]
fn numeric_jumps_pin_the_layout() {
    let mut s = Script::parse(&blank()).unwrap();
    s.code = vec![0x25, 3, 7, 0, 0, 0, 0x29, 3, 8, 0, 0, 0, 0x3B];
    s.header.capacity = 64;
    let bytes = s.build().unwrap();
    let text = Script::parse(&bytes).unwrap().disasm().unwrap();
    assert!(text.contains("goto 8") || text.contains("jump 8"), "{text}");
    assert_eq!(Script::asm(&bytes, &text).unwrap(), bytes);
    assert!(Script::asm(&bytes, &text.replacen("push 7", "push 9", 1)).is_ok(), "不改布局可以");
    assert!(Script::asm(&bytes, &text.replacen("    push 7", "    push 7\n    push 8", 1)).is_err());
}

/// 返回值按控制流看：前面不会执行到的 return 不算，分支不一致的不折。
#[test]
fn return_values_follow_control_flow() {
    let src = "\n.kcs version=0.0 storage=0x20 stack=0x400 capacity=64 encoding=cp932\nentry:\n    call @fn_a args=0\n    pop_store u32[0x8]\n    call @fn_b args=0\n    halt\nfn_a:\n    jump @x\n    return ret=0 args=0\nx:\n    push 1\n    return ret=4 args=0\nfn_b:\n    push 1\n    jz @y\n    return ret=4 args=0\ny:\n    return ret=0 args=0\n";
    let bytes = Script::asm(&blank(), src).unwrap();
    let s = Script::parse(&bytes).unwrap();
    let text = s.disasm().unwrap();
    assert_eq!(Script::asm(&bytes, &text).unwrap(), bytes, "{text}");
}

/// 样本全部 KCS（kcs.int / mot.int / ptcl.int）：解析 → 生成、反汇编 → 回编都逐字节相同；
/// 在入口插一条指令后，所有直接跳转都指向原来那条指令的新位置。
#[test]
#[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
fn sample_kcs_all() {
    let (mut files, mut insns_total, mut moved, mut strings) = (0, 0, 0, 0);
    for dir in ["kcs.int", "mot.int", "ptcl.int"] {
        for (member, bytes) in crate::samples::members(dir) {
            let name = format!("{dir}/{member}");
            assert!(is_kcs(&bytes), "{name}");
            let s = Script::parse(&bytes).unwrap();
            assert_eq!(s.build().unwrap(), bytes, "{name}");
            let text = s.disasm().unwrap();
            assert_eq!(Script::asm(&bytes, &text).unwrap(), bytes, "{name}");
            assert!(s.header.capacity as usize >= s.code.len() + s.table().unwrap().len(), "{name}");
            let (old, tail) = decode(&s.code);
            assert_eq!(tail, s.code.len(), "{name}");
            insns_total += old.len();
            strings += s.strings.len();
            // 插入：entry 后加一条 6 字节的 push。
            let edited = text.replacen("entry:\n", "entry:\n    push 7\n", 1);
            let t = Script::parse(&Script::asm(&bytes, &edited).unwrap()).unwrap();
            let (new, _) = decode(&t.code);
            assert_eq!(new.len(), old.len() + 1);
            for (o, n) in old.iter().zip(&new[1..]) {
                assert_eq!(n.offset, o.offset + 6);
                if let Some(k) = branch_arg(o.op).filter(|&k| o.args[k].is_direct()) {
                    let v = o.args[k].value;
                    assert_eq!(n.args[k].value, if v == 0 { 0 } else { v + 6 }, "{name} @{:X}", o.offset);
                    moved += 1;
                }
            }
            if name.ends_with("main.kcs") {
                println!("{}", text.lines().take(40).collect::<Vec<_>>().join("\n"));
            }
            files += 1;
        }
    }
    println!("{files} files, {insns_total} instructions, {strings} strings, {moved} relocated branch targets");
    assert_eq!(files, 79);
}

/// `return` 的两个操作数：第一个是返回值字节数，第二个是参数字节数（与调用方 `call` 的参数字节数相同）。
#[test]
#[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
fn sample_return_operands() {
    let (mut checked, mut bad) = (0, Vec::new());
    for dir in ["kcs.int", "mot.int", "ptcl.int"] {
        for (member, bytes) in crate::samples::members(dir) {
            let s = Script::parse(&bytes).unwrap();
            let (insns, _) = decode(&s.code);
            for c in insns.iter().filter(|i| i.op == 0x2A && i.args[0].is_direct()) {
                let target = c.args[0].value as usize;
                let Some(ret) = insns.iter().find(|i| i.offset >= target && i.op == 0x2C) else { continue };
                checked += 1;
                if ret.args[1].value != c.args[1].value {
                    bad.push(format!("{dir}/{member} @{:X}: call args={} return {} {}", c.offset, c.args[1].value, ret.args[0].value, ret.args[1].value));
                }
            }
        }
    }
    println!("{checked} 处 call，{} 处不符", bad.len());
    assert!(bad.is_empty(), "{:?}", &bad[..bad.len().min(10)]);
}
