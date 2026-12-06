//! ANM：HG 图片的帧动画脚本（与同名 `.hg3` 放在一起，如 `image.int/gg_noise.anm`）。
//!
//! ```text
//! 0x00 "ANM\0"
//! 0x04 u32 未知（实测为 0）
//! 0x08 u32 指令数
//! 0x0C 20 字节未知（实测为 0，原样保留）
//! 0x20 起：指令数 × 68 字节记录
//!   u32 指令编号
//!   8 × { u32 参数类型, i32 值 }   类型 0 常量、1 变量（值是变量号）、2 标签；用不到的参数一般是 0
//! ```
//! 跳转目标是记录下标。时间单位是 1/60 秒（CatSystem2 的“拍”）。

use std::collections::{BTreeSet, HashMap};
use std::fmt::Write as _;

use anyhow::{Context, Result, bail, ensure};

use crate::io::{Reader, Writer};

const MAGIC: &[u8; 4] = b"ANM\0";
const RECORD: usize = 68;

/// 指令：名字、用到的参数个数、跳转目标参数的位置。
const OPS: [(&str, usize, Option<usize>); 18] = [
    ("frame", 3, None),   // 帧 ID, 最短, 最长：显示该帧并等待
    ("set", 3, None),     // 变量, 下限, 上限：取随机值
    ("loop", 2, Some(1)), // 变量, 目标：变量 > 0 时减一并往下走，否则跳转（原执行器；手册写的是相反）
    ("jump", 1, Some(0)), // 目标
    ("if", 2, Some(1)),   // 值, 目标：值 > 0 时跳转（比变量写 v3）
    ("ife", 3, Some(2)),  // 值, 值, 目标：相等时跳转（比变量写 v3）
    ("ifn", 3, Some(2)),  // 不等
    ("ifg", 3, Some(2)),  // 大于
    ("ifs", 3, Some(2)),  // 小于
    ("ifge", 3, Some(2)), // 大于等于
    ("ifse", 3, Some(2)), // 小于等于
    ("max", 1, None),     // 变量 ← 最大帧 ID
    ("blend", 1, None),   // 不透明度 0–255
    ("disp", 1, None),    // 显示 / 隐藏
    ("pos", 2, None),     // x, y 偏移
    ("wait", 2, None),    // 最短, 最长
    ("add", 2, None),     // 变量 += 值
    ("sub", 2, None),     // 变量 -= 值
];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Param {
    pub kind: u32,
    pub value: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub op: u32,
    pub params: [Param; 8],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Anm {
    pub unknown_04: u32,
    pub unknown_0c: [u8; 20],
    pub commands: Vec<Command>,
}

/// 预览用的一步：显示 `frame` 号帧 `ticks` 拍（1/60 秒）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Step {
    pub frame: u32,
    pub ticks: u32,
    pub alpha: u8,
    pub visible: bool,
    pub pos: [i32; 2],
}

/// 展开后的播放序列：放完 `steps` 后从 `steps[loop_to]` 继续；`None` 表示停在最后一步。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Timeline {
    pub steps: Vec<Step>,
    pub loop_to: Option<usize>,
}

pub fn is_anm(bytes: &[u8]) -> bool {
    bytes.starts_with(MAGIC)
}

