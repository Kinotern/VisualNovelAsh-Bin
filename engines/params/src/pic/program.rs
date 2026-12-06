//! 动画的播放程序（AN00 / AN10 的帧表，AN20 / AN21 的命令表），按引擎的规则算出时间轴。
//!
//! ```text
//! AN00/AN10  帧表 (u16 等待, u16 图片)×n，图片 0xFFFF = 不显示；头部 +22 处 u8 循环
//! AN20/AN21  u16 命令数 u8 循环 u8 · 命令：u8 类型 + 参数 · u16 表项数 · 表项 (i32 跳转目标, i32 次数)
//!   0 空 | 1 显示 (i32 槽位, i32 图片) | 2 等待 (i32 拍) | 3 重置计数 (i32 表项)
//!   4 循环 (i32 表项：次数 > 0 时计数用完就往下走，否则跳到目标) | 5 结果 (i32 值，给脚本等待用)
//! ```
//!
//! 引擎的动画时钟是每秒 30 拍（FrameTimer 30 FPS）。执行规则照 BB16 Start.exe 的 432D50：一直执行到“等待”为止；
//! 等待 N 时，这一拍画出来，之后 N 拍倒数，再下一拍才从下一条继续，所以这个样子停 N + 1 拍；走到末尾时循环动画回到开头，
//! 不循环的停住（末尾那次等待不再等）。表项越界引擎当出错停掉；跳转目标、槽位为负会读写到数组外面，这里一律报错。
//! 显示的图号越界时引擎取不到表面、什么都不画（432FE0），所以不算错。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::{u16_at, u32_at};

/// 引擎的动画时钟：每秒多少拍。
pub const TICKS_PER_SECOND: f32 = 30.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Nop,
    Show { slot: i32, image: i32 },
    Wait(i32),
    ResetCounter(i32),
    Loop(i32),
    Result(i32),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Program {
    pub looping: bool,
    pub ops: Vec<Op>,
    /// 循环表：(跳转目标命令下标, 次数；0 = 无限)。
    pub tables: Vec<(i32, i32)>,
}

/// 单图层动画时间轴最多展开步数（防畸形脚本或无周期循环触发无限展开 / OOM）。
const MAX_PROGRAM_TIMELINE_STEPS: usize = 4096;
/// 两次等待之间最多执行多少条命令（防畸形文件超大循环次数触发卡死 / OOM）。
const MAX_INNER_STEPS: usize = 65_536;
/// 动画槽位号上限（防畸形文件超大槽位号触发 OOM）。
const MAX_SLOTS: usize = 256;

/// 时间轴的一步：显示哪张图（每个槽位，−1 = 不显示），停多少拍。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub slots: Vec<i32>,
    pub ticks: u32,
}

/// 算好的时间轴：`steps[loop_from..]` 循环播放；`loop_from == steps.len()` 表示播完停在最后一步。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeline {
    pub steps: Vec<Step>,
    pub loop_from: usize,
}

fn i32_le(b: &[u8], at: usize) -> Result<i32> {
    Ok(u32_at(b, at)? as i32)
}

