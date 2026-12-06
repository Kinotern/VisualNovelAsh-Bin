//! `BurikoCompiledScriptVer1.00\0` 编译脚本无损反汇编、汇编与安全字符串池重写。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::encoding::{self, Codepage};

use super::opcodes::{V1Args, format_v1_name, parse_v1_name, v1_spec};

pub const V1_MAGIC: &[u8; 28] = b"BurikoCompiledScriptVer1.00\0";

/// 头部中解析出的导入表与可选导出函数表（同时完整保留原头部字节以保证零损回编）。
#[derive(Debug, Clone)]
pub struct V1Header {
    pub raw: Vec<u8>,
    pub imports: Vec<String>,
    pub exports: Vec<(String, u32)>,
}

/// 一条已解码的 v1 指令。
#[derive(Debug, Clone)]
pub struct V1Inst {
    /// 相对代码基址（`code_base`）的字节偏移。
    pub offset: usize,
    /// 指令总字节数（4 + 立即数字节数）。
    pub size: usize,
    pub op: u32,
    pub args: Vec<V1Val>,
}

/// 一条指令的单个操作数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum V1Val {
    I32(i32),
    U32(u32),
    CodeOffset(u32),
    String { offset: u32, text: String, raw: Vec<u8> },
}

/// 完整解析后的 `BurikoCompiledScriptVer1.00` 脚本。
#[derive(Debug, Clone)]
pub struct V1Script {
    pub header: V1Header,
    pub code_base: usize,
    pub code_size: usize,
    pub f07e_is_string: bool,
    pub insts: Vec<V1Inst>,
    pub labels: BTreeSet<u32>,
    pub str_pool: Vec<u8>,
}

#[must_use]
pub fn is_v1(data: &[u8]) -> bool {
    data.len() >= 32 && data.starts_with(V1_MAGIC)
}

/// 将原始字符串字节按指定编码解码（无效或不可逆字节序列用 `\xHH` 占位保留，避免乱码与回写丢失）。
pub fn decode_bytes(raw: &[u8], cp: Codepage) -> String {
    if raw.is_ascii() {
        return String::from_utf8_lossy(raw).into_owned();
    }
    if cp == Codepage::Utf8
        && let Ok(s) = std::str::from_utf8(raw)
    {
        return s.to_owned();
    }
    // BGI 运行时本身优先接受合法 UTF-8，否则按 CP932/指定代码页。
    if cp == Codepage::Cp932
        && let Ok(s) = std::str::from_utf8(raw)
        && !s.is_ascii()
    {
        return s.to_owned();
    }
    let decoded = encoding::decode(raw, cp);
    if !decoded.contains('\u{FFFD}') && encoding::encode(&decoded, cp).ok().as_deref() == Some(raw) {
        return decoded;
    }
    // 不可逆字节用转义保留，保证 `scr export` → `scr import` 逐字节无损。
    let mut out = String::with_capacity(raw.len() * 2);
    for &b in raw {
        let _ = write!(out, "\\x{b:02x}");
    }
    out
}

/// 将含转义（`\\`、`\"`、`\n`、`\r`、`\t`、`\xHH`）的汇编字符串编回字节。
pub fn encode_escaped(escaped: &str, cp: Codepage) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(escaped.len());
    let mut plain = String::new();
    let flush = |plain: &mut String, out: &mut Vec<u8>| -> Result<()> {
        if !plain.is_empty() {
            let b = encoding::encode(plain, cp).with_context(|| trf!("字符串无法用 {} 编码：{plain}", "cannot encode string with {}: {plain}", cp.name()))?;
            out.extend_from_slice(&b);
            plain.clear();
        }
        Ok(())
    };
    let mut chars = escaped.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\\' {
            plain.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => plain.push('\n'),
            Some('r') => plain.push('\r'),
            Some('t') => plain.push('\t'),
            Some('\\') => plain.push('\\'),
            Some('"') => plain.push('"'),
            Some('x') => {
                let (Some(h1), Some(h2)) = (chars.next(), chars.next()) else {
                    bail!("{}", tr!("字符串中的 \\x 转义不完整", "incomplete \\x escape in string"));
                };
                let hex = format!("{h1}{h2}");
                let byte = u8::from_str_radix(&hex, 16).with_context(|| trf!("无效的十六进制转义：\\x{hex}", "invalid hex escape: \\x{hex}"))?;
                flush(&mut plain, &mut out)?;
                out.push(byte);
            }
            Some(other) => {
                plain.push('\\');
                plain.push(other);
            }
            None => plain.push('\\'),
        }
    }
    flush(&mut plain, &mut out)?;
    Ok(out)
}

