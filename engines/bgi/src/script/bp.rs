//! BGI 紧凑系统虚拟机（`._bp`）反汇编、无损汇编与屏幕分辨率提取。
//! 依据：`vnlens-script/src/bgi/{compact,compact_layout}.rs`、`ona.exe` 运行时分发表 `0x1401CFB80` 与实测 `ipl._bp`。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::Codepage;

use super::opcodes::{BP_EXT_PREFIXES, BpEnc, bp_layout, bp_name, parse_bp_name};
use super::v1::{decode_bytes, encode_escaped, escape_for_asm, hex_decode, hex_encode, parse_int, split_asm_args, strip_line_comment};

/// 一条已解码的紧凑虚拟机指令。
#[derive(Debug, Clone)]
pub struct BpInst {
    pub offset: usize,
    pub size: usize,
    pub opcode: u32,
    pub args: Vec<BpArg>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BpArg {
    Int(i64),
    Tagged { tag: u64, value: i64 },
    Bytes(Vec<u8>),
    CodeTarget(usize),
    DataString { target: usize, text: String, raw: Vec<u8> },
}

/// 解析后的 `._bp` 脚本。
#[derive(Debug, Clone)]
pub struct BpScript {
    pub code_base: usize,
    pub length: usize,
    pub insts: Vec<BpInst>,
    pub labels: BTreeSet<usize>,
    pub trailing: Vec<u8>,
}

#[must_use]
pub fn is_bp(data: &[u8]) -> bool {
    data.len() >= 16 && data[..4] == [0x10, 0, 0, 0] && data[8..16] == [0; 8]
}

fn read_tagged_sleb64(data: &[u8], pos: &mut usize, tag_bits: u32) -> Result<(u64, i64)> {
    ensure!(*pos < data.len(), "{}", tr!("紧凑脚本变长数截断", "truncated compact script varint"));
    let first = data[*pos];
    *pos += 1;
    let tag = if tag_bits > 0 { u64::from(first & ((1u8 << tag_bits) - 1)) } else { 0 };
    let first_bits = 7 - tag_bits;
    let mut raw = u64::from((first & 0x7F) >> tag_bits);
    let mut shift = first_bits;
    let mut more = (first & 0x80) != 0;
    while more {
        ensure!(*pos < data.len() && shift < 64, "{}", tr!("紧凑脚本变长数溢出或截断", "compact script varint overflow or EOF"));
        let b = data[*pos];
        *pos += 1;
        raw |= u64::from(b & 0x7F) << shift;
        shift += 7;
        more = (b & 0x80) != 0;
    }
    let sign_bit = 1u64.checked_shl(shift.saturating_sub(1)).unwrap_or(0);
    let signed = if shift < 64 && (raw & sign_bit) != 0 { (raw | (!0u64 << shift)) as i64 } else { raw as i64 };
    Ok((tag, signed))
}

fn read_enc(bytes: &[u8], pos: &mut usize, enc: BpEnc) -> Result<BpArg> {
    let take = |n: usize, pos: &mut usize| -> Result<&[u8]> {
        let s = bytes.get(*pos..*pos + n).ok_or_else(|| anyhow::anyhow!("{}", tr!("紧凑脚本操作数越界", "compact script operand out of bounds")))?;
        *pos += n;
        Ok(s)
    };
    Ok(match enc {
        BpEnc::U8 => BpArg::Int(i64::from(take(1, pos)?[0])),
        BpEnc::I8 => BpArg::Int(i64::from(take(1, pos)?[0] as i8)),
        BpEnc::U16 => {
            let b = take(2, pos)?;
            BpArg::Int(i64::from(u16::from_le_bytes([b[0], b[1]])))
        }
        BpEnc::I16 => {
            let b = take(2, pos)?;
            BpArg::Int(i64::from(i16::from_le_bytes([b[0], b[1]])))
        }
        BpEnc::U32 => {
            let b = take(4, pos)?;
            BpArg::Int(i64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
        }
        BpEnc::I32 => {
            let b = take(4, pos)?;
            BpArg::Int(i64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])))
        }
        BpEnc::I64 => {
            let b = take(8, pos)?;
            BpArg::Int(i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
        }
        BpEnc::Signed => BpArg::Int(read_tagged_sleb64(bytes, pos, 0)?.1),
        BpEnc::Tagged => {
            let (tag, value) = read_tagged_sleb64(bytes, pos, 2)?;
            BpArg::Tagged { tag, value }
        }
    })
}

