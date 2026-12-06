//! 从 x86 代码里取 Hxv4 的两样东西：资源的盐（exe）、封包种子（BOOTSTRAP 模块）。
//! 按解码后的操作数认，不按字节模式或固定偏移。
//!
//! 参考 vnlens 的 `vnlens-engine/src/krkrz_hxv4/key/native.rs`（MIT）。

use anyhow::{Result, ensure};
use iced_x86::{Decoder, DecoderOptions, Instruction, MemorySize, Mnemonic, OpKind, Register};

use crate::io::{u16_at, u32_at};
use crate::pe::{Image, X86, find_all};

/// 盐的长度。
const SALT: usize = 0x2000;

/// 从符合首字节条件的位置开始解码（指令边界不知道；先按指令首字节过滤避免逐字节构造解码器）。
fn scan<'a>(image: &'a Image<'a>, lead: impl Fn(u8) -> bool + Copy + 'a) -> impl Iterator<Item = Decoder<'a>> + 'a {
    image.code().flat_map(move |(_, code)| {
        code.iter()
            .enumerate()
            .filter(move |&(_, &b)| lead(b))
            .filter_map(move |(at, _)| Some(Decoder::with_ip(32, code.get(at..)?, at as u64, DecoderOptions::NONE)))
    })
}

fn absolute(i: &Instruction) -> bool {
    i.memory_base() == Register::None && i.memory_index() == Register::None
}

/// `mov dword [..], 立即数`。
fn constant_store(i: &Instruction) -> bool {
    i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Memory && i.memory_size() == MemorySize::UInt32 && i.op1_kind() == OpKind::Immediate32
}

fn immediate(i: &Instruction) -> Option<u32> {
    match i.op1_kind() {
        OpKind::Immediate8to32 => Some(i.immediate8to32() as u32),
        OpKind::Immediate32 => Some(i.immediate32()),
        _ => None,
    }
}