/// 将字符串转义为反汇编文本中的双引号字面量内容。
#[must_use]
pub fn escape_for_asm(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                // 保留 `decode_bytes` 生成的 `\xHH` 原始字节转义
                let mut look = chars.clone();
                if look.next() == Some('x') && look.next().is_some_and(|h| h.is_ascii_hexdigit()) && look.next().is_some_and(|h| h.is_ascii_hexdigit()) {
                    out.push('\\');
                } else {
                    out.push_str("\\\\");
                }
            }
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

fn read_u32(data: &[u8], pos: usize) -> Result<u32> {
    let b = data.get(pos..pos + 4).ok_or_else(|| anyhow::anyhow!("{}", trf!("偏移 {pos:#x} 处读取 32 位整数越界", "u32 read out of bounds at {pos:#x}")))?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn read_cstr_at(code: &[u8], off: usize) -> Result<&[u8]> {
    let rest = code.get(off..).ok_or_else(|| anyhow::anyhow!("{}", trf!("字符串偏移 {off:#x} 越界", "string offset {off:#x} out of range")))?;
    let nul = rest
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| anyhow::anyhow!("{}", trf!("偏移 {off:#x} 处的字符串缺少 NUL 结尾", "unterminated string at {off:#x}")))?;
    Ok(&rest[..nul])
}

type ExportSlot = (String, u32, usize);
type HeaderExportSlots = (Vec<String>, Vec<ExportSlot>, Option<usize>);

fn parse_header_export_slots(raw: &[u8], cp: Codepage) -> HeaderExportSlots {
    let mut imports = Vec::new();
    let mut exports = Vec::new();
    let mut exports_pos = None;
    if raw.len() >= 0x24 {
        let count = u32::from_le_bytes([raw[0x20], raw[0x21], raw[0x22], raw[0x23]]) as usize;
        let mut pos = 0x24usize;
        let mut ok = true;
        for _ in 0..count {
            let Some(rel_nul) = raw.get(pos..).and_then(|s| s.iter().position(|&b| b == 0)) else {
                ok = false;
                break;
            };
            imports.push(decode_bytes(&raw[pos..pos + rel_nul], cp));
            pos += rel_nul + 1;
        }
        if ok {
            exports_pos = Some(pos);
        }
        // 解析可选导出函数表（count + (cstr name, u32 code_offset)*count）
        if ok && pos + 4 <= raw.len() {
            let exp_cnt = u32::from_le_bytes([raw[pos], raw[pos + 1], raw[pos + 2], raw[pos + 3]]) as usize;
            if exp_cnt > 0 && exp_cnt < 4096 {
                let mut ep = pos + 4;
                let mut cand = Vec::with_capacity(exp_cnt);
                let mut valid = true;
                for _ in 0..exp_cnt {
                    while ep < raw.len() && raw[ep] == 0 {
                        ep += 1;
                    }
                    let Some(rel_nul) = raw.get(ep..).and_then(|s| s.iter().position(|&b| b == 0)) else {
                        valid = false;
                        break;
                    };
                    let name = decode_bytes(&raw[ep..ep + rel_nul], cp);
                    ep += rel_nul + 1;
                    if ep + 4 > raw.len() || name.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic()) {
                        valid = false;
                        break;
                    }
                    let off = u32::from_le_bytes([raw[ep], raw[ep + 1], raw[ep + 2], raw[ep + 3]]);
                    cand.push((name, off, ep));
                    ep += 4;
                }
                if valid && cand.windows(2).all(|w| w[0].1 <= w[1].1) && raw[ep..].iter().all(|&b| b == 0) {
                    exports = cand;
                }
            }
        }
    }
    (imports, exports, exports_pos)
}

fn parse_header(raw: &[u8], cp: Codepage) -> V1Header {
    let (imports, slots, _) = parse_header_export_slots(raw, cp);
    let exports = slots.into_iter().map(|(name, off, _)| (name, off)).collect();
    V1Header { raw: raw.to_vec(), imports, exports }
}

/// 区分 `0x016` 是 0 参数（现代 BGI）还是 1 参数（旧版 BGI）：向后看最多 20 条指令链的合法度。
fn op_chain_score(code: &[u8], pos: usize, depth: usize, memo: &mut HashMap<(usize, usize), i32>) -> i32 {
    if depth == 0 {
        return 0;
    }
    if let Some(&v) = memo.get(&(pos, depth)) {
        return v;
    }
    let Ok(op) = read_u32(code, pos) else {
        return -1_000_000;
    };
    let Some((args, _)) = v1_spec(op) else {
        return -1_000_000;
    };
    let step1 = 4 + args.byte_len();
    let mut best = if pos + step1 <= code.len() { 1 + op_chain_score(code, pos + step1, depth - 1, memo) } else { -1_000_000 };
    if op == 0x016 && pos + 4 <= code.len() {
        let s0 = 1 + op_chain_score(code, pos + 4, depth - 1, memo);
        if s0 > best {
            best = s0;
        }
    }
    memo.insert((pos, depth), best);
    best
}