impl Anm {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(is_anm(bytes), "{}", tr!("不是 ANM 文件（缺少 ANM 签名）", "not an ANM file (missing the ANM signature)"));
        let mut r = Reader::new(bytes);
        r.seek(4)?;
        let unknown_04 = r.u32()?;
        let count = r.u32()? as usize;
        let unknown_0c = r.take(20)?.try_into()?;
        ensure!(
            count.checked_mul(RECORD) == Some(r.remaining()),
            "{}",
            trf!("指令数 {count} 与文件长度 {} 不符", "command count {count} does not match the file length {}", bytes.len())
        );
        let mut commands = Vec::with_capacity(count);
        for _ in 0..count {
            let op = r.u32()?;
            let mut params = [Param::default(); 8];
            for p in &mut params {
                *p = Param { kind: r.u32()?, value: r.i32()? };
            }
            commands.push(Command { op, params });
        }
        Ok(Self { unknown_04, unknown_0c, commands })
    }

    pub fn build(&self) -> Result<Vec<u8>> {
        let mut w = Writer::new();
        w.bytes(MAGIC);
        w.u32(self.unknown_04);
        w.len_u32(self.commands.len(), tr!("指令数", "command count"))?;
        w.bytes(&self.unknown_0c);
        for c in &self.commands {
            w.u32(c.op);
            for p in &c.params {
                w.u32(p.kind);
                w.i32(p.value);
            }
        }
        Ok(w.finish())
    }

    /// 反汇编：一行一条指令，跳转写 `@标签`，变量写 `v编号`。
    pub fn disasm(&self) -> String {
        self.disasm_named("")
    }

    /// 带名字的反汇编（`name` 写进开头注释）。
    pub fn disasm_named(&self, name: &str) -> String {
        let targets: BTreeSet<usize> = self.commands.iter().filter_map(|c| direct_target(c).filter(|&t| t <= self.commands.len())).collect();
        let names: HashMap<usize, String> = targets.iter().enumerate().map(|(i, &t)| (t, format!("L{i}"))).collect();
        let mut out = String::new();
        let title = if name.is_empty() { String::new() } else { trf!("：{name}", ": {name}") };
        let _ = writeln!(out, ";! {}{title}", tr!("vnab 反汇编", "vnab disassembly"));
        let _ = writeln!(
            out,
            ";! {}",
            tr!("ANM 帧动画：时间单位 1/60 秒；参数 v3 是 3 号变量， 是标签", "ANM frame animation: times in 1/60 s; argument v3 is variable 3,  is a label")
        );
        let _ = writeln!(out, ".header {} {}", self.unknown_04, crate::io::hex(&self.unknown_0c));
        for (i, c) in self.commands.iter().enumerate() {
            if let Some(n) = names.get(&i) {
                let _ = writeln!(out, "{n}:");
            }
            let op = OPS.get(c.op as usize);
            out.push_str("    ");
            match op {
                Some((name, ..)) => out.push_str(name),
                None => {
                    let _ = write!(out, "op{}", c.op);
                }
            }
            // 参数写到“用到的个数”和“最后一个非零参数”中较大的那个，未写出的按 0 回编。
            let used = c.params.iter().rposition(|p| *p != Param::default()).map_or(0, |i| i + 1).max(op.map_or(0, |o| o.1));
            for (k, p) in c.params[..used].iter().enumerate() {
                let label = (op.and_then(|o| o.2) == Some(k) && p.kind != 1 && p.value >= 0).then(|| names.get(&(p.value as usize))).flatten();
                let _ = match (p.kind, label) {
                    (0, Some(l)) => write!(out, " @{l}"),
                    (2, Some(l)) => write!(out, " label(@{l})"),
                    (0, None) => write!(out, " {}", p.value),
                    (1, None) => write!(out, " v{}", p.value),
                    (2, None) => write!(out, " label({})", p.value),
                    (k, _) => write!(out, " t{k}({})", p.value),
                };
            }
            out.push('\n');
        }
        if let Some(n) = names.get(&self.commands.len()) {
            let _ = writeln!(out, "{n}:");
        }
        out
    }

    /// 读回反汇编文本。头部未知字段写在 `.header` 行里，必须有且只有一行（不照原文件补）。
    pub fn asm(text: &str) -> Result<Vec<u8>> {
        let mut anm = Self { unknown_04: 0, unknown_0c: [0; 20], commands: Vec::new() };
        let mut header = false;
        // 第一遍：标签 → 记录下标；第二遍：解析参数。
        let mut labels = HashMap::new();
        let mut lines = Vec::new();
        for (no, raw) in text.lines().enumerate() {
            let line = raw.split(';').next().unwrap_or("").trim();
            let at = || trf!("第 {} 行", "line {}", no + 1);
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix(".header") {
                ensure!(!header, "{}: {}", at(), tr!(".header 写了两次", ".header is given twice"));
                header = true;
                let mut it = rest.split_whitespace();
                anm.unknown_04 = it.next().and_then(|v| v.parse().ok()).with_context(at)?;
                let raw = crate::io::unhex(it.next().unwrap_or("")).with_context(at)?;
                anm.unknown_0c =
                    raw.try_into().map_err(|_| anyhow::anyhow!("{}: {}", at(), tr!(".header 需要 20 字节十六进制", ".header needs 20 hex bytes")))?;
            } else if let Some(name) = line.strip_suffix(':') {
                ensure!(labels.insert(name.to_owned(), lines.len()).is_none(), "{}: {}", at(), trf!("标签 {name} 重复", "duplicate label {name}"));
            } else {
                lines.push((no, line));
            }
        }
        ensure!(header, "{}", tr!("没有 .header 行（头部字段），重新导出", "there is no .header line (header fields); export again"));
        for (no, line) in lines {
            anm.commands.push(parse_command(line, &labels).with_context(|| trf!("第 {} 行：{line}", "line {}: {line}", no + 1))?);
        }
        anm.build()
    }

    /// 按指令执行一遍，得到预览用的帧序列。只供浏览：随机区间一律取下限，所以带随机分支的动画只展开其中一条路径；
    /// 移植数据里不用它，原样给出指令（反汇编）。
    pub fn timeline(&self) -> Result<Timeline> {
        let len = self.commands.len();
        let max_id = self.commands.iter().filter(|c| c.op == 0 && c.params[0].kind == 0).map(|c| c.params[0].value).max().unwrap_or(0);
        let mut vm = Vm { vars: [0; 64], cursor: 0, frame: 0, alpha: 255, visible: true, pos: [0, 0] };
        let mut steps = Vec::new();
        let mut seen: HashMap<(usize, [i32; 64]), usize> = HashMap::new();
        let mut budget = 1_000_000usize;
        loop {
            let Some(c) = self.commands.get(vm.cursor) else { return Ok(Timeline { steps, loop_to: None }) };
            budget = budget.checked_sub(1).context(tr!("ANM 执行步数过多（死循环？）", "ANM ran too many commands (endless loop?)"))?;
            vm.cursor += 1;
            let ps = c.params;
            let wait = match c.op {
                0 => {
                    vm.frame = u32::try_from(vm.param(ps[0])?).context(tr!("帧 ID 为负数", "frame ID is negative"))?;
                    Some(vm.param(ps[1])?.min(vm.param(ps[2])?))
                }
                1 => {
                    let v = vm.param(ps[1])?.min(vm.param(ps[2])?);
                    *vm.var(ps[0])? = v;
                    None
                }
                // 变量 > 0 时减一、往下走；否则跳转（原执行器的行为；官方手册写反了）。
                2 => {
                    let t = vm.param(ps[1])?;
                    let v = vm.var(ps[0])?;
                    if *v > 0 {
                        *v -= 1;
                    } else {
                        vm.jump(t, len)?;
                    }
                    None
                }
                3 => {
                    vm.jump(vm.param(ps[0])?, len)?;
                    None
                }
                // 条件指令比较的是参数解析出的值（要比变量就写 v3）。
                4 => {
                    if vm.param(ps[0])? > 0 {
                        vm.jump(vm.param(ps[1])?, len)?;
                    }
                    None
                }
                5..=10 => {
                    let (a, b) = (vm.param(ps[0])?, vm.param(ps[1])?);
                    if [a == b, a != b, a > b, a < b, a >= b, a <= b][c.op as usize - 5] {
                        vm.jump(vm.param(ps[2])?, len)?;
                    }
                    None
                }
                11 => {
                    *vm.var(ps[0])? = max_id;
                    None
                }
                12 => {
                    vm.alpha = vm.param(ps[0])?.clamp(0, 255) as u8;
                    None
                }
                13 => {
                    vm.visible = vm.param(ps[0])? != 0;
                    None
                }
                14 => {
                    vm.pos = [vm.param(ps[0])?, vm.param(ps[1])?];
                    None
                }
                15 => Some(vm.param(ps[0])?.min(vm.param(ps[1])?)),
                16 | 17 => {
                    let d = vm.param(ps[1])?;
                    let v = vm.var(ps[0])?;
                    *v = if c.op == 16 { v.wrapping_add(d) } else { v.wrapping_sub(d) };
                    None
                }
                op => bail!("{}", trf!("ANM 指令 {op} 无法预览", "ANM command {op} cannot be previewed")),
            };
            let Some(ticks) = wait else { continue };
            // 同一位置、同样的变量再次出现就是循环。
            let key = (vm.cursor, vm.vars);
            if let Some(&at) = seen.get(&key) {
                return Ok(Timeline { steps, loop_to: Some(at) });
            }
            seen.insert(key, steps.len());
            steps.push(Step { frame: vm.frame, ticks: ticks.max(1) as u32, alpha: vm.alpha, visible: vm.visible, pos: vm.pos });
        }
    }
}