/// 解析 `._bp` 紧凑脚本（遵循 CFG 可达边界与字符串池下界）。
pub fn parse(data: &[u8], cp: Codepage) -> Result<BpScript> {
    ensure!(is_bp(data), "{}", tr!("不是 BGI 紧凑系统脚本（._bp）", "not a BGI compact script (._bp)"));
    let base = u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as usize;
    let length = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    let end_all = base
        .checked_add(length)
        .filter(|&e| e <= data.len())
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("._bp 脚本长度超出文件大小", "._bp script length exceeds file size")))?;
    let bytes = &data[base..end_all];

    let mut instructions: BTreeMap<usize, BpInst> = BTreeMap::new();
    let mut labels = BTreeSet::new();
    let mut data_start = length;
    let mut code_end = bytes.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let mut pending = BTreeSet::from([0usize]);

    while let Some(mut pc) = pending.pop_first() {
        while pc < data_start && !instructions.contains_key(&pc) {
            if instructions.range(..pc).next_back().is_some_and(|(_, i)| i.offset + i.size > pc) {
                bail!("{}", trf!("._bp 分支跳入操作数内部（偏移 {pc:#x}）", "._bp branch enters operand at {pc:#x}"));
            }
            let mut pos = pc;
            let code = bytes[pos];
            pos += 1;
            let mut opcode = u32::from(code);
            let mut args = Vec::new();
            match code {
                0x03 => {
                    let mode_arg = read_enc(bytes, &mut pos, BpEnc::U8)?;
                    let mode = match mode_arg {
                        BpArg::Int(v) => v as u8,
                        _ => 0,
                    };
                    args.push(mode_arg);
                    if mode < 128 {
                        for _ in 0..=mode {
                            args.push(read_enc(bytes, &mut pos, BpEnc::Signed)?);
                        }
                    } else if (mode & 0x7C) == 0 {
                        let enc = match mode & 3 {
                            0 => BpEnc::I8,
                            1 => BpEnc::I16,
                            2 => BpEnc::I32,
                            _ => BpEnc::I64,
                        };
                        args.push(read_enc(bytes, &mut pos, enc)?);
                    }
                }
                0x0B => {
                    let cnt_arg = read_enc(bytes, &mut pos, BpEnc::U8)?;
                    let count = match cnt_arg {
                        BpArg::Int(v) => v as usize,
                        _ => 0,
                    };
                    args.push(cnt_arg);
                    let raw = bytes
                        .get(pos..pos + count)
                        .ok_or_else(|| anyhow::anyhow!("{}", tr!("._bp 字节块操作数越界", "._bp byte-block operand out of bounds")))?;
                    pos += count;
                    args.push(BpArg::Bytes(raw.to_vec()));
                }
                0x15 => {
                    let flags_arg = read_enc(bytes, &mut pos, BpEnc::U8)?;
                    let flags = match flags_arg {
                        BpArg::Int(v) => v,
                        _ => 0,
                    };
                    args.push(flags_arg);
                    if (flags & 8) != 0 {
                        args.push(read_enc(bytes, &mut pos, BpEnc::I16)?);
                    }
                }
                0xE2 | 0xE3 => {
                    let cnt_arg = read_enc(bytes, &mut pos, BpEnc::U8)?;
                    let cnt = match cnt_arg {
                        BpArg::Int(v) => v,
                        _ => 0,
                    };
                    args.push(cnt_arg);
                    for _ in 0..=cnt {
                        args.push(read_enc(bytes, &mut pos, BpEnc::U16)?);
                    }
                }
                0x7F | 0x80 | 0x81 | 0x90 | 0x91 | 0x92 | 0xA0 | 0xB0 | 0xC0 | 0xD0 | 0xE0 | 0xFF => {
                    let sub = *bytes.get(pos).ok_or_else(|| anyhow::anyhow!("{}", tr!("._bp 扩展操作码截断", "truncated ._bp extended opcode")))?;
                    pos += 1;
                    opcode = (u32::from(code) << 8) | u32::from(sub);
                }
                _ => {
                    let Some(encs) = bp_layout(code) else {
                        bail!("{}", trf!("._bp 偏移 {pc:#x} 存在未知操作码 {code:#04x}", "unknown ._bp opcode {code:#04x} at {pc:#x}"));
                    };
                    for &enc in encs {
                        args.push(read_enc(bytes, &mut pos, enc)?);
                    }
                }
            }
            let target_index = match code {
                0x05 | 0x06 | 0x13 | 0xEE | 0xDE | 0xDF => Some(0),
                0x15 if args.len() == 2 => Some(1),
                0x37 | 0x3B | 0xDC | 0xDD => Some(1),
                _ => None,
            };
            if let Some(ti) = target_index
                && let Some(&BpArg::Int(rel)) = args.get(ti)
            {
                let target = (pc as i64)
                    .checked_add(rel)
                    .and_then(|v| usize::try_from(v).ok())
                    .filter(|&v| v < length)
                    .ok_or_else(|| anyhow::anyhow!("{}", trf!("._bp 偏移 {pc:#x} 的相对目标越界", "._bp relative target out of bounds at {pc:#x}")))?;
                if code == 0x05 {
                    if target < data_start {
                        data_start = target;
                        code_end = code_end.min(data_start);
                        while code_end > 0 && bytes[code_end - 1] == 0 {
                            code_end -= 1;
                        }
                    }
                    let rest = &bytes[target..];
                    let nul = rest.iter().position(|&b| b == 0).unwrap_or(rest.len());
                    let raw = rest[..nul].to_vec();
                    let text = decode_bytes(&raw, cp);
                    args[ti] = BpArg::DataString { target, text, raw };
                } else {
                    labels.insert(target);
                    pending.insert(target);
                    args[ti] = BpArg::CodeTarget(target);
                }
            }
            let size = pos - pc;
            instructions.insert(pc, BpInst { offset: pc, size, opcode, args });
            pc = pos;
            if pc >= code_end {
                break;
            }
        }
    }

    Ok(BpScript { code_base: base, length, insts: instructions.into_values().collect(), labels, trailing: data[end_all..].to_vec() })
}

