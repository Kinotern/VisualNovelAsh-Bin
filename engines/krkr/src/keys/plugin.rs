//! 插件（tpm、dll）里注册的过滤器：静态地找到交给 `TVPSetXP3ArchiveExtractionFilter` 的回调，按指令认出算法和参数。
//!
//! 引擎只有一个全局的过滤器（引擎源码 XP3Archive.cpp：`TVPXP3ArchiveExtractionFilter`，读每个成员的每一段都调用它）。
//! 吉里吉里 2 的插件经由 `TVPGetFunctionExporter` 按函数签名的字串取引擎函数，所以注册的地方是
//! `push "void ::TVPSetXP3ArchiveExtractionFilter(…)"; call 取函数; …; push 回调; call 引擎函数`（V2Link）。
//! 回调的参数是 `tTVPXP3ExtractionFilterInfo`：SizeOfSelf、Offset（u64）、Buffer、BufferSize、FileHash（偏移 0x14）。
//!
//! 认得的算法：滚动异或（[`Scheme::Rolling`]）。别的写法一律报“认不出”。

use anyhow::{Context, Result, bail};
use iced_x86::{Decoder, DecoderOptions, Instruction, Mnemonic, OpKind, Register};

use crate::keys::Scheme;
use crate::pe::{Image, X86, find, find_all};

/// 引擎函数的签名（插件用它向引擎取函数）。
const SETTER: &[u8] = b"void ::TVPSetXP3ArchiveExtractionFilter(tTVPXP3ArchiveExtractionFilter)\0";
/// `tTVPXP3ExtractionFilterInfo::FileHash` 的偏移。
const FILE_HASH: u64 = 0x14;
/// 从注册函数名的 `push` 到 `push 回调` 最多隔多少条指令。
const REACH: usize = 24;
/// 回调最多看多少条指令（到 `ret` 为止）。
const BODY: usize = 512;

/// 一个 PE 注册的过滤器：没有注册的是 None；注册了而认不出来的是错误。
pub fn registered(image: &Image<'_>) -> Result<Option<Scheme>> {
    if image.machine != X86 {
        return Ok(None);
    }
    let Some(name) = string_va(image, SETTER) else { return Ok(None) };
    let mut push = vec![0x68];
    push.extend(u32::try_from(name)?.to_le_bytes());
    let mut callbacks: Vec<u64> = Vec::new();
    for (start, code) in image.code() {
        for at in find_all(code, &push) {
            let Some(rest) = code.get(at..) else { continue };
            let mut d = Decoder::with_ip(32, rest, start + at as u64, DecoderOptions::NONE);
            let _push = d.decode();
            let mut list: Vec<Instruction> = Vec::new();
            while d.can_decode() && list.len() < REACH {
                let i = d.decode();
                if matches!(i.mnemonic(), Mnemonic::Ret | Mnemonic::INVALID) {
                    break;
                }
                list.push(i);
            }
            // `push 回调` 紧跟着一个调用（V2Unlink 推的是 0，不算）。
            for w in list.windows(2) {
                if let [p, c] = w
                    && p.mnemonic() == Mnemonic::Push
                    && p.op0_kind() == OpKind::Immediate32
                    && c.mnemonic() == Mnemonic::Call
                    && executable(image, u64::from(p.immediate32()))
                {
                    callbacks.push(u64::from(p.immediate32()));
                }
            }
        }
    }
    callbacks.sort_unstable();
    callbacks.dedup();
    let schemes = callbacks.iter().map(|&va| recognize(image, va)).collect::<Result<Vec<_>>>()?;
    match schemes.as_slice() {
        [] => bail!(
            "{}",
            tr!(
                "引用了 TVPSetXP3ArchiveExtractionFilter，但找不到交给它的回调",
                "TVPSetXP3ArchiveExtractionFilter is referenced, but no callback is passed to it"
            )
        ),
        [one] => Ok(Some(one.clone())),
        [first, rest @ ..] if rest.iter().all(|s| s.same(first)) => Ok(Some(first.clone())),
        _ => bail!("{}", trf!("注册了 {} 个不同的过滤器回调", "{} different filter callbacks are registered", schemes.len())),
    }
}

/// 以 0 结尾的字串在哪个虚拟地址。
fn string_va(image: &Image<'_>, s: &[u8]) -> Option<u64> {
    image.sections.iter().find_map(|sec| Some(image.base + u64::from(sec.va) + find(image.data(sec), s)? as u64))
}