/// 读动画文件里的播放程序；不是 AN（PL 等没有程序）时返回 None。
pub fn parse(b: &[u8]) -> Result<Option<Program>> {
    let Some(tag) = b.get(..4) else { return Ok(None) };
    match tag {
        b"AN00" | b"AN10" => {
            let entries = usize::from(u16_at(b, 20)?);
            let looping = *b.get(22).context(tr!("AN 头部被截断", "AN header truncated"))? != 0;
            let mut ops = Vec::with_capacity(entries * 2);
            for i in 0..entries {
                let at = 24 + i * 4;
                let wait = u16_at(b, at)?;
                let image = u16_at(b, at + 2)?;
                ops.push(Op::Show { slot: 0, image: if image == 0xFFFF { -1 } else { i32::from(image) } });
                ops.push(Op::Wait(i32::from(wait)));
            }
            Ok(Some(Program { looping, ops, tables: Vec::new() }))
        }
        b"AN20" | b"AN21" => {
            let count = usize::from(u16_at(b, 4)?);
            let looping = *b.get(6).context(tr!("AN 头部被截断", "AN header truncated"))? != 0;
            let mut at = 8;
            let mut ops = Vec::with_capacity(count);
            for _ in 0..count {
                let kind = *b.get(at).context(tr!("命令表被截断", "command table truncated"))?;
                at += 1;
                ops.push(match kind {
                    0 => Op::Nop,
                    1 => {
                        let op = Op::Show { slot: i32_le(b, at)?, image: i32_le(b, at + 4)? };
                        at += 8;
                        op
                    }
                    2..=5 => {
                        let v = i32_le(b, at)?;
                        at += 4;
                        match kind {
                            2 => Op::Wait(v),
                            3 => Op::ResetCounter(v),
                            4 => Op::Loop(v),
                            _ => Op::Result(v),
                        }
                    }
                    k => bail!("{}", trf!("未知的动画命令 {k}", "unknown animation command {k}")),
                });
            }
            let n = usize::from(u16_at(b, at)?);
            at += 2;
            let tables = (0..n).map(|i| Ok((i32_le(b, at + i * 8)?, i32_le(b, at + i * 8 + 4)?))).collect::<Result<_>>()?;
            Ok(Some(Program { looping, ops, tables }))
        }
        _ => Ok(None),
    }
}

impl Program {
    fn slot_count(&self) -> Result<usize> {
        let mut max_slot = 0usize;
        for (at, op) in self.ops.iter().enumerate() {
            if let Op::Show { slot, .. } = *op {
                let s = usize::try_from(slot).ok().filter(|&s| s < MAX_SLOTS).with_context(|| {
                    trf!(
                        "第 {at} 条动画命令的槽位 {slot} 超出范围（应为 0～{}）",
                        "animation command {at}: slot {slot} is out of range (expected 0-{})",
                        MAX_SLOTS - 1
                    )
                })?;
                max_slot = max_slot.max(s);
            }
        }
        Ok(max_slot + 1)
    }