fn f016_has_arg(code: &[u8], pos: usize, memo: &mut HashMap<(usize, usize), i32>) -> bool {
    if pos + 8 > code.len() {
        return false;
    }
    let no_arg = op_chain_score(code, pos + 4, 20, memo);
    let with_arg = op_chain_score(code, pos + 8, 20, memo);
    with_arg > no_arg
}

fn looks_like_f07e_string(code: &[u8], pos: usize) -> bool {
    let Ok(off) = read_u32(code, pos + 4) else {
        return false;
    };
    let off = off as usize;
    if off < pos + 8 || off >= code.len() {
        return false;
    }
    let Ok(raw) = read_cstr_at(code, off) else {
        return false;
    };
    raw.len() >= 2 && raw[0].is_ascii_alphabetic() && raw.iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_')
}

/// 确定代码段末尾：找到最后一个指令结束位置（受所有已知字符串偏移下界与尾随 `0x0F4` 约束）。
fn find_code_limit(code: &[u8], memo: &mut HashMap<(usize, usize), i32>) -> (usize, bool) {
    let mut pos = 0usize;
    let mut limit = code.len();
    let mut f07e_str = false;
    while pos + 4 <= limit {
        let Ok(op) = read_u32(code, pos) else {
            break;
        };
        let Some((args, _)) = v1_spec(op) else {
            break;
        };
        let extra = if op == 0x016 && !f016_has_arg(code, pos, memo) { 0 } else { args.byte_len() };
        if pos + 4 + extra > limit {
            break;
        }
        if op == 0x07E && looks_like_f07e_string(code, pos) {
            f07e_str = true;
        }
        if matches!(op, 0x003 | 0x07F)
            && let Ok(str_off) = read_u32(code, pos + 4)
        {
            let off = str_off as usize;
            if off > pos + 4 + extra && off < limit {
                limit = off;
            }
        }
        pos += 4 + extra;
    }
    // 若代码段后面没有引用字符串，则以最后一个 `0x0F4`（脚本结束）收尾
    if limit == code.len() && pos < code.len() {
        limit = pos;
    }
    (limit.min(pos), f07e_str)
}

/// 解析整份 `BurikoCompiledScriptVer1.00` 脚本。
pub fn parse(data: &[u8], cp: Codepage) -> Result<V1Script> {
    ensure!(is_v1(data), "{}", tr!("不是 BurikoCompiledScriptVer1.00 编译脚本", "not a BurikoCompiledScriptVer1.00 script"));
    let extent = read_u32(data, 28)? as usize;
    ensure!(extent >= 4, "{}", tr!("脚本头长度小于 4 字节", "script header extent smaller than 4 bytes"));
    let code_base = 28usize
        .checked_add(extent)
        .filter(|&b| b <= data.len())
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("脚本头长度越界", "script header extent exceeds file size")))?;
    let header = parse_header(&data[..code_base], cp);
    let code = &data[code_base..];
    let mut f016_memo = HashMap::new();
    let (code_size, f07e_is_string) = find_code_limit(code, &mut f016_memo);
    let mut insts = Vec::new();
    let mut labels = BTreeSet::new();
    for &(_, off) in &header.exports {
        if (off as usize) <= code_size {
            labels.insert(off);
        }
    }
    let mut pos = 0usize;
    while pos + 4 <= code_size {
        let op = read_u32(code, pos)?;
        let Some((args_kind, _)) = v1_spec(op) else {
            bail!("{}", trf!("偏移 {:#x} 处出现未知操作码 {op:#x}", "unknown opcode {op:#x} at offset {:#x}", code_base + pos));
        };
        let effective_kind = if op == 0x016 && !f016_has_arg(code, pos, &mut f016_memo) { V1Args::None } else { args_kind };
        let size = 4 + effective_kind.byte_len();
        ensure!(pos + size <= code_size, "{}", trf!("偏移 {:#x} 处的指令操作数越界", "instruction operands out of bounds at {:#x}", code_base + pos));
        let mut args = Vec::new();
        match effective_kind {
            V1Args::None => {}
            V1Args::I32 => args.push(V1Val::I32(read_u32(code, pos + 4)? as i32)),
            V1Args::U32 => args.push(V1Val::U32(read_u32(code, pos + 4)?)),
            V1Args::Offset => {
                let target = read_u32(code, pos + 4)?;
                labels.insert(target);
                args.push(V1Val::CodeOffset(target));
            }
            V1Args::String => {
                let off = read_u32(code, pos + 4)?;
                let raw = read_cstr_at(code, off as usize)?.to_vec();
                let text = decode_bytes(&raw, cp);
                args.push(V1Val::String { offset: off, text, raw });
            }
            V1Args::F07e => {
                let v = read_u32(code, pos + 4)?;
                if f07e_is_string {
                    let raw = read_cstr_at(code, v as usize)?.to_vec();
                    let text = decode_bytes(&raw, cp);
                    args.push(V1Val::String { offset: v, text, raw });
                } else {
                    labels.insert(v);
                    args.push(V1Val::CodeOffset(v));
                }
            }
            V1Args::Line => {
                let off = read_u32(code, pos + 4)?;
                let lno = read_u32(code, pos + 8)? as i32;
                let raw = read_cstr_at(code, off as usize)?.to_vec();
                let text = decode_bytes(&raw, cp);
                args.push(V1Val::String { offset: off, text, raw });
                args.push(V1Val::I32(lno));
            }
            V1Args::Triple => {
                args.push(V1Val::U32(read_u32(code, pos + 4)?));
                args.push(V1Val::I32(read_u32(code, pos + 8)? as i32));
                args.push(V1Val::I32(read_u32(code, pos + 12)? as i32));
            }
        }
        insts.push(V1Inst { offset: pos, size, op, args });
        pos += size;
    }
    Ok(V1Script { header, code_base, code_size, f07e_is_string, insts, labels, str_pool: code[code_size..].to_vec() })
}