fn executable(image: &Image<'_>, va: u64) -> bool {
    image.code().any(|(start, code)| (start..start + code.len() as u64).contains(&va))
}

/// 回调的指令（到第一个 `ret`）。
fn body(image: &Image<'_>, va: u64) -> Result<Vec<Instruction>> {
    let code = image.at(va).with_context(|| trf!("过滤器回调 0x{va:X} 不在文件里", "the filter callback 0x{va:X} is not in the file"))?;
    let mut d = Decoder::with_ip(32, code, va, DecoderOptions::NONE);
    let mut out = Vec::new();
    while d.can_decode() && out.len() < BODY {
        let i = d.decode();
        let end = matches!(i.mnemonic(), Mnemonic::Ret | Mnemonic::INVALID);
        out.push(i);
        if end {
            return Ok(out);
        }
    }
    bail!("{}", trf!("过滤器回调 0x{va:X} 没有在 {BODY} 条指令里返回", "the filter callback 0x{va:X} does not return within {BODY} instructions"))
}

fn immediate(i: &Instruction) -> Option<u32> {
    match i.op1_kind() {
        OpKind::Immediate8to32 => Some(i.immediate8to32() as u32),
        OpKind::Immediate32 | OpKind::Immediate8 => Some(i.immediate(1) as u32),
        _ => None,
    }
}

/// `助记符 寄存器, 立即数`。
fn op_imm(i: &Instruction, m: Mnemonic) -> Option<(Register, u32)> {
    (i.mnemonic() == m && i.op0_kind() == OpKind::Register).then(|| Some((i.op0_register(), immediate(i)?)))?
}

