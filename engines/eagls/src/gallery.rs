//! 图库：立绘和 CG 的清单，全部从游戏自己的脚本里算出来。
//!
//! 引擎没有“立绘表”这类数据：一张图怎么用，是游戏的脚本写的。剧本里先设好参数
//! （`52("变量","名字")`、`变量=数,`），再 `42("例程","脚本")` 调用游戏的绘制例程，例程里才是引擎的画图命令。
//! 所以这里：
//!
//! 1. 顺着每个剧本往下走（[`trace`]）：常数赋值记进沙箱（[`crate::vm`]）的变量里，遇到调用就真的把那个例程跑一遍。
//!    沙箱像引擎一样维护画面（[`crate::screen`]：平面、层、子层），并且跨调用保留——例程这次只换了表情、
//!    没重新装载身体时，身体还在原来的平面里；
//! 2. 每次调用之后，看它改过的层现在显示的是什么（[`Picture`]）：一张立绘是“身体 + 表情 + 红晕”几张图还是一张整图、
//!    各放在哪、画布多大，都是引擎的状态，不是猜的；
//! 3. 按例程分类：例程画出来的图大多带成片透明的是立绘，否则是 CG / 背景；类别的名字就是游戏里例程的名字；
//! 4. 每类再分两级。立绘：人物（名字开头相同的；剧本里紧跟着说话的人对得上就标人名）→ 身体（同一张底图上换表情）；
//!    CG：名字的开头 → 再细一段。
//!
//! 剧本是按书写顺序走的，不管分支（选项两边都走），每个剧本文件从空画面开始。
//! 脚本没有直接写名字的图（界面零件、用数字拼名字的图）归在 CG 页的“其余”里。

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::screen::{Assets, Shot};
use crate::vm::{BlockKind, Consts, Ins, Machine, Operand, Program, Snapshot, Value};

/// 合成里的一层：图（封包里的成员名，小写、不带扩展名）和左上角的位置。
pub use crate::screen::Piece as Layer;

/// 一张可以看的图：一层或几层叠起来。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    /// 剧本里写的名字（例程的参数）；同一个名字对应好几种叠法时是上面几层的图名。
    pub name: String,
    /// 从下到上。
    pub layers: Vec<Layer>,
    /// 画布大小（层显示的那一块）；没有就按能装下各层的大小。
    pub canvas: Option<(u32, u32)>,
    /// 引擎按“不看透明度、字节不是 0 才盖上去”的方式画的（状态 2 的层）。
    pub keyed: bool,
}

impl Picture {
    fn from_shot(shot: Shot) -> Self {
        let canvas = (shot.width > 0 && shot.height > 0).then_some((shot.width, shot.height));
        Picture { name: String::new(), layers: shot.pieces, canvas, keyed: shot.keyed }
    }
}

/// 游戏的一个例程（`脚本` 里的 `$标签`）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Routine {
    pub file: String,
    pub label: String,
}

/// 一个例程画出来的全部图。
#[derive(Debug, Clone)]
pub struct Drawn {
    pub routine: Routine,
    pub pictures: Vec<Picture>,
    /// 和 `pictures` 一一对应：剧本里紧跟着说话的人和次数。
    pub speakers: Vec<HashMap<String, usize>>,
}

/// 每次执行的步数上限（等输入的循环到这就停）。
const MAX_STEPS: usize = 20_000;
/// 一个例程这么多次都跑到步数上限（在等输入）还没画出图，就不再跑它。
const GIVE_UP: usize = 3;
/// 画出来的图不到这么多张的例程不单独成类，合在“其他例程”里。
const SMALL: usize = 4;
/// 调用之后往后看多少条指令数说话人（到同一个例程再被调用为止）。
const SPEAKER_WINDOW: usize = 60;

/// 一种叠法：各层 + 画布。
type Shape = (Vec<Layer>, Option<(u32, u32)>);

#[derive(Default)]
struct Found {
    pictures: Vec<Picture>,
    /// 叠法 → 在 `pictures` 里的位置。
    index: HashMap<Shape, usize>,
    speakers: Vec<HashMap<String, usize>>,
    stuck: usize,
    skip: bool,
}