    /// 按引擎规则模拟，得到时间轴。状态（下一条命令、计数器、槽位）重复出现时就是循环点。
    /// 引擎会出错或卡死的程序（见模块说明；没有等待的死循环）报错。
    pub fn timeline(&self) -> Result<Timeline> {
        let len = self.ops.len();
        let mut slots = vec![-1i32; self.slot_count()?];
        let mut counters = vec![0i32; self.tables.len()];
        let mut next = 0usize;
        let mut steps: Vec<Step> = Vec::new();
        let mut seen: std::collections::HashMap<(usize, Vec<i32>, Vec<i32>), usize> = std::collections::HashMap::new();
        if len == 0 {
            return Ok(Timeline { steps, loop_from: 0 });
        }
        let entry = |at: usize, t: i32| -> Result<(usize, i32, i32)> {
            let found = usize::try_from(t).ok().and_then(|i| self.tables.get(i).map(|&(target, count)| (i, target, count)));
            found.with_context(|| {
                tr!(
                    format!("第 {at} 条动画命令的表项 {t} 越界（共 {} 项）", self.tables.len()),
                    format!(
                        "animation command {at}: table entry {t} is out of range ({} {})",
                        self.tables.len(),
                        vnab_core::log::noun(self.tables.len(), "entries")
                    )
                )
            })
        };
        loop {
            if steps.len() >= MAX_PROGRAM_TIMELINE_STEPS {
                bail!(
                    "{}",
                    trf!(
                        "动画程序超过 {MAX_PROGRAM_TIMELINE_STEPS} 步还没有循环",
                        "the animation program does not repeat within {MAX_PROGRAM_TIMELINE_STEPS} steps"
                    )
                );
            }
            let state = (next, counters.clone(), slots.clone());
            if let Some(&i) = seen.get(&state) {
                return Ok(Timeline { steps, loop_from: i });
            }
            seen.insert(state, steps.len());
            // 执行到下一个“等待”。两次等待之间状态重复 = 没有等待的死循环。
            let mut wait = None;
            let mut inner: std::collections::HashSet<(usize, Vec<i32>)> = std::collections::HashSet::new();
            let mut inner_steps = 0usize;
            while wait.is_none() {
                if inner_steps >= MAX_INNER_STEPS {
                    bail!(
                        "{}",
                        trf!(
                            "动画程序在两次等待之间超过 {MAX_INNER_STEPS} 条命令（循环次数过大或死循环）",
                            "the animation program exceeded {MAX_INNER_STEPS} commands between waits (excessive loop count or infinite loop)"
                        )
                    );
                }
                inner_steps += 1;
                if !inner.insert((next, counters.clone())) {
                    bail!("{}", trf!("动画程序从第 {next} 条命令起是没有等待的死循环", "the animation program loops without waiting from command {next}"));
                }
                let at = next;
                let op = self.ops[at];
                next += 1;
                match op {
                    Op::Nop | Op::Result(_) => {}
                    Op::Show { slot, image } => {
                        let s = usize::try_from(slot).ok().and_then(|s| slots.get_mut(s));
                        *s.with_context(|| trf!("第 {at} 条动画命令的槽位是 {slot}", "animation command {at}: the slot is {slot}"))? = image;
                    }
                    Op::Wait(t) => {
                        wait = Some(u32::try_from(t).with_context(|| {
                            tr!(format!("第 {at} 条动画命令等待 {t} 拍"), format!("animation command {at} waits {t} {}", if t == 1 { "tick" } else { "ticks" }))
                        })?);
                    }
                    Op::ResetCounter(t) => {
                        let (i, _, count) = entry(at, t)?;
                        counters[i] = count;
                    }
                    Op::Loop(t) => {
                        let (i, target, count) = entry(at, t)?;
                        // 有限次数用完时往下走，否则跳回目标（与原版一致）。
                        if count <= 0 || counters[i] != 0 {
                            if count > 0 {
                                counters[i] -= 1;
                            }
                            next = usize::try_from(target)
                                .with_context(|| trf!("动画循环表第 {i} 项的跳转目标是 {target}", "animation loop table entry {i} jumps to {target}"))?;
                        }
                    }
                }
                if next >= len {
                    next = 0;
                    if !self.looping {
                        // 不循环：最后的样子停住。
                        steps.push(Step { slots: slots.clone(), ticks: 0 });
                        let n = steps.len();
                        return Ok(Timeline { steps, loop_from: n });
                    }
                }
            }
            steps.push(Step { slots: slots.clone(), ticks: wait.unwrap_or(0) + 1 });
        }
    }
}

impl Timeline {
    /// 一轮（含开头不循环的部分）总共多少拍。
    pub fn total_ticks(&self) -> u32 {
        self.steps.iter().map(|s| s.ticks).sum()
    }

    /// 用到几个槽位。
    pub fn slots(&self) -> usize {
        self.steps.first().map_or(0, |s| s.slots.len())
    }

    /// 槽位 0 显示的图。
    pub fn image(&self, step: usize) -> i32 {
        self.steps.get(step).and_then(|s| s.slots.first().copied()).unwrap_or(-1)
    }

    /// 下一步：到末尾时回到循环点；不循环的停在最后一步（返回 None）。
    pub fn next(&self, step: usize) -> Option<usize> {
        if step + 1 < self.steps.len() {
            Some(step + 1)
        } else if self.loop_from < self.steps.len() {
            Some(self.loop_from)
        } else {
            None
        }
    }
}

/// 动画播放程序 `program.toml` 文档（AN00/AN10 帧表或 AN20/AN21 字节码命令表与循环表）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProgramDoc {
    pub format: String,
    pub looping: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub step: Vec<An0Step>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub op: Vec<An2Op>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loop_table: Vec<LoopEntry>,
}

/// AN00 / AN10 帧表项：`image = -1` 表示隐藏（二进制 0xFFFF）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct An0Step {
    pub wait: u16,
    pub image: i32,
}

/// AN20 / AN21 字节码命令。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum An2Op {
    Nop,
    Show { slot: i32, image: i32 },
    Wait { ticks: i32 },
    ResetCounter { table: i32 },
    Loop { table: i32 },
    Result { value: i32 },
}

