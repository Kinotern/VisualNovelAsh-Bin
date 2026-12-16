//! Compiled CxFilterFS: recover emitter permutations and the control table from
//! PE instructions. No game offsets, key blobs, native calls or JIT execution.
use crate::{
    cxdec::Filter,
    pe::{Image, X86, find, find_all},
};
use anyhow::{Context, Result, ensure};
use iced_x86::{Decoder, DecoderOptions, Mnemonic, OpKind, Register};

fn decode(image: &Image<'_>, va: u64) -> Option<iced_x86::Instruction> {
    Some(Decoder::with_ip(32, image.at(va)?, va, DecoderOptions::NONE).decode())
}

/// Read emitted opcode arguments, following only direct unconditional jumps.
/// Conditional error exits and helper calls are never executed.
fn pushes(image: &Image<'_>, mut va: u64) -> Vec<u32> {
    let mut out = Vec::new();
    let mut visited = std::collections::HashSet::new();
    for _ in 0..100 {
        if !visited.insert(va) {
            break;
        }
        let Some(i) = decode(image, va) else {
            break;
        };
        va = i.next_ip();
        match i.mnemonic() {
            Mnemonic::Push => match i.op0_kind() {
                OpKind::Immediate8to32 => out.push(i.immediate8to32() as u32),
                OpKind::Immediate32 => out.push(i.immediate32()),
                _ => {}
            },
            Mnemonic::Jmp if i.op0_kind() == OpKind::NearBranch32 => va = i.near_branch_target(),
            Mnemonic::Ret | Mnemonic::INVALID => break,
            _ => {}
        }
    }
    out
}
fn unary(p: &[u32]) -> Option<usize> {
    Some(match *p.first()? {
        0xD0 => 0,
        0xD8 => 1,
        0x40 => 2,
        0x48 => 3,
        0x53 => 4,
        0x35 => 5,
        0x05 | 0x2D => 6,
        0xBE => 7,
        _ => return None,
    })
}
fn binary(p: &[u32]) -> Option<usize> {
    Some(match *p.first()? {
        0xD8 => match *p.get(1)? {
            0x01 => 0,
            0x29 => 1,
            0xF7 => 2,
            _ => return None,
        },
        0xC3 if p.get(1) == Some(&0xAF) => 3,
        0x51 => match p.iter().find(|&&v| v == 0xE0 || v == 0xE8)? {
            0xE0 => 4,
            0xE8 => 5,
            _ => return None,
        },
        _ => return None,
    })
}
fn invert(cases: &[usize]) -> Option<Vec<u8>> {
    let mut out = vec![u8::MAX; cases.len()];
    for (value, &operation) in cases.iter().enumerate() {
        let slot = out.get_mut(operation)?;
        if *slot != u8::MAX {
            return None;
        }
        *slot = value as u8;
    }
    Some(out)
}
fn permutation(image: &Image<'_>, n: usize) -> Result<Vec<u8>> {
    let mut candidates = Vec::new();
    for (_, code) in image.code() {
        // jmp [index*4 + absolute table], with either eax or edx as index.
        for at in find_all(code, &[0xFF, 0x24]) {
            if !matches!(code.get(at + 2), Some(0x85 | 0x95)) {
                continue;
            }
            let Some(bytes) = code.get(at + 3..at + 7).and_then(|b| b.try_into().ok()) else {
                continue;
            };
            let table = u64::from(u32::from_le_bytes(bytes));
            let cases = (0..n)
                .map(|k| {
                    let target = u64::from(image.u32(table + 4 * k as u64)?);
                    if !image.code().any(|(start, b)| (start..start + b.len() as u64).contains(&target)) {
                        return None;
                    }
                    let args = pushes(image, target);
                    if n == 8 { unary(&args) } else { binary(&args) }
                })
                .collect::<Option<Vec<_>>>();
            if let Some(p) = cases.and_then(|c| invert(&c))
                && !candidates.contains(&p)
            {
                candidates.push(p);
            }
        }
    }
    ensure!(candidates.len() == 1, "compiled Cxdec: ambiguous or unknown {n}-operation emitter");
    candidates.pop().context("compiled Cxdec emitter missing")
}
fn first_byte_store(image: &Image<'_>, mut va: u64) -> Option<u32> {
    for _ in 0..40 {
        let i = decode(image, va)?;
        va = i.next_ip();
        if i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Memory && i.op1_kind() == OpKind::Immediate8 {
            return Some(u32::from(i.immediate8()));
        }
        if matches!(i.mnemonic(), Mnemonic::Ret | Mnemonic::INVALID) {
            return None;
        }
    }
    None
}
fn leaf(image: &Image<'_>) -> Result<Vec<u8>> {
    let mut candidates = Vec::new();
    for (base, code) in image.code() {
        // Three-way leaf dispatcher: sub edx,0; je A; sub edx,ebx; je B;
        // sub edx,ebx; jne invalid. ebx was established as 1 by lea ebx,[3-2].
        for at in find_all(code, &[0x83, 0xEA, 0x00, 0x0F, 0x84]) {
            if code.get(at.saturating_sub(3)..at) != Some(&[0x8D, 0x5E, 0xFE]) {
                continue;
            }
            let Some(a) = decode(image, base + at as u64 + 3) else {
                continue;
            };
            let Some(rest) = image.at(a.next_ip()) else {
                continue;
            };
            if rest.get(..3) != Some(&[0x2B, 0xD3, 0x74]) {
                continue;
            }
            let Some(b) = decode(image, a.next_ip() + 2) else {
                continue;
            };
            let Some(c) = decode(image, b.next_ip() + 2) else {
                continue;
            };
            let cases = [a.near_branch_target(), b.near_branch_target(), c.next_ip()]
                .into_iter()
                .map(|target| match first_byte_store(image, target)? {
                    0xB8 => Some(0),
                    0x8B => Some(1),
                    0xBE => Some(2),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>();
            if let Some(p) = cases.and_then(|c| invert(&c))
                && !candidates.contains(&p)
            {
                candidates.push(p);
            }
        }
    }
    ensure!(candidates.len() == 1, "compiled Cxdec: unknown leaf dispatcher");
    candidates.pop().context("compiled Cxdec leaf missing")
}

pub(super) fn recover(image: &Image<'_>) -> Result<Option<Filter>> {
    if image.machine != X86 || find(image.bytes, b".?AVCxdecFilterCore@@").is_none() || find(image.bytes, b"hnfn\0").is_none() {
        return Ok(None);
    }
    let mut params = permutation(image, 8)?;
    params.extend(permutation(image, 6)?);
    params.extend(leaf(image)?);
    params.push(0);
    let mut splits = Vec::new();
    let mut tables = Vec::new();
    for (base, code) in image.code() {
        for at in find_all(code, &[0x81, 0xE1]) {
            // and ecx,mask; add ecx,bias; mov [eax+8],ecx; mov [eax+0xc],0.
            let Some(b) = code.get(at..at + 22) else {
                continue;
            };
            if b.get(6..8) != Some(&[0x81, 0xC1]) || b.get(12..22) != Some(&[0x89, 0x48, 0x08, 0xC7, 0x40, 0x0C, 0, 0, 0, 0]) {
                continue;
            }
            let mask = u32::from_le_bytes(b[2..6].try_into()?);
            let bias = u32::from_le_bytes(b[8..12].try_into()?);
            if let (Ok(mask), Ok(bias)) = (u16::try_from(mask), u16::try_from(bias))
                && !splits.contains(&(mask, bias))
            {
                splits.push((mask, bias));
            }
        }
        // Code generator obtains its table via a leaf getter, then passes the
        // table and 128-byte capacity to the compiler. Resolve the call target.
        for at in find_all(code, &[0x68, 0x80, 0, 0, 0, 0x50, 0x57, 0xE8]) {
            let Some(start) = at.checked_sub(10) else {
                continue;
            };
            let Some(call) = decode(image, base + start as u64) else {
                continue;
            };
            if call.mnemonic() != Mnemonic::Call || code.get(start + 5..at) != Some(&[0x50, 0x8B, 0x44, 0x24, 0x28]) {
                continue;
            }
            let Some(get) = decode(image, call.near_branch_target()) else {
                continue;
            };
            if get.mnemonic() != Mnemonic::Mov
                || get.op0_register() != Register::EAX
                || get.op1_kind() != OpKind::Immediate32
                || decode(image, get.next_ip()).is_none_or(|i| i.mnemonic() != Mnemonic::Ret)
            {
                continue;
            }
            let ptr = u64::from(get.immediate32());
            if image.at(ptr).is_some_and(|b| b.len() >= 4096) && !tables.contains(&ptr) {
                tables.push(ptr);
            }
        }
    }
    ensure!(splits.len() == 1 && tables.len() == 1, "compiled Cxdec: ambiguous split or control table");
    let (mask, bias) = splits[0];
    params.extend(mask.to_le_bytes());
    params.extend(bias.to_le_bytes());
    Ok(Some(Filter::classic(&params, &image.at(tables[0]).context("Cxdec table missing")?[..4096])?))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn emitted_operations_reconstruct_permutations_without_duplicates() {
        let cases = [vec![0xBE], vec![0xD0, 0xF7], vec![0x35], vec![0xD8, 0xF7], vec![5], vec![0x53], vec![0x40], vec![0x48]];
        assert_eq!(invert(&cases.iter().map(|p| unary(p).unwrap()).collect::<Vec<_>>()).unwrap(), [1, 3, 6, 7, 5, 2, 4, 0]);
        let cases = [vec![0xD8, 1], vec![0xD8, 0x29], vec![0xC3, 0xAF, 0xF], vec![0x51, 0xE8], vec![0xD8, 0xF7], vec![0x51, 0xE0]];
        assert_eq!(invert(&cases.iter().map(|p| binary(p).unwrap()).collect::<Vec<_>>()).unwrap(), [0, 1, 4, 2, 5, 3]);
        assert!(invert(&[0, 0]).is_none());
        assert!(unary(&[0x99]).is_none());
        assert!(binary(&[0xD8, 0x99]).is_none());
    }
}