/// 将已解析的 v1 脚本渲染为可编辑、可无损回编的反汇编文本。
#[must_use]
pub fn disassemble(script: &V1Script, cp: Codepage) -> String {
    let mut out = String::with_capacity(script.insts.len() * 32 + 256);
    let _ = writeln!(out, "#v1");
    let _ = writeln!(out, "#encoding {}", cp.name());
    let _ = writeln!(out, "#header-hex {}", hex_encode(&script.header.raw));
    for imp in &script.header.imports {
        let _ = writeln!(out, ";! import \"{}\"", escape_for_asm(imp));
    }
    let mut export_by_off: HashMap<u32, Vec<&str>> = HashMap::new();
    for (name, off) in &script.header.exports {
        let _ = writeln!(out, "#export \"{}\" L{off:05x}", escape_for_asm(name));
        export_by_off.entry(*off).or_default().push(name.as_str());
    }
    out.push('\n');
    for inst in &script.insts {
        let off = inst.offset as u32;
        if let Some(names) = export_by_off.get(&off) {
            for nm in names {
                let _ = writeln!(out, ";! --- export {nm} ---");
            }
        }
        if script.labels.contains(&off) {
            let _ = writeln!(out, "L{off:05x}:");
        }
        let name = format_v1_name(inst.op);
        let args_str = format_args(&inst.args);
        let _ = writeln!(out, "\t{name}({args_str});");
    }
    let end_off = script.code_size as u32;
    if script.labels.contains(&end_off) {
        let _ = writeln!(out, "L{end_off:05x}:");
    }
    out
}

#[must_use]
pub fn format_args(args: &[V1Val]) -> String {
    let mut parts = Vec::with_capacity(args.len());
    for a in args {
        match a {
            V1Val::I32(v) => parts.push(v.to_string()),
            V1Val::U32(v) => parts.push(format!("{v:#x}")),
            V1Val::CodeOffset(o) => parts.push(format!("L{o:05x}")),
            V1Val::String { text, .. } => parts.push(format!("\"{}\"", escape_for_asm(text))),
        }
    }
    parts.join(", ")
}

pub(super) fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

pub(super) fn hex_decode(s: &str) -> Result<Vec<u8>> {
    let s = s.trim();
    ensure!(s.len().is_multiple_of(2), "{}", tr!("十六进制头长度必须为偶数", "hex header length must be even"));
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        let txt = std::str::from_utf8(pair).context("hex utf8")?;
        out.push(u8::from_str_radix(txt, 16).with_context(|| trf!("无效的十六进制字节：{txt}", "invalid hex byte: {txt}"))?);
    }
    Ok(out)
}

pub(super) fn split_asm_args(argstr: &str, line_no: usize) -> Result<Vec<String>> {
    let argstr = argstr.trim();
    if argstr.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quote = false;
    let mut esc = false;
    for c in argstr.chars() {
        if in_quote {
            cur.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_quote = false;
            }
        } else if c == '"' {
            in_quote = true;
            cur.push(c);
        } else if c == ',' {
            out.push(cur.trim().to_owned());
            cur.clear();
        } else {
            cur.push(c);
        }
    }
    ensure!(!in_quote, "{}", trf!("第 {line_no} 行字符串引号未闭合", "line {line_no}: unclosed string quote"));
    out.push(cur.trim().to_owned());
    Ok(out)
}

