//! 移植数据包导出（格式 `vnab-port` v2）。
//!
//! 资源按虚拟路径导出一份（有 update 的成员只导 update；散文件按引擎的次序，框架的目录里的、脚本用到的也导）；每个脚本是一个场景
//! （引擎从标签 `SYSTEM_START` 开始，经框架的脚本才到剧本，跳转、调用都要接得上）；人名、目录、鉴赏来自框架的定义；
//! 核心层表达不了的命令是 `native`，效果已经由核心事件表达的也留着 `native`，写 `core = true`；IR 层（`ir/`）有全部脚本的无损内容。
//! 没有依据的（图在哪一层、放几遍不知道的声音、变量存在哪）不写。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use vnab_core::Task;
use vnab_core::control::Piece;
use vnab_core::encoding::{self, Codepage};
use vnab_core::log::{self as console, Cat, count, items};
use vnab_core::port::{self, Character, Line, PortOptions, PortWriter, Resource, Scene, Strings, Unresolved, Variable};

use crate::asm::{self, Env};
use crate::assets::{self, Assets, Media, Source};
use crate::chars::CODES;
use crate::eris::{self, Alias, BG, EV, Found, STAND};
use crate::exe;
use crate::expr::{self, Token};
use crate::game::{Game, Scripts, ext_of, file_name};
use crate::ops::{Kind, detect};
use crate::script::Script;
use crate::tables::Label;
use crate::{images, ir, msg};

/// 引擎开始执行的标签：555 版 0x46CB78、554 版 0x4678B8、494 版 0x465B04、482 版 0x463DA5 都是
/// `mov eax, "SYSTEM_START"; mov edx, 12; call 找标签`（455、462 版的 exe 里也只有这一处这个字符串）。
pub const START: &str = "SYSTEM_START";

/// 编码 → 语言：读取编码（试出来的或指定的）就是写这种语言的代码页。
fn lang_of(cp: Codepage) -> Option<&'static str> {
    Some(match cp {
        Codepage::Cp932 => "ja",
        Codepage::Gbk | Codepage::Gb18030 => "zh-Hans",
        Codepage::Big5 => "zh-Hant",
        Codepage::Cp949 => "ko",
        _ => return None,
    })
}

/// 源语言：编码定得出来就用它（`--lang` 给了要一样），定不出来用 `--lang`。
fn language(cp: Codepage, given: Option<&str>) -> Result<String> {
    match (lang_of(cp), given) {
        (Some(l), Some(g)) if l != g => {
            bail!("{}", trf!("读取编码 {} 是 {l} 的，和 --lang {g} 不一致", "the read encoding {} is for {l}, which differs from --lang {g}", cp.name()))
        }
        (Some(l), _) => Ok(l.to_owned()),
        (None, Some(g)) => Ok(g.to_owned()),
        (None, None) => bail!(
            "{}",
            trf!(
                "读取编码 {} 定不下是哪种语言，用 --lang 指定源语言",
                "the read encoding {} does not tell the language; give the source language with --lang",
                cp.name()
            )
        ),
    }
}

/// 起始场景：`SYSTEM_START` 所在的脚本（标签在脚本开头时自动取用，这时不接受 `--entry`）；
/// 标签不在脚本开头或没有这个标签时必须用 `--entry` 指定。
fn entry(labels: &[Label], names: &HashMap<u32, String>, given: Option<&str>) -> Result<String> {
    match labels.iter().find(|l| l.name == START) {
        Some(l) if l.instruction == 0 => {
            ensure!(
                given.is_none(),
                "{}",
                tr!("游戏里有起始标签 SYSTEM_START，不用 --entry", "the game has the start label SYSTEM_START; --entry is not needed")
            );
            names
                .get(&u32::from(l.script))
                .cloned()
                .with_context(|| trf!("标签 {START} 所在的脚本 {} 不存在", "script {} of the label {START} does not exist", l.script))
        }
        Some(l) => given.map(str::to_owned).with_context(|| {
            trf!(
                "标签 {START} 不在脚本 {} 的开头（第 {} 条指令），起始场景要用 --entry 指定",
                "the label {START} is not at the start of script {} (instruction {}); give the starting scene with --entry",
                l.script,
                l.instruction
            )
        }),
        None => given.map(str::to_owned).with_context(|| {
            trf!(
                "游戏里没有引擎开始执行的标签 {START}，用 --entry 指定起始场景",
                "the game has no label {START} where the engine starts; give the starting scene with --entry"
            )
        }),
    }
}

/// 虚拟路径 → 资源 id：只去掉文件名段的扩展名，`/` 分隔；只有扩展名不同的几个都带上扩展名。
struct Ids {
    map: HashMap<String, String>,
}

impl Ids {
    fn new<'a>(paths: impl Iterator<Item = &'a str>) -> Result<Self> {
        let stem = |p: &str| {
            let cut = match p.rsplit_once(['\\', '/']) {
                Some((dir, file)) => match file.rsplit_once('.').filter(|(s, _)| !s.is_empty()) {
                    Some((s, _)) => format!("{dir}/{s}"),
                    None => p.to_owned(),
                },
                None => p.rsplit_once('.').filter(|(s, _)| !s.is_empty()).map_or(p, |(s, _)| s).to_owned(),
            };
            port::logical(&cut)
        };
        let list: Vec<&str> = paths.collect();
        let mut count: HashMap<String, usize> = HashMap::new();
        list.iter().for_each(|p| *count.entry(stem(p)).or_default() += 1);
        let mut map = HashMap::new();
        let mut used = BTreeSet::new();
        for p in list {
            let s = stem(p);
            let id = if count.get(&s) == Some(&1) { s } else { port::logical(p) };
            ensure!(used.insert(id.clone()), "{}", trf!("资源 id {id} 重复", "duplicate resource id {id}"));
            map.insert(p.to_owned(), id);
        }
        Ok(Self { map })
    }

    fn get(&self, path: &str) -> Result<String> {
        self.map.get(path).cloned().with_context(|| trf!("没有资源 {path}", "no resource {path}"))
    }
}

/// 一个资源的内容是不是要导出的。
fn exported(kind: Kind) -> bool {
    matches!(kind, Kind::Image(_) | Kind::Ogg | Kind::Wav | Kind::Video | Kind::Ymv)
}

/// 内容的种类。
fn kind_at(assets: &Assets, s: &Source) -> Result<Kind> {
    Ok(match s {
        Source::Member(a, i) => detect(&assets.archives.get(*a).context(tr!("封包序号越界", "archive index out of range"))?.head(*i, 64)?),
        Source::File(p) => {
            use std::io::Read as _;
            let mut head = Vec::new();
            let f = std::fs::File::open(p).with_context(|| trf!("无法读取 {}", "cannot read {}", p.display()))?;
            f.take(64).read_to_end(&mut head).with_context(|| p.display().to_string())?;
            detect(&head)
        }
    })
}

