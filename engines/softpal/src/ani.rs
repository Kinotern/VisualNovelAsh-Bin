//! Instruction-oriented view of koikake's compiled ANI animation programs.
//! Operand widths come from Game.exe's dispatch at 0x4467c0/0x447150.

use anyhow::{Context, Result, bail, ensure};

struct Op {
    name: &'static str,
    fields: &'static [&'static str],
}

fn op(code: u8) -> Option<Op> {
    let spec = match code {
        0x00 => ("MOVE_3D", &["x", "y", "z", "duration_ms"][..]),
        0x01 => ("DELAY", &["duration_ms"][..]),
        0x02 => ("TWEEN_FLOAT", &["delta", "duration_ms"][..]),
        0x03 => ("TWEEN_16BIT", &["delta", "duration_ms"][..]),
        0x04 => ("TWEEN_3D_MODE", &["x", "y", "z", "duration_ms"][..]),
        0x07 => ("ADD_POSITION", &["dx", "dy", "dz"][..]),
        0x08 => ("RANDOM_DELAY", &["min_ms", "max_ms"][..]),
        0x0a => ("JUMP_TABLE", &["index"][..]),
        0x0b => ("CHILD_ANIMATION", &["slot", "word_count"][..]),
        0x0c => ("SET_RECT_POS", &["x", "y"][..]),
        0x0d => ("SET_RECT", &["x", "y", "width", "height"][..]),
        0x0e => ("TWEEN_MODE_1", &["value0", "value1", "value2", "duration_ms"][..]),
        0x0f => ("TWEEN_MODE_2", &["value0", "value1", "value2", "duration_ms"][..]),
        0x11 => ("TARGET_TWEEN", &["value0", "value1", "value2", "value3", "duration_ms"][..]),
        0x12 => ("TWEEN_MODE_4", &["value0", "value1", "value2", "duration_ms"][..]),
        0x13 => ("STOP", &[][..]),
        0x14 => ("CURVE_EFFECT", &["value0", "value1", "duration_ms"][..]),
        0x15 => ("COMPLEX_EFFECT", &["value0", "value1", "value2", "value3", "value4", "value5", "value6", "value7", "duration_ms"][..]),
        0x16 => ("COMPLEX_EFFECT_OFF", &["value0", "value1", "value2", "value3", "value4", "value5", "value6", "value7", "duration_ms"][..]),
        0xfc => ("NOP", &[][..]),
        0xfd => ("STATE", &[][..]),
        0xfe => ("WAIT", &["duration_ms"][..]),
        0xff => ("END", &[][..]),
        _ => return None,
    };
    Some(Op { name: spec.0, fields: spec.1 })
}

fn hint(code: u8) -> &'static str {
    match code {
        0x00 => tr!("三轴位移渐变", "three-axis position tween"),
        0x01 | 0xfe => tr!("等待指定毫秒", "wait for milliseconds"),
        0x02 => tr!("浮点属性渐变，具体属性由对象决定", "float property tween; target depends on object"),
        0x03 => tr!("16 位属性渐变，具体属性由对象决定", "16-bit property tween; target depends on object"),
        0x07 => tr!("立即叠加三轴位置", "add three-axis position immediately"),
        0x08 => tr!("在范围内随机等待", "random wait within range"),
        0x0c => tr!("设置矩形位置", "set rectangle position"),
        0x0d => tr!("设置矩形范围", "set rectangle bounds"),
        0x13 => tr!("设置停止状态", "set stopped state"),
        0xfc => tr!("空操作", "no operation"),
        0xfd => tr!("切换动画状态", "change animation state"),
        0xff => tr!("指令流结束", "end of instruction stream"),
        _ => tr!("参数已分组；具体效果仍待确认", "operands grouped; exact effect unconfirmed"),
    }
}