/// 盐：`cmp [全局], 0; jbe …; mov [全局], 盐的地址; mov [全局], 0x2000`。
pub fn salts<'a>(image: &Image<'a>) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    if image.machine != X86 {
        return out;
    }
    for mut d in scan(image, |b| matches!(b, 0x81 | 0x83)) {
        let cmp = d.decode();
        if cmp.mnemonic() != Mnemonic::Cmp
            || cmp.op0_kind() != OpKind::Memory
            || !absolute(&cmp)
            || cmp.memory_size() != MemorySize::UInt32
            || immediate(&cmp) != Some(0)
        {
            continue;
        }
        let branch = d.decode();
        if branch.mnemonic() != Mnemonic::Jbe {
            continue;
        }
        let mut pointer = d.decode();
        while pointer.mnemonic() == Mnemonic::Mov
            && pointer.op0_kind() == OpKind::Register
            && pointer.op1_kind() == OpKind::Memory
            && absolute(&pointer)
            && pointer.next_ip() < branch.near_branch_target()
        {
            pointer = d.decode();
        }
        let length = d.decode();
        let stores = [&pointer, &length].iter().all(|i| constant_store(i) && absolute(i));
        if !stores
            || branch.near_branch_target() < length.next_ip()
            || pointer.memory_displacement32() == length.memory_displacement32()
            || immediate(&length) != Some(SALT as u32)
        {
            continue;
        }
        out.extend(immediate(&pointer).and_then(|a| image.at(u64::from(a))?.get(..SALT)));
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// 盐的回退候选（加壳 exe 缺少 `.text` 引用或编译器生成了无前导 `cmp/jbe` 的赋值时使用；必须由调用方用 `STARTUP.TJS` 加密校验唯一确认）：
/// 1. 宽松 x86：`mov dword [g1], 盐地址` 后 64 字节内跟 `mov dword [g2], 0x2000`（`g1 != g2`）；
/// 2. 映像邻域标记：`V2Link\0\0` 紧前 `0x2000` 字节，以及 `forcedataxp3\0` 后 `[+13 .. +0x100]` 范围内按 16 字节对齐的 `0x2000` 字节切片。
pub fn salts_fallback<'a>(image: &Image<'a>) -> Vec<&'a [u8]> {
    let mut out = Vec::new();
    if image.machine == X86 {
        for mut d in scan(image, |b| b == 0xC7) {
            let pointer = d.decode();
            if !constant_store(&pointer) || !absolute(&pointer) {
                continue;
            }
            let Some(salt) = immediate(&pointer).and_then(|a| image.at(u64::from(a))?.get(..SALT)) else {
                continue;
            };
            let start = pointer.ip();
            while d.can_decode() {
                let next = d.decode();
                if next.ip().saturating_sub(start) > 64 || matches!(next.mnemonic(), Mnemonic::INVALID | Mnemonic::Ret | Mnemonic::Retf | Mnemonic::Int3) {
                    break;
                }
                if constant_store(&next)
                    && absolute(&next)
                    && next.memory_displacement32() != pointer.memory_displacement32()
                    && immediate(&next) == Some(SALT as u32)
                {
                    out.push(salt);
                    break;
                }
            }
        }
    }
    let bytes = image.bytes;
    for at in find_all(bytes, b"V2Link\0\0") {
        if let Some(salt) = at.checked_sub(SALT).and_then(|s| bytes.get(s..at)) {
            out.push(salt);
        }
    }
    for at in find_all(bytes, b"forcedataxp3\0") {
        let start = (at + 13).next_multiple_of(16);
        let end = (at + 0x100).min(bytes.len().saturating_sub(SALT));
        if start <= end {
            for off in (start..=end).step_by(16) {
                if let Some(salt) = bytes.get(off..off + SALT) {
                    out.push(salt);
                }
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    out
}

/// 种子：代码里缺省的 8 字节（两条 `mov [ebp-x], 立即数` 后面用 `cmovne` 选它的指针、当作 8 字节的参数传给派生函数）；
/// 有 `--xopt` 配置（第三个字是 `x`）时是配置记录后面的 8 字节。
pub fn seeds(image: &Image<'_>) -> Result<Vec<[u8; 8]>> {
    let mut out = Vec::new();
    if image.machine != X86 {
        return Ok(out);
    }
    for mut d in scan(image, |b| b == 0xC7) {
        let low = d.decode();
        if !constant_store(&low) || low.memory_base() != Register::EBP || low.memory_index() != Register::None {
            continue;
        }
        let high = d.decode();
        if !constant_store(&high)
            || high.memory_base() != Register::EBP
            || high.memory_index() != Register::None
            || low.memory_displacement32().checked_add(4) != Some(high.memory_displacement32())
        {
            continue;
        }
        let select = d.decode();
        if select.mnemonic() != Mnemonic::Cmovne || select.op0_kind() != OpKind::Register || select.op1_kind() != OpKind::Register {
            continue;
        }
        if passed_as_seed(&mut d, select.op0_register()) {
            let mut seed = [0; 8];
            let words = [low.immediate32(), high.immediate32()];
            seed.iter_mut().zip(words.iter().flat_map(|w| w.to_le_bytes())).for_each(|(a, b)| *a = b);
            out.push(seed);
        }
    }
    if !out.is_empty() {
        let configured = configured(image)?;
        if !configured.is_empty() {
            out = configured;
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// 选中的指针接着当作（指针, 8, 第一个字）传给派生函数。
fn passed_as_seed(d: &mut Decoder<'_>, register: Register) -> bool {
    let (mut pointer, mut size, mut word, mut setup) = (false, false, false, None);
    while d.can_decode() {
        let i = d.decode();
        match i.mnemonic() {
            Mnemonic::Push => match i.op0_kind() {
                OpKind::Register if i.op0_register() == register => pointer = true,
                OpKind::Immediate8to32 if i.immediate8to32() == 8 => size = true,
                OpKind::Immediate32 if i.immediate32() == 8 => size = true,
                OpKind::Memory if i.memory_base() == register && i.memory_index() == Register::None && i.memory_displacement32() == 0 => word = true,
                _ => {}
            },
            Mnemonic::Call => {
                let near = i.op0_kind() == OpKind::NearBranch32;
                // 第一次派生用的是密码，选中的指针留在不会被破坏的寄存器里。
                let kept = matches!(register, Register::EBX | Register::ESI | Register::EDI | Register::EBP);
                if !pointer && !size && !word && setup.is_none() && near && kept {
                    setup = Some(i.near_branch_target());
                    continue;
                }
                return pointer && size && word && near && setup.is_none_or(|t| t == i.near_branch_target());
            }
            Mnemonic::Mov | Mnemonic::Lea | Mnemonic::Xor if i.op0_register() == register => return false,
            Mnemonic::INVALID | Mnemonic::Ret | Mnemonic::Retf | Mnemonic::Int3 | Mnemonic::Jmp => return false,
            _ => {}
        }
    }
    false
}

/// `mov r16, [标志]; mov r32, 种子地址; cmp r16, 'x'; cmovne r32, [指针]; mov [指针], r32`。
fn configured(image: &Image<'_>) -> Result<Vec<[u8; 8]>> {
    let mut out = Vec::new();
    for mut d in scan(image, |b| b == 0x66) {
        let flag = d.decode();
        if flag.mnemonic() != Mnemonic::Mov
            || flag.op0_kind() != OpKind::Register
            || flag.op1_kind() != OpKind::Memory
            || flag.memory_size() != MemorySize::UInt16
            || !absolute(&flag)
        {
            continue;
        }
        let (pointer, compare, select, store) = (d.decode(), d.decode(), d.decode(), d.decode());
        let is_x = match compare.op1_kind() {
            OpKind::Immediate8to16 => compare.immediate8to16() == i16::from(b'x'),
            OpKind::Immediate16 => compare.immediate16() == u16::from(b'x'),
            _ => false,
        };
        if pointer.mnemonic() != Mnemonic::Mov
            || pointer.op0_kind() != OpKind::Register
            || pointer.op1_kind() != OpKind::Immediate32
            || compare.mnemonic() != Mnemonic::Cmp
            || compare.op0_kind() != OpKind::Register
            || compare.op0_register() != flag.op0_register()
            || !is_x
            || select.mnemonic() != Mnemonic::Cmovne
            || select.op0_kind() != OpKind::Register
            || select.op0_register() != pointer.op0_register()
            || select.op1_kind() != OpKind::Memory
            || !absolute(&select)
            || store.mnemonic() != Mnemonic::Mov
            || store.op0_kind() != OpKind::Memory
            || !absolute(&store)
            || store.op1_kind() != OpKind::Register
            || store.op1_register() != pointer.op0_register()
            || store.memory_displacement32() != select.memory_displacement32()
        {
            continue;
        }
        let (at, flag_at) = (u64::from(pointer.immediate32()), u64::from(flag.memory_displacement32()));
        if at.checked_sub(flag_at) != Some(20) {
            continue;
        }
        let preset = image.at(u64::from(select.memory_displacement32())).and_then(|b| u32_at(b, 0)).unwrap_or(0);
        ensure!(preset == 0, "{}", tr!("Hxv4：配置的种子指针不是静态的", "Hxv4: the configured seed pointer is not static"));
        if image.at(flag_at).and_then(|b| u16_at(b, 0)) == Some(u16::from(b'x'))
            && let Some(b) = image.at(at).and_then(|b| b.first_chunk::<8>())
        {
            out.push(*b);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个最小的 32 位 PE 映像：`.text`（可执行，RVA 0x1000）+ `.rdata`（RVA 0x2000），ImageBase 0x0040_0000。
    fn pe32(code: &[u8], rdata: &[u8]) -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x44..0x46].copy_from_slice(&X86.to_le_bytes());
        b[0x46..0x48].copy_from_slice(&2u16.to_le_bytes());
        b[0x54..0x56].copy_from_slice(&0xE0u16.to_le_bytes()); // SizeOfOptionalHeader
        let opt = 0x58;
        b[opt..opt + 2].copy_from_slice(&0x10Bu16.to_le_bytes());
        b[opt + 28..opt + 32].copy_from_slice(&0x0040_0000u32.to_le_bytes());
        b[opt + 92..opt + 96].copy_from_slice(&0u32.to_le_bytes());
        let text_raw = 0x200u32;
        let text_len = code.len().next_multiple_of(0x200).max(0x200) as u32;
        let rdata_raw = text_raw + text_len;
        let rdata_len = rdata.len().next_multiple_of(0x200).max(0x200) as u32;
        let sec = opt + 0xE0;
        // .text
        b[sec..sec + 5].copy_from_slice(b".text");
        b[sec + 12..sec + 16].copy_from_slice(&0x1000u32.to_le_bytes());
        b[sec + 16..sec + 20].copy_from_slice(&text_len.to_le_bytes());
        b[sec + 20..sec + 24].copy_from_slice(&text_raw.to_le_bytes());
        b[sec + 36..sec + 40].copy_from_slice(&0x6000_0020u32.to_le_bytes());
        // .rdata
        let sec2 = sec + 40;
        b[sec2..sec2 + 6].copy_from_slice(b".rdata");
        b[sec2 + 12..sec2 + 16].copy_from_slice(&0x2000u32.to_le_bytes());
        b[sec2 + 16..sec2 + 20].copy_from_slice(&rdata_len.to_le_bytes());
        b[sec2 + 20..sec2 + 24].copy_from_slice(&rdata_raw.to_le_bytes());
        b[sec2 + 36..sec2 + 40].copy_from_slice(&0x4000_0040u32.to_le_bytes());
        b.resize((rdata_raw + rdata_len) as usize, 0);
        b[text_raw as usize..text_raw as usize + code.len()].copy_from_slice(code);
        b[rdata_raw as usize..rdata_raw as usize + rdata.len()].copy_from_slice(rdata);
        b
    }

    #[test]
    fn fallback_salts_cover_relaxed_x86_and_packed_markers() {
        let salt: Vec<u8> = (0..SALT).map(|i| ((i * 7 + 3) & 0xFF) as u8).collect();
        // 1. 宽松 x86：无 cmp/jbe，两条 mov dword [g], imm32 间隔几条 nop。
        let mut code = Vec::new();
        // mov dword ptr [0x00410000], 0x00402000
        code.extend([0xC7, 0x05]);
        code.extend(0x0041_0000u32.to_le_bytes());
        code.extend(0x0040_2000u32.to_le_bytes());
        code.extend([0x90; 8]);
        // mov dword ptr [0x00410004], 0x2000
        code.extend([0xC7, 0x05]);
        code.extend(0x0041_0004u32.to_le_bytes());
        code.extend((SALT as u32).to_le_bytes());
        let raw = pe32(&code, &salt);
        let img = Image::parse(&raw).unwrap();
        assert!(salts(&img).is_empty());
        assert_eq!(salts_fallback(&img), [salt.as_slice()]);

        // 2. V2Link\0\0 紧前 0x2000 字节（代码段为空，模拟加壳）。
        let mut rdata = salt.clone();
        rdata.extend_from_slice(b"V2Link\0\0");
        let raw = pe32(&[], &rdata);
        let img = Image::parse(&raw).unwrap();
        assert!(salts(&img).is_empty());
        assert!(salts_fallback(&img).contains(&salt.as_slice()));

        // 3. forcedataxp3\0 后 16 字节对齐的 0x2000 字节（偏移 +0x30）。
        let mut rdata = b"forcedataxp3\0".to_vec();
        rdata.resize(0x30, 0);
        rdata.extend_from_slice(&salt);
        let raw = pe32(&[], &rdata);
        let img = Image::parse(&raw).unwrap();
        assert!(salts(&img).is_empty());
        assert!(salts_fallback(&img).contains(&salt.as_slice()));
    }
}