/// AN20 / AN21 循环表项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoopEntry {
    pub target: i32,
    pub count: i32,
}

/// 解析 AN 文件的播放程序成可编辑的 [`ProgramDoc`]；不是 AN（如 PL）返回 None。
pub fn parse_doc(b: &[u8]) -> Result<Option<ProgramDoc>> {
    let Some(tag) = b.get(..4) else { return Ok(None) };
    match tag {
        b"AN00" | b"AN10" => {
            let entries = usize::from(u16_at(b, 20)?);
            let looping = *b.get(22).context(tr!("AN 头部被截断", "AN header truncated"))? != 0;
            let mut step = Vec::with_capacity(entries);
            for i in 0..entries {
                let at = 24 + i * 4;
                let wait = u16_at(b, at)?;
                let image = u16_at(b, at + 2)?;
                step.push(An0Step { wait, image: if image == 0xFFFF { -1 } else { i32::from(image) } });
            }
            Ok(Some(ProgramDoc { format: String::from_utf8_lossy(tag).into_owned(), looping, step, op: Vec::new(), loop_table: Vec::new() }))
        }
        b"AN20" | b"AN21" => {
            let Some(prog) = parse(b)? else { return Ok(None) };
            let op = prog
                .ops
                .into_iter()
                .map(|o| match o {
                    Op::Nop => An2Op::Nop,
                    Op::Show { slot, image } => An2Op::Show { slot, image },
                    Op::Wait(ticks) => An2Op::Wait { ticks },
                    Op::ResetCounter(table) => An2Op::ResetCounter { table },
                    Op::Loop(table) => An2Op::Loop { table },
                    Op::Result(value) => An2Op::Result { value },
                })
                .collect();
            let loop_table = prog.tables.into_iter().map(|(target, count)| LoopEntry { target, count }).collect();
            Ok(Some(ProgramDoc { format: String::from_utf8_lossy(tag).into_owned(), looping: prog.looping, step: Vec::new(), op, loop_table }))
        }
        _ => Ok(None),
    }
}

impl ProgramDoc {
    pub fn to_toml(&self) -> Result<String> {
        crate::tomlfmt::to_string(
            self,
            tr!(
                "ANM 动画播放程序：AN00/AN10 编辑 [[step]]（wait 拍数、image 帧号或 -1 隐藏）；AN20/AN21 编辑 [[op]] 与 [[loop_table]]",
                "ANM animation playback program: edit [[step]] for AN00/AN10 (wait ticks, image index or -1 to hide), or [[op]] & [[loop_table]] for AN20/AN21"
            ),
        )
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        toml::from_str(text).map_err(|e| anyhow::anyhow!("{}", trf!("program.toml 格式错误：{e}", "program.toml syntax error: {e}")))
    }

    /// 编码 AN00 / AN10 帧表区（从偏移 20 开始：`u16 count, u8 looping, u8 pad, (u16 wait, u16 image)*n`）。
    pub fn encode_an0(&self, pad: u8) -> Result<Vec<u8>> {
        if !self.op.is_empty() || !self.loop_table.is_empty() {
            bail!("{}", tr!("AN00/AN10 的 program.toml 不能包含 [[op]] 或 [[loop_table]]", "AN00/AN10 program.toml cannot contain [[op]] or [[loop_table]]"));
        }
        let n = u16::try_from(self.step.len()).map_err(|_| anyhow::anyhow!("{}", tr!("AN00/AN10 帧表项超过 65535", "AN00/AN10 step count exceeds 65535")))?;
        let mut out = Vec::with_capacity(4 + self.step.len() * 4);
        out.extend(n.to_le_bytes());
        out.push(u8::from(self.looping));
        out.push(pad);
        for (i, s) in self.step.iter().enumerate() {
            let img = if s.image < 0 {
                if s.image != -1 {
                    bail!("{}", trf!("第 {i} 步的 image = {} 无效（隐藏请写 -1）", "step {i}: invalid image = {} (use -1 to hide)", s.image));
                }
                0xFFFFu16
            } else {
                u16::try_from(s.image)
                    .ok()
                    .filter(|&v| v != 0xFFFF)
                    .with_context(|| trf!("第 {i} 步的 image = {} 超出范围（0～65534）", "step {i}: image = {} out of range (0-65534)", s.image))?
            };
            out.extend(s.wait.to_le_bytes());
            out.extend(img.to_le_bytes());
        }
        Ok(out)
    }

