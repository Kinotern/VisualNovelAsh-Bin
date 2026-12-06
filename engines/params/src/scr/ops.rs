//! 各 opcode 的操作数布局。解码严格：必须恰好用完指令长度；布局对不上的指令、未知的 opcode 都报错
//! （引擎的解释器里没有的东西，留着原始字节的话改过长度后里面的跳转目标不会跟着动）。
//!
//! 布局由引擎的脚本解释器逆向得出（BB 01～18 的全部脚本都按此解析通过、写回逐字节一致）。

use anyhow::{Result, bail};

use super::SoundLayout;
use crate::io::{Reader, Writer};

/// 文本/选单共有的参数。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Text {
    /// message.dat 的 Commands 下标（决定说话人和正文）。
    pub message: i32,
    /// 本脚本 `[LAYER]` 表的下标。
    pub layers: i32,
    /// Pattern 资源编号（BGM）。
    pub music: i32,
    pub sounds1: Vec<i32>,
    pub sounds2: Vec<i32>,
    /// 文本窗效果：-1 无，0 toss，1 roll。
    pub effect: i32,
    /// 存档点编号。
    pub save: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateTail {
    None,
    /// flags & 0x01：效果状态。
    Status(u32),
    /// flags & 0x06：Pattern 资源（0x02 时是存放资源编号的变量）。
    Resource(i32),
    /// flags & 0x08：(图层, x, y) 位置。
    Positions(Vec<(u8, i16, i16)>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Op {
    /// 1：`dest = lhs op rhs`。flags：0x02 lhs 是变量，0x08 lhs 视为 0，0x20 rhs 是变量。
    Assign {
        flags: u8,
        op: u8,
        dest: u16,
        lhs: i32,
        rhs: i32,
    },
    SetFlag(u16),
    ClearFlag(u16),
    End,
    /// 5：flags 0x02 value 是变量；0x10 带 aux。
    Wait {
        flags: u8,
        value: u16,
        aux: Option<u16>,
    },
    Update {
        layers: i32,
        effect: i32,
        flags: u8,
        tail: UpdateTail,
    },
    Text(Text),
    Menu {
        mode: i8,
        choices: Vec<i32>,
        text: Text,
    },
    Sound {
        port: i8,
        resource: i32,
    },
    Music(i32),
    Jump(i32),
    /// 12：flags 0x02 脚本编号是变量、0x04 立即数；0x10 带入口（0x40 入口是变量）；0x80 清文件栈。
    FileJump {
        flags: u8,
        script: i32,
        entry: Option<i32>,
    },
    /// 13：`dest = (lhs cmp rhs)`。
    Compare {
        flags: u8,
        op: u8,
        dest: u16,
        lhs: i32,
        rhs: i32,
    },
    /// 14 / 15。flags 0x02：条件是变量。
    JumpIf {
        when: bool,
        flags: u8,
        cond: u16,
        target: i32,
    },
    FileCall {
        flags: u8,
        script: i32,
    },
    FileReturn,
    Call(i32),
    Return,
    /// 20：flags 0x02 命令号是变量、0x01 立即数。
    Program {
        flags: u8,
        command: u16,
    },
    /// 21：原始字节（通常是 CP932 文本加 NUL）。
    Title(Vec<u8>),
    Scene(u16),
    DateWindow,
    DatePlaceReset,
    SavePoint(i32),
    FollowJump {
        flags: u8,
        script: i32,
    },
    Voice(Vec<i32>),
    /// 28：原版忽略操作数，但仍原样保留。
    Nop(Vec<u8>),
}

impl Op {
    pub fn opcode(&self) -> u16 {
        match self {
            Op::Assign { .. } => 1,
            Op::SetFlag(_) => 2,
            Op::ClearFlag(_) => 3,
            Op::End => 4,
            Op::Wait { .. } => 5,
            Op::Update { .. } => 6,
            Op::Text(_) => 7,
            Op::Menu { .. } => 8,
            Op::Sound { .. } => 9,
            Op::Music(_) => 10,
            Op::Jump(_) => 11,
            Op::FileJump { .. } => 12,
            Op::Compare { .. } => 13,
            Op::JumpIf { when: true, .. } => 14,
            Op::JumpIf { when: false, .. } => 15,
            Op::FileCall { .. } => 16,
            Op::FileReturn => 17,
            Op::Call(_) => 18,
            Op::Return => 19,
            Op::Program { .. } => 20,
            Op::Title(_) => 21,
            Op::Scene(_) => 22,
            Op::DateWindow => 23,
            Op::DatePlaceReset => 24,
            Op::SavePoint(_) => 25,
            Op::FollowJump { .. } => 26,
            Op::Voice(_) => 27,
            Op::Nop(_) => 28,
        }
    }

    /// 反汇编助记符。
    pub fn name(&self) -> &'static str {
        match self {
            Op::Assign { .. } => "calc",
            Op::SetFlag(_) => "flag_on",
            Op::ClearFlag(_) => "flag_off",
            Op::End => "end",
            Op::Wait { .. } => "wait",
            Op::Update { .. } => "update",
            Op::Text(_) => "text",
            Op::Menu { .. } => "menu",
            Op::Sound { .. } => "sound",
            Op::Music(_) => "music",
            Op::Jump(_) => "jump",
            Op::FileJump { .. } => "file_jump",
            Op::Compare { .. } => "compare",
            Op::JumpIf { when: true, .. } => "jump_if",
            Op::JumpIf { when: false, .. } => "jump_unless",
            Op::FileCall { .. } => "file_call",
            Op::FileReturn => "file_return",
            Op::Call(_) => "call",
            Op::Return => "return",
            Op::Program { .. } => "program",
            Op::Title(_) => "title",
            Op::Scene(_) => "scene",
            Op::DateWindow => "date_window",
            Op::DatePlaceReset => "date_reset",
            Op::SavePoint(_) => "save_point",
            Op::FollowJump { .. } => "follow_jump",
            Op::Voice(_) => "voice",
            Op::Nop(_) => "nop",
        }
    }
}

fn i32s(r: &mut Reader<'_>, n: usize) -> Result<Vec<i32>> {
    (0..n).map(|_| r.i32()).collect()
}

fn text(r: &mut Reader<'_>, s: SoundLayout) -> Result<Text> {
    Ok(Text { message: r.i32()?, layers: r.i32()?, music: r.i32()?, sounds1: i32s(r, s.first)?, sounds2: i32s(r, s.second)?, effect: r.i32()?, save: r.i32()? })
}

/// 解码；布局不匹配、未知 opcode 报错；调试构建额外核对编回原字节一致。
pub fn decode(opcode: u16, body: &[u8], sounds: SoundLayout) -> Result<Op> {
    let op = strict(opcode, body, sounds)?;
    #[cfg(debug_assertions)]
    if encode(&op, sounds)? != body {
        bail!("{}", trf!("操作数 {} 编不回原样", "operands {} do not encode back", crate::io::hex(body)));
    }
    Ok(op)
}

fn strict(opcode: u16, body: &[u8], sounds: SoundLayout) -> Result<Op> {
    let mut r = Reader::new(body);
    let op = match opcode {
        1 | 13 => {
            let (flags, op, dest, lhs, rhs) = (r.u8()?, r.u8()?, r.u16()?, r.i32()?, r.i32()?);
            if opcode == 1 { Op::Assign { flags, op, dest, lhs, rhs } } else { Op::Compare { flags, op, dest, lhs, rhs } }
        }
        2 => Op::SetFlag(r.u16()?),
        3 => Op::ClearFlag(r.u16()?),
        4 => Op::End,
        5 => {
            let (flags, value) = (r.u8()?, r.u16()?);
            Op::Wait { flags, value, aux: if flags & 0x10 != 0 { Some(r.u16()?) } else { None } }
        }
        6 => {
            let (layers, effect, flags) = (r.i32()?, r.i32()?, r.u8()?);
            let tail = if flags & 0x01 != 0 {
                UpdateTail::Status(r.u32()?)
            } else if flags & 0x06 != 0 {
                UpdateTail::Resource(r.i32()?)
            } else if flags & 0x08 != 0 {
                let n = r.u8()?;
                UpdateTail::Positions((0..n).map(|_| Ok((r.u8()?, r.i16()?, r.i16()?))).collect::<Result<_>>()?)
            } else if flags == 0 {
                UpdateTail::None
            } else {
                bail!("{}", trf!("update 的 flags 0x{flags:02X} 不对应任何已知形式", "update flags 0x{flags:02X} match no known form"));
            };
            Op::Update { layers, effect, flags, tail }
        }
        7 => Op::Text(text(&mut r, sounds)?),
        8 => {
            let mode = r.i8()?;
            let n = usize::from(r.u8()?);
            let choices = i32s(&mut r, n)?;
            Op::Menu { mode, choices, text: text(&mut r, sounds)? }
        }
        9 => Op::Sound { port: r.i8()?, resource: r.i32()? },
        10 => Op::Music(r.i32()?),
        11 => Op::Jump(r.i32()?),
        12 => {
            let (flags, script) = (r.u8()?, r.i32()?);
            Op::FileJump { flags, script, entry: if flags & 0x10 != 0 { Some(r.i32()?) } else { None } }
        }
        14 | 15 => Op::JumpIf { when: opcode == 14, flags: r.u8()?, cond: r.u16()?, target: r.i32()? },
        16 => Op::FileCall { flags: r.u8()?, script: r.i32()? },
        17 => Op::FileReturn,
        18 => Op::Call(r.i32()?),
        19 => Op::Return,
        20 => Op::Program { flags: r.u8()?, command: r.u16()? },
        21 => {
            let n = usize::from(r.u8()?);
            Op::Title(r.take(n)?.to_vec())
        }
        22 => Op::Scene(r.u16()?),
        23 => Op::DateWindow,
        24 => Op::DatePlaceReset,
        25 => Op::SavePoint(r.i32()?),
        26 => Op::FollowJump { flags: r.u8()?, script: r.i32()? },
        27 => {
            let n = usize::from(r.u8()?);
            Op::Voice(i32s(&mut r, n)?)
        }
        28 => return Ok(Op::Nop(body.to_vec())),
        _ => bail!("{}", trf!("未知 opcode {opcode}", "Unknown opcode {opcode}")),
    };
    if !r.is_end() {
        let left = r.remaining();
        bail!("{}", tr!(format!("操作数后面还多出 {left} 字节"), format!("{left} {} after the operands", vnab_core::log::noun(left, "extra bytes"))));
    }
    Ok(op)
}

fn check_u8(n: usize, what: &str) -> Result<()> {
    if n > usize::from(u8::MAX) {
        bail!("{}", trf!("{what}为 {n}，超出 u8 上限", "{what} is {n}, exceeding the u8 limit"));
    }
    Ok(())
}

fn text_len(t: &Text, s: SoundLayout) -> Result<usize> {
    if t.sounds1.len() != s.first || t.sounds2.len() != s.second {
        bail!(
            "{}",
            tr!(
                format!("两组音效应各有 {} / {} 项，现在是 {} / {} 项", s.first, s.second, t.sounds1.len(), t.sounds2.len()),
                format!(
                    "The two sound groups need {} / {} {}, got {} / {}",
                    s.first,
                    s.second,
                    vnab_core::log::noun(s.second, "items"),
                    t.sounds1.len(),
                    t.sounds2.len()
                )
            )
        );
    }
    Ok((5 + s.first + s.second) * 4)
}

fn put_text(w: &mut Writer, t: &Text, s: SoundLayout) -> Result<()> {
    text_len(t, s)?;
    [t.message, t.layers, t.music].iter().chain(&t.sounds1).chain(&t.sounds2).chain(&[t.effect, t.save]).for_each(|&v| w.i32(v));
    Ok(())
}

/// 不分配缓冲区直接计算操作数编码后的字节数，并与 [`encode`] 执行相同的合法性校验。
pub fn encoded_len(op: &Op, sounds: SoundLayout) -> Result<usize> {
    Ok(match op {
        Op::Assign { .. } | Op::Compare { .. } => 12,
        Op::SetFlag(_) | Op::ClearFlag(_) | Op::Scene(_) => 2,
        Op::End | Op::FileReturn | Op::Return | Op::DateWindow | Op::DatePlaceReset => 0,
        Op::Wait { flags, aux, .. } => match (flags & 0x10 != 0, aux) {
            (true, Some(_)) => 5,
            (false, None) => 3,
            _ => bail!("{}", trf!("wait 的 aux 与 flags 0x10 不一致", "wait aux does not match flags 0x10")),
        },
        Op::Update { flags, tail, .. } => {
            let expect = if flags & 0x01 != 0 {
                1
            } else if flags & 0x06 != 0 {
                2
            } else if flags & 0x08 != 0 {
                3
            } else {
                0
            };
            let tail_len = match (expect, tail) {
                (0, UpdateTail::None) => 0,
                (1, UpdateTail::Status(_)) | (2, UpdateTail::Resource(_)) => 4,
                (3, UpdateTail::Positions(list)) => {
                    check_u8(list.len(), tr!("位置数", "position count"))?;
                    1 + list.len() * 5
                }
                _ => bail!("{}", trf!("update 的附加参数与 flags 0x{flags:02X} 不一致", "update extra arguments do not match flags 0x{flags:02X}")),
            };
            9 + tail_len
        }
        Op::Text(t) => text_len(t, sounds)?,
        Op::Menu { choices, text, .. } => {
            check_u8(choices.len(), tr!("选项数", "choice count"))?;
            2 + choices.len() * 4 + text_len(text, sounds)?
        }
        Op::Sound { .. } => 5,
        Op::Music(_) | Op::Jump(_) | Op::Call(_) | Op::SavePoint(_) => 4,
        Op::FileJump { flags, entry, .. } => match (flags & 0x10 != 0, entry) {
            (true, Some(_)) => 9,
            (false, None) => 5,
            _ => bail!("{}", trf!("file_jump 的入口与 flags 0x10 不一致", "file_jump entry does not match flags 0x10")),
        },
        Op::JumpIf { .. } => 7,
        Op::FileCall { .. } | Op::FollowJump { .. } => 5,
        Op::Program { .. } => 3,
        Op::Title(bytes) => {
            check_u8(bytes.len(), tr!("标题字节数", "title byte count"))?;
            1 + bytes.len()
        }
        Op::Voice(ids) => {
            check_u8(ids.len(), tr!("语音数", "voice count"))?;
            1 + ids.len() * 4
        }
        Op::Nop(bytes) => bytes.len(),
    })
}

pub fn encode(op: &Op, sounds: SoundLayout) -> Result<Vec<u8>> {
    let mut w = Writer::new();
    match op {
        Op::Assign { flags, op, dest, lhs, rhs } | Op::Compare { flags, op, dest, lhs, rhs } => {
            w.u8(*flags);
            w.u8(*op);
            w.u16(*dest);
            w.i32(*lhs);
            w.i32(*rhs);
        }
        Op::SetFlag(v) | Op::ClearFlag(v) | Op::Scene(v) => w.u16(*v),
        Op::End | Op::FileReturn | Op::Return | Op::DateWindow | Op::DatePlaceReset => {}
        Op::Wait { flags, value, aux } => {
            w.u8(*flags);
            w.u16(*value);
            match (flags & 0x10 != 0, aux) {
                (true, Some(a)) => w.u16(*a),
                (false, None) => {}
                _ => bail!("{}", trf!("wait 的 aux 与 flags 0x10 不一致", "wait aux does not match flags 0x10")),
            }
        }
        Op::Update { layers, effect, flags, tail } => {
            w.i32(*layers);
            w.i32(*effect);
            w.u8(*flags);
            let expect = if flags & 0x01 != 0 {
                1
            } else if flags & 0x06 != 0 {
                2
            } else if flags & 0x08 != 0 {
                3
            } else {
                0
            };
            match (expect, tail) {
                (0, UpdateTail::None) => {}
                (1, UpdateTail::Status(s)) => w.u32(*s),
                (2, UpdateTail::Resource(r)) => w.i32(*r),
                (3, UpdateTail::Positions(list)) => {
                    w.len_u8(list.len(), tr!("位置数", "position count"))?;
                    for &(layer, x, y) in list {
                        w.u8(layer);
                        w.i16(x);
                        w.i16(y);
                    }
                }
                _ => bail!("{}", trf!("update 的附加参数与 flags 0x{flags:02X} 不一致", "update extra arguments do not match flags 0x{flags:02X}")),
            }
        }
        Op::Text(t) => put_text(&mut w, t, sounds)?,
        Op::Menu { mode, choices, text } => {
            w.u8(*mode as u8);
            w.len_u8(choices.len(), tr!("选项数", "choice count"))?;
            choices.iter().for_each(|&c| w.i32(c));
            put_text(&mut w, text, sounds)?;
        }
        Op::Sound { port, resource } => {
            w.u8(*port as u8);
            w.i32(*resource);
        }
        Op::Music(v) | Op::Jump(v) | Op::Call(v) | Op::SavePoint(v) => w.i32(*v),
        Op::FileJump { flags, script, entry } => {
            w.u8(*flags);
            w.i32(*script);
            match (flags & 0x10 != 0, entry) {
                (true, Some(e)) => w.i32(*e),
                (false, None) => {}
                _ => bail!("{}", trf!("file_jump 的入口与 flags 0x10 不一致", "file_jump entry does not match flags 0x10")),
            }
        }
        Op::JumpIf { flags, cond, target, .. } => {
            w.u8(*flags);
            w.u16(*cond);
            w.i32(*target);
        }
        Op::FileCall { flags, script } | Op::FollowJump { flags, script } => {
            w.u8(*flags);
            w.i32(*script);
        }
        Op::Program { flags, command } => {
            w.u8(*flags);
            w.u16(*command);
        }
        Op::Title(bytes) => {
            w.len_u8(bytes.len(), tr!("标题字节数", "title byte count"))?;
            w.bytes(bytes);
        }
        Op::Voice(ids) => {
            w.len_u8(ids.len(), tr!("语音数", "voice count"))?;
            ids.iter().for_each(|&v| w.i32(v));
        }
        Op::Nop(bytes) => w.bytes(bytes),
    }
    Ok(w.finish())
}