/// 顺着全部剧本走一遍，指定脚本实际编码（用于沙箱命令 54/58）。返回各例程画出来的图，和脚本里直接写名字装载的图（脚本名, 图名）。
/// `assets` 回答图片的大小，`screen` 是屏幕大小。
pub fn trace_with(
    programs: &HashMap<String, Program>, consts: &Consts, assets: &dyn Assets, screen: (u32, u32), cp: crate::text::Codepage,
) -> (Vec<Drawn>, Vec<(String, String)>) {
    let mut found: BTreeMap<Routine, Found> = BTreeMap::new();
    let mut direct = Vec::new();
    let mut files: Vec<&String> = programs.keys().collect();
    files.sort();
    for file in files {
        let code = &programs[file].code;
        let depth = &programs[file].depth;
        let mut m = Machine::new(programs, consts).with_codepage(cp).with_screen(assets, screen.0, screen.1);
        // 上一次调用之后设的字符串参数（起名字用）。
        let mut pending: Vec<(String, String)> = Vec::new();
        // 正在走的一串分支：(嵌套深度, 进入之前的状态)。
        let mut chains: Vec<(u16, Snapshot)> = Vec::new();
        for (at, ins) in code.iter().enumerate() {
            match ins {
                Ins::Label(_) => pending.clear(),
                Ins::Cmd { num: 52, args } => {
                    m.exec(ins);
                    if let (Some(Operand::Str(var)), Some(Operand::Str(value))) = (args.first(), args.get(1))
                        && let Operand::Var(v) = crate::vm::operand(var)
                    {
                        pending.push((v.name.to_lowercase(), value.clone()));
                    }
                }
                Ins::Cmd { num: 0, args } => {
                    m.exec(ins);
                    if let Some(Operand::Str(name)) = args.first()
                        && !name.is_empty()
                    {
                        direct.push((file.clone(), name.clone()));
                    }
                }
                Ins::Cmd { num: 42, args } => {
                    let Some(Operand::Str(label)) = args.first() else { continue };
                    let target = match args.get(1) {
                        Some(Operand::Str(s)) if !s.is_empty() => s.to_lowercase(),
                        Some(Operand::Var(v)) => match consts.get(&v.name, 0) {
                            Some(Value::Str(s)) if !s.is_empty() => s.to_lowercase(),
                            _ => file.clone(),
                        },
                        _ => file.clone(),
                    };
                    let args = std::mem::take(&mut pending);
                    if programs.get(&target).is_none_or(|p| !p.labels.contains_key(&label.to_lowercase())) {
                        continue;
                    }
                    let f = found.entry(Routine { file: target.clone(), label: label.clone() }).or_default();
                    if f.skip {
                        continue;
                    }
                    m.begin();
                    m.run(&target, label, MAX_STEPS);
                    let shots = m.screen.shots();
                    if shots.is_empty() {
                        f.stuck += usize::from(m.timed_out);
                        f.skip = f.pictures.is_empty() && f.stuck >= GIVE_UP;
                        continue;
                    }
                    // 这张图换下去之前（同一个例程再被调用之前）说话的人。
                    let mut who: HashMap<String, usize> = HashMap::new();
                    for i in code[at + 1..].iter().take(SPEAKER_WINDOW) {
                        match i {
                            Ins::Speaker(name) => {
                                // 名字是变量（`#@SecondName`，玩家能改的名字）：用它的初值，算不出就不算。
                                let shown = if name.starts_with(['@', '_', ':']) {
                                    consts.get(name, 0).or_else(|| consts.initial(name, 0)).map(|v| v.text()).filter(|s| !s.trim().is_empty() && s != "0")
                                } else {
                                    Some(name.clone())
                                };
                                if let Some(shown) = shown {
                                    *who.entry(shown).or_default() += 1;
                                }
                            }
                            // 同一个例程又被调用：换下一张了。还没人说话时不算（一连画好几个人上场，大家共用后面的对话）。
                            Ins::Cmd { num: 42, args } if !who.is_empty() && matches!(args.first(), Some(Operand::Str(l)) if l.eq_ignore_ascii_case(label)) => {
                                break;
                            }
                            _ => {}
                        }
                    }
                    for shot in shots {
                        let mut pic = Picture::from_shot(shot);
                        let key = (pic.layers.clone(), pic.canvas);
                        let slot = match f.index.get(&key) {
                            Some(&i) => i,
                            None => {
                                // 名字：例程读到的、剧本刚设的字符串参数。
                                let used: Vec<&str> = args.iter().filter(|(k, v)| !v.is_empty() && m.has_input(k)).map(|(_, v)| v.as_str()).collect();
                                pic.name = used.join(" + ");
                                f.index.insert(key, f.pictures.len());
                                f.pictures.push(pic);
                                f.speakers.push(HashMap::new());
                                f.pictures.len() - 1
                            }
                        };
                        for (name, n) in &who {
                            *f.speakers[slot].entry(name.clone()).or_default() += n;
                        }
                    }
                }
                // 分支：如果 / 否则如果 / 否则 每一支都走，而且每一支都从进入这一串分支之前的状态开始
                // （不然后一支会看到前一支改过的变量和画面）；只有后面真跟着 ElseIf / Else 才需要 snapshot。
                Ins::Open { kind: BlockKind::If, end, .. } => {
                    if matches!(code.get(end.saturating_add(1)), Some(Ins::Open { kind: BlockKind::ElseIf | BlockKind::Else, .. })) {
                        chains.push((depth[at], m.snapshot()));
                    }
                }
                Ins::Open { kind: BlockKind::ElseIf | BlockKind::Else, .. } => {
                    if let Some((d, snap)) = chains.last()
                        && *d == depth[at]
                    {
                        m.restore(snap.clone());
                    }
                }
                Ins::Close { .. } => {
                    let next_is_sibling = matches!(code.get(at + 1), Some(Ins::Open { kind: BlockKind::ElseIf | BlockKind::Else, .. }));
                    if !next_is_sibling && chains.last().is_some_and(|(d, _)| *d == depth[at]) {
                        chains.pop();
                    }
                }
                // 赋值和别的命令照常执行（画面、变量都跟着变）；跳转不管，往下走。
                other => m.exec(other),
            }
        }
    }
    let drawn = found
        .into_iter()
        .filter(|(_, f)| !f.pictures.is_empty())
        .map(|(routine, mut f)| {
            // 一个名字对应好几种叠法（表情、服装是数值参数）时，名字不够区分：改用各层的图名。
            let mut count: HashMap<String, usize> = HashMap::new();
            for p in &f.pictures {
                *count.entry(p.name.to_lowercase()).or_default() += 1;
            }
            for p in &mut f.pictures {
                if p.name.is_empty() || count[&p.name.to_lowercase()] > 1 {
                    p.name = p.layers.iter().map(|l| l.image.as_str()).collect::<Vec<_>>().join(" + ");
                }
            }
            Drawn { routine, pictures: f.pictures, speakers: f.speakers }
        })
        .collect();
    (drawn, direct)
}

/// 名字切成“字母段 / 数字段 / 其他”几段：`chab13uh` → `chab` `13` `uh`。
pub fn tokens(name: &str) -> Vec<&str> {
    let class = |c: char| {
        if c.is_ascii_digit() {
            0
        } else if c.is_alphabetic() {
            1
        } else {
            2
        }
    };
    let mut out = Vec::new();
    let mut start = 0;
    let mut last = None;
    for (i, c) in name.char_indices() {
        let k = class(c);
        if last.is_some_and(|l| l != k) {
            out.push(&name[start..i]);
            start = i;
        }
        last = Some(k);
    }
    if start < name.len() {
        out.push(&name[start..]);
    }
    out
}

/// 名字的前 `n` 段（小写）。
fn prefix(name: &str, n: usize) -> String {
    tokens(name).into_iter().take(n).collect::<String>().to_lowercase().trim().to_owned()
}

/// 一批名字按开头分组要取几段：从 `from` 段起最多再加 2 段，取第一个“最大的一组不超过一半”的；
/// 都做不到就取最大的一组最小的那个（名字全一样开头时，分得越开越好）。
fn split_depth<'a>(names: impl Iterator<Item = &'a str> + Clone, from: usize) -> usize {
    let total = names.clone().count().max(1);
    let largest = |n: usize| {
        let mut count: HashMap<String, usize> = HashMap::new();
        for s in names.clone() {
            *count.entry(prefix(s, n)).or_default() += 1;
        }
        count.into_values().max().unwrap_or(0)
    };
    let mut best = (from, usize::MAX);
    for n in from..from + 3 {
        let big = largest(n);
        if big * 2 <= total {
            return n;
        }
        if big < best.1 {
            best = (n, big);
        }
    }
    best.0
}

/// 二级分组：标题 + 里面的图。
#[derive(Debug, Clone)]
pub struct Sub {
    pub title: String,
    pub pictures: Vec<Picture>,
}

/// 一级分组。
#[derive(Debug, Clone)]
pub struct Group {
    pub title: String,
    pub subs: Vec<Sub>,
}

impl Group {
    pub fn count(&self) -> usize {
        self.subs.iter().map(|s| s.pictures.len()).sum()
    }
}

/// 一类（人物，游戏的一个绘制例程，或“直接装载”“其余”）。
#[derive(Debug, Clone)]
pub struct Category {
    pub title: String,
    pub groups: Vec<Group>,
    /// 立绘页里不是人物立绘的类（特效、界面零件等例程画的图）；排在人物后面，立绘查看器默认不显示。
    pub other: bool,
}

impl Category {
    pub fn count(&self) -> usize {
        self.groups.iter().map(Group::count).sum()
    }
}

/// 图库的两页。
#[derive(Debug, Clone, Default)]
pub struct Gallery {
    pub sprites: Vec<Category>,
    pub cg: Vec<Category>,
}