/// 将解析好的 `._bp` 脚本渲染为可编辑、可无损回编的反汇编文本。
#[must_use]
pub fn disassemble(script: &BpScript, cp: Codepage) -> String {
    let mut out = String::with_capacity(script.insts.len() * 28 + 128);
    let _ = writeln!(out, "#bp");
    let _ = writeln!(out, "#encoding {}", cp.name());
    if !script.trailing.is_empty() {
        let _ = writeln!(out, "#trailing-hex {}", hex_encode(&script.trailing));
    }
    let _ = writeln!(out, ";! BGI compact script (._bp), {} instructions", script.insts.len());
    for inst in &script.insts {
        if script.labels.contains(&inst.offset) {
            let _ = writeln!(out, "L{:05x}:", inst.offset);
        }
        let known = bp_name(inst.opcode);
        let name = if !known.is_empty() {
            known.to_owned()
        } else if inst.opcode > 0xFF {
            format!("ext_{:02x}_{:02x}", inst.opcode >> 8, inst.opcode & 0xFF)
        } else {
            format!("op_{:02x}", inst.opcode)
        };
        let parts: Vec<String> = inst
            .args
            .iter()
            .map(|a| match a {
                BpArg::Int(v) => v.to_string(),
                BpArg::Tagged { tag, value } => format!("{tag:#x}:{value}"),
                BpArg::Bytes(b) => format!("bytes(\"{}\")", hex_encode(b)),
                BpArg::CodeTarget(t) => format!("L{t:05x}"),
                BpArg::DataString { text, .. } => format!("\"{}\"", escape_for_asm(text)),
            })
            .collect();
        let _ = writeln!(out, "\t{name}({});", parts.join(", "));
    }
    if let Some(last) = script.insts.last() {
        let end_off = last.offset + last.size;
        if script.labels.contains(&end_off) {
            let _ = writeln!(out, "L{end_off:05x}:");
        }
    }
    out
}

