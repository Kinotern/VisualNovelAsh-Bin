//! 脚本 → 反汇编文本。
//!
//! 每条指令一行：助记符 + 带名字的操作数。资源写 Pattern 里的名字（不唯一时写 `#编号`），
//! 变量写 exe 里的变量名（没有时写 `v编号`），跳转写标签，文本指令上方用注释显示说话人和原文。
//! 能由操作数推出的 flags 不写；推不出的写成 `flags=0x..`，保证逐字节回编。

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write;

use anyhow::{Result, bail};

use super::syntax::quote;
use super::{LayerData, Op, Script, SoundLayout, Text, UpdateTail};
use crate::msg::MessageFile;
use crate::params::Params;
use crate::text::{self, Codepage};
use crate::vars::Variables;

pub const ASSIGN_OPS: [&str; 12] = ["=", "+", "-", "*", "/", "%", "&", "|", "^", "~", "<<", ">>"];
pub const COMPARE_OPS: [&str; 8] = ["==", "!=", "<", "<=", ">", ">=", "&&", "||"];
/// wait 的等待对象（flags 去掉 0x02 后的值）。
pub const WAIT_MODES: [(u8, &str); 4] = [(0x80, "sound"), (0x40, "engine"), (0x20, "surface"), (0x10, "progress")];

/// program 子命令的行为说明，来自 v05.8 Start.exe 的 handler；别的版本没有逐条核对过，见 [`programs`]。
pub const PROGRAMS: [(&str, &str); 24] = [
    ("播放影片（prog_param00）", "play movie (prog_param00)"),
    ("置系统字标记", "set system word flag"),
    ("回放/跳过标记", "replay/skip flag"),
    ("返回状态 10", "return state 10"),
    ("启用子系统 3、4", "enable subsystems 3, 4"),
    ("停用子系统 3、4", "disable subsystems 3, 4"),
    ("空操作", "no-op"),
    ("随机数 → prog_result", "random number → prog_result"),
    ("等待子系统 1 就绪", "wait for subsystem 1 ready"),
    ("置子系统 2 标记", "set subsystem 2 flag"),
    ("读子系统 1 标记 → prog_result", "read subsystem 1 flag → prog_result"),
    ("返回状态 12", "return state 12"),
    ("读系统字数组[prog_param00]", "read system word array[prog_param00]"),
    ("写系统字数组[prog_param00]", "write system word array[prog_param00]"),
    ("返回状态 13", "return state 13"),
    ("空调用", "empty call"),
    ("置布尔数组[prog_param00] = prog_param01", "set bool array[prog_param00] = prog_param01"),
    ("读布尔数组[prog_param00]", "read bool array[prog_param00]"),
    ("读 gague_disp", "read gague_disp"),
    ("重建 restart_point / follow_point", "rebuild restart_point / follow_point"),
    ("返回状态 15", "return state 15"),
    ("读计量显示标记", "read gauge display flag"),
    ("空操作", "no-op"),
    ("返回状态 16", "return state 16"),
];

/// 这部作品的 program 子命令说明：只有核对过的引擎版本（v05.8）才有。
pub fn programs(params: &Params) -> &'static [(&'static str, &'static str)] {
    if params.header == "[SCR-PARAMS]v05.8" { &PROGRAMS } else { &[] }
}

/// Pattern 资源名：名字唯一时可以用名字引用。
///
/// BB 01～13 的 params 把资源写成“名字.封包”（`BGM03.bgm` = bgm.arc 里的 BGM03），新作写成 `bgm:\BGM01.ogg`，反汇编照原样写。
/// 回编时“名字.封包”也认成 `封包:\名字`（引擎的拆法，见 [`crate::res`]；脚本里存的是编号，写法不影响字节）。
#[derive(Debug, Default)]
pub struct Resources {
    names: Vec<String>,
    unique: HashMap<String, Option<usize>>,
}

impl Resources {
    pub fn new(params: &Params) -> Self {
        let names: Vec<String> = params.pattern.items.iter().map(|i| i.name.clone()).collect();
        let mut unique: HashMap<String, Option<usize>> = HashMap::new();
        for (i, n) in names.iter().enumerate().filter(|(_, n)| !n.is_empty()) {
            let mut keys = vec![n.clone()];
            if let Some(crate::res::Ref::Title { arc, title }) = crate::res::parse(n) {
                keys.push(format!("{arc}:\\{title}"));
            }
            for k in keys {
                unique.entry(k).and_modify(|v| *v = None).or_insert(Some(i));
            }
        }
        Self { names, unique }
    }