impl Gallery {
    /// 存成字节（立绘查看器的缓存用；格式只给 [`Self::from_bytes`] 读）。
    pub fn to_bytes(&self) -> Vec<u8> {
        fn s(out: &mut Vec<u8>, v: &str) {
            n(out, v.len());
            out.extend_from_slice(v.as_bytes());
        }
        fn n(out: &mut Vec<u8>, v: usize) {
            out.extend_from_slice(&(v as u32).to_le_bytes());
        }
        let mut out = Vec::new();
        for page in [&self.sprites, &self.cg] {
            n(&mut out, page.len());
            for c in page {
                s(&mut out, &c.title);
                out.push(u8::from(c.other));
                n(&mut out, c.groups.len());
                for g in &c.groups {
                    s(&mut out, &g.title);
                    n(&mut out, g.subs.len());
                    for sub in &g.subs {
                        s(&mut out, &sub.title);
                        n(&mut out, sub.pictures.len());
                        for p in &sub.pictures {
                            s(&mut out, &p.name);
                            let (w, h) = p.canvas.unwrap_or((u32::MAX, u32::MAX));
                            out.extend_from_slice(&w.to_le_bytes());
                            out.extend_from_slice(&h.to_le_bytes());
                            out.push(u8::from(p.keyed));
                            n(&mut out, p.layers.len());
                            for l in &p.layers {
                                s(&mut out, &l.image);
                                out.extend_from_slice(&l.x.to_le_bytes());
                                out.extend_from_slice(&l.y.to_le_bytes());
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// [`Self::to_bytes`] 的反面；不对就是 `None`。
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        struct R<'a>(&'a [u8]);
        impl R<'_> {
            fn take(&mut self, k: usize) -> Option<&[u8]> {
                let (a, b) = (self.0.get(..k)?, self.0.get(k..)?);
                self.0 = b;
                Some(a)
            }
            fn u32(&mut self) -> Option<u32> {
                Some(u32::from_le_bytes(self.take(4)?.try_into().ok()?))
            }
            fn n(&mut self) -> Option<usize> {
                let v = self.u32()? as usize;
                // 数量不会比剩下的字节还多（坏文件不至于分配一大块）。
                (v <= self.0.len()).then_some(v)
            }
            fn s(&mut self) -> Option<String> {
                let k = self.n()?;
                String::from_utf8(self.take(k)?.to_vec()).ok()
            }
        }
        let mut r = R(bytes);
        let mut pages = Vec::new();
        for _ in 0..2 {
            let mut page = Vec::new();
            for _ in 0..r.n()? {
                let title = r.s()?;
                let other = r.take(1)?[0] != 0;
                let mut groups = Vec::new();
                for _ in 0..r.n()? {
                    let title = r.s()?;
                    let mut subs = Vec::new();
                    for _ in 0..r.n()? {
                        let title = r.s()?;
                        let mut pictures = Vec::new();
                        for _ in 0..r.n()? {
                            let name = r.s()?;
                            let (w, h) = (r.u32()?, r.u32()?);
                            let keyed = r.take(1)?[0] != 0;
                            let mut layers = Vec::new();
                            for _ in 0..r.n()? {
                                let image = r.s()?;
                                let (x, y) = (r.u32()? as i32, r.u32()? as i32);
                                layers.push(Layer { image, x, y });
                            }
                            let canvas = (w != u32::MAX || h != u32::MAX).then_some((w, h));
                            pictures.push(Picture { name, layers, canvas, keyed });
                        }
                        subs.push(Sub { title, pictures });
                    }
                    groups.push(Group { title, subs });
                }
                page.push(Category { title, groups, other });
            }
            pages.push(page);
        }
        let cg = pages.pop()?;
        let sprites = pages.pop()?;
        r.0.is_empty().then_some(Gallery { sprites, cg })
    }
}

/// 一张图的基本情况（判断立绘 / CG 用）。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    /// 全透明的像素占多少（0–1）。
    pub clear: f32,
}

/// 例程是不是画立绘的：抽几张，底图大多有成片的透明就是。
fn is_sprite(d: &Drawn, info: &(dyn Fn(&str) -> Option<ImageInfo> + Sync)) -> bool {
    let step = (d.pictures.len() / 9).max(1);
    let sample: Vec<ImageInfo> = d.pictures.iter().step_by(step).take(9).filter_map(|p| info(&p.layers[0].image)).collect();
    let clear = sample.iter().filter(|i| i.clear > 0.05).count();
    !sample.is_empty() && clear * 2 > sample.len()
}

fn sorted(mut pictures: Vec<Picture>) -> Vec<Picture> {
    pictures.sort_by_key(|p| p.name.to_lowercase());
    pictures.dedup_by(|a, b| a.layers == b.layers && a.canvas == b.canvas);
    pictures
}

/// 说话人的票：名字 → 次数。
type Votes = HashMap<String, usize>;

/// 这一组的图“是谁”：看图在场时说话的人，但不是谁说得多就是谁——主角到处都说话。
/// 所以按“这个人的话有多少是对着这一组说的”来比：分数 = 这组里的次数² ÷ 这个人的总次数，
/// 取分数最高的；至少 3 次，这个人至少四分之一的话落在这一组，而且他在这一组里说的话至少占三成才算
/// （台词少的路人碰巧都在这组图前面说话时，分数也会很高，但在这组里只占一点）。`all` 是同一页里各组的票加起来。
fn winner<'a>(votes: &'a Votes, all: &Votes) -> Option<&'a str> {
    let here: usize = votes.values().sum();
    votes
        .iter()
        .filter(|(name, n)| **n >= 3 && **n * 4 >= all.get(*name).copied().unwrap_or(**n) && **n * 10 >= here * 3)
        .max_by(|a, b| {
            let score = |(name, n): &(&String, &usize)| (**n * **n) as f64 / all.get(*name).copied().unwrap_or(**n).max(1) as f64;
            score(a).total_cmp(&score(b)).then_with(|| b.0.cmp(a.0))
        })
        .map(|(name, _)| name.as_str())
}

/// 各组的票加起来。
fn total_votes<'a>(drafts: impl Iterator<Item = &'a Draft>) -> Votes {
    total_votes_of(drafts.map(|d| &d.votes))
}

fn total_votes_of<'a>(groups: impl Iterator<Item = &'a Votes>) -> Votes {
    let mut all = Votes::new();
    for votes in groups {
        for (who, n) in votes {
            *all.entry(who.clone()).or_default() += n;
        }
    }
    all
}

/// 还没起标题的一组：分组用的开头、票、二级组（标题 → 图）。
struct Draft {
    key: String,
    /// 按“共同开头之后的一个单位”分出来的组：那个单位（`chad`、`fcd` 都是 `d`），别的例程里同一个人的组靠它匹配。
    id: Option<String>,
    votes: Votes,
    subs: BTreeMap<String, Vec<Picture>>,
}

impl Draft {
    fn title(&self, all: &Votes) -> String {
        match winner(&self.votes, all) {
            Some(name) => format!("{name} · {}", self.key),
            None => self.key.clone(),
        }
    }

    fn count(&self) -> usize {
        self.subs.values().map(Vec::len).sum()
    }

    fn finish(self, all: &Votes) -> Group {
        Group { title: self.title(all), subs: self.subs.into_iter().map(|(title, pictures)| Sub { title, pictures: sorted(pictures) }).collect() }
    }
}

/// 一个例程的各组起好标题。
fn titled(drafts: Vec<Draft>) -> Vec<Group> {
    let all = total_votes(drafts.iter());
    drafts.into_iter().map(|d| d.finish(&all)).collect()
}

/// 几层叠的图，名字是各层图名拼的时候太长：去掉和这一组相同的开头，只留上面几层（`cha37_b01u + cha37_f01u` → `f01u`）。
fn short_name(p: &Picture, key: &str) -> String {
    let joined = p.layers.iter().map(|l| l.image.as_str()).collect::<Vec<_>>().join(" + ");
    if p.name != joined {
        return p.name.clone();
    }
    let strip = |image: &str| image.strip_prefix(key).unwrap_or(image).trim_start_matches(['_', '-', ' ']).to_owned();
    match p.layers.as_slice() {
        [only] => strip(&only.image),
        [_, upper @ ..] => upper.iter().map(|l| strip(&l.image)).collect::<Vec<_>>().join(" + "),
        [] => String::new(),
    }
}