pub(super) fn strip_line_comment(line: &str) -> &str {
    let mut in_quote = false;
    let mut esc = false;
    for (i, c) in line.char_indices() {
        if in_quote {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_quote = false;
            }
        } else if c == '"' {
            in_quote = true;
        } else if (c == ';' && (line[i..].starts_with("; ") || line[i..].starts_with(";!"))) || (c == '/' && line[i..].starts_with("//")) {
            return &line[..i];
        }
    }
    line
}

pub(super) fn parse_int(tok: &str, line_no: usize) -> Result<i64> {
    let t = tok.trim();
    if let Some(hex) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).with_context(|| trf!("第 {line_no} 行无效十六进制数：{t}", "line {line_no}: invalid hex integer: {t}"))
    } else if let Some(hex) = t.strip_prefix("-0x").or_else(|| t.strip_prefix("-0X")) {
        Ok(-i64::from_str_radix(hex, 16).with_context(|| trf!("第 {line_no} 行无效十六进制数：{t}", "line {line_no}: invalid hex integer: {t}"))?)
    } else {
        t.parse::<i64>().with_context(|| trf!("第 {line_no} 行无效整数：{t}", "line {line_no}: invalid integer: {t}"))
    }
}

fn parse_export_directive(rest: &str, line_no: usize) -> Result<(String, String)> {
    let rest = rest.trim();
    ensure!(rest.starts_with('"'), "{}", trf!("第 {line_no} 行 #export 缺少函数名引号", "line {line_no}: #export missing quoted function name"));
    let mut esc = false;
    let mut end_quote = None;
    for (i, c) in rest[1..].char_indices() {
        if esc {
            esc = false;
        } else if c == '\\' {
            esc = true;
        } else if c == '"' {
            end_quote = Some(1 + i);
            break;
        }
    }
    let Some(eq) = end_quote else {
        bail!("{}", trf!("第 {line_no} 行 #export 函数名引号未闭合", "line {line_no}: unclosed quote in #export"));
    };
    let raw_name = &rest[1..eq];
    let name_bytes = encode_escaped(raw_name, Codepage::Utf8)?;
    let name =
        String::from_utf8(name_bytes).with_context(|| trf!("第 {line_no} 行 #export 函数名不是合法 UTF-8", "line {line_no}: invalid UTF-8 in #export name"))?;
    let label = rest[eq + 1..].trim();
    ensure!(!label.is_empty(), "{}", trf!("第 {line_no} 行 #export 缺少目标标签", "line {line_no}: #export missing target label"));
    Ok((name, label.to_owned()))
}

fn rewrite_header_exports(hdr: &mut Vec<u8>, exports_pos: usize, resolved: &[(String, u32)]) -> Result<()> {
    hdr.truncate(exports_pos);
    let exp_cnt = u32::try_from(resolved.len()).map_err(|_| anyhow::anyhow!("{}", tr!("导出函数数量超出 32 位上限", "export count exceeds u32 limit")))?;
    hdr.extend_from_slice(&exp_cnt.to_le_bytes());
    for (name, off) in resolved {
        ensure!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_graphic()),
            "{}",
            trf!("导出函数名必须是可见 ASCII 字符：{name}", "export function name must be printable ASCII: {name}")
        );
        hdr.extend_from_slice(name.as_bytes());
        hdr.push(0);
        hdr.extend_from_slice(&off.to_le_bytes());
    }
    let extent = u32::try_from(hdr.len() - 28).map_err(|_| anyhow::anyhow!("{}", tr!("脚本头长度超出 32 位上限", "script header extent exceeds u32 limit")))?;
    hdr[28..32].copy_from_slice(&extent.to_le_bytes());
    Ok(())
}