/// 认出回调的算法。
fn recognize(image: &Image<'_>, va: u64) -> Result<Scheme> {
    let list = body(image, va)?;
    let unknown = || trf!("过滤器回调 0x{va:X} 的算法无法识别", "the algorithm of the filter callback 0x{va:X} is not recognized");
    // 成员的哈希：`mov r, [info + 14h]`。
    let load = list
        .iter()
        .position(|i| {
            i.mnemonic() == Mnemonic::Mov
                && i.op0_kind() == OpKind::Register
                && i.op1_kind() == OpKind::Memory
                && i.memory_index() == Register::None
                && u64::from(i.memory_displacement32()) == FILE_HASH
        })
        .with_context(unknown)?;
    let hash = list.get(load).map(Instruction::op0_register).with_context(unknown)?;
    let after = list.get(load + 1..).unwrap_or_default();
    // 滚动异或：(hash ^ seed) & 0x7FFFFFFF；state |= state << 31；每轮 state = ((state & ~1) << 23) | (state >> 8)。
    let mask = after.iter().position(|i| op_imm(i, Mnemonic::And) == Some((hash, 0x7FFF_FFFF))).with_context(unknown)?;
    let seeds: Vec<u32> = after.get(..mask).unwrap_or_default().iter().filter_map(|i| op_imm(i, Mnemonic::Xor).filter(|x| x.0 == hash).map(|x| x.1)).collect();
    let seed = match seeds.as_slice() {
        [] => 0,
        [s] => *s,
        _ => bail!("{}", unknown()),
    };
    let rest = after.get(mask..).unwrap_or_default();
    let has = |m: Mnemonic, v: u32| rest.iter().any(|i| op_imm(i, m).is_some_and(|x| x.1 == v));
    if !(has(Mnemonic::Shl, 31) && has(Mnemonic::And, 0xFFFF_FFFE) && has(Mnemonic::Shl, 23) && has(Mnemonic::Shr, 8)) {
        bail!("{}", unknown());
    }
    // 一轮多长：生成密钥的循环的上界，也是按位置取余的除数（`push 0; push 周期; …; call __aullrem`）。
    let shr = rest.iter().position(|i| op_imm(i, Mnemonic::Shr).is_some_and(|x| x.1 == 8)).with_context(unknown)?;
    let bound = rest.get(shr..).unwrap_or_default().iter().find_map(|i| op_imm(i, Mnemonic::Cmp)).map(|x| x.1).with_context(unknown)?;
    // 除数是 64 位的：先推高 32 位（0），中间可以夹着算被除数的指令，再推低 32 位（周期）。
    let push = |i: &Instruction, v: u32| {
        i.mnemonic() == Mnemonic::Push && matches!(i.op0_kind(), OpKind::Immediate8to32 | OpKind::Immediate32) && i.immediate(0) as u32 == v
    };
    let divisor =
        rest.iter().enumerate().any(|(k, i)| push(i, bound) && rest.get(k.saturating_sub(3)..k).is_some_and(|before| before.iter().any(|b| push(b, 0))));
    if !divisor || bound == 0 {
        bail!("{}", unknown());
    }
    Ok(Scheme::Rolling { seed, period: usize::try_from(bound)? })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一个最小的 PE：一个可执行段，内容是 `code`，后面跟着 `data`。
    pub fn image(code: &[u8], data: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x44..0x46].copy_from_slice(&X86.to_le_bytes());
        b[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        b[0x54..0x56].copy_from_slice(&0xE0u16.to_le_bytes());
        let opt = 0x58;
        b[opt..opt + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        b[opt + 28..opt + 32].copy_from_slice(&0x1000_0000u32.to_le_bytes());
        b[opt + 92..opt + 96].copy_from_slice(&16u32.to_le_bytes());
        let sec = opt + 0xE0;
        let body = [code, data].concat();
        b[sec..sec + 5].copy_from_slice(b".text");
        b[sec + 8..sec + 12].copy_from_slice(&(body.len() as u32).to_le_bytes());
        b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        b[sec + 16..sec + 20].copy_from_slice(&(body.len() as u32).to_le_bytes());
        b[sec + 20..sec + 24].copy_from_slice(&0x200u32.to_le_bytes());
        b[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        b.extend(body);
        b
    }

    /// 样本 kinglove.tpm 的回调（0x10001000）和 V2Link 的样子，`xor` 是加上去的种子。
    pub fn plugin(seed: Option<u32>, period: u8) -> Vec<u8> {
        let base = 0x1000_1000u32;
        let mut cb: Vec<u8> = vec![0x8B, 0x47, 0x14]; // mov eax, [edi+14h]
        if let Some(s) = seed {
            cb.push(0x35); // xor eax, imm32
            cb.extend(s.to_le_bytes());
        }
        cb.extend([0x25, 0xFF, 0xFF, 0xFF, 0x7F]); // and eax, 7FFFFFFFh
        cb.extend([0x8B, 0xC8, 0xC1, 0xE1, 0x1F, 0x0B, 0xC1, 0x33, 0xC9]); // mov ecx, eax; shl ecx, 1Fh; or eax, ecx; xor ecx, ecx
        cb.extend([0x8B, 0xD0, 0x83, 0xE2, 0xFE, 0xC1, 0xE2, 0x17, 0xC1, 0xE8, 0x08, 0x41, 0x0B, 0xC2]); // mov edx, eax; and edx, -2; shl edx, 17h; shr eax, 8; inc ecx; or eax, edx
        cb.extend([0x83, 0xF9, period, 0x7C, 0xEE]); // cmp ecx, period; jl
        cb.extend([0x6A, 0x00, 0x90, 0x6A, period, 0xC2, 0x04, 0x00]); // push 0; nop; push period; retn 4
        let link_at = base + cb.len() as u32;
        let name_at = link_at + 32;
        let mut link = vec![0x68];
        link.extend(name_at.to_le_bytes());
        link.extend([0xFF, 0xD0, 0x68]); // call eax; push 回调
        link.extend(base.to_le_bytes());
        link.extend([0xFF, 0xD0, 0xC3]); // call eax; ret
        link.resize(32, 0xCC);
        image(&[cb, link].concat(), SETTER)
    }

    #[test]
    fn finds_the_rolling_callback() {
        for (seed, period) in [(None, 31), (Some(0x2F91_DE55), 32)] {
            let b = plugin(seed, period);
            let i = Image::parse(&b).unwrap();
            let s = registered(&i).unwrap().unwrap();
            assert!(s.same(&Scheme::Rolling { seed: seed.unwrap_or(0), period: usize::from(period) }), "{s:?}");
        }
        // 没有注册的。
        let b = image(&[0xC3], b"x");
        assert!(registered(&Image::parse(&b).unwrap()).unwrap().is_none());
        // 注册了，回调认不出来。
        let mut b = plugin(None, 31);
        let at = b.windows(5).position(|w| w == [0x25, 0xFF, 0xFF, 0xFF, 0x7F]).unwrap();
        b[at + 1] = 0xFE;
        assert!(registered(&Image::parse(&b).unwrap()).is_err());
    }
}