    pub fn show(&self, id: i32) -> String {
        if id < 0 {
            return id.to_string();
        }
        let i = id as usize;
        match self.names.get(i) {
            Some(n) if self.unique.get(n) == Some(&Some(i)) => quote(n),
            _ => format!("#{id}"),
        }
    }

    pub fn lookup(&self, name: &str) -> Option<usize> {
        self.unique.get(name).copied().flatten()
    }

    pub fn name(&self, id: usize) -> Option<&str> {
        self.names.get(id).map(String::as_str)
    }
}

/// 反汇编需要的游戏数据。
pub struct Context<'a> {
    pub params: &'a Params,
    pub resources: &'a Resources,
    pub vars: &'a Variables,
    /// 用于在文本指令上方显示原文。
    pub message: Option<(&'a MessageFile, Codepage, &'a text::Placeholders)>,
    /// 标题（opcode 21）文本的编码。
    pub encoding: Codepage,
}

impl Context<'_> {
    pub fn sounds(&self) -> Result<SoundLayout> {
        self.params.text_sounds()
    }

    fn var(&self, v: u16) -> String {
        self.vars.display(v).unwrap_or_else(|| format!("v{v}"))
    }

    fn preview(&self, message: i32) -> Option<String> {
        let (msg, cp, ph) = self.message?;
        let Some(cmd) = msg.commands.get(usize::try_from(message).ok()?) else {
            return Some(trf!("（message.dat 里没有 Commands {message}）", "(no Commands {message} in message.dat)"));
        };
        let speaker = usize::try_from(cmd.name).ok().and_then(|n| msg.names.get(n)).map(|n| text::decode_with(n, cp, ph));
        let bodies: Vec<String> = cmd
            .bodies
            .iter()
            .filter_map(|&b| msg.bodies.get(usize::try_from(b).ok()?))
            .map(|b| text::decode_with(&b.text, cp, ph).replace('\n', "\\n"))
            .collect();
        let body = bodies.join(" ｜ ");
        Some(match speaker {
            Some(s) => format!("【{s}】{body}"),
            None => body,
        })
    }

    fn choice(&self, id: i32) -> Option<String> {
        let (msg, cp, ph) = self.message?;
        msg.choices.get(usize::try_from(id).ok()?).map(|c| text::decode_with(c, cp, ph))
    }
}

struct Printer<'a> {
    ctx: &'a Context<'a>,
    labels: BTreeMap<u32, String>,
    groups: usize,
    out: String,
    /// 上一条 text / menu 的 msg、save（按书写顺序）。
    prev_msg: Option<i32>,
    prev_save: Option<i32>,
}

/// 连号的下一个：`prev + 1`。text / menu 的 `msg=`、`save=` 等于它时反汇编不写，回编时按它补上。
/// 文件里第一条 text / menu 总是写出来。
pub fn next_in_sequence(prev: Option<i32>) -> Option<i32> {
    prev?.checked_add(1)
}