/// 直接写在参数里的跳转目标（记录下标）。
fn direct_target(c: &Command) -> Option<usize> {
    let p = c.params[OPS.get(c.op as usize)?.2?];
    (p.kind != 1 && p.value >= 0).then_some(p.value as usize)
}

struct Vm {
    vars: [i32; 64],
    cursor: usize,
    frame: u32,
    alpha: u8,
    visible: bool,
    pos: [i32; 2],
}

impl Vm {
    fn param(&self, p: Param) -> Result<i32> {
        match p.kind {
            0 | 2 => Ok(p.value),
            1 => Ok(self.vars[var_index(p.value)?]),
            k => bail!("{}", trf!("ANM 参数类型 {k} 无法预览", "ANM parameter type {k} cannot be previewed")),
        }
    }

    /// 目标变量（set / loop / max / add / sub 的第一个参数）：参数解析出的值是变量号——写 `3` 是 3 号变量，
    /// 写 `v3` 是“3 号变量的值”那个号的变量（按 2.6.1.90 原执行器核对过的行为，见 KatzeSystem2 的 anm.md）。
    fn var(&mut self, p: Param) -> Result<&mut i32> {
        let i = var_index(self.param(p)?)?;
        Ok(&mut self.vars[i])
    }

    fn jump(&mut self, target: i32, len: usize) -> Result<()> {
        self.cursor =
            usize::try_from(target).ok().filter(|&t| t <= len).with_context(|| trf!("跳转目标 {target} 越界", "jump target {target} is out of range"))?;
        Ok(())
    }
}