/// 几个名字共同的开头（按段比，小写，去掉结尾的分隔符）：`cha01_b01`、`cha01_f02` → `cha01`。
/// 下一段里最短的那个是其余的开头时也算上（身体 `ch_a14`、表情 `ch_aa111` → `ch_a`）。
fn common_prefix(names: &[&str]) -> String {
    let Some(first) = names.first() else { return String::new() };
    let lead: Vec<String> = tokens(first).iter().map(|t| t.to_lowercase()).collect();
    let same = names.iter().map(|n| tokens(n).iter().zip(&lead).take_while(|(a, b)| a.to_lowercase() == **b).count()).min().unwrap_or(0);
    let mut out = lead[..same].concat();
    let next: Vec<String> = names.iter().filter_map(|n| tokens(n).get(same).map(|t| t.to_lowercase())).collect();
    if next.len() == names.len()
        && let Some(short) = next.iter().min_by_key(|t| t.len())
        && short.chars().all(char::is_alphabetic)
        && next.iter().all(|t| t.starts_with(short.as_str()))
    {
        out.push_str(short);
    }
    out.trim_end_matches(|c: char| !c.is_alphanumeric()).to_owned()
}

/// 一个例程的图分成组：一级按底图名字的开头（立绘是人物），票是这一组的图后面说话的人；
/// 二级：几层叠的按底图（同一个身体换表情），其余按名字再细一段。
fn drafts(d: &Drawn, skip: &HashSet<&str>) -> Vec<Draft> {
    let keep: Vec<usize> = (0..d.pictures.len()).filter(|&i| !skip.contains(d.pictures[i].layers[0].image.as_str())).collect();
    let base = |i: usize| d.pictures[i].layers[0].image.as_str();
    // 整图的按剧本里的名字分（`a01r1` 和 `a01` 是一组）；几层叠的名字可能是拼出来的，按底图分。
    let composed = keep.iter().any(|&i| d.pictures[i].layers.len() > 1);
    let name_of = |i: usize| if composed { base(i) } else { d.pictures[i].name.as_str() };
    let mut n = split_depth(keep.iter().map(|&i| name_of(i)), 1);
    let mut groups: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut units: Option<UnitSplit>;
    if composed {
        // 几层叠的：用到同一张上层图（表情、红晕）的身体是同一个人——连起来，各人的名字取他那些图名共同的开头。
        let mut owner: HashMap<&str, usize> = HashMap::new();
        let mut parent: Vec<usize> = (0..d.pictures.len()).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        // 和很多身体都叠在一起的上层图不是表情，是界面零件（对话框、名字牌之类），不能拿来连人。
        let mut bodies_of: HashMap<&str, HashSet<&str>> = HashMap::new();
        for &i in &keep {
            for l in d.pictures[i].layers.iter().skip(1) {
                bodies_of.entry(l.image.as_str()).or_default().insert(base(i));
            }
        }
        let all_bodies: HashSet<&str> = keep.iter().map(|&i| base(i)).collect();
        let shared = |image: &str| bodies_of.get(image).is_some_and(|b| b.len() > 8 && b.len() * 4 > all_bodies.len());
        for &i in &keep {
            for l in d.pictures[i].layers.iter().skip(1).filter(|l| !shared(&l.image)) {
                let j = *owner.entry(l.image.as_str()).or_insert(i);
                let (a, b) = (root(&mut parent, i), root(&mut parent, j));
                parent[a] = b;
            }
        }
        let mut names: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for &i in &keep {
            let own: Vec<&str> = d.pictures[i].layers.iter().map(|l| l.image.as_str()).filter(|im| !shared(im)).collect();
            if own.len() > 1 {
                names.entry(root(&mut parent, i)).or_default().extend(own);
            }
        }
        let keys: Vec<(usize, String)> = names.into_iter().map(|(r, list)| (r, common_prefix(&list))).collect();
        if let Some(depth) = keys.iter().map(|k| tokens(&k.1).len()).filter(|&t| t > 0).min() {
            n = depth;
        }
        // 统一路径压缩一次，再用 HashMap / 切片查，避免在循环里反复 `parent.clone()`。
        for &i in &keep {
            root(&mut parent, i);
        }
        let key_by_root: HashMap<usize, &str> = keys.iter().filter(|(_, s)| !s.is_empty()).map(|(r, s)| (*r, s.as_str())).collect();
        let non_empty_keys: Vec<&str> = keys.iter().filter(|(_, s)| !s.is_empty()).map(|(_, s)| s.as_str()).collect();
        // 没和别的图连上、名字开头也对不上谁的：按段取开头；按段分不开（几乎一张一组）时按“共同开头 + 下一个字母”。
        let loose: Vec<usize> = keep
            .iter()
            .copied()
            .filter(|&i| {
                let r = parent[i];
                !key_by_root.contains_key(&r) && !non_empty_keys.iter().any(|k| base(i).starts_with(k))
            })
            .collect();
        units = UnitSplit::coarser(&loose.iter().map(|&i| base(i)).collect::<Vec<_>>(), n);
        if let Some(u) = &mut units {
            u.choose(&loose.iter().map(|&i| (base(i), &d.speakers[i])).collect::<Vec<_>>());
        }
        for &i in &keep {
            // 只有界面零件的（对话框底图之类）不算人。
            if d.pictures[i].layers.iter().all(|l| shared(&l.image)) {
                continue;
            }
            let r = parent[i];
            // 没和别的图连上的（只有身体、没有表情的）：归到名字开头对得上的那个人，没有就按同样的段数取开头。
            let key = match key_by_root.get(&r) {
                Some(&k) => k.to_owned(),
                None => non_empty_keys
                    .iter()
                    .copied()
                    .filter(|k| base(i).starts_with(k))
                    .max_by_key(|k| k.len())
                    .map(str::to_owned)
                    .unwrap_or_else(|| units.as_ref().map_or_else(|| prefix(base(i), n), |u| u.group(base(i)))),
            };
            groups.entry(key).or_default().push(i);
        }
    } else {
        // 按名字的段分不开（全在一组，或几乎一张一组：`ch_ia1111`、`ch_ja1112` 这种字母连写的）时，
        // 改成“共同开头 + 下一个字母（或一串数字）”。
        let names: Vec<&str> = keep.iter().map(|&i| name_of(i)).collect();
        units = UnitSplit::coarser(&names, n);
        if let Some(u) = &mut units {
            u.choose(&keep.iter().map(|&i| (name_of(i), &d.speakers[i])).collect::<Vec<_>>());
        }
        for &i in &keep {
            let key = match &units {
                Some(u) => u.group(name_of(i)),
                None => prefix(name_of(i), n),
            };
            groups.entry(key).or_default().push(i);
        }
    }
    groups
        .into_iter()
        .map(|(key, members)| {
            let mut votes = Votes::new();
            for &i in &members {
                for (who, n) in &d.speakers[i] {
                    *votes.entry(who.clone()).or_default() += n;
                }
            }
            let fine = split_depth(members.iter().map(|&i| name_of(i)), n + 1);
            let mut subs: BTreeMap<String, Vec<Picture>> = BTreeMap::new();
            for &i in &members {
                let k = match &units {
                    _ if composed && (d.pictures[i].layers.len() > 1 || units.is_none()) => base(i).to_owned(),
                    Some(u) => u.sub(name_of(i)),
                    None => prefix(name_of(i), fine),
                };
                let mut p = d.pictures[i].clone();
                p.name = short_name(&p, &key);
                subs.entry(k).or_default().push(p);
            }
            let id =
                units.as_ref().filter(|_| !composed || members.iter().all(|&i| d.pictures[i].layers.len() == 1)).map(|u| u.unit(name_of(members[0]), u.pos));
            Draft { key, id, votes, subs }
        })
        .collect()
}