fn write_tagged_sleb64(out: &mut Vec<u8>, tag: u64, value: i64, tag_bits: u32) -> Result<()> {
    ensure!(tag_bits <= 6, "{}", tr!("变长数标签位数无效", "invalid varint tag bit width"));
    let max_tag = 1u64 << tag_bits;
    ensure!(tag < max_tag, "{}", trf!("变长数标签 {tag:#x} 超出范围", "varint tag {tag:#x} out of range"));
    let first_bits = 7 - tag_bits;
    let first_mask = (1u64 << first_bits) - 1;
    let bits = (value as u64) & first_mask;
    let mut rem = value >> first_bits;
    let mut sign_set = (bits & (1u64 << (first_bits - 1))) != 0;
    let mut done = (rem == 0 && !sign_set) || (rem == -1 && sign_set);
    let mut first = (tag as u8) | ((bits as u8) << tag_bits);
    if !done {
        first |= 0x80;
    }
    out.push(first);
    while !done {
        let chunk = (rem as u64) & 0x7F;
        let next_rem = rem >> 7;
        sign_set = (chunk & 0x40) != 0;
        done = (next_rem == 0 && !sign_set) || (next_rem == -1 && sign_set);
        let mut byte = chunk as u8;
        if !done {
            byte |= 0x80;
        }
        out.push(byte);
        rem = next_rem;
    }
    Ok(())
}

fn parse_tagged_arg(tok: &str, line_no: usize) -> Result<(u64, i64)> {
    let Some((tag_s, val_s)) = tok.split_once(':') else {
        bail!("{}", trf!("第 {line_no} 行带标签操作数格式应为 <tag>:<value>：{tok}", "line {line_no}: expected <tag>:<value> operand: {tok}"));
    };
    let tag_i = parse_int(tag_s, line_no)?;
    let tag = u64::try_from(tag_i).ok().filter(|&t| t < 4).ok_or_else(|| {
        anyhow::anyhow!("{}", trf!("第 {line_no} 行带标签操作数 tag 必须在 0..=3 之间：{tok}", "line {line_no}: tagged operand tag must be in 0..=3: {tok}"))
    })?;
    let value = parse_int(val_s, line_no)?;
    Ok((tag, value))
}

fn parse_bytes_arg(tok: &str, line_no: usize) -> Result<Vec<u8>> {
    let t = tok.trim();
    if let Some(inner) = t.strip_prefix("bytes(\"").and_then(|s| s.strip_suffix("\")")) {
        return hex_decode(inner).with_context(|| trf!("第 {line_no} 行字节块十六进制无效", "line {line_no}: invalid hex in bytes(...)"));
    }
    bail!("{}", trf!("第 {line_no} 行字节块操作数必须写成 bytes(\"...\")：{tok}", "line {line_no}: byte-block operand must use bytes(\"...\") syntax: {tok}"))
}

fn write_enc_arg(out: &mut Vec<u8>, tok: &str, enc: BpEnc, line_no: usize) -> Result<()> {
    match enc {
        BpEnc::U8 => {
            let v = parse_int(tok, line_no)?;
            let b = u8::try_from(v)
                .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 u8 操作数越界：{tok}", "line {line_no}: u8 operand out of range: {tok}")))?;
            out.push(b);
        }
        BpEnc::I8 => {
            let v = parse_int(tok, line_no)?;
            let b = i8::try_from(v)
                .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 i8 操作数越界：{tok}", "line {line_no}: i8 operand out of range: {tok}")))?;
            out.push(b as u8);
        }
        BpEnc::U16 => {
            let v = parse_int(tok, line_no)?;
            let n = u16::try_from(v)
                .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 u16 操作数越界：{tok}", "line {line_no}: u16 operand out of range: {tok}")))?;
            out.extend_from_slice(&n.to_le_bytes());
        }
        BpEnc::I16 => {
            let v = parse_int(tok, line_no)?;
            let n = i16::try_from(v)
                .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 i16 操作数越界：{tok}", "line {line_no}: i16 operand out of range: {tok}")))?;
            out.extend_from_slice(&n.to_le_bytes());
        }
        BpEnc::U32 => {
            let v = parse_int(tok, line_no)?;
            let n = u32::try_from(v)
                .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 u32 操作数越界：{tok}", "line {line_no}: u32 operand out of range: {tok}")))?;
            out.extend_from_slice(&n.to_le_bytes());
        }
        BpEnc::I32 => {
            let v = parse_int(tok, line_no)?;
            let n = i32::try_from(v)
                .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 i32 操作数越界：{tok}", "line {line_no}: i32 operand out of range: {tok}")))?;
            out.extend_from_slice(&n.to_le_bytes());
        }
        BpEnc::I64 => {
            let v = parse_int(tok, line_no)?;
            out.extend_from_slice(&v.to_le_bytes());
        }
        BpEnc::Signed => {
            let v = parse_int(tok, line_no)?;
            write_tagged_sleb64(out, 0, v, 0)?;
        }
        BpEnc::Tagged => {
            let (tag, v) = parse_tagged_arg(tok, line_no)?;
            write_tagged_sleb64(out, tag, v, 2)?;
        }
    }
    Ok(())
}