fn var_index(v: i32) -> Result<usize> {
    usize::try_from(v).ok().filter(|&i| i < 64).with_context(|| trf!("变量号 {v} 越界（0–63）", "variable {v} is out of range (0–63)"))
}

fn parse_command(line: &str, labels: &HashMap<String, usize>) -> Result<Command> {
    let mut it = line.split_whitespace();
    let name = it.next().unwrap_or_default();
    let op = match OPS.iter().position(|(n, ..)| *n == name) {
        Some(i) => i as u32,
        None => name.strip_prefix("op").and_then(|n| n.parse().ok()).with_context(|| trf!("未知指令 {name}", "unknown command {name}"))?,
    };
    let mut params = [Param::default(); 8];
    let mut n = 0;
    for tok in it {
        ensure!(n < 8, "{}", tr!("参数最多 8 个", "at most 8 parameters"));
        params[n] = parse_param(tok, labels)?;
        n += 1;
    }
    let arity = OPS.get(op as usize).map_or(0, |o| o.1);
    ensure!(n >= arity, "{}", tr!(format!("{name} 需要 {arity} 个参数"), format!("{name} needs {arity} {}", vnab_core::log::noun(arity, "parameters"))));
    Ok(Command { op, params })
}

fn parse_param(tok: &str, labels: &HashMap<String, usize>) -> Result<Param> {
    let label = |l: &str| -> Result<i32> {
        let t = labels.get(&l[1..]).with_context(|| trf!("标签 {} 不存在", "label {} does not exist", &l[1..]))?;
        Ok(*t as i32)
    };
    let int = |s: &str| -> Result<i32> { s.parse().with_context(|| trf!("“{s}”不是整数", "\"{s}\" is not an integer")) };
    let value = |s: &str| if s.starts_with('@') { label(s) } else { int(s) };
    Ok(if tok.starts_with('@') {
        Param { kind: 0, value: label(tok)? }
    } else if let Some(v) = tok.strip_prefix('v') {
        Param { kind: 1, value: int(v)? }
    } else if let Some(v) = tok.strip_prefix("label(").and_then(|s| s.strip_suffix(')')) {
        Param { kind: 2, value: value(v)? }
    } else if let Some((k, v)) = tok.strip_prefix('t').and_then(|s| s.strip_suffix(')')).and_then(|s| s.split_once('(')) {
        Param { kind: k.parse().with_context(|| trf!("参数类型“{k}”无效", "invalid parameter type \"{k}\""))?, value: value(v)? }
    } else {
        Param { kind: 0, value: int(tok)? }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Anm {
        let cmd = |op: u32, ps: &[(u32, i32)]| {
            let mut params = [Param::default(); 8];
            for (p, &(kind, value)) in params.iter_mut().zip(ps) {
                *p = Param { kind, value };
            }
            Command { op, params }
        };
        Anm {
            unknown_04: 0,
            unknown_0c: [0; 20],
            commands: vec![
                cmd(1, &[(0, 3), (0, 2), (0, 2)]),                 // set 3 2 2
                cmd(0, &[(0, 0), (0, 5), (0, 5)]),                 // L0: frame 0 5 5
                cmd(0, &[(0, 1), (0, 4), (0, 6)]),                 // frame 1 4 6
                cmd(2, &[(0, 3), (0, 1)]),                         // loop 3 @L0
                cmd(15, &[(0, 10), (0, 10)]),                      // L1: wait 10 10
                cmd(3, &[(0, 4), (0, 0), (0, 0), (0, 0), (1, 7)]), // jump @L1，带一个多余的非零参数
            ],
        }
    }

    #[test]
    fn round_trip() {
        let a = sample();
        let bytes = a.build().unwrap();
        assert_eq!(Anm::parse(&bytes).unwrap(), a);
        let text = a.disasm();
        assert!(text.contains("loop 3 @L0") && text.contains("jump @L1 0 0 0 v7"), "{text}");
        assert_eq!(Anm::asm(&text).unwrap(), bytes);
        // 没有 .header：报错，不照原文件补。
        assert!(Anm::asm(&text.replace(".header", ";")).is_err());
        // 在开头插一条指令：跳转目标跟着后移。
        let edited = text.replacen("    set", "    blend 128\n    set", 1);
        let b = Anm::parse(&Anm::asm(&edited).unwrap()).unwrap();
        assert_eq!(b.commands.len(), 7);
        assert_eq!(b.commands[4].params[1].value, 2);
        assert_eq!(b.commands[6].params[0].value, 5);
    }

    #[test]
    fn timeline() {
        let t = sample().timeline().unwrap();
        let frames: Vec<(u32, u32)> = t.steps.iter().map(|s| (s.frame, s.ticks)).collect();
        // loop：v3 = 2 > 0，减一后往下走（不跳回 L0）。
        assert_eq!(frames, [(0, 5), (1, 4), (1, 10)]);
        assert_eq!(t.loop_to, Some(2));
    }

    /// 实际样本测试（不在默认测试里跑）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn real_samples() {
        for name in ["gg_noise.anm", "sys_hh_anm1.anm", "sys_hh_anm2.anm"] {
            let bytes = crate::samples::member("image.int", name);
            let a = Anm::parse(&bytes).unwrap();
            assert_eq!(a.build().unwrap(), bytes, "{name}");
            let text = a.disasm();
            assert_eq!(Anm::asm(&text).unwrap(), bytes, "{name}");
            let t = a.timeline().unwrap();
            println!("{name}: {} commands, {} steps, loop_to {:?}\n{text}", a.commands.len(), t.steps.len(), t.loop_to);
        }
    }
}