/// 按“共同开头之后的第几个单位”分组：单位是一个字母（或别的字符），或一整串数字。
/// `ch_ia1111`、`ch_ja1112` → 共同开头 `ch_`，一级 `ch_i` / `ch_j`，二级 `ch_ia` / `ch_ja`。
struct UnitSplit {
    /// 簇（见 [`Self::head`]）→ 这一簇大半名字共有的开头（小写）。按簇分开算：
    /// 混进来的别的图（`mesparts_no` 和一堆 `fc_…`）不会把共同开头拉成空的。
    start: HashMap<String, String>,
    /// 按开头之后的第几个单位分人（默认第 1 个；`chana01` 这种第 1 个是服装、第 2 个才是人的，由说话人定，见 [`Self::choose`]）。
    pos: usize,
    /// 分人的那个单位是一串数字时去掉最后一位（`cha011`、`cha012` 的人是 `01`，最后一位是姿势），同样由说话人定。
    trim: bool,
}

impl UnitSplit {
    /// 分得出 2 组以上、而且平均每组不止一张时才用。
    fn new(names: &[&str]) -> Option<Self> {
        let mut clusters: HashMap<String, Vec<String>> = HashMap::new();
        for s in names {
            clusters.entry(Self::head(s)).or_default().push(s.to_lowercase());
        }
        let mut start = HashMap::new();
        for (head, lower) in clusters {
            // 八成以上的名字共有的最长开头（几张别的图，比如 `info`、`mask`，不会把它拉成空的；
            // 只过半不行：一个人的图多过一半时会把那个人的字母也算进开头）。
            let mut common = String::new();
            loop {
                let mut next: HashMap<char, usize> = HashMap::new();
                for s in lower.iter().filter(|s| s.starts_with(common.as_str())) {
                    if let Some(c) = s[common.len()..].chars().next() {
                        *next.entry(c).or_default() += 1;
                    }
                }
                match next.into_iter().max_by_key(|&(c, n)| (n, std::cmp::Reverse(c))) {
                    Some((c, n)) if n * 5 >= lower.len() * 4 => common.push(c),
                    _ => break,
                }
            }
            // 共同开头停在一串数字中间（`cha0` | `1`、`cha0` | `2`）：退到这串数字前面。
            while common.ends_with(|c: char| c.is_ascii_digit()) {
                common.pop();
            }
            start.insert(head, common);
        }
        let split = UnitSplit { start, pos: 1, trim: false };
        let groups: HashSet<String> = names.iter().map(|s| split.key(s, 1)).collect();
        (groups.len() >= 2).then_some(split)
    }

    /// 开头之后第 `j` 个单位（没有就是空的）；`trim` 时一串三位以上的数字去掉最后一位。
    fn unit_with(&self, name: &str, j: usize, trim: bool) -> String {
        let (a, b) = (self.key(name, j - 1), self.key(name, j));
        let u = &b[a.len()..];
        if trim && u.len() >= 3 && u.bytes().all(|c| c.is_ascii_digit()) { u[..u.len() - 1].to_owned() } else { u.to_owned() }
    }

    fn unit(&self, name: &str, j: usize) -> String {
        self.unit_with(name, j, self.trim)
    }

    /// 一级组：按第 [`Self::pos`] 个单位；不是第 1 个时写成 `开头*单位`（`cha*a`：`chana…`、`chada…` 都是 a 这个人）。
    fn group(&self, name: &str) -> String {
        if self.pos == 1 { format!("{}{}", self.key(name, 0), self.unit(name, 1)) } else { format!("{}*{}", self.key(name, 0), self.unit(name, self.pos)) }
    }

    /// 二级组：到分人的那个单位为止（`pos` 是 1、又没有去掉数字时再多一个）。
    fn sub(&self, name: &str) -> String {
        self.key(name, if self.pos == 1 && !self.trim { 2 } else { self.pos })
    }

    /// 用说话人选按第几个单位分人：匹配名字（而且名字不重复）的图最多的那种分法；不比第 1 个好就用第 1 个。
    fn choose(&mut self, items: &[(&str, &HashMap<String, usize>)]) {
        let score = |j: usize, trim: bool| -> usize {
            let mut groups: HashMap<String, (usize, Votes)> = HashMap::new();
            for (name, votes) in items {
                let g = groups.entry(self.unit_with(name, j, trim)).or_default();
                g.0 += 1;
                for (who, n) in *votes {
                    *g.1.entry(who.clone()).or_default() += n;
                }
            }
            if groups.len() < 2 || groups.contains_key("") && groups[""].0 * 5 > items.len() {
                return 0;
            }
            let all = total_votes_of(groups.values().map(|g| &g.1));
            // 同一个名字对上几组时只算最大的那组。
            let mut best: HashMap<&str, usize> = HashMap::new();
            for (count, votes) in groups.values() {
                if let Some(who) = winner(votes, &all) {
                    let e = best.entry(who).or_default();
                    *e = (*e).max(*count);
                }
            }
            best.values().sum()
        };
        let mut chosen = ((1, false), score(1, false));
        for candidate in (1..=4).flat_map(|j| [(j, false), (j, true)]).skip(1) {
            let s = score(candidate.0, candidate.1);
            if s > chosen.1 {
                chosen = (candidate, s);
            }
        }
        (self.pos, self.trim) = chosen.0;
    }

    /// 按前 `n` 段分出来的组不像样时换成这种：大半的图挤在一组里，或者组太碎（十几组以上，
    /// 这样分只有不到一半的组数——比如 `fc_aa`、`fc_ab` … 几十组其实是 `fc_a`、`fc_b` 几个人）。
    fn coarser(names: &[&str], n: usize) -> Option<Self> {
        if names.len() < 4 {
            return None;
        }
        let mut by_tokens: HashMap<String, usize> = HashMap::new();
        for s in names {
            *by_tokens.entry(prefix(s, n)).or_default() += 1;
        }
        let largest = by_tokens.values().copied().max().unwrap_or(0);
        let mut split = Self::new(names)?;
        // 挤在一组：换成按字母分，分出来平均每组不止一张才换。
        // 太碎：换成按字母分（或者一串数字去掉最后一位）能少一半以上的组才换。
        for trim in [false, true] {
            split.trim = trim;
            let groups: HashSet<String> = names.iter().map(|s| split.group(s)).collect();
            let crowded = largest * 2 > names.len() && groups.len() * 2 <= names.len();
            let scattered = by_tokens.len() > 12 && groups.len() * 2 <= by_tokens.len();
            if groups.len() >= 2 && (crowded || scattered) {
                return Some(split);
            }
        }
        None
    }

    /// 分簇用的开头：名字以“字母 + 分隔符”开头时是这一段（`ch_`、`fc_`、`mesparts_`），否则是空的（全在一簇）。
    fn head(name: &str) -> String {
        let lower = name.to_lowercase();
        let letters = lower.chars().take_while(|c| c.is_alphabetic()).map(char::len_utf8).sum::<usize>();
        match lower[letters..].chars().next() {
            Some(c) if letters > 0 && !c.is_alphanumeric() => lower[..letters + c.len_utf8()].to_owned(),
            _ => String::new(),
        }
    }