enum BpPatch {
    CodeTarget { line_no: usize, inst_pc: usize, patch_pos: usize, token: String },
    DataString { line_no: usize, inst_pc: usize, patch_pos: usize, raw: Vec<u8> },
}

/// 将 `._bp` 反汇编文本无损汇编回二进制紧凑虚拟机脚本。
pub fn assemble(text: &str, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    let mut file_cp = Codepage::Cp932;
    let mut trailing = Vec::new();
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut code = Vec::new();
    let mut patches: Vec<BpPatch> = Vec::new();

    // 预扫描 `#encoding`（确保首遍解析字符串操作数时使用正确编码）
    for raw_line in text.strip_prefix('\u{FEFF}').unwrap_or(text).lines() {
        let trimmed = raw_line.trim();
        if let Some(enc) = trimmed.strip_prefix("#encoding ") {
            file_cp = Codepage::parse(enc.trim())?;
        }
    }
    let cp = override_cp.unwrap_or(file_cp);

    for (idx, raw_line) in text.strip_prefix('\u{FEFF}').unwrap_or(text).lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with("//") {
            continue;
        }
        if trimmed == "#bp" || trimmed.starts_with("#encoding ") {
            continue;
        }
        if let Some(hex) = trimmed.strip_prefix("#trailing-hex ") {
            trailing = hex_decode(hex).with_context(|| trf!("第 {line_no} 行 #trailing-hex 无效", "line {line_no}: invalid #trailing-hex"))?;
            continue;
        }
        let clean = strip_line_comment(trimmed).trim();
        if clean.is_empty() {
            continue;
        }
        if let Some(lbl) = clean.strip_suffix(':') {
            let lbl = lbl.trim();
            ensure!(!lbl.is_empty(), "{}", trf!("第 {line_no} 行标签名为空", "line {line_no}: empty label name"));
            labels.insert(lbl.to_owned(), code.len());
            continue;
        }
        let stmt = clean.strip_suffix(';').unwrap_or(clean).trim();
        let Some(lp) = stmt.find('(') else {
            bail!("{}", trf!("第 {line_no} 行指令格式错误：{stmt}", "line {line_no}: invalid instruction syntax: {stmt}"));
        };
        ensure!(stmt.ends_with(')'), "{}", trf!("第 {line_no} 行缺少右括号：{stmt}", "line {line_no}: missing closing parenthesis: {stmt}"));
        let fname = stmt[..lp].trim();
        let argstr = &stmt[lp + 1..stmt.len() - 1];
        let opcode = parse_bp_name(fname)
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("第 {line_no} 行未知 ._bp 指令名：{fname}", "line {line_no}: unknown ._bp instruction: {fname}")))?;
        let args = split_asm_args(argstr, line_no)?;
        let inst_pc = code.len();

        if opcode > 0xFF {
            let hi = (opcode >> 8) as u8;
            let lo = (opcode & 0xFF) as u8;
            ensure!(
                BP_EXT_PREFIXES.contains(&hi),
                "{}",
                trf!("第 {line_no} 行无效 ._bp 扩展前缀：{hi:#04x}", "line {line_no}: invalid ._bp extended prefix: {hi:#04x}")
            );
            ensure!(
                args.is_empty(),
                "{}",
                trf!("第 {line_no} 行扩展指令 {fname} 不接受参数", "line {line_no}: extended instruction {fname} takes no arguments")
            );
            code.push(hi);
            code.push(lo);
            continue;
        }

        let op = opcode as u8;
        code.push(op);
        match op {
            0x03 => {
                ensure!(!args.is_empty(), "{}", trf!("第 {line_no} 行 pushx 缺少 mode 参数", "line {line_no}: pushx missing mode argument"));
                let mode_i = parse_int(&args[0], line_no)?;
                let mode = u8::try_from(mode_i)
                    .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 pushx mode 越界：{}", "line {line_no}: pushx mode out of range: {}", args[0])))?;
                code.push(mode);
                if mode < 128 {
                    let expected = 1 + usize::from(mode) + 1;
                    ensure!(
                        args.len() == expected,
                        "{}",
                        trf!(
                            "第 {line_no} 行 pushx(mode={mode}) 需要 {expected} 个参数，实际给了 {} 个",
                            "line {line_no}: pushx(mode={mode}) expects {expected} arguments, got {}",
                            args.len()
                        )
                    );
                    for a in &args[1..] {
                        write_enc_arg(&mut code, a, BpEnc::Signed, line_no)?;
                    }
                } else if (mode & 0x7C) == 0 {
                    ensure!(
                        args.len() == 2,
                        "{}",
                        trf!(
                            "第 {line_no} 行 pushx(mode={mode}) 需要 2 个参数，实际给了 {} 个",
                            "line {line_no}: pushx(mode={mode}) expects 2 arguments, got {}",
                            args.len()
                        )
                    );
                    let enc = match mode & 3 {
                        0 => BpEnc::I8,
                        1 => BpEnc::I16,
                        2 => BpEnc::I32,
                        _ => BpEnc::I64,
                    };
                    write_enc_arg(&mut code, &args[1], enc, line_no)?;
                } else {
                    ensure!(
                        args.len() == 1,
                        "{}",
                        trf!(
                            "第 {line_no} 行 pushx(mode={mode}) 需要 1 个参数，实际给了 {} 个",
                            "line {line_no}: pushx(mode={mode}) expects 1 argument, got {}",
                            args.len()
                        )
                    );
                }
            }
            0x0B => {
                ensure!(
                    args.len() == 2,
                    "{}",
                    trf!("第 {line_no} 行 store_bytes 需要 2 个参数，实际给了 {} 个", "line {line_no}: store_bytes expects 2 arguments, got {}", args.len())
                );
                let count_i = parse_int(&args[0], line_no)?;
                let count = u8::try_from(count_i).map_err(|_| {
                    anyhow::anyhow!("{}", trf!("第 {line_no} 行 store_bytes 长度越界：{}", "line {line_no}: store_bytes count out of range: {}", args[0]))
                })?;
                let bytes = parse_bytes_arg(&args[1], line_no)?;
                ensure!(
                    bytes.len() == usize::from(count),
                    "{}",
                    trf!(
                        "第 {line_no} 行 store_bytes 声明长度 {count} 与字节块实际长度 {} 不符",
                        "line {line_no}: store_bytes declared count {count} differs from byte length {}",
                        bytes.len()
                    )
                );
                code.push(count);
                code.extend_from_slice(&bytes);
            }
            0x15 => {
                ensure!(!args.is_empty(), "{}", trf!("第 {line_no} 行 jc 缺少 flags 参数", "line {line_no}: jc missing flags argument"));
                let flags_i = parse_int(&args[0], line_no)?;
                let flags = u8::try_from(flags_i)
                    .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行 jc flags 越界：{}", "line {line_no}: jc flags out of range: {}", args[0])))?;
                code.push(flags);
                if (flags & 8) != 0 {
                    ensure!(
                        args.len() == 2,
                        "{}",
                        trf!(
                            "第 {line_no} 行 jc(flags={flags}) 需要 2 个参数，实际给了 {} 个",
                            "line {line_no}: jc(flags={flags}) expects 2 arguments, got {}",
                            args.len()
                        )
                    );
                    let patch_pos = code.len();
                    code.extend_from_slice(&0i16.to_le_bytes());
                    patches.push(BpPatch::CodeTarget { line_no, inst_pc, patch_pos, token: args[1].clone() });
                } else {
                    ensure!(
                        args.len() == 1,
                        "{}",
                        trf!(
                            "第 {line_no} 行 jc(flags={flags}) 需要 1 个参数，实际给了 {} 个",
                            "line {line_no}: jc(flags={flags}) expects 1 argument, got {}",
                            args.len()
                        )
                    );
                }
            }
            0xE2 | 0xE3 => {
                ensure!(!args.is_empty(), "{}", trf!("第 {line_no} 行 {fname} 缺少计数参数", "line {line_no}: {fname} missing count argument"));
                let cnt_i = parse_int(&args[0], line_no)?;
                let cnt = u8::try_from(cnt_i).map_err(|_| {
                    anyhow::anyhow!("{}", trf!("第 {line_no} 行 {fname} 计数越界：{}", "line {line_no}: {fname} count out of range: {}", args[0]))
                })?;
                let expected = 1 + usize::from(cnt) + 1;
                ensure!(
                    args.len() == expected,
                    "{}",
                    trf!(
                        "第 {line_no} 行 {fname} 需要 {expected} 个参数，实际给了 {} 个",
                        "line {line_no}: {fname} expects {expected} arguments, got {}",
                        args.len()
                    )
                );
                code.push(cnt);
                for a in &args[1..] {
                    write_enc_arg(&mut code, a, BpEnc::U16, line_no)?;
                }
            }
            _ => {
                let Some(encs) = bp_layout(op) else {
                    bail!("{}", trf!("第 {line_no} 行不支持的 ._bp 操作码：{op:#04x}", "line {line_no}: unsupported ._bp opcode: {op:#04x}"));
                };
                ensure!(
                    args.len() == encs.len(),
                    "{}",
                    trf!(
                        "第 {line_no} 行 {fname} 需要 {} 个参数，实际给了 {} 个",
                        "line {line_no}: {fname} expects {} arguments, got {}",
                        encs.len(),
                        args.len()
                    )
                );
                let target_index = match op {
                    0x05 | 0x06 | 0x13 | 0xEE | 0xDE | 0xDF => Some(0),
                    0x37 | 0x3B | 0xDC | 0xDD => Some(1),
                    _ => None,
                };
                for (ai, (&enc, tok)) in encs.iter().zip(args.iter()).enumerate() {
                    if target_index == Some(ai) {
                        let patch_pos = code.len();
                        code.extend_from_slice(&0i16.to_le_bytes());
                        if op == 0x05 {
                            ensure!(
                                tok.len() >= 2 && tok.starts_with('"') && tok.ends_with('"'),
                                "{}",
                                trf!("第 {line_no} 行 push_string 需要双引号字符串：{tok}", "line {line_no}: push_string expects quoted string: {tok}")
                            );
                            let raw = encode_escaped(&tok[1..tok.len() - 1], cp)?;
                            ensure!(!raw.contains(&0), "{}", trf!("第 {line_no} 行字符串不能包含 NUL 字节", "line {line_no}: string cannot contain NUL byte"));
                            patches.push(BpPatch::DataString { line_no, inst_pc, patch_pos, raw });
                        } else {
                            patches.push(BpPatch::CodeTarget { line_no, inst_pc, patch_pos, token: tok.clone() });
                        }
                    } else {
                        write_enc_arg(&mut code, tok, enc, line_no)?;
                    }
                }
            }
        }
    }

    let code_end = code.len();
    let mut str_pool: Vec<u8> = Vec::new();
    let mut str_offsets: HashMap<Vec<u8>, usize> = HashMap::new();
    for patch in patches {
        match patch {
            BpPatch::CodeTarget { line_no, inst_pc, patch_pos, token } => {
                let target_pc = if let Some(&pos) = labels.get(&token) {
                    pos
                } else if let Some(hex) = token.strip_prefix('L')
                    && let Ok(v) = usize::from_str_radix(hex, 16)
                {
                    v
                } else {
                    let v = parse_int(&token, line_no)?;
                    usize::try_from(v)
                        .map_err(|_| anyhow::anyhow!("{}", trf!("第 {line_no} 行跳转目标为负数：{token}", "line {line_no}: negative jump target: {token}")))?
                };
                let rel = (target_pc as i64) - (inst_pc as i64);
                let rel16 = i16::try_from(rel).map_err(|_| {
                    anyhow::anyhow!(
                        "{}",
                        trf!("第 {line_no} 行相对跳转偏移 {rel} 超出 16 位有符号范围", "line {line_no}: relative jump {rel} exceeds i16 range")
                    )
                })?;
                code[patch_pos..patch_pos + 2].copy_from_slice(&rel16.to_le_bytes());
            }
            BpPatch::DataString { line_no, inst_pc, patch_pos, raw } => {
                let target = if let Some(&off) = str_offsets.get(&raw) {
                    off
                } else {
                    let off = code_end + str_pool.len();
                    str_pool.extend_from_slice(&raw);
                    str_pool.push(0);
                    str_offsets.insert(raw, off);
                    off
                };
                let rel = (target as i64) - (inst_pc as i64);
                let rel16 = i16::try_from(rel).map_err(|_| {
                    anyhow::anyhow!(
                        "{}",
                        trf!("第 {line_no} 行字符串相对偏移 {rel} 超出 16 位有符号范围", "line {line_no}: string relative offset {rel} exceeds i16 range")
                    )
                })?;
                code[patch_pos..patch_pos + 2].copy_from_slice(&rel16.to_le_bytes());
            }
        }
    }

    let length = u32::try_from(code.len() + str_pool.len())
        .map_err(|_| anyhow::anyhow!("{}", tr!("._bp 脚本大小超出 32 位上限", "._bp script size exceeds u32 limit")))?;
    let mut out = Vec::with_capacity(16 + code.len() + str_pool.len() + trailing.len());
    out.extend_from_slice(&0x10u32.to_le_bytes());
    out.extend_from_slice(&length.to_le_bytes());
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&code);
    out.extend_from_slice(&str_pool);
    out.extend_from_slice(&trailing);
    Ok(out)
}