/// 预规范化后的框架目录前缀表（避免逐资源重复 `assets::normalize` 分配）。
struct FolderKinds {
    images: Vec<(String, &'static str)>,
    sounds: Vec<(String, &'static str)>,
}

impl FolderKinds {
    fn new(s: &Scripts) -> Self {
        let e = &s.eris;
        let resolve = |list: &[(i64, &'static str)]| -> Vec<(String, &'static str)> {
            let mut out: Vec<(String, &'static str)> = list.iter().filter_map(|&(n, kind)| Some((e.folder(n).and_then(assets::normalize)?, kind))).collect();
            out.sort_unstable();
            out.dedup();
            out
        };
        let images = resolve(&[(BG, "bg"), (EV, "cg"), (STAND, "sprite-part")]);
        let sound_list: Vec<(i64, &'static str)> = e
            .channels
            .iter()
            .filter_map(|c| match (c.voice, c.alias) {
                (true, _) => Some((c.folder, "voice")),
                (false, Some(Alias::Music)) => Some((c.folder, "bgm")),
                (false, Some(Alias::Effect)) => Some((c.folder, "se")),
                (false, None) => None,
            })
            .collect();
        let sounds = resolve(&sound_list);
        Self { images, sounds }
    }

    fn deepest(list: &[(String, &'static str)], path: &str) -> Option<&'static str> {
        let mut best_len = 0usize;
        let mut best_kind: Option<&'static str> = None;
        let mut tied = false;
        for (root, kind) in list {
            if path.strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('\\')) {
                let len = root.len();
                if best_kind.is_none() || len > best_len {
                    best_len = len;
                    best_kind = Some(*kind);
                    tied = false;
                } else if len == best_len && best_kind != Some(*kind) {
                    tied = true;
                }
            }
        }
        (!tied).then_some(best_kind).flatten()
    }

    /// 资源的种类：框架用它所在的目录放什么（目录表：1 背景、2 事件 CG、3 立绘；`es.SND` 的通道）。看不出用途的图是 `image`，
    /// 别的是 `other`。立绘目录里的是 `sprite-part`（框架运行时再和表情等叠成立绘）。
    fn kind_of(&self, path: &str, what: Kind) -> &'static str {
        match what {
            Kind::Image(_) => Self::deepest(&self.images, path).unwrap_or("image"),
            Kind::Ogg | Kind::Wav => Self::deepest(&self.sounds, path).unwrap_or("other"),
            Kind::Video | Kind::Ymv => "video",
            _ => "other",
        }
    }
}

/// 各条指令用到的资源：指令 → 名字、资源（接口认得但找不到的是 None）。
type Uses = HashMap<usize, Vec<(String, Option<Found>)>>;

fn uses(g: &Game, s: &Scripts, script: &Script, cache: &mut eris::TargetCache) -> Result<Uses> {
    let mut out = Uses::new();
    for (n, i, _, args) in script.each() {
        if let Some(c) = eris::call(script, &s.commands, i.op, args, s.cp)? {
            let list: Vec<_> = s.eris.uses_with_cache(&g.assets, &s.flow, &c, cache).into_iter().map(|(_, name, f)| (name, f)).collect();
            if !list.is_empty() {
                out.insert(n, list);
            }
        }
    }
    Ok(out)
}

/// 正文（双行文本的写法，`crate::msg`）→ 移植包的文字写法（§6）。控制符的含义见 `crate::chars`（框架的 `es.TX.CRPREPLACE`）：
/// `\n` 换行、`\c` 停下等点击（`{wait}`）、`\t` 制表符；`\p`（翻页）和别的字节是 `{native:…}`。`{n}` 是第 n 个插入的式子：
/// 整个是一个变量的写 `{var:变量}`，别的写 `{native:式子}`；`{\x7B}` 是字面的 `{`，解不出的字节 `{\xHH}` 是 `{native:\xHH}`。
fn port_text(text: &str, inserts: &[String], vars: &mut BTreeSet<String>) -> Result<String> {
    let mut out = String::with_capacity(text.len());
    let native = |out: &mut String, raw: &str| -> Result<()> {
        ensure!(
            !raw.contains(['{', '}']),
            "{}",
            trf!("“{raw}”里有花括号，写不成 {{native:…}}：{text}", "\"{raw}\" contains braces and cannot be written as {{native:...}}: {text}")
        );
        out.push_str(&format!("{{native:{raw}}}"));
        Ok(())
    };
    for piece in CODES.split(text) {
        match piece {
            Piece::Code(b) => {
                let mut rest = b.as_slice();
                let mut other: Vec<u8> = Vec::new();
                while !rest.is_empty() {
                    let (put, n) = match rest {
                        [0xEF, 0xF0, ..] => ("\n", 2),
                        [0xEF, 0xF3, ..] => ("{wait}", 2),
                        [0x09, ..] => ("\t", 1),
                        [0xEF, 0xF2, ..] => ("", 2),
                        _ => ("", 1),
                    };
                    if put.is_empty() {
                        other.extend(rest.get(..n).unwrap_or_default());
                    } else {
                        if !other.is_empty() {
                            native(&mut out, &CODES.show(&std::mem::take(&mut other)))?;
                        }
                        out.push_str(put);
                    }
                    rest = rest.get(n..).unwrap_or_default();
                }
                if !other.is_empty() {
                    native(&mut out, &CODES.show(&other))?;
                }
            }
            Piece::Text(t) => {
                let mut rest = t.as_str();
                while let Some(c) = rest.chars().next() {
                    let close = rest.find('}');
                    let inner = close.and_then(|e| rest.get(1..e)).unwrap_or_default();
                    if c == '{' && inner.starts_with("\\x") && inner.len() == 4 && u8::from_str_radix(&inner[2..], 16).is_ok() {
                        if inner == "\\x7B" {
                            out.push_str("{{");
                        } else {
                            native(&mut out, inner)?;
                        }
                        rest = &rest[6..];
                    } else if c == '{' && !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                        let k: usize = inner.parse().with_context(|| inner.to_owned())?;
                        let e = k
                            .checked_sub(1)
                            .and_then(|k| inserts.get(k))
                            .with_context(|| trf!("正文里的 {{{k}}} 没有对应的式子", "{{{k}}} in the text has no expression"))?;
                        let plain = e.len() > 1 && e.starts_with(['@', '$']) && e[1..].bytes().all(|b| b.is_ascii_digit());
                        if plain {
                            vars.insert(e.clone());
                            out.push_str(&format!("{{var:{e}}}"));
                        } else {
                            native(&mut out, e)?;
                        }
                        rest = &rest[inner.len() + 2..];
                    } else {
                        match c {
                            '{' => out.push_str("{{"),
                            '}' => out.push_str("}}"),
                            c => out.push(c),
                        }
                        rest = &rest[c.len_utf8()..];
                    }
                }
            }
        }
    }
    Ok(out)
}

/// 名字等普通字符串：只要把花括号写两遍。
fn plain(s: &str) -> String {
    s.replace('{', "{{").replace('}', "}}")
}

#[derive(Default)]
struct Collected {
    lines: Vec<Line>,
    strings: Strings,
    unresolved: Vec<Unresolved>,
    vars: BTreeSet<String>,
}

/// 场景之间要用的东西。
struct Cx<'a> {
    s: &'a Scripts,
    ids: &'a Ids,
    /// 标签 → 跳转目标（`场景:标签`）。
    targets: HashMap<&'a str, String>,
    /// 剧本 `\GOSUB` 用的返回标签栈（数组变量）。
    stacks: HashSet<u16>,
}

fn var(t: &Token<'_>) -> Option<u16> {
    match (t.code, t.data) {
        (b'H' | b'V', [_, lo, hi]) => Some(u16::from_le_bytes([*lo, *hi])),
        _ => None,
    }
}

/// `X(@n)`：数组 X 用变量 n 作下标。
fn indexed(ts: &[Token<'_>], n: u16) -> Option<u16> {
    match ts {
        [a, i, end] if a.code == b'V' && i.code == b'H' && end.code == b')' && var(i) == Some(n) => var(a),
        _ => None,
    }
}

/// 只由字符串常量和 `+` 组成的式子的值。
fn concat(ts: &[Token<'_>], cp: Codepage) -> Option<String> {
    let mut stack: Vec<Vec<u8>> = Vec::new();
    for t in ts {
        match t.code {
            b'M' => stack.push(expr::string_bytes(t.data, cp)?),
            b'+' if t.data.is_empty() => {
                let b = stack.pop()?;
                stack.last_mut()?.extend(b);
            }
            _ => return None,
        }
    }
    match stack.as_slice() {
        [one] => Some(encoding::decode(one, cp)),
        _ => None,
    }
}

/// 剧本的 `\GOSUB 标签`（框架展开成三条，见 `es.SN.GSBCHK`）：`LET 栈(@嵌套) = "返回标签"`、`GOSUB es.SN.GSBCHK`（嵌套加一）、
/// `GO 标签`，紧接着就是返回标签。返回是 `LET @嵌套 -= 1` … `GO 栈(@嵌套)`。
struct Gosub {
    /// `LET`、`GOSUB es.SN.GSBCHK` 两条（效果由 `call` 表达）。
    parts: [usize; 2],
    /// `GO` 那条和它去的标签。
    go: usize,
    target: String,
    stack: u16,
}

fn gosubs(s: &Scripts, id: u32, script: &Script) -> Result<Vec<Gosub>> {
    let Some(nest) = s.eris.nest else { return Ok(Vec::new()) };
    let labels = s.labels_of(id);
    if labels.is_empty() {
        return Ok(Vec::new());
    }
    let mut labels_at: HashMap<usize, Vec<&str>> = HashMap::new();
    for (at, name) in &labels {
        labels_at.entry(*at as usize).or_default().push(name.as_str());
    }
    let rows: Vec<_> = script.each().collect();
    let mut out = Vec::new();
    for w in rows.windows(3) {
        let [(a, li, _, la), (b, ci, _, ca), (c, gi, _, ga)] = w else { continue };
        let is = |op: u8, name: &str| s.commands.name(op) == Some(name);
        if !is(li.op, "LET") || !is(ci.op, "GOSUB") || !is(gi.op, "GO") {
            continue;
        }
        let Some(call) = eris::call(script, &s.commands, ci.op, ca, s.cp)? else { continue };
        if call.label != "es.SN.GSBCHK" || call.count != 0 {
            continue;
        }
        let (Some(d), Some(v)) =
            (la.first().and_then(|x| script.value(x)).and_then(expr::tokens), la.get(1).and_then(|x| script.value(x)).and_then(expr::tokens))
        else {
            continue;
        };
        let (Some(stack), Some(back)) = (indexed(&d, nest).filter(|_| la.first().is_some_and(|x| x.oper == 0)), concat(&v, s.cp)) else { continue };
        let Some(target) = ga.first().and_then(|x| script.value(x)).and_then(|v| expr::constant(v, s.cp)).map(|t| encoding::decode(&t, s.cp)) else { continue };
        if labels_at.get(&(c + 1)).is_some_and(|names| names.contains(&back.as_str())) {
            out.push(Gosub { parts: [*a, *b], go: *c, target, stack });
        }
    }
    Ok(out)
}

/// `es.SND` 写成核心事件。
enum Snd {
    /// 写了 `music` / `sound`。
    Event,
    /// 下一句台词的语音。
    Voice(String),
    /// 写不出来。
    Native,
}

/// 放几遍 → `loop`：0 是一直循环、1 是放一遍，别的次数表达不了。
fn looping(n: i64) -> Option<bool> {
    match n {
        0 => Some(true),
        1 => Some(false),
        _ => None,
    }
}

fn sound(cx: &Cx<'_>, c: &eris::Call, found: Option<&Found>, out: &mut Scene) -> Result<Snd> {
    let e = &cx.s.eris;
    let (Some(channel), Some(name)) = (c.pint(1), c.text(2)) else { return Ok(Snd::Native) };
    let Some(rule) = e.channel(channel) else { return Ok(Snd::Native) };
    let music = rule.alias == Some(Alias::Music);
    let Some(f) = found else {
        // 名字是空的、音量没写：停下。
        if !name.is_empty() || c.pint(4) != Some(-1) || rule.voice {
            return Ok(Snd::Native);
        }
        if music {
            out.push("music", []);
        } else {
            out.push("sound", [("channel", channel.into())]);
        }
        return Ok(Snd::Event);
    };
    let id = cx.ids.get(&f.path)?;
    // 每段的第一个通道是台词的语音（`PINT7` 不是 0 的不记进履历，不是）。
    if rule.voice && channel == rule.above + 1 && c.pint(7).is_none_or(|v| v == 0) {
        return Ok(Snd::Voice(id));
    }
    let Some(repeat) = e.repeat_of(c, rule, name).and_then(looping) else { return Ok(Snd::Native) };
    let mut t = toml::Table::new();
    t.insert("op".into(), if music { "music" } else { "sound" }.into());
    if !music {
        t.insert("channel".into(), channel.into());
    }
    t.insert("resource".into(), id.into());
    t.insert("loop".into(), repeat.into());
    out.events.push(t);
    Ok(Snd::Event)
}

/// 一个脚本 → 场景。
fn convert(cx: &Cx<'_>, id: u32, scene: &str, script: &Script, uses: &Uses, subs: &[Gosub], c: &mut Collected) -> Result<Scene> {
    let s = cx.s;
    let mut out = Scene { scene: scene.to_owned(), source: s.source(id).to_owned(), events: Vec::new() };
    let labels = s.labels_of(id);
    let points: Vec<u32> = labels.iter().map(|l| l.0).collect();
    let mx = s.message(id);
    let (runs, inserts) = msg::runs_and_insertions(script, &mx, &points);
    let mut by_inst: HashMap<usize, &msg::Run> = runs.iter().map(|r| (r.first, r)).collect();
    let mut label_at: BTreeMap<u32, Vec<&str>> = BTreeMap::new();
    labels.iter().for_each(|(i, n)| label_at.entry(*i).or_default().push(n));
    let rows: HashMap<usize, String> =
        asm::listing(script, s.cp, &Env::new(&s.commands)).into_iter().filter_map(|r| Some((r.inst?, r.text.trim_start().to_owned()))).collect();
    let mut jumps: BTreeSet<u32> = BTreeSet::new();
    for (_, i, _, args) in script.each() {
        let name = s.commands.name(i.op).unwrap_or_default();
        jumps.extend(args.iter().enumerate().filter(|(k, a)| asm::is_jump(name, *k, a) && a.len > 0).map(|(_, a)| a.len));
    }
    let parts: HashSet<usize> = subs.iter().flat_map(|g| g.parts).collect();
    let calls: HashMap<usize, &str> = subs.iter().map(|g| (g.go, g.target.as_str())).collect();
    let nest = s.eris.nest;
    // 下一句的语音和写它们的 native（台词用上了才是 core）。
    let mut voices: Vec<String> = Vec::new();
    let mut voice_events: Vec<usize> = Vec::new();
    let mut count = 0;
    let mut skip_to = 0;
    for (n, inst, _, args) in script.each() {
        for name in label_at.get(&(n as u32)).into_iter().flatten() {
            out.push("label", [("name", (*name).into())]);
        }
        if jumps.contains(&(n as u32)) {
            out.push("label", [("name", format!("L{n}").into())]);
        }
        // 语音只跟着同一段指令流里的下一句。
        if label_at.contains_key(&(n as u32)) || jumps.contains(&(n as u32)) {
            voices.clear();
            voice_events.clear();
        }
        if n < skip_to {
            continue;
        }
        if let Some(r) = by_inst.remove(&n) {
            skip_to = r.end;
            let key = format!("{scene}:{count}");
            count += 1;
            let at = || trf!("{}，第 {n} 条指令", "{}, instruction {n}", s.source(id));
            c.strings.lines.insert(key.clone(), port_text(r.body(), &inserts, &mut c.vars).with_context(at)?);
            for k in voice_events.drain(..) {
                if let Some(e) = out.events.get_mut(k) {
                    e.insert("core".into(), true.into());
                }
            }
            c.lines.push(Line { id: key.clone(), speaker: r.name().to_owned(), voices: std::mem::take(&mut voices), source: format!("{}#{n}", s.source(id)) });
            out.push("line", [("id", key.into())]);
            continue;
        }
        let name = s
            .commands
            .name(inst.op)
            .with_context(|| trf!("第 {n} 条指令：命令表里没有命令 {}", "instruction {n}: no command {} in the command table", inst.op))?;
        let at = || format!("{scene}#{n}");
        let text = || rows.get(&n).cloned().unwrap_or_default();
        let native = |out: &mut Scene, name: &str, core: bool| {
            out.push("native", [("name", name.into()), ("args", text().into()), ("source", at().into())]);
            if let (true, Some(e)) = (core, out.events.last_mut()) {
                e.insert("core".into(), true.into());
            }
        };
        let value = |k: usize| args.get(k).and_then(|a| script.value(a));
        if parts.contains(&n) {
            native(&mut out, name, true);
            continue;
        }
        if let Some(t) = calls.get(&n) {
            voices.clear();
            voice_events.clear();
            match cx.targets.get(t) {
                Some(target) => out.push("call", [("target", target.clone().into())]),
                None => native(&mut out, name, false),
            }
            continue;
        }
        if let Some(call) = eris::call(script, &s.commands, inst.op, args, s.cp)? {
            let list = uses.get(&n).map(Vec::as_slice).unwrap_or_default();
            for (name, _) in list.iter().filter(|(_, f)| f.is_none()) {
                c.unresolved.push(Unresolved { reference: name.clone(), location: at() });
            }
            if call.label == "es.SND" {
                match sound(cx, &call, list.iter().find_map(|(_, f)| f.as_ref()), &mut out)? {
                    Snd::Event => native(&mut out, &call.label, true),
                    Snd::Voice(v) => {
                        voices.push(v);
                        native(&mut out, &call.label, false);
                        voice_events.push(out.events.len() - 1);
                    }
                    Snd::Native => native(&mut out, &call.label, false),
                }
                continue;
            }
            // 显示图：框架按精灵的名字在运行时排层（`es.SP.*` 的槽位、Z），在哪一层定不了，不写 `show`。
            match cx.targets.get(call.label.as_str()).filter(|_| call.count == 0) {
                Some(target) => out.push("call", [("target", target.clone().into())]),
                None => native(&mut out, &call.label, false),
            }
            continue;
        }
        match name {
            "GO" => {
                voices.clear();
                voice_events.clear();
                let tokens = value(0).and_then(expr::tokens);
                let back = nest.and_then(|v| tokens.as_deref().and_then(|t| indexed(t, v))).is_some_and(|a| cx.stacks.contains(&a));
                let label = value(0).and_then(|v| expr::constant(v, s.cp)).map(|t| encoding::decode(&t, s.cp));
                match (back, label.and_then(|l| cx.targets.get(l.as_str()))) {
                    (true, _) => out.push("return", []),
                    (false, Some(target)) => out.push("goto", [("target", target.clone().into())]),
                    (false, None) => native(&mut out, name, false),
                }
            }
            "RETURN" if args.is_empty() => out.push("return", []),
            "END" if args.is_empty() => out.push("end", []),
            // 句子的结尾标记。
            "RETURNCODE" => {}
            _ => {
                let mut core = false;
                if name == "LET"
                    && let Some(d) = value(0)
                {
                    c.vars.insert(expr::to_text(d, s.cp));
                    // 剧本 `\GOSUB` 返回前的出栈（由 `return` 表达）。
                    let pop = args.first().is_some_and(|a| a.oper == 2)
                        && expr::tokens(d).is_some_and(|t| matches!(t.as_slice(), [x] if x.code == b'H' && var(x).is_some() && var(x) == nest))
                        && value(1).and_then(expr::constant_int) == Some(1)
                        && !cx.stacks.is_empty();
                    core = pop;
                }
                if matches!(name, "IF" | "ELSE" | "IFEND" | "LOOP" | "LOOPEND") {
                    voices.clear();
                    voice_events.clear();
                }
                native(&mut out, name, core);
            }
        }
    }
    Ok(out)
}

/// 要导出的资源：虚拟路径 → 在哪。封包里的、框架的目录里的散文件、脚本用到的散文件（谁优先照引擎）。
fn resources(g: &Game, s: &Scripts, used: &[Uses]) -> Result<BTreeMap<String, (Source, Kind)>> {
    let mut paths: BTreeSet<String> = g.assets.members().into_keys().map(str::to_owned).collect();
    for dir in s.eris.folders.values() {
        paths.extend(g.assets.loose_names(dir)?);
    }
    paths.extend(used.iter().flat_map(HashMap::values).flatten().filter_map(|(_, f)| Some(f.as_ref()?.path.clone())));
    let mut out = BTreeMap::new();
    for p in paths {
        let source = g.assets.find(&p).with_context(|| trf!("没有资源 {p}", "no resource {p}"))?;
        let kind = kind_at(&g.assets, &source).with_context(|| p.clone())?;
        if exported(kind) {
            out.insert(p, (source, kind));
        }
    }
    Ok(out)
}

/// 字节表里为 1 的连续段（闭区间）。
fn ranges(t: &[u8; 256]) -> Vec<toml::Value> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < 256 {
        if t[i] == 0 {
            i += 1;
            continue;
        }
        let start = i;
        while i < 256 && t[i] != 0 {
            i += 1;
        }
        out.push(toml::Value::Array(vec![(start as i64).into(), ((i - 1) as i64).into()]));
    }
    out
}

/// 运行时要的表（照原引擎执行用）：命令表带形参、标签、变量、引擎 exe 的双字节字符表。
/// 每条指令、参数（12 字节头 + 数据）、行号已经在 `ir/` 的四个节里（解开异或的原字节），这里不重复。
fn runtime(g: &Game, s: &Scripts) -> Result<Vec<(&'static str, toml::Table)>> {
    let table = |key: &str, list: Vec<toml::Value>| toml::Table::from_iter([(key.to_owned(), toml::Value::Array(list))]);
    let mut out = Vec::new();

    // ysc.ybn：命令号就是顺序；形参的取值方式（kind）和检查种类（rule）原样（0x421A49）。
    let commands = s
        .commands
        .list
        .iter()
        .map(|c| {
            let params = c
                .params
                .iter()
                .map(|p| {
                    let mut t = toml::Table::new();
                    t.insert("name".into(), p.name.clone().into());
                    t.insert("kind".into(), i64::from(p.kind).into());
                    t.insert("rule".into(), i64::from(p.rule).into());
                    toml::Value::Table(t)
                })
                .collect();
            let mut t = toml::Table::new();
            t.insert("name".into(), c.name.clone().into());
            t.insert("params".into(), toml::Value::Array(params));
            toml::Value::Table(t)
        })
        .collect();
    out.push(("commands.toml", table("command", commands)));

    // ysl.ybn：名字的原字节（引擎按字节找标签，`bytes`），给人看的 `name`。
    let mut labels = Vec::with_capacity(s.labels.len());
    for l in &s.labels {
        let raw = encoding::encode(&l.name, s.cp).with_context(|| trf!("标签 {} 编不回原来的字节", "label {} cannot be encoded back", l.name))?;
        let mut t = toml::Table::new();
        t.insert("name".into(), l.name.clone().into());
        t.insert("bytes".into(), crate::io::hex(&raw).into());
        t.insert("script".into(), i64::from(l.script).into());
        t.insert("instruction".into(), i64::from(l.instruction).into());
        t.insert("if_depth".into(), i64::from(l.if_depth).into());
        t.insert("loop_depth".into(), i64::from(l.loop_depth).into());
        labels.push(toml::Value::Table(t));
    }
    out.push(("labels.toml", table("label", labels)));

    // ysv.ybn 全部字段 + yst.ybn 的变量数。初值：整数 `int`、浮点的位 `float_bits`、字符串的记号串 `tokens`（十六进制）。
    let mut vars = Vec::with_capacity(s.variables.len());
    for v in &s.variables {
        let mut t = toml::Table::new();
        t.insert("id".into(), i64::from(v.id).into());
        t.insert("scope".into(), i64::from(v.scope).into());
        if let Some(st) = v.storage {
            t.insert("storage".into(), i64::from(st).into());
        }
        t.insert("script".into(), i64::from(v.script).into());
        t.insert("type".into(), i64::from(v.ty).into());
        t.insert("dims".into(), toml::Value::Array(v.dims.iter().map(|d| i64::from(*d).into()).collect()));
        let init = || v.init.as_deref().with_context(|| trf!("变量 {} 没有初值", "variable {} has no initial value", v.id));
        match v.ty {
            1 => {
                let n: i64 = init()?.parse().with_context(|| trf!("变量 {} 的整数初值不对", "bad integer initial value of variable {}", v.id))?;
                t.insert("int".into(), n.into());
            }
            2 => {
                t.insert("float_bits".into(), init()?.into());
            }
            3 => {
                let b = expr::from_text(init()?, s.cp).with_context(|| trf!("变量 {} 的字符串初值", "string initial value of variable {}", v.id))?;
                t.insert("tokens".into(), crate::io::hex(&b).into());
            }
            _ => {}
        }
        vars.push(toml::Value::Table(t));
    }
    let mut variables = table("variable", vars);
    variables.insert("count".into(), i64::from(s.var_count).into());
    out.push(("variables.toml", variables));

    // 引擎 exe / dll 的双字节字符表（555 版 0x59B4C0）：只找得到和已知代码页的表逐字节相同的；压缩过的 exe 找不到，`tables` 是空的。
    let mut exes = Vec::new();
    for (file, cps) in &g.engines().tables {
        let mut found: Vec<[u8; 256]> = Vec::new();
        for cp in cps {
            let t = exe::lead_table(*cp).with_context(|| trf!("{} 没有双字节字符表", "{} has no lead-byte table", cp.name()))?;
            if !found.contains(&t) {
                found.push(t);
            }
        }
        let mut t = toml::Table::new();
        t.insert("file".into(), file.clone().into());
        t.insert("encodings".into(), toml::Value::Array(cps.iter().map(|c| c.name().into()).collect()));
        t.insert("lead_bytes".into(), toml::Value::Array(found.iter().map(|x| toml::Value::Array(ranges(x))).collect()));
        exes.push(toml::Value::Table(t));
    }
    out.push(("exe.toml", table("exe", exes)));
    Ok(out)
}

/// 导出整个数据包；返回一行总结。`read` 是读取编码（None = 引擎自己的）。
pub fn export(g: &Game, out: &Path, options: &PortOptions, read: Option<Codepage>, task: &Task) -> Result<String> {
    let mut w = PortWriter::new(out, "yuris", &file_name(&g.root), options.clone());
    let s = g.scripts(read)?;
    let s = s.as_ref();
    if !s.eris.problems.is_empty() {
        let n = s.eris.problems.len();
        let msg = if vnab_core::i18n::zh() {
            format!("框架定义有 {} 处无法读取 — 这部分不进移植包", count(n))
        } else {
            format!("{} cannot be read — left out of the package", items(n, "", "framework definitions"))
        };
        task.warn_list(Cat::Check, msg, &s.eris.problems);
    }
    let lang = language(s.cp, options.language.as_deref())?;
    let lang = lang.as_str();
    let c = &g.assets.config;
    ensure!(
        c.width > 0 && c.height > 0,
        "{}",
        tr!(
            "yscfg.ybn 没写画面大小（引擎用显示器的大小），移植包要写",
            "yscfg.ybn has no screen size (the engine uses the display's), which the package needs"
        )
    );
    ensure!(!c.title.is_empty(), "{}", tr!("yscfg.ybn 没写游戏的标题，移植包要写", "yscfg.ybn has no game title, which the package needs"));
    w.manifest.screen = port::Screen { width: c.width, height: c.height };
    w.manifest.source.title = c.title.clone();
    w.manifest.source.engine_version = s.version.number.to_string();
    w.manifest.text = port::TextInfo { source_lang: lang.to_owned(), languages: vec![lang.to_owned()], player_names: Vec::new() };

    // 场景名：脚本清单里的源文件路径。
    let sources = g.sources(None)?;
    let names: HashMap<u32, String> = s.scripts.iter().map(|(id, _)| (*id, sources.path(*id).map_or_else(|| format!("yst{id:05}"), port::logical))).collect();
    w.manifest.source.entry = entry(&s.labels, &names, options.entry.as_deref())?;
    let mut target_cache = eris::TargetCache::new();
    let used: Vec<Uses> = s.scripts.iter().map(|(_, x)| uses(g, s, x, &mut target_cache)).collect::<Result<_>>()?;

    // 资源：图片统一成 PNG，声音、影片原样。
    let list = resources(g, s, &used)?;
    let ids = Ids::new(list.keys().map(String::as_str))?;
    let folder_kinds = FolderKinds::new(s);
    task.stage(tr!("资源", "Resources"), list.len() as u64);
    let mut done = 0;
    for (path, (source, kind)) in &list {
        task.check()?;
        let r = task.each(path, || -> Result<()> {
            let mut r =
                Resource { id: ids.get(path)?, source: g.assets.describe(source), kind: folder_kinds.kind_of(path, *kind).into(), ..Default::default() };
            // 不导出资源时声音、影片不用读内容（索引里只有路径和种类）。
            let b = if options.resources || matches!(kind, Kind::Image(_)) { g.assets.read_source(source)? } else { Vec::new() };
            match kind {
                Kind::Image(f) => {
                    let (data, (width, height)) = if *f == images::Format::Png || !options.resources {
                        let size = images::size(&b).with_context(|| trf!("{path}：无法读取尺寸", "{path}: cannot read its size"))?;
                        (b, size)
                    } else {
                        let img = images::decode(&b)?;
                        (images::to_png(&img)?, (img.width, img.height))
                    };
                    r.path = format!("{}.png", r.id);
                    r.format = "png".into();
                    (r.width, r.height) = (Some(width), Some(height));
                    w.resource(r, &data)
                }
                _ => {
                    let ext = ext_of(path);
                    r.path = if ext.is_empty() { r.id.clone() } else { format!("{}.{ext}", r.id) };
                    r.format = ext;
                    w.resource(r, &b)
                }
            }
        })?;
        done += usize::from(r.is_some());
        task.advance(1);
    }
    task.end(console::Line::ok(Cat::Export, tr!("资源", "Resources")).value(crate::cmd::qty(done, "项", "resources")));

    // 场景、台词。
    let label_targets: HashMap<&str, String> =
        s.labels.iter().filter_map(|l| Some((l.name.as_str(), format!("{}:{}", names.get(&u32::from(l.script))?, l.name)))).collect();
    let all_subs: Vec<Vec<Gosub>> = s.scripts.iter().map(|(id, script)| gosubs(s, *id, script)).collect::<Result<_>>()?;
    let stacks: HashSet<u16> = all_subs.iter().flat_map(|list| list.iter().map(|g| g.stack)).collect();
    task.stage(tr!("场景", "Scenes"), s.scripts.len() as u64);
    let mut done = 0;
    let mut col = Collected::default();
    let mut scripts_table = Vec::new();
    let cx = Cx { s, ids: &ids, targets: label_targets, stacks };
    for (((id, script), uses), subs) in s.scripts.iter().zip(&used).zip(&all_subs) {
        task.check()?;
        let name = names.get(id).cloned().unwrap_or_default();
        let r = task.each(&name, || -> Result<()> {
            w.scene(&convert(&cx, *id, &name, script, uses, subs, &mut col)?)?;
            w.ir(&name, &ir::to_ir(script, &s.commands, s.cp)?)?;
            let mut t = toml::Table::new();
            t.insert("id".into(), i64::from(*id).into());
            t.insert("script".into(), name.clone().into());
            t.insert("source".into(), s.source(*id).into());
            scripts_table.push(toml::Value::Table(t));
            Ok(())
        })?;
        done += usize::from(r.is_some());
        task.advance(1);
    }
    task.end(console::Line::ok(Cat::Export, tr!("场景", "Scenes")).value(crate::cmd::qty(done, "场景", "scenes")));
    w.lines = col.lines;

    // 角色：框架的人名定义（说话人只认定义里的）。
    for (id, shown) in &s.eris.names {
        let mut names = BTreeMap::new();
        if !shown.is_empty() {
            col.strings.names.insert(id.clone(), plain(shown));
            names.insert(lang.to_owned(), shown.clone());
        }
        w.characters.push(Character { id: id.clone(), names, ..Default::default() });
    }
    *w.strings(lang) = col.strings;
    w.variables = col.vars.into_iter().map(|v| Variable { id: v.clone(), scope: "unknown".into(), name: v, values: BTreeMap::new() }).collect();

    // 鉴赏。
    let mut unresolved = col.unresolved;
    for (n, group) in s.eris.cg_groups.iter().enumerate() {
        let mut members: Vec<toml::Value> = Vec::new();
        for name in &group.names {
            let found = s.eris.folder(EV).and_then(|d| g.assets.locate(&format!("{d}{name}"), Media::Image));
            match found {
                Some((path, _)) => members.push(ids.get(&path)?.into()),
                None => unresolved.push(Unresolved { reference: name.clone(), location: format!("gallery:cg/{n}") }),
            }
        }
        w.gallery.cg_groups.push(toml::Table::from_iter([("id".to_owned(), format!("cg/{n}").into()), ("members".to_owned(), toml::Value::Array(members))]));
    }
    for label in &s.eris.scenes {
        let scene = s.labels.iter().find(|l| l.name == *label).and_then(|l| names.get(&u32::from(l.script)));
        match scene {
            Some(scene) => w.gallery.replays.push(toml::Table::from_iter([
                ("id".to_owned(), label.clone().into()),
                ("scene".to_owned(), scene.clone().into()),
                ("label".to_owned(), label.clone().into()),
            ])),
            None => unresolved.push(Unresolved { reference: label.clone(), location: "gallery:replay".into() }),
        }
    }
    let music = s.eris.channels.iter().find(|c| c.alias == Some(Alias::Music)).map(|c| c.above + 1);
    for (alias, _) in &s.eris.music {
        let found = music.and_then(|n| s.eris.sound_path(n, alias)).and_then(|p| g.assets.locate(&p, Media::Sound));
        match found {
            Some((path, _)) => {
                let r = ids.get(&path)?;
                w.gallery.music.push(toml::Table::from_iter([("id".to_owned(), alias.clone().into()), ("resource".to_owned(), r.into())]));
            }
            None => unresolved.push(Unresolved { reference: alias.clone(), location: "gallery:music".into() }),
        }
    }
    w.unresolved = unresolved;

    // 引擎扩展段。
    let mut engine = toml::Table::new();
    engine.insert("script_key".into(), crate::io::hex(&s.key).into());
    engine.insert("version".into(), i64::from(s.version.number).into());
    engine.insert("encoding".into(), s.cp.name().into());
    engine.insert("folders".into(), toml::Value::Table(s.eris.folders.iter().map(|(k, v)| (k.to_string(), v.clone().into())).collect()));
    let pairs = |v: &[(String, String)]| toml::Value::Array(v.iter().map(|(a, b)| toml::Value::Array(vec![a.clone().into(), b.clone().into()])).collect());
    engine.insert("voice_folders".into(), pairs(&s.eris.voices));
    let rules = s.eris.sprites.iter().map(|r| toml::Value::Array(vec![r.prefix.clone().into(), r.suffix.clone().into(), r.folder.clone().into()])).collect();
    engine.insert("sprite_folders".into(), toml::Value::Array(rules));
    engine.insert("image_extensions".into(), toml::Value::Array(c.image_exts()?.into_iter().map(Into::into).collect()));
    engine.insert("sound_extensions".into(), toml::Value::Array(c.sound_exts()?.into_iter().map(Into::into).collect()));
    w.ext_toml("engine.toml", &engine)?;
    w.ext_toml("scripts.toml", &toml::Table::from_iter([("script".to_owned(), toml::Value::Array(scripts_table))]))?;
    for (file, table) in runtime(g, s)? {
        w.ext_toml(file, &table)?;
    }

    let summary = w.finish(task)?;
    task.summary()?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;

    #[test]
    fn package_has_every_layer() {
        let t = make("port");
        // 框架的目录里的散文件也导；别处的不导。
        for d in ["cg/ev", "junk"] {
            let p = d.split('/').fold(t.0.clone(), |p, x| p.join(x));
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(p.join("loose.png"), crate::images::to_png(&crate::images::tests::picture()).unwrap()).unwrap();
        }
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let out = vnab_core::workplace::PORT.under(&t.0.join("workplace"));
        export(&g, &out, &PortOptions::default(), None, &Task::silent()).unwrap();
        let read = |f: &str| std::fs::read_to_string(out.join(f)).unwrap_or_else(|e| panic!("{f}: {e}"));
        let scene = read("scenes/data/scr/scene.txt.toml");
        // 别名的循环次数在定义里（0 = 一直循环）；写成核心事件的调用留着 native，core = true；图在哪一层定不了，不写 show。
        assert!(scene.contains("op = \"music\"") && scene.contains("resource = \"bgm/m01\"") && scene.contains("loop = true"), "{scene}");
        assert!(scene.contains("core = true") && !scene.contains("op = \"show\"") && !scene.contains("core = \""), "{scene}");
        // 剧本的 \GOSUB 是 call（场景:标签），出栈后的 GO 是 return，出栈的 LET 是 core。
        let more = read("scenes/more.txt.toml");
        assert!(more.contains("op = \"call\"\ntarget = \"data/scr/scene.txt:SCENE\"") && more.contains("op = \"return\""), "{more}");
        // 只有扩展名不同的两张：id 带扩展名，都在。
        assert!(out.join("resources/cg/st/l/ch_a/a_l_b_01_a.ycg.png").is_file() && out.join("resources/cg/st/l/ch_a/a_l_b_01_a.png.png").is_file());
        let dialogue = read("dialogue.toml");
        assert!(dialogue.contains("voices = [\"voice/03_yur/yur_1\"]") && dialogue.contains("speaker = \"ユリナ\""), "{dialogue}");
        let text: Strings = toml::from_str(&read("text/ja.toml")).unwrap();
        assert!(text.lines.values().any(|l| l == "「おはよう\nございます」"), "{:?}", text.lines);
        assert!(
            out.join("resources/cg/bg/room.png").is_file() && out.join("ir/data/scr/def.yst.toml").is_file() && out.join("resources/bgm/m01.wav").is_file()
        );
        assert!(out.join("resources/cg/ev/loose.png").is_file() && !out.join("resources/junk").exists());
        // 鉴赏里找不到的写进 unresolved，不给缩略图。
        let (index, gallery) = (read("resources/index.toml"), read("gallery.toml"));
        assert!(index.contains("ref = \"ev1c\"") && gallery.contains("cg/ev/ev1b") && !gallery.contains("thumbnail"), "{index} {gallery}");
        assert!(index.contains("kind = \"bg\"") && index.contains("kind = \"sprite-part\"") && index.contains("kind = \"image\""), "{index}");
        assert!(read("ext/yuris/engine.toml").contains("cg/st/"));
        // 运行时的表：命令带形参、标签的原字节、变量全部字段和变量数、exe 的双字节字符表、脚本编号。
        let ext = |f: &str| -> toml::Table { toml::from_str(&read(&format!("ext/yuris/{f}"))).unwrap() };
        let commands = ext("commands.toml");
        let gosub = commands["command"].as_array().unwrap().iter().find(|c| c["name"].as_str() == Some("GOSUB")).unwrap();
        let first = &gosub["params"].as_array().unwrap()[0];
        assert!(first["name"].as_str() == Some("#") && first.get("kind").is_some() && first.get("rule").is_some(), "{gosub}");
        let labels = ext("labels.toml");
        let scene = labels["label"].as_array().unwrap().iter().find(|l| l["name"].as_str() == Some("SCENE")).unwrap();
        assert_eq!((scene["bytes"].as_str(), scene["script"].as_integer()), (Some("5343454E45"), Some(2)), "{scene}");
        let vars = ext("variables.toml");
        let v = &vars["variable"].as_array().unwrap()[0];
        assert_eq!(vars["count"].as_integer(), Some(2000));
        assert_eq!((v["id"].as_integer(), v["storage"].as_integer(), v["type"].as_integer(), v["tokens"].as_str()), (Some(127), Some(0), Some(3), Some("")));
        assert_eq!(v["dims"].as_array().unwrap(), &vec![toml::Value::Integer(256)]);
        let exe = ext("exe.toml");
        let e = &exe["exe"].as_array().unwrap()[0];
        assert_eq!(e["file"].as_str(), Some("engine.dll"));
        assert_eq!(e["lead_bytes"].to_string(), "[[[129, 159], [224, 252]]]");
        let scripts = ext("scripts.toml");
        assert!(scripts["script"].as_array().unwrap().iter().any(|s| s["id"].as_integer() == Some(2) && s["script"].as_str() == Some("data/scr/scene.txt")));
        let manifest = read("manifest.toml");
        assert!(manifest.contains("width = 640") && manifest.contains("entry = \"more.txt\"") && manifest.contains("title = \"テスト\""), "{manifest}");
        // 语言定不下来的编码：报错；给了 --lang 就用它。和游戏数据不一致的 --lang、--entry：报错。
        let opt =
            |entry: Option<&str>, lang: Option<&str>| PortOptions { entry: entry.map(Into::into), language: lang.map(Into::into), ..PortOptions::default() };
        assert!(export(&g, &out, &PortOptions::default(), Some(Codepage::Windows1252), &Task::silent()).is_err());
        let other = t.0.join("workplace").join("port2");
        export(&g, &other, &opt(None, Some("en")), Some(Codepage::Windows1252), &Task::silent()).unwrap();
        for (o, n) in [(opt(None, Some("zh-Hans")), 3), (opt(Some("data/scr/scene.txt"), None), 4)] {
            let e = format!("{:#}", export(&g, &t.0.join("workplace").join(format!("port{n}")), &o, None, &Task::silent()).unwrap_err());
            assert!(e.contains("zh-Hans") || e.contains("--entry"), "{e}");
        }
        drop(g);
    }

    #[test]
    fn entry_follows_the_start_label() {
        let s = |labels: &[(&str, u32, u16)]| -> Vec<Label> {
            labels.iter().map(|(n, i, sc)| Label { name: (*n).into(), instruction: *i, script: *sc, if_depth: 0, loop_depth: 0 }).collect()
        };
        let names: HashMap<u32, String> = [(1, "a".to_owned()), (2, "b".to_owned())].into();
        assert_eq!(entry(&s(&[("X", 0, 1), (START, 0, 2)]), &names, None).unwrap(), "b");
        // 标签不在开头、没有标签又没给 --entry、给了 --entry 却有开头标签：报错；
        // 标签不在开头或没有标签时给了 --entry：采用 --entry。
        assert!(entry(&s(&[(START, 3, 2)]), &names, None).is_err());
        assert_eq!(entry(&s(&[(START, 3, 2)]), &names, Some("a")).unwrap(), "a");
        assert!(entry(&s(&[]), &names, None).is_err() && entry(&s(&[(START, 0, 2)]), &names, Some("b")).is_err());
        assert_eq!(entry(&s(&[]), &names, Some("a")).unwrap(), "a");
    }

    #[test]
    fn text_uses_the_package_markup() {
        let mut vars = BTreeSet::new();
        let ins = ["$5000".to_owned(), "str(@1 + 2)".to_owned(), "x{".to_owned()];
        let t = |s: &str, vars: &mut BTreeSet<String>| port_text(s, &ins, vars);
        assert_eq!(t(r"あ\nい\cう\tえ\p", &mut vars).unwrap(), "あ\nい{wait}う\tえ{native:\\p}");
        assert_eq!(
            t(r"{1}と{2}、{\\x7B}1}、{\\x81}\x0D\x0A", &mut vars).unwrap(),
            "{var:$5000}と{native:str(@1 + 2)}、{{1}}、{native:\\x81}{native:\\x0D}{native:\\x0A}"
        );
        assert_eq!(t("a{b}c", &mut vars).unwrap(), "a{{b}}c");
        assert!(vars.contains("$5000") && vars.len() == 1);
        assert!(t("{3}", &mut vars).is_err() && t("{4}", &mut vars).is_err());
        for s in [r"あ\nい\cう\tえ\p", "{1}{2}", "a{b}c"] {
            vnab_core::port::check_text(&t(s, &mut vars).unwrap()).unwrap();
        }
        assert_eq!(plain("{x}"), "{{x}}");
    }

    #[test]
    fn ids_stay_unique() {
        let i = Ids::new(["a\\x.png", "a\\x.ycg", "a\\y.ogg", "v1.0\\noext", "v1.0\\sub.wav"].into_iter()).unwrap();
        assert_eq!(
            (i.get("a\\x.png").unwrap(), i.get("a\\y.ogg").unwrap(), i.get("v1.0\\noext").unwrap(), i.get("v1.0\\sub.wav").unwrap()),
            ("a/x.png".into(), "a/y".into(), "v1.0/noext".into(), "v1.0/sub".into())
        );
        assert!(i.get("a\\z").is_err() && Ids::new(["x.png", "x.ogg", "x.png.ogg"].into_iter()).is_err());
        assert!(lang_of(Codepage::Utf8).is_none() && lang_of(Codepage::Gbk) == Some("zh-Hans"));
        assert_eq!(language(Codepage::Cp932, Some("ja")).unwrap(), "ja");
        assert!(language(Codepage::Cp932, Some("en")).is_err() && language(Codepage::Utf8, None).is_err());
        assert_eq!((looping(0), looping(1), looping(2)), (Some(true), Some(false), None));
    }
}