    /// 名字（小写）的共同开头加上之后 `units` 个单位。
    fn key(&self, name: &str, units: usize) -> String {
        let lower = name.to_lowercase();
        // 有这一簇的共同开头的从它后面算，没有的（簇里少数的别的图）从头算。
        let mut end = self.start.get(&Self::head(name)).filter(|p| lower.starts_with(p.as_str())).map_or(0, String::len);
        for _ in 0..units {
            let rest = &lower[end..];
            let Some(c) = rest.chars().next() else { break };
            end += if c.is_ascii_digit() { rest.bytes().take_while(u8::is_ascii_digit).count() } else { c.len_utf8() };
        }
        lower[..end].to_owned()
    }
}

fn single(image: &str) -> Picture {
    Picture { name: image.to_owned(), layers: vec![Layer { image: image.to_owned(), x: 0, y: 0 }], canvas: None, keyed: false }
}

/// 没有例程信息的一批图按名字开头分两级。
fn name_groups(pictures: Vec<Picture>) -> Vec<Group> {
    let speakers = vec![HashMap::new(); pictures.len()];
    let d = Drawn { routine: Routine { file: String::new(), label: String::new() }, pictures, speakers };
    titled(drafts(&d, &HashSet::new()))
}

/// 建图库。
///
/// - `scripts`：(脚本名, 解码后的正文)；
/// - `images`：封包里全部图的名字（小写、不带扩展名）；
/// - `assets`：图的大小（沙箱装载图片时问）；`screen`：屏幕大小（游戏的 EAGLS.INI 里写的）；
/// - `info`：读一张图的大小和透明情况（要解码，所以只对抽样的图调用）。
pub fn build(
    scripts: &[(String, String)], images: &[String], assets: &dyn Assets, screen: (u32, u32), info: &(dyn Fn(&str) -> Option<ImageInfo> + Sync),
) -> Gallery {
    build_with(scripts, images, assets, screen, crate::game::ENGINE_CODEPAGE, info)
}