/// 将反汇编文本重新汇编为 `BurikoCompiledScriptVer1.00` 二进制脚本。
pub fn assemble(text: &str, override_cp: Option<Codepage>) -> Result<Vec<u8>> {
    let mut header_raw: Option<Vec<u8>> = None;
    let mut file_cp = Codepage::Cp932;
    let mut labels: HashMap<String, usize> = HashMap::new();
    let mut exports_decl: Vec<(usize, String, String)> = Vec::new();
    let mut parsed: Vec<(usize, u32, V1Args, Vec<String>)> = Vec::new();
    let mut code_pos = 0usize;

    for (idx, raw_line) in text.strip_prefix('\u{FEFF}').unwrap_or(text).lines().enumerate() {
        let line_no = idx + 1;
        let trimmed = raw_line.trim();
        if let Some(rest) = trimmed.strip_prefix("#export ") {
            let (name, label) = parse_export_directive(rest, line_no)?;
            exports_decl.push((line_no, name, label));
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("; export ")
            && rest.trim_start().starts_with('"')
        {
            let (name, label) = parse_export_directive(rest, line_no)?;
            exports_decl.push((line_no, name, label));
            continue;
        }
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with("//") {
            continue;
        }
        if trimmed == "#v1" {
            continue;
        }
        if let Some(enc) = trimmed.strip_prefix("#encoding ") {
            file_cp = Codepage::parse(enc.trim())?;
            continue;
        }
        if let Some(hex) = trimmed.strip_prefix("#header-hex ") {
            header_raw = Some(hex_decode(hex)?);
            continue;
        }
        let clean = strip_line_comment(trimmed).trim();
        if clean.is_empty() {
            continue;
        }
        if let Some(lbl) = clean.strip_suffix(':') {
            let lbl = lbl.trim();
            ensure!(!lbl.is_empty(), "{}", trf!("第 {line_no} 行标签名为空", "line {line_no}: empty label name"));
            labels.insert(lbl.to_owned(), code_pos);
            continue;
        }
        let stmt = clean.strip_suffix(';').unwrap_or(clean).trim();
        let Some(lp) = stmt.find('(') else {
            bail!("{}", trf!("第 {line_no} 行指令格式错误：{stmt}", "line {line_no}: invalid instruction syntax: {stmt}"));
        };
        ensure!(stmt.ends_with(')'), "{}", trf!("第 {line_no} 行缺少右括号：{stmt}", "line {line_no}: missing closing parenthesis: {stmt}"));
        let fname = stmt[..lp].trim();
        let argstr = &stmt[lp + 1..stmt.len() - 1];
        let op = parse_v1_name(fname)
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("第 {line_no} 行未知指令名：{fname}", "line {line_no}: unknown instruction: {fname}")))?;
        let (mut kind, _) =
            v1_spec(op).ok_or_else(|| anyhow::anyhow!("{}", trf!("第 {line_no} 行未知操作码：{op:#x}", "line {line_no}: unknown opcode: {op:#x}")))?;
        let args = split_asm_args(argstr, line_no)?;
        if op == 0x016 && args.is_empty() {
            kind = V1Args::None;
        }
        let expected_args = match kind {
            V1Args::None => 0,
            V1Args::I32 | V1Args::U32 | V1Args::Offset | V1Args::String | V1Args::F07e => 1,
            V1Args::Line => 2,
            V1Args::Triple => 3,
        };
        ensure!(
            args.len() == expected_args,
            "{}",
            trf!(
                "第 {line_no} 行 {fname} 需要 {expected_args} 个参数，实际给了 {} 个",
                "line {line_no}: {fname} expects {expected_args} arguments, got {}",
                args.len()
            )
        );
        code_pos += 4 + kind.byte_len();
        parsed.push((line_no, op, kind, args));
    }

    let cp = override_cp.unwrap_or(file_cp);
    let code_size = code_pos;
    let mut str_pool = Vec::new();
    let mut str_offsets: HashMap<Vec<u8>, u32> = HashMap::new();
    let mut intern = |raw: Vec<u8>| -> Result<u32> {
        if let Some(&off) = str_offsets.get(&raw) {
            return Ok(off);
        }
        let off = u32::try_from(code_size + str_pool.len())
            .map_err(|_| anyhow::anyhow!("{}", tr!("脚本字符串偏移超出 32 位上限", "script string offset exceeds 32-bit limit")))?;
        str_pool.extend_from_slice(&raw);
        str_pool.push(0);
        str_offsets.insert(raw, off);
        Ok(off)
    };

    let mut code = Vec::with_capacity(code_size);
    for (line_no, op, kind, args) in &parsed {
        code.extend_from_slice(&op.to_le_bytes());
        let resolve_label = |tok: &str| -> Result<u32> {
            if let Some(&pos) = labels.get(tok) {
                return Ok(pos as u32);
            }
            if let Some(hex) = tok.strip_prefix('L')
                && let Ok(v) = u32::from_str_radix(hex, 16)
            {
                return Ok(v);
            }
            Ok(parse_int(tok, *line_no)? as u32)
        };
        let parse_str_arg = |tok: &str| -> Result<Vec<u8>> {
            ensure!(
                tok.len() >= 2 && tok.starts_with('"') && tok.ends_with('"'),
                "{}",
                trf!("第 {line_no} 行需要双引号字符串：{tok}", "line {line_no}: expected quoted string: {tok}")
            );
            encode_escaped(&tok[1..tok.len() - 1], cp)
        };
        match kind {
            V1Args::None => {}
            V1Args::I32 => code.extend_from_slice(&(parse_int(&args[0], *line_no)? as i32).to_le_bytes()),
            V1Args::U32 => code.extend_from_slice(&(parse_int(&args[0], *line_no)? as u32).to_le_bytes()),
            V1Args::Offset => code.extend_from_slice(&resolve_label(&args[0])?.to_le_bytes()),
            V1Args::String => {
                let raw = parse_str_arg(&args[0])?;
                code.extend_from_slice(&intern(raw)?.to_le_bytes());
            }
            V1Args::F07e => {
                if args[0].starts_with('"') {
                    let raw = parse_str_arg(&args[0])?;
                    code.extend_from_slice(&intern(raw)?.to_le_bytes());
                } else {
                    code.extend_from_slice(&resolve_label(&args[0])?.to_le_bytes());
                }
            }
            V1Args::Line => {
                let raw = parse_str_arg(&args[0])?;
                code.extend_from_slice(&intern(raw)?.to_le_bytes());
                code.extend_from_slice(&(parse_int(&args[1], *line_no)? as i32).to_le_bytes());
            }
            V1Args::Triple => {
                code.extend_from_slice(&(parse_int(&args[0], *line_no)? as u32).to_le_bytes());
                code.extend_from_slice(&(parse_int(&args[1], *line_no)? as i32).to_le_bytes());
                code.extend_from_slice(&(parse_int(&args[2], *line_no)? as i32).to_le_bytes());
            }
        }
    }

    let resolve_export_offset = |tok: &str, line_no: usize| -> Result<u32> {
        if let Some(&pos) = labels.get(tok) {
            return u32::try_from(pos).map_err(|_| anyhow::anyhow!("{}", tr!("导出函数偏移超出 32 位上限", "export offset exceeds u32 limit")));
        }
        if let Some(hex) = tok.strip_prefix('L')
            && let Ok(v) = u32::from_str_radix(hex, 16)
        {
            return Ok(v);
        }
        Ok(parse_int(tok, line_no)? as u32)
    };
    let mut resolved_exports: Vec<(String, u32)> = Vec::with_capacity(exports_decl.len());
    for (line_no, name, tok) in &exports_decl {
        resolved_exports.push((name.clone(), resolve_export_offset(tok, *line_no)?));
    }

    let hdr = match header_raw {
        Some(mut h) => {
            ensure!(
                is_v1(&h),
                "{}",
                tr!("#header-hex 不是合法的 BurikoCompiledScriptVer1.00 头", "#header-hex is not a valid BurikoCompiledScriptVer1.00 header")
            );
            let (_, slots, exports_pos) = parse_header_export_slots(&h, cp);
            if !resolved_exports.is_empty() {
                let same_layout = slots.len() == resolved_exports.len() && slots.iter().zip(resolved_exports.iter()).all(|((sn, _, _), (rn, _))| sn == rn);
                if same_layout {
                    for ((_, _, byte_pos), (_, new_off)) in slots.iter().zip(resolved_exports.iter()) {
                        h[*byte_pos..*byte_pos + 4].copy_from_slice(&new_off.to_le_bytes());
                    }
                } else if let Some(pos) = exports_pos {
                    rewrite_header_exports(&mut h, pos, &resolved_exports)?;
                }
            } else if !slots.is_empty() {
                for (_, orig_off, byte_pos) in &slots {
                    let lbl = format!("L{orig_off:05x}");
                    if let Some(&new_pos) = labels.get(&lbl) {
                        let new_off =
                            u32::try_from(new_pos).map_err(|_| anyhow::anyhow!("{}", tr!("导出函数偏移超出 32 位上限", "export offset exceeds u32 limit")))?;
                        h[*byte_pos..*byte_pos + 4].copy_from_slice(&new_off.to_le_bytes());
                    }
                }
            }
            h
        }
        None => {
            if resolved_exports.is_empty() {
                let mut h = vec![0u8; 64];
                h[..28].copy_from_slice(V1_MAGIC);
                h[28..32].copy_from_slice(&36u32.to_le_bytes());
                h
            } else {
                let mut h = vec![0u8; 0x24];
                h[..28].copy_from_slice(V1_MAGIC);
                rewrite_header_exports(&mut h, 0x24, &resolved_exports)?;
                h
            }
        }
    };
    let mut out = Vec::with_capacity(hdr.len() + code.len() + str_pool.len());
    out.extend_from_slice(&hdr);
    out.extend_from_slice(&code);
    out.extend_from_slice(&str_pool);
    Ok(out)
}