fn check(bytes: &[u8]) -> Result<usize> {
    ensure!((10..=1024 * 1024).contains(&bytes.len()), "invalid ANI length");
    let entry = u32::from_le_bytes(bytes[bytes.len() - 4..].try_into()?) as usize;
    ensure!(entry < bytes.len() - 4, "ANI entry offset is outside bytecode");
    let mut pos = 0;
    while pos < bytes.len() - 4 {
        let code = bytes[pos];
        let spec = op(code).with_context(|| format!("unknown ANI opcode {code:02X} at 0x{pos:X}"))?;
        let next = pos + 1 + spec.fields.len() * 4;
        ensure!(next <= bytes.len() - 4, "ANI instruction at 0x{pos:X} is truncated");
        pos = next;
        if code == 0xff {
            return Ok(pos);
        }
    }
    bail!("ANI has no END instruction")
}

pub fn text(bytes: &[u8]) -> Result<String> {
    let end = check(bytes)?;
    let entry = u32::from_le_bytes(bytes[bytes.len() - 4..].try_into()?);
    let mut lines = vec![
        tr!("# ANI 动画指令；每行操作和参数可读，未知语义保留 value 编号", "# ANI animation instructions; uncertain fields retain value numbers").to_owned(),
        trf!("# 入口偏移 0x{entry:04X}；duration_ms 单位为毫秒", "# Entry offset 0x{entry:04X}; duration_ms is milliseconds"),
        tr!("# 末尾 RAW_TAIL 包含运行时附加数据和最后 4 字节入口偏移", "# RAW_TAIL contains runtime data and the final four-byte entry offset").to_owned(),
    ];
    let mut pos = 0;
    while pos < end {
        let code = bytes[pos];
        let spec = op(code).context("validated opcode")?;
        let mut line = format!("{pos:04X}: {code:02X} {}", spec.name);
        for (index, field) in spec.fields.iter().enumerate() {
            let at = pos + 1 + index * 4;
            let value = i32::from_le_bytes(bytes[at..at + 4].try_into()?);
            line.push_str(&format!(" {field}={value}"));
        }
        line.push_str(&format!(" # {}", hint(code)));
        lines.push(line);
        pos += 1 + spec.fields.len() * 4;
    }
    lines.push(format!("{end:04X}: RAW_TAIL {}", bytes[end..].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(" ")));
    Ok(lines.join("\n"))
}

pub fn bytes(text: &str, expected_len: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(expected_len);
    let mut ended = false;
    let mut tailed = false;
    for (line_no, raw) in text.lines().enumerate() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (offset, rest) = line.split_once(':').with_context(|| format!("ANI line {} needs an offset", line_no + 1))?;
        let at = usize::from_str_radix(offset.trim(), 16)?;
        ensure!(at == out.len(), "ANI offset mismatch on line {}", line_no + 1);
        let instruction = rest.split('#').next().unwrap_or(rest);
        let mut parts = instruction.split_whitespace();
        let first = parts.next().context("empty ANI instruction")?;
        if first == "RAW_TAIL" {
            ensure!(ended && !tailed, "ANI tail must follow END once");
            for pair in parts {
                ensure!(pair.len() == 2 && pair.bytes().all(|c| c.is_ascii_hexdigit()), "invalid ANI tail hex");
                out.push(u8::from_str_radix(pair, 16)?);
            }
            tailed = true;
            continue;
        }
        ensure!(!ended && !tailed, "ANI instructions after END");
        let code = u8::from_str_radix(first, 16)?;
        let spec = op(code).with_context(|| format!("unknown ANI opcode {code:02X}"))?;
        let name = parts.next().context("missing ANI instruction name")?;
        ensure!(name == spec.name, "ANI opcode/name mismatch at 0x{at:X}");
        out.push(code);
        for field in spec.fields {
            let item = parts.next().with_context(|| format!("missing ANI field {field}"))?;
            let (key, value) = item.split_once('=').context("ANI field must use key=value")?;
            ensure!(key == *field, "ANI field mismatch: expected {field}");
            let number: i32 = value.parse()?;
            out.extend_from_slice(&number.to_le_bytes());
        }
        ensure!(parts.next().is_none(), "extra ANI fields at 0x{at:X}");
        if code == 0xff {
            ended = true
        }
    }
    ensure!(ended && tailed, "ANI requires END and RAW_TAIL");
    ensure!(out.len() == expected_len, "ANI length changed from {expected_len} to {}", out.len());
    check(&out)?;
    Ok(out)
}