/// 同 [`build`]，并指定脚本编码（用于沙箱命令 54/58）。
pub fn build_with(
    scripts: &[(String, String)], images: &[String], assets: &dyn Assets, screen: (u32, u32), cp: crate::text::Codepage,
    info: &(dyn Fn(&str) -> Option<ImageInfo> + Sync),
) -> Gallery {
    let programs: HashMap<String, Program> = scripts.iter().map(|(name, body)| (name.to_lowercase(), Program::parse(body))).collect();
    let consts = Consts::new(programs.values());
    let known = |name: &str| assets.image(name).map(|i| i.0);
    let (drawn, direct) = trace_with(&programs, &consts, assets, screen, cp);

    // 同名的例程（不同脚本里的）标题带上脚本名。
    let mut labels: HashMap<String, usize> = HashMap::new();
    for d in &drawn {
        *labels.entry(d.routine.label.to_lowercase()).or_default() += 1;
    }
    let title =
        |d: &Drawn| if labels[&d.routine.label.to_lowercase()] > 1 { format!("{} · {}", d.routine.label, d.routine.file) } else { d.routine.label.clone() };
    let parts: HashSet<&str> = HashSet::new();

    let mut gallery = Gallery::default();
    let mut used: HashSet<String> = HashSet::new();
    // 立绘：各例程分好组以后，开头相同的组并在一起（换表情的例程和画立绘的例程画的是同一批人）。
    let mut people: BTreeMap<String, Draft> = BTreeMap::new();
    let mut origin: HashMap<String, Vec<String>> = HashMap::new();
    let mut small: Vec<Group> = Vec::new();
    // 例程标题 → 它各组的（图数, 票）。
    let mut per_routine: HashMap<String, Vec<(usize, Votes)>> = HashMap::new();
    // 组 → 分人的那个单位（见 [`Draft::id`]）。
    let mut ids: HashMap<String, String> = HashMap::new();
    // 抽样要解码整张图，各例程一起算。
    let sprite: Vec<bool> = {
        use rayon::prelude::*;
        drawn.par_iter().map(|d| is_sprite(d, info)).collect()
    };
    for (d, &sprite) in drawn.iter().zip(&sprite) {
        used.extend(d.pictures.iter().flat_map(|p| p.layers.iter().map(|l| l.image.clone())));
        if sprite {
            let list = drafts(d, &parts);
            // 几层叠的组（按名字连起来的）没有 id：组名的最后一个单位当 id，前面那部分得是这个例程里至少三个组共有的
            // （`chaa`…`chay` 的 `cha`；`chad` → `d`）。
            let split = |key: &str| -> Option<(String, String)> {
                let last = key.chars().next_back()?;
                let cut =
                    if last.is_ascii_digit() { key.len() - key.bytes().rev().take_while(u8::is_ascii_digit).count() } else { key.len() - last.len_utf8() };
                (cut > 0).then(|| (key[..cut].to_owned(), key[cut..].to_owned()))
            };
            let mut stems: HashMap<String, usize> = HashMap::new();
            for g in &list {
                if let Some((stem, _)) = split(&g.key) {
                    *stems.entry(stem).or_default() += 1;
                }
            }
            for draft in list {
                let id = draft.id.clone().or_else(|| split(&draft.key).filter(|(stem, _)| stems[stem] >= 3).map(|(_, unit)| unit));
                if let Some(id) = id {
                    ids.insert(draft.key.clone(), id);
                }
                origin.entry(draft.key.clone()).or_default().push(title(d));
                per_routine.entry(title(d)).or_default().push((draft.count(), draft.votes.clone()));
                match people.get_mut(&draft.key) {
                    Some(old) => {
                        for (who, n) in draft.votes {
                            *old.votes.entry(who).or_default() += n;
                        }
                        for (k, pictures) in draft.subs {
                            old.subs.entry(k).or_default().extend(pictures);
                        }
                    }
                    None => {
                        people.insert(draft.key.clone(), draft);
                    }
                }
            }
        } else if d.pictures.len() < SMALL {
            small.push(Group { title: title(d), subs: vec![Sub { title: title(d), pictures: sorted(d.pictures.clone()) }] });
        } else {
            gallery.cg.push(Category { title: title(d), groups: titled(drafts(d, &HashSet::new())), other: false });
        }
    }
    // 人物：一个例程画的图里，对得上说话人的组占了大半（按图数）、而且对上的不止一个人，它画的就是人物；
    // 其余例程的（特效、界面零件）留在各自的例程名下面。
    // 一个人一共说了多少：取各例程里最多的那个（同一段对话会被画立绘、画头像、画对话框几个例程各数一遍，加起来就虚高了）。
    let mut all = Votes::new();
    for groups in per_routine.values() {
        let mut here = Votes::new();
        for (_, votes) in groups {
            for (who, n) in votes {
                *here.entry(who.clone()).or_default() += n;
            }
        }
        for (who, n) in here {
            let e = all.entry(who).or_default();
            *e = (*e).max(n);
        }
    }
    let character_routines: HashSet<&String> = per_routine
        .iter()
        .filter(|(_, groups)| {
            let total: usize = groups.iter().map(|g| g.0).sum();
            let named: Vec<(usize, &str)> = groups.iter().filter_map(|(n, votes)| Some((*n, winner(votes, &all)?))).collect();
            let names: HashSet<&str> = named.iter().map(|n| n.1).collect();
            named.iter().map(|n| n.0).sum::<usize>() * 2 > total && names.len() >= 2
        })
        .map(|(title, _)| title)
        .collect();
    // 同一个人的几组（立绘、切入图用的是不同的名字）并成一组，标题里把几个开头都写上。
    let mut characters: Vec<(Option<String>, Vec<String>, Vec<Sub>)> = Vec::new();
    let mut others: BTreeMap<String, Vec<Group>> = BTreeMap::new();
    for (key, draft) in people {
        let Some(from) = origin.get_mut(&key) else { continue };
        from.dedup();
        if !from.iter().any(|t| character_routines.contains(t)) {
            others.entry(from.join(" / ")).or_default().push(draft.finish(&all));
            continue;
        }
        let who = winner(&draft.votes, &all).map(str::to_owned);
        let subs = draft.finish(&all).subs;
        match characters.iter_mut().find(|c| who.is_some() && c.0 == who) {
            Some(c) => {
                c.1.push(key);
                c.2.extend(subs);
            }
            None => characters.push((who, vec![key], subs)),
        }
    }
    // 没对上名字的组：同一个人另一套图（`ch_c` 是立绘、`fc_c` 是头像）对上了名字时并过去——
    // 开头那段（`ch_` / `fc_`）以外都一样、而且只有一个这样的有名字的组。
    let tail = |key: &str| ids.get(key).cloned().unwrap_or_else(|| key[UnitSplit::head(key).len()..].to_owned());
    let mut k = 0;
    while k < characters.len() {
        if characters[k].0.is_none() {
            let mine: HashSet<String> = characters[k].1.iter().map(|key| tail(key)).filter(|t| !t.is_empty()).collect();
            let matches: Vec<usize> =
                (0..characters.len()).filter(|&j| j != k && characters[j].0.is_some() && characters[j].1.iter().any(|key| mine.contains(&tail(key)))).collect();
            // 都没对上名字的：同一个人的几套图至少放在一组。
            let unnamed: Vec<usize> =
                (0..characters.len()).filter(|&j| j != k && characters[j].0.is_none() && characters[j].1.iter().any(|key| mine.contains(&tail(key)))).collect();
            let matches = if matches.is_empty() && unnamed.len() == 1 { unnamed } else { matches };
            if let [j] = matches[..] {
                let (_, keys, subs) = characters.remove(k);
                let j = if j > k { j - 1 } else { j };
                characters[j].1.extend(keys);
                characters[j].2.extend(subs);
                continue;
            }
        }
        k += 1;
    }
    // 对上名字的排前面。
    characters.sort_by_key(|c| c.0.is_none());
    if !characters.is_empty() {
        let groups = characters
            .into_iter()
            .map(|(who, keys, subs)| Group {
                title: match who {
                    Some(name) => format!("{name} · {}", keys.join(" / ")),
                    None => keys.join(" / "),
                },
                subs,
            })
            .collect();
        gallery.sprites.push(Category { title: tr!("人物", "Characters").to_owned(), groups, other: false });
    }
    // 图少的例程不单独成类。
    let mut minor: Vec<Group> = Vec::new();
    let mut rest_sprites: Vec<Category> = Vec::new();
    for (title, groups) in others {
        if groups.iter().map(Group::count).sum::<usize>() < SMALL {
            let pictures = groups.into_iter().flat_map(|g| g.subs.into_iter().flat_map(|s| s.pictures)).collect();
            minor.push(Group { title: title.clone(), subs: vec![Sub { title, pictures }] });
        } else {
            rest_sprites.push(Category { title, groups, other: true });
        }
    }
    rest_sprites.sort_by_key(|c| std::cmp::Reverse(c.count()));
    gallery.sprites.extend(rest_sprites);
    if !minor.is_empty() {
        gallery.sprites.push(Category { title: tr!("其他例程", "Other routines").to_owned(), groups: minor, other: true });
    }
    gallery.cg.sort_by_key(|c| std::cmp::Reverse(c.count()));
    if !small.is_empty() {
        gallery.cg.push(Category { title: tr!("其他例程", "Other routines").to_owned(), groups: small, other: false });
    }
    // 脚本里直接写名字装载的：按脚本分。
    let mut by_file: BTreeMap<String, Vec<Picture>> = BTreeMap::new();
    for (file, name) in &direct {
        if let Some(image) = known(name)
            && used.insert(image.clone())
        {
            by_file.entry(file.clone()).or_default().push(single(&image));
        }
    }
    if !by_file.is_empty() {
        let groups =
            by_file.into_iter().map(|(title, pictures)| Group { title: title.clone(), subs: vec![Sub { title, pictures: sorted(pictures) }] }).collect();
        gallery.cg.push(Category { title: tr!("脚本直接装载", "Loaded directly by scripts").to_owned(), groups, other: false });
    }
    let rest: Vec<Picture> = images.iter().filter(|i| !used.contains(*i)).map(|i| single(i)).collect();
    if !rest.is_empty() {
        gallery.cg.push(Category {
            title: tr!("其余（脚本没有直接写名字）", "Others (not named in scripts)").to_owned(),
            groups: name_groups(rest),
            other: false,
        });
    }
    gallery
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::screen::Assets;

    #[test]
    fn unit_split() {
        let names = ["ch_ia1111", "ch_ia1112", "ch_ib1111", "ch_ja1111", "ch_jb1211", "ch_jb1311"];
        let u = UnitSplit::new(&names).unwrap();
        assert_eq!((u.key(names[0], 1), u.key(names[0], 2), u.key(names[4], 1)), ("ch_i".into(), "ch_ia".into(), "ch_j".into()));
        // 共同开头停在数字中间时退到数字前面：cha01 / cha02 是两个人。
        let num = ["cha01_a", "cha01_b", "cha02_a", "cha02_b"];
        assert_eq!(UnitSplit::new(&num).unwrap().key(num[2], 1), "cha02");
        // 分不出来（只有一组、或一张一组）就不用。
        assert!(UnitSplit::coarser(&["aa", "ab", "ac", "ad"], 1).is_none());
        assert!(UnitSplit::coarser(&["xa", "xa1", "xa2", "xa3"], 1).is_none());
        // 一串数字的最后一位是姿势：去掉以后才分得开。
        let poses: Vec<String> = (1..=7).flat_map(|p| (1..=3).map(move |s| format!("cha{p:02}{s}"))).collect();
        let poses: Vec<&str> = poses.iter().map(String::as_str).collect();
        let u = UnitSplit::coarser(&poses, 2).unwrap();
        assert_eq!((u.group("cha053"), u.sub("cha053")), ("cha05".into(), "cha053".into()));
        // 混进来的别的图不影响共同开头。
        let mixed = ["fc_aa1111", "fc_ab1111", "fc_ac1111", "fc_ba1111", "fc_bb1112", "fc_bc1112", "mesparts_no"];
        assert_eq!(UnitSplit::new(&mixed).unwrap().key(mixed[3], 1), "fc_b");
    }

    #[test]
    fn gallery_bytes_roundtrip() {
        let p = |name: &str, canvas, keyed| Picture {
            name: name.into(),
            layers: vec![Layer { image: "体".into(), x: -3, y: 7 }, Layer { image: "f".into(), x: 0, y: 0 }],
            canvas,
            keyed,
        };
        let g = Gallery {
            sprites: vec![
                Category {
                    title: "人物".into(),
                    groups: vec![Group {
                        title: "a".into(),
                        subs: vec![Sub { title: "b".into(), pictures: vec![p("x", Some((800, 600)), true), p("", None, false)] }],
                    }],
                    other: false,
                },
                Category { title: "fx".into(), groups: Vec::new(), other: true },
            ],
            cg: vec![Category { title: "c".into(), groups: Vec::new(), other: false }],
        };
        let bytes = g.to_bytes();
        let back = Gallery::from_bytes(&bytes).unwrap();
        assert_eq!((back.sprites[0].groups[0].subs[0].pictures.clone(), back.cg[0].title.as_str()), (g.sprites[0].groups[0].subs[0].pictures.clone(), "c"));
        assert_eq!(back.sprites.iter().map(|c| c.other).collect::<Vec<_>>(), [false, true]);
        assert!(Gallery::from_bytes(&bytes[..bytes.len() - 1]).is_none());
        assert!(Gallery::from_bytes(&[0xFF; 16]).is_none());
    }

    #[test]
    fn splits_tokens() {
        assert_eq!(tokens("chab13uh"), ["chab", "13", "uh"]);
        assert_eq!(tokens("a01r1_t"), ["a", "01", "r", "1", "_", "t"]);
        assert_eq!(prefix("ChaB13", 1), "chab");
    }

    fn images(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    fn scripts(list: &[(&str, &str)]) -> Vec<(String, String)> {
        list.iter().map(|(n, b)| (n.to_string(), b.to_string())).collect()
    }

    fn info(name: &str) -> Option<ImageInfo> {
        Some(ImageInfo { width: 800, height: 600, clear: if name.starts_with("cha") { 0.6 } else { 0.0 } })
    }

    /// 测试用的图：都是 800 × 600。
    struct Fake(Vec<String>);

    impl Assets for Fake {
        fn image(&self, name: &str) -> Option<(String, u32, u32)> {
            let key = name.to_lowercase();
            let key = key.rsplit_once('.').map_or(key.clone(), |(s, _)| s.to_owned());
            self.0.contains(&key).then_some((key, 800, 600))
        }
    }

    fn run(s: &[(String, String)], names: &[&str]) -> Gallery {
        let list = images(names);
        build(s, &list, &Fake(list.clone()), (800, 600), &info)
    }

    /// 名字里带着身体和表情：例程自己拆名字、拼图名。
    #[test]
    fn sprites_named_by_string() {
        let s = scripts(&[
            ("def.dat", "$Def\n_FX[1]=40,\r\n_FY[1]=30,\r\n52(\"@File\",\"draw.dat\")\r\n"),
            (
                "draw.dat",
                "$DrawChar\n50(\"_b\",1)50(\"_f\",1)54(\"_b\",_G,0,4,__i)54(\"_f\",_G,5,5,__i)54(\"_c\",_G,0,3,__i)59(\"_f\",\"%s0%s\",_c,_f,0,0,0)59(\"_b\",\"%s0\",_b,0,0,0,0)\r\n0(_f,22)0(_b,21)19(20,1,20,0,0,800,600,0,0,800,600,255,0,0,0,0)17(20,0,21,0,0,800,600,0)17(20,1,22,_FX[1],_FY[1],\\,\\,0)\r\n43()\r\n$DrawBG\n0(_G,1)19(1,1,1,0,0,800,600,0,0,800,600,255,0,0,0,0)\r\n43()\r\n$Wait\n123,1(0){\r\n}1;\r\n",
            ),
            (
                "sc01.dat",
                "$sc01\n52(\"_G\",\"bg01\")42(\"DrawBG\",\"draw.dat\")\r\n52(\"_G\",\"chaa11\")\r\n42(\"DrawChar\",@File)\r\n#凛=v1\r\n&1\"a\"52(\"_G\",\"chaa12\")42(\"DrawChar\",\"Draw.dat\")#凛=v2\r\n&2\"b\"52(\"_G\",\"chaa21\")42(\"DrawChar\",\"draw.dat\")#凛\r\n&3\"c\"52(\"_G\",\"chab11\")42(\"DrawChar\",\"draw.dat\")#蛍\r\n&4\"d\"#蛍\r\n&5\"e\"#蛍\r\n&6\"f\"52(\"_S\",\"x\")42(\"Wait\",\"draw.dat\")0(\"frame\",9)\r\n",
            ),
        ]);
        let g = run(&s, &["bg01", "bg02", "chaa1", "chaa10", "chaa20", "chaa01", "chaa02", "chab10", "chab01", "frame", "icon"]);
        assert_eq!(g.sprites.len(), 1);
        let titles: Vec<&str> = g.sprites[0].groups.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, ["凛 · chaa", "蛍 · chab"]);
        let a = &g.sprites[0].groups[0];
        assert_eq!(a.subs.iter().map(|s| (s.title.as_str(), s.pictures.len())).collect::<Vec<_>>(), [("chaa10", 2), ("chaa20", 1)]);
        let p = &a.subs[0].pictures[1];
        assert_eq!((p.name.as_str(), p.canvas), ("chaa12", Some((800, 600))));
        assert_eq!(p.layers, [Layer { image: "chaa10".into(), x: 0, y: 0 }, Layer { image: "chaa02".into(), x: 40, y: 30 }]);
        let cg: Vec<(&str, usize)> = g.cg.iter().map(|c| (c.title.as_str(), c.count())).collect();
        assert_eq!((g.cg[0].groups[0].title.as_str(), cg[0].1), ("DrawBG", 1));
        assert_eq!(cg[1].1, 1);
        // 其余：bg02、chaa1、icon（没有被引用）。
        assert_eq!(cg[2].1, 3);
    }

    /// 表情、服装是数值变量，而且设一次一直有效：同一个名字有好几种叠法，名字改用上面几层的图名（去掉和这一组相同的开头）。
    #[test]
    fn sprites_with_numeric_state() {
        let s = scripts(&[
            (
                "draw.dat",
                "$DrawChar\n59(\"_b\",\"%s_b%02d\",_G,_Cos,0,0,0)59(\"_f\",\"%s_f%02d\",_G,_Face,0,0,0)0(0,12)0(_b,11)120,1(_Face,0,!,){\r\n0(_f,12)}1;\r\n17(10,0,11,0,0)17(10,1,12,5,6)19(10,1,10,_X,0,800,600)\r\n43()\r\n",
            ),
            (
                "sc01.dat",
                "$sc01\n_Cos=1,\r\n_Face=2,\r\n_X=100,\r\n52(\"_G\",\"cha01\")\r\n42(\"DrawChar\",\"draw.dat\")\r\n_X=300,\r\n52(\"_G\",\"cha01\")\r\n42(\"DrawChar\",\"draw.dat\")\r\n_Face=3,\r\n52(\"_G\",\"cha01\")\r\n42(\"DrawChar\",\"draw.dat\")\r\n_Face=4,\r\n52(\"_G\",\"cha01\")\r\n42(\"DrawChar\",\"draw.dat\")\r\n_Face=0,\r\n52(\"_G\",\"cha01\")\r\n42(\"DrawChar\",\"draw.dat\")\r\n_Face=2,\r\n52(\"_G\",\"cha02\")\r\n42(\"DrawChar\",\"draw.dat\")\r\n",
            ),
        ]);
        let g = run(&s, &["cha01_b01", "cha01_f02", "cha01_f03", "cha01_f04", "cha02_b01", "cha02_f02"]);
        assert_eq!(g.sprites[0].title, "DrawChar");
        assert_eq!(g.sprites[0].groups.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(), ["cha01", "cha02"]);
        let subs = &g.sprites[0].groups[0].subs;
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].title, "cha01_b01");
        // 位置不同（_X）不算两张；表情不同才算。
        let names: Vec<&str> = subs[0].pictures.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["b01", "f02", "f03", "f04"]);
        assert!(g.cg.is_empty());
    }
}