/// 从 `system.arc/ipl._bp` 提取游戏屏幕分辨率：
/// 实测 FD1/FD2/HWE/ONA 的 `ipl._bp` 开头均在 `sys2_set_display_mode (0x8163)` 后紧接
/// `pushx(1, cx, cy)` + `grp1_current_surface_size_set (0x9006)`，画布分辨率为 `(cx * 2, cy * 2)`。
#[must_use]
pub fn screen_size_from_ipl(script: &BpScript) -> Option<(u32, u32)> {
    for win in script.insts.windows(2) {
        if win[1].opcode == 0x9006
            && win[0].opcode == 0x03
            && let [BpArg::Int(1), BpArg::Int(cx), BpArg::Int(cy)] = win[0].args.as_slice()
            && *cx >= 160
            && *cy >= 120
            && *cx <= 4096
            && *cy <= 2160
        {
            return Some(((*cx as u32) * 2, (*cy as u32) * 2));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tagged_sleb64_roundtrip_extremes() {
        let vals = [0, 1, -1, 15, 16, -16, -17, 63, 64, -64, -65, 128, -129, 32767, -32768, i32::MIN as i64, i32::MAX as i64, i64::MIN, i64::MAX];
        for &v in &vals {
            let mut buf = Vec::new();
            write_tagged_sleb64(&mut buf, 0, v, 0).unwrap();
            let mut pos = 0;
            let (tag, dec) = read_tagged_sleb64(&buf, &mut pos, 0).unwrap();
            assert_eq!((tag, dec, pos), (0, v, buf.len()), "untagged v={v}");
            for t in 0..4u64 {
                let mut tbuf = Vec::new();
                write_tagged_sleb64(&mut tbuf, t, v, 2).unwrap();
                let mut tpos = 0;
                let (dtag, dval) = read_tagged_sleb64(&tbuf, &mut tpos, 2).unwrap();
                assert_eq!((dtag, dval, tpos), (t, v, tbuf.len()), "tagged t={t} v={v}");
            }
        }
    }

    #[test]
    fn bp_assemble_disassemble_edit_roundtrip() {
        let src = "\
#bp
#encoding cp932
\tpushx(1, 640, 360);
\tgrp1_current_surface_size_set();
\tpush_string(\"システム\");
\tstore_bytes(3, bytes(\"01fe0a\"));
\tstore_imm(0x2:-42);
\tjc(8, L_end);
\tpush_byte(7);
L_end:
\tret();
";
        let bin = assemble(src, None).unwrap();
        assert!(is_bp(&bin));
        let parsed = parse(&bin, Codepage::Cp932).unwrap();
        assert_eq!(screen_size_from_ipl(&parsed), Some((1280, 720)));
        assert_eq!(parsed.insts.len(), 8);

        let dis = disassemble(&parsed, Codepage::Cp932);
        let bin2 = assemble(&dis, None).unwrap();
        assert_eq!(bin, bin2);

        // 修改分辨率为 1920x1080 并重新汇编
        let edited = dis.replace("pushx(1, 640, 360);", "pushx(1, 960, 540);");
        let bin3 = assemble(&edited, None).unwrap();
        let parsed3 = parse(&bin3, Codepage::Cp932).unwrap();
        assert_eq!(screen_size_from_ipl(&parsed3), Some((1920, 1080)));
    }
}