pub fn disassemble(script: &Script, file_name: &str, ctx: &Context<'_>) -> Result<String> {
    let boundaries: std::collections::HashSet<u32> = script.code.iter().map(|i| i.offset).collect();
    // 跳转目标、存档点必须落在指令开头：落在别处的写不成标签，改过脚本后就跳错了。
    let code_targets = script.code.iter().filter_map(|ins| match &ins.op {
        Op::Jump(t) | Op::Call(t) | Op::JumpIf { target: t, .. } => u32::try_from(*t).ok().map(|t| (format!("0x{:X} {}", ins.offset, ins.op.name()), t)),
        _ => None,
    });
    let save_targets = script.saves.iter().enumerate().map(|(i, &t)| (format!("[SAVE] {i}"), t));
    if let Some((from, t)) = code_targets.chain(save_targets).find(|(_, t)| !boundaries.contains(t)) {
        bail!("{}", trf!("{from} 指向 0x{t:X}，不是指令的开头", "{from} points to 0x{t:X}, which is not the start of an instruction"));
    }
    // 存档点标签叫 S编号（与 text 的 save= 对应），其余跳转目标按出现顺序叫 L1、L2 …
    let mut labels: BTreeMap<u32, String> = BTreeMap::new();
    for (i, &s) in script.saves.iter().enumerate() {
        labels.entry(s).or_insert_with(|| format!("S{i}"));
    }
    let mut jumps: Vec<u32> = script
        .code
        .iter()
        .filter_map(|ins| match &ins.op {
            Op::Jump(t) | Op::Call(t) | Op::JumpIf { target: t, .. } if *t >= 0 => Some(*t as u32),
            _ => None,
        })
        .filter(|t| !labels.contains_key(t))
        .collect();
    jumps.sort_unstable();
    jumps.dedup();
    for (i, t) in jumps.into_iter().enumerate() {
        labels.insert(t, format!("L{}", i + 1));
    }
    let layers = script.layers()?;
    let groups = layers.groups.len();
    let mut p = Printer { ctx, labels, groups, out: String::with_capacity(script.code.len() * 48), prev_msg: None, prev_save: None };
    let s = ctx.sounds()?;
    let _ = writeln!(p.out, "{}", trf!(";! vnab 反汇编：{file_name}", ";! vnab disassembly: {file_name}"));
    let _ = writeln!(
        p.out,
        "{}",
        tr!(
            ";! 改完用 `vnab params scr import` 回编。`;` 之后是注释；资源写名字或 #编号，变量写名字或 v编号，跳转写 @标签。",
            ";! Reassemble with `vnab params scr import` after editing. Text after `;` is a comment; write resources as a name or #index, variables as a name or v<index>, jumps as @label."
        )
    );
    let _ = writeln!(p.out, ".header {}", script.header);
    let _ = writeln!(p.out, ".sounds {} {}", s.first, s.second);
    let _ = writeln!(p.out, ".encoding {}", ctx.encoding.name());
    p.out.push('\n');
    for ins in &script.code {
        if let Some(l) = p.labels.get(&ins.offset) {
            let _ = writeln!(p.out, "{l}:");
        }
        p.instruction(&ins.op);
    }
    p.out.push('\n');
    for &save in &script.saves {
        let _ = writeln!(p.out, ".save {}", p.target(save as i32));
    }
    p.layers(&layers);
    Ok(p.out)
}