    /// 编码 AN20 / AN21 命令表与循环表区（从偏移 4 开始）。
    pub fn encode_an2(&self, pad: u8) -> Result<Vec<u8>> {
        if !self.step.is_empty() {
            bail!("{}", tr!("AN20/AN21 的 program.toml 不能包含 [[step]]", "AN20/AN21 program.toml cannot contain [[step]]"));
        }
        let n_ops = u16::try_from(self.op.len()).map_err(|_| anyhow::anyhow!("{}", tr!("AN20/AN21 命令数超过 65535", "AN20/AN21 op count exceeds 65535")))?;
        let n_tbl = u16::try_from(self.loop_table.len())
            .map_err(|_| anyhow::anyhow!("{}", tr!("AN20/AN21 循环表超过 65535 项", "AN20/AN21 loop table exceeds 65535 entries")))?;
        let mut out = Vec::with_capacity(6 + self.op.len() * 9 + self.loop_table.len() * 8);
        out.extend(n_ops.to_le_bytes());
        out.push(u8::from(self.looping));
        out.push(pad);
        for o in &self.op {
            match *o {
                An2Op::Nop => out.push(0),
                An2Op::Show { slot, image } => {
                    out.push(1);
                    out.extend(slot.to_le_bytes());
                    out.extend(image.to_le_bytes());
                }
                An2Op::Wait { ticks } => {
                    out.push(2);
                    out.extend(ticks.to_le_bytes());
                }
                An2Op::ResetCounter { table } => {
                    out.push(3);
                    out.extend(table.to_le_bytes());
                }
                An2Op::Loop { table } => {
                    out.push(4);
                    out.extend(table.to_le_bytes());
                }
                An2Op::Result { value } => {
                    out.push(5);
                    out.extend(value.to_le_bytes());
                }
            }
        }
        out.extend(n_tbl.to_le_bytes());
        for t in &self.loop_table {
            out.extend(t.target.to_le_bytes());
            out.extend(t.count.to_le_bytes());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn an20(looping: bool, ops: &[(u8, &[i32])], tables: &[(i32, i32)]) -> Vec<u8> {
        let mut b = b"AN20".to_vec();
        b.extend((ops.len() as u16).to_le_bytes());
        b.extend([u8::from(looping), 0]);
        for (k, args) in ops {
            b.push(*k);
            for a in *args {
                b.extend(a.to_le_bytes());
            }
        }
        b.extend((tables.len() as u16).to_le_bytes());
        for (t, c) in tables {
            b.extend(t.to_le_bytes());
            b.extend(c.to_le_bytes());
        }
        b
    }

    #[test]
    fn blink_with_counted_loop() {
        // 睁眼 60 拍，闭眼 3 拍，重复 2 次后结束（不循环）。
        let b = an20(false, &[(3, &[0]), (1, &[0, 0]), (2, &[60]), (1, &[0, 1]), (2, &[3]), (4, &[0])], &[(1, 1)]);
        let p = parse(&b).unwrap().unwrap();
        let t = p.timeline().unwrap();
        let imgs: Vec<(i32, u32)> = t.steps.iter().map(|s| (s.slots[0], s.ticks)).collect();
        assert_eq!(imgs, [(0, 61), (1, 4), (0, 61), (1, 4), (1, 0)]);
        assert_eq!(t.loop_from, t.steps.len());
    }

    #[test]
    fn looping_program_finds_cycle() {
        let b = an20(true, &[(1, &[0, 0]), (2, &[10]), (1, &[0, 1]), (2, &[5])], &[]);
        let t = parse(&b).unwrap().unwrap().timeline().unwrap();
        // 第一轮开始时槽位是空的，第二轮开始时显示着图 1，所以循环点在第二步（播放效果一样）。
        let imgs: Vec<(i32, u32)> = t.steps.iter().map(|s| (s.slots[0], s.ticks)).collect();
        assert_eq!(imgs, [(0, 11), (1, 6), (0, 11)]);
        assert_eq!(t.loop_from, 1);
        assert_eq!(t.next(2), Some(1));
    }

    #[test]
    fn an00_frame_table() {
        let mut b = b"AN00".to_vec();
        b.extend([0u8; 16]);
        b.extend(2u16.to_le_bytes());
        b.extend([1, 0]);
        b.extend([4, 0, 0, 0, 6, 0, 1, 0]);
        let t = parse(&b).unwrap().unwrap().timeline().unwrap();
        assert_eq!(t.steps.iter().map(|s| (s.slots[0], s.ticks)).collect::<Vec<_>>(), [(0, 5), (1, 7), (0, 5)]);
        assert_eq!(t.loop_from, 1);
    }

    /// 引擎会出错或卡死的程序报错：表项越界、负的跳转目标 / 槽位 / 等待、没有等待的死循环；图号越界不算错。
    #[test]
    fn broken_programs_are_errors() {
        let line = |looping: bool, ops: &[(u8, &[i32])], tables: &[(i32, i32)]| parse(&an20(looping, ops, tables)).unwrap().unwrap().timeline();
        assert!(line(true, &[(1, &[0, 99]), (2, &[1])], &[]).is_ok());
        assert!(line(true, &[(3, &[0]), (2, &[1])], &[]).is_err());
        assert!(line(true, &[(4, &[2]), (2, &[1])], &[(0, 0)]).is_err());
        assert!(line(true, &[(2, &[1]), (4, &[0])], &[(-1, 0)]).is_err());
        assert!(line(true, &[(1, &[-1, 0]), (2, &[1])], &[]).is_err());
        assert!(line(true, &[(2, &[-5])], &[]).is_err());
        assert!(line(true, &[(1, &[0, 0])], &[]).is_err());
        assert!(line(true, &[(2, &[1]), (0, &[]), (4, &[0])], &[(1, 0)]).is_err());
        // 不循环、没有等待的：一步停住。
        assert_eq!(line(false, &[(1, &[0, 3])], &[]).unwrap().steps, [Step { slots: vec![3], ticks: 0 }]);
    }

    #[test]
    fn huge_loop_count_errors_quickly() {
        // 超大循环次数且循环内无 Wait：命中步数上限立即报错，不会 OOM 或卡死。
        let b = an20(false, &[(3, &[0]), (0, &[]), (4, &[0]), (2, &[1])], &[(1, 1_000_000_000)]);
        assert!(parse(&b).unwrap().unwrap().timeline().is_err());
    }

    #[test]
    fn program_doc_toml_roundtrip() {
        let an20_bytes = an20(true, &[(0, &[]), (3, &[0]), (1, &[0, 2]), (2, &[15]), (4, &[0]), (5, &[9])], &[(2, 3)]);
        let doc = parse_doc(&an20_bytes).unwrap().unwrap();
        let toml = doc.to_toml().unwrap();
        let back = ProgramDoc::from_toml(&toml).unwrap();
        assert_eq!(back, doc);
        let mut rebuilt = b"AN20".to_vec();
        rebuilt.extend(back.encode_an2(0).unwrap());
        assert_eq!(rebuilt, an20_bytes);

        let mut an00 = b"AN00".to_vec();
        an00.extend([0u8; 16]);
        an00.extend(2u16.to_le_bytes());
        an00.extend([1, 7]);
        an00.extend([4, 0, 0, 0, 6, 0, 0xFF, 0xFF]);
        let doc0 = parse_doc(&an00).unwrap().unwrap();
        let back0 = ProgramDoc::from_toml(&doc0.to_toml().unwrap()).unwrap();
        assert_eq!(back0, doc0);
        assert_eq!(back0.encode_an0(7).unwrap(), an00[20..]);
    }
}