/// 零漂移字符串回注：保留头部与代码段逐字节不变，仅把 `replacements`（键为 `push_string` 指令相对代码基址的字节偏移）
/// 指向的新字符串追加/重排到字符串池，并更新对应 `push_string` 的 32 位偏移。
/// 绝不改变任何代码地址、跳转目标或导出函数偏移。
pub fn patch_strings(original: &[u8], replacements: &BTreeMap<usize, String>, write_cp: Codepage) -> Result<Vec<u8>> {
    ensure!(is_v1(original), "{}", tr!("不是 BurikoCompiledScriptVer1.00 编译脚本", "not a BurikoCompiledScriptVer1.00 script"));
    let extent = read_u32(original, 28)? as usize;
    let code_base = 28usize
        .checked_add(extent)
        .filter(|&b| b <= original.len())
        .ok_or_else(|| anyhow::anyhow!("{}", tr!("脚本头长度越界", "script header extent exceeds file size")))?;
    let mut out = original.to_vec();
    let mut appended_cache: HashMap<Vec<u8>, u32> = HashMap::new();
    for (&inst_rel_off, new_text) in replacements {
        let abs = code_base
            .checked_add(inst_rel_off)
            .filter(|&a| a + 8 <= original.len())
            .ok_or_else(|| anyhow::anyhow!("{}", trf!("指令偏移 {inst_rel_off:#x} 越界", "instruction offset {inst_rel_off:#x} out of bounds")))?;
        let op = read_u32(&out, abs)?;
        ensure!(
            op == 0x0003,
            "{}",
            trf!("偏移 {inst_rel_off:#x} 处的指令不是 push_string（实际为 {op:#x}）", "instruction at {inst_rel_off:#x} is not push_string (found {op:#x})")
        );
        let encoded = encode_escaped(new_text, write_cp)?;
        ensure!(!encoded.contains(&0), "{}", tr!("译文编码结果包含 NUL 字节", "encoded translation contains NUL byte"));
        let new_rel_off = if let Some(&cached) = appended_cache.get(&encoded) {
            cached
        } else {
            let off = u32::try_from(out.len() - code_base)
                .map_err(|_| anyhow::anyhow!("{}", tr!("脚本追加字符串后超出 32 位偏移上限", "patched script exceeds 32-bit string offset")))?;
            out.extend_from_slice(&encoded);
            out.push(0);
            appended_cache.insert(encoded, off);
            off
        };
        out[abs + 4..abs + 8].copy_from_slice(&new_rel_off.to_le_bytes());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_assemble_disassemble_and_patch_roundtrip() {
        let asm = "\
#v1
#encoding cp932
\tpush_dword(1);
\tpush_string(\"桜雅\");
\tpush_string(\"「こんにちは」\");
\tf_PrintMessage();
\tf_TerminateExecutionOfScript();
";
        let bin = assemble(asm, None).unwrap();
        let parsed = parse(&bin, Codepage::Cp932).unwrap();
        assert_eq!(parsed.insts.len(), 5);
        let dis = disassemble(&parsed, Codepage::Cp932);
        let bin2 = assemble(&dis, None).unwrap();
        assert_eq!(bin, bin2);

        // 零漂移字符串回注（更长的 GBK 中文文本）
        let mut rep = BTreeMap::new();
        rep.insert(parsed.insts[2].offset, "「你好，这是一句更长的中文译文测试」".to_owned());
        let patched = patch_strings(&bin, &rep, Codepage::Gbk).unwrap();
        let p2 = parse(&patched, Codepage::Gbk).unwrap();
        assert_eq!(p2.insts.len(), 5);
        assert_eq!(p2.insts[2].offset, parsed.insts[2].offset);
        assert!(matches!(&p2.insts[2].args[0], V1Val::String { text, .. } if text == "「你好，这是一句更长的中文译文测试」"));
    }

    #[test]
    fn v1_assemble_updates_export_table_offsets_after_inserting_instructions() {
        let asm = "\
#v1
#encoding cp932
#export \"main\" L_main
#export \"helper\" L_helper
L_main:
\tpush_dword(1);
\tret();
L_helper:
\tpush_dword(2);
\tret();
";
        let bin = assemble(asm, None).unwrap();
        let parsed = parse(&bin, Codepage::Cp932).unwrap();
        assert_eq!(parsed.header.exports, vec![("main".to_owned(), 0), ("helper".to_owned(), 12)]);

        // 反汇编后在 helper 前插入两条 push_dword 指令（16 字节）并重新汇编
        let dis = disassemble(&parsed, Codepage::Cp932);
        assert!(dis.contains("#export \"main\" L00000"));
        assert!(dis.contains("#export \"helper\" L0000c"));
        let edited = dis.replace("L0000c:", "\tpush_dword(10);\n\tpush_dword(20);\nL0000c:");
        let bin2 = assemble(&edited, None).unwrap();
        let parsed2 = parse(&bin2, Codepage::Cp932).unwrap();
        assert_eq!(parsed2.header.exports, vec![("main".to_owned(), 0), ("helper".to_owned(), 28)]);
        // 验证 helper 的重定位目标仍指向 push_dword(2)
        let helper_inst = parsed2.insts.iter().find(|i| i.offset == 28).unwrap();
        assert_eq!(helper_inst.op, 0x000);
        assert_eq!(helper_inst.args, vec![V1Val::I32(2)]);
    }
}