impl Printer<'_> {
    fn target(&self, t: i32) -> String {
        if t < 0 {
            return t.to_string();
        }
        self.labels.get(&(t as u32)).map_or_else(|| format!("0x{t:X}"), |l| format!("@{l}"))
    }

    fn group(&self, g: i32) -> String {
        if g >= 0 && (g as usize) < self.groups { format!("G{g}") } else { g.to_string() }
    }

    fn res(&self, id: i32) -> String {
        self.ctx.resources.show(id)
    }

    fn var_i32(&self, v: i32) -> String {
        u16::try_from(v).map_or_else(|_| v.to_string(), |v| self.ctx.var(v))
    }

    fn line(&mut self, mnemonic: &str, args: &[String]) {
        let _ = write!(self.out, "    {mnemonic}");
        for a in args.iter().filter(|a| !a.is_empty()) {
            self.out.push(' ');
            self.out.push_str(a);
        }
        self.out.push('\n');
    }

    /// 注释只占一行：换行写成 `\n`。
    fn comment(&mut self, text: &str) {
        let _ = writeln!(self.out, "    ;! {}", text.replace('\r', "\\r").replace('\n', "\\n"));
    }

    /// 赋值/比较的操作数：flags 的半字节是种类（1 整数、2 变量、4 资源、8 无 / 消息）。
    fn operand(&self, kind: u8, value: i32, lhs: bool) -> Option<String> {
        match kind {
            1 => Some(value.to_string()),
            2 => u16::try_from(value).ok().map(|v| self.ctx.var(v)),
            4 if !lhs => Some(self.res(value)),
            8 if lhs => (value == 0).then(|| "_".to_owned()),
            8 => Some(format!("msg#{value}")),
            _ => None,
        }
    }

    fn expression(&self, flags: u8, op: u8, dest: u16, lhs: i32, rhs: i32, compare: bool) -> Option<String> {
        let l = self.operand(flags & 0x0F, lhs, true)?;
        let r = self.operand(flags >> 4, rhs, false)?;
        let symbol = if compare { COMPARE_OPS.get(usize::from(op))? } else { ASSIGN_OPS.get(usize::from(op))? };
        let dest = self.ctx.var(dest);
        Some(match (compare, op, l.as_str()) {
            (false, 0, "_") => format!("{dest} = {r}"),
            (false, 9, "_") => format!("{dest} = ~ {r}"),
            (false, 0 | 9, _) => return None,
            _ => format!("{dest} = {l} {symbol} {r}"),
        })
    }

    /// text / menu 的参数。`msg=`、`save=` 是上一条 text / menu 的加 1 时不写（回编时照样推出来，见 [`next_in_sequence`]）。
    fn text_args(&mut self, t: &Text) -> Vec<String> {
        let msg = if next_in_sequence(self.prev_msg) == Some(t.message) { String::new() } else { format!("msg={}", t.message) };
        let save = if next_in_sequence(self.prev_save) == Some(t.save) { String::new() } else { format!("save={}", t.save) };
        self.prev_msg = Some(t.message);
        self.prev_save = Some(t.save);
        let list = |v: &[i32]| format!("[{}]", v.iter().map(|&x| self.res(x)).collect::<Vec<_>>().join(", "));
        let mut args = vec![msg, format!("layers={}", self.group(t.layers)), format!("bgm={}", self.res(t.music))];
        if t.sounds1.iter().any(|&v| v != -1) {
            args.push(format!("se1={}", list(&t.sounds1)));
        }
        if t.sounds2.iter().any(|&v| v != -1) {
            args.push(format!("se2={}", list(&t.sounds2)));
        }
        if t.effect != -1 {
            args.push(format!("effect={}", t.effect));
        }
        args.push(save);
        args
    }

    fn script_ref(&self, flags: u8, script: i32) -> String {
        if flags & 0x02 != 0 { self.var_i32(script) } else { self.res(script) }
    }

    fn instruction(&mut self, op: &Op) {
        let name = op.name();
        let flags_arg = |actual: u8, derived: u8| if actual == derived { String::new() } else { format!("flags=0x{actual:02X}") };
        match op {
            Op::Assign { flags, op: o, dest, lhs, rhs } | Op::Compare { flags, op: o, dest, lhs, rhs } => {
                let compare = matches!(op, Op::Compare { .. });
                match self.expression(*flags, *o, *dest, *lhs, *rhs, compare) {
                    Some(e) => self.line(name, &[e]),
                    None => {
                        let args = [
                            format!("flags=0x{flags:02X}"),
                            format!("op={o}"),
                            format!("dest={}", self.ctx.var(*dest)),
                            format!("lhs={lhs}"),
                            format!("rhs={rhs}"),
                        ];
                        self.line(name, &args)
                    }
                }
            }
            Op::SetFlag(v) | Op::ClearFlag(v) => {
                let v = self.ctx.var(*v);
                self.line(name, &[v])
            }
            Op::Wait { flags, value, aux } => {
                let is_var = flags & 0x02 != 0;
                let value = if is_var { self.ctx.var(*value) } else { value.to_string() };
                let mode = WAIT_MODES.iter().find(|(f, _)| *f == flags & !0x02);
                let derived = mode.map_or(0, |m| m.0) | if is_var { 0x02 } else { 0 };
                let until = mode.map_or(String::new(), |m| format!("until={}", m.1));
                let aux = aux.map_or(String::new(), |a| format!("aux={a}"));
                self.line(name, &[value, until, aux, flags_arg(*flags, derived)]);
            }
            Op::Update { layers, effect, flags, tail } => {
                let (tail, derived) = match tail {
                    UpdateTail::None => (String::new(), 0),
                    UpdateTail::Status(s) => (format!("status=0x{s:X}"), 0x01),
                    UpdateTail::Resource(r) if flags & 0x04 == 0 => (format!("res_var={}", self.var_i32(*r)), 0x02),
                    UpdateTail::Resource(r) => (format!("res={}", self.res(*r)), 0x04),
                    UpdateTail::Positions(list) => {
                        (format!("move=[{}]", list.iter().map(|(l, x, y)| format!("({l}, {x}, {y})")).collect::<Vec<_>>().join(", ")), 0x08)
                    }
                };
                let effect = if *effect == -1 { String::new() } else { format!("effect={effect}") };
                self.line(name, &[format!("layers={}", self.group(*layers)), effect, tail, flags_arg(*flags, derived)]);
            }
            Op::Text(t) => {
                if let Some(p) = self.ctx.preview(t.message) {
                    self.comment(&p);
                }
                let args = self.text_args(t);
                self.line(name, &args);
            }
            Op::Menu { mode, choices, text } => {
                if self.ctx.message.is_some() {
                    let shown: Vec<String> = choices.iter().map(|&c| self.ctx.choice(c).unwrap_or_else(|| format!("#{c}"))).collect();
                    self.comment(&trf!("选项：{}", "choices: {}", shown.join(" ／ ")));
                }
                let mut args = vec![format!("mode={mode}"), format!("choices=[{}]", choices.iter().map(i32::to_string).collect::<Vec<_>>().join(", "))];
                args.extend(self.text_args(text));
                self.line(name, &args);
            }
            Op::Sound { port, resource } => {
                let args = [format!("port={port}"), format!("res={}", self.res(*resource))];
                self.line(name, &args)
            }
            Op::Music(r) => {
                let r = self.res(*r);
                self.line(name, &[r])
            }
            Op::Jump(t) | Op::Call(t) => {
                let t = self.target(*t);
                self.line(name, &[t])
            }
            Op::FileJump { flags, script, entry } => {
                let mut derived = if flags & 0x02 != 0 { 0x02 } else { 0x04 };
                let entry = match entry {
                    Some(e) if flags & 0x40 != 0 => {
                        derived |= 0x50;
                        format!("entry_var={}", self.var_i32(*e))
                    }
                    Some(e) => {
                        derived |= 0x30;
                        format!("entry={e}")
                    }
                    None => String::new(),
                };
                let clear = if flags & 0x80 != 0 {
                    derived |= 0x80;
                    "clear".to_owned()
                } else {
                    String::new()
                };
                let target = self.script_target(*flags, *script);
                self.line(name, &[target, entry, clear, flags_arg(*flags, derived)]);
            }
            Op::JumpIf { flags, cond, target, .. } => {
                let (c, derived) = if flags & 0x02 != 0 { (self.ctx.var(*cond), 0x02) } else { (cond.to_string(), 0x01) };
                self.line(name, &[c, self.target(*target), flags_arg(*flags, derived)]);
            }
            Op::FileCall { flags, script } | Op::FollowJump { flags, script } => {
                let derived = if flags & 0x02 != 0 { 0x02 } else { 0x04 };
                let target = self.script_target(*flags, *script);
                self.line(name, &[target, flags_arg(*flags, derived)]);
            }
            Op::Program { flags, command } => {
                let (c, derived) = if flags & 0x02 != 0 { (self.ctx.var(*command), 0x02) } else { (command.to_string(), 0x01) };
                if flags & 0x02 == 0
                    && let Some(desc) = programs(self.ctx.params).get(usize::from(*command))
                {
                    self.comment(tr!(desc.0, desc.1));
                }
                self.line(name, &[c, flags_arg(*flags, derived)]);
            }
            Op::Title(raw) => {
                let t = quote(&text::decode(raw, self.ctx.encoding));
                self.line(name, &[t])
            }
            Op::Scene(v) => self.line(name, &[v.to_string()]),
            Op::SavePoint(v) => self.line(name, &[v.to_string()]),
            Op::Voice(ids) => self.line(name, &[format!("[{}]", ids.iter().map(i32::to_string).collect::<Vec<_>>().join(", "))]),
            Op::Nop(b) if b.is_empty() => self.line(name, &[]),
            Op::Nop(b) => self.line(name, &[format!("hex={}", crate::io::hex(b))]),
            Op::End | Op::FileReturn | Op::Return | Op::DateWindow | Op::DatePlaceReset => self.line(name, &[]),
        }
    }

    /// 跳转目标脚本：立即数写资源名，变量写 `var=名字`。
    fn script_target(&self, flags: u8, script: i32) -> String {
        if flags & 0x02 != 0 { format!("var={}", self.script_ref(flags, script)) } else { self.script_ref(flags, script) }
    }

    fn layers(&mut self, layers: &LayerData) {
        let _ = writeln!(self.out, "\n.layers");
        let sets = &self.ctx.params.pattern.layer_sets;
        for (g, group) in layers.groups.iter().enumerate() {
            let _ = writeln!(self.out, "G{g}:");
            for r in &group.records {
                let mut line = format!("    set={} layer={} x={} y={}", r.item, r.layer, r.x, r.y);
                if let Some(f) = r.flags {
                    let _ = write!(line, " flags={f}");
                }
                if r.filter != -1 {
                    let _ = write!(line, " filter={}", r.filter);
                }
                if !r.args.is_empty() {
                    let _ = write!(line, " args=[{}]", r.args.iter().map(u32::to_string).collect::<Vec<_>>().join(", "));
                }
                // 注释：这一组资源的名字（编号对不上的写编号）。
                let names: Vec<String> = match usize::try_from(r.item).ok().map(|i| sets.get(i)) {
                    Some(Some(set)) => set.iter().map(|&id| self.ctx.resources.name(id as usize).map_or_else(|| format!("#{id}?"), str::to_owned)).collect(),
                    Some(None) => vec![trf!("（params.dat 里没有图层组 {}）", "(no layer set {} in params.dat)", r.item)],
                    None => Vec::new(),
                };
                if !names.is_empty() {
                    let _ = write!(line, "  ; {}", names.join(", "));
                }
                self.out.push_str(&line);
                self.out.push('\n');
            }
        }
    }
}
