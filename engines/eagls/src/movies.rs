//! 影片配什么声音：从游戏自己的脚本里算。
//!
//! 很多影片文件里只有画面（MPEG-1 视频基本流 `.m1v`，或只含视频的节目流 / ASF）。游戏里它们并不是无声的：
//! 脚本先用声音命令放上循环的音效 / 音乐，再放影片，两边各走各的。引擎里没有“影片 ↔ 声音”的表，
//! 所以这里像图库（[`crate::gallery`]）那样顺着每个脚本往下走：常数赋值、字符串赋值记进沙箱，
//! 遇到调用就把那个例程真的跑一遍，看它发出了哪些命令。用到的引擎命令：
//!
//! | 命令 | 含义 |
//! |---|---|
//! | `100(名字, 方式, 通道, …)` | 声音：方式 0 放一遍、1 循环；名字为空或别的方式是停掉这个通道 |
//! | `61(影片通道, 文件名, …)` | 装载影片 |
//! | `62(影片通道, 方式, 循环)` | 开始播放；第三个参数不是 0 就循环 |
//!
//! 影片开始时各通道上**正在循环**的声音就是它的配音（放一遍的音效早就放完了，不算）。
//!
//! 局限：脚本按书写顺序走、不管分支，每个脚本开头当作没有声音在放（上一个脚本留下来的音乐不知道）；
//! 影片名、声音名是变量、沙箱又算不出来的，对不上。

use std::collections::{BTreeMap, HashMap};

use crate::vm::{Consts, Event, Ins, Machine, Operand, Program, Value};

const SOUND: u32 = 100;
const MOVIE_LOAD: u32 = 61;
const MOVIE_PLAY: u32 = 62;
/// 一次调用最多走这么多步（等输入的循环到这里就停）。
const MAX_STEPS: usize = 20_000;
/// 一个例程连着这么多次走到步数上限、又从没发出过声音 / 影片命令，以后就不再跑它。
const GIVE_UP: usize = 3;

/// 一路正在放的声音。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Sound {
    pub channel: i64,
    /// 脚本里写的名字（可能带目录，没有扩展名）。
    pub name: String,
    pub looped: bool,
}

/// 脚本里放了一次影片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Use {
    /// 哪个脚本（小写的成员名）。
    pub script: String,
    /// 影片文件名（脚本里写的，去掉目录）。
    pub movie: String,
    /// 游戏里循环放还是放一遍；没看到播放命令时不知道。
    pub looped: Option<bool>,
    /// 这时正在循环的声音，按通道排。
    pub sounds: Vec<Sound>,
}

/// 名字里最后一个路径分隔符之后的部分。
fn base_name(name: &str) -> &str {
    name.rsplit(['\\', '/']).next().unwrap_or(name)
}

/// 文件名去掉扩展名、转小写。
pub fn stem_of(name: &str) -> String {
    let lower = base_name(name).to_lowercase();
    lower.rsplit_once('.').map_or(lower.clone(), |(s, _)| s.to_owned())
}

/// 走一个脚本时的状态。
struct Walk<'a> {
    script: &'a str,
    /// 通道 → 上面的声音（放一遍的也记着：它把原来循环的顶掉了）。
    channels: BTreeMap<i64, Sound>,
    /// 影片通道 → 刚装载的那次（在 `uses` 里的位置）。
    loaded: HashMap<i64, usize>,
    uses: Vec<Use>,
}

impl Walk<'_> {
    fn looping(&self) -> Vec<Sound> {
        self.channels.values().filter(|s| s.looped).cloned().collect()
    }

    /// 一条命令（参数已经算好；算不出的是 None）。返回是不是声音 / 影片命令。
    fn command(&mut self, num: u32, args: &[Option<Value>]) -> bool {
        let int = |i: usize| args.get(i).and_then(|v| v.as_ref()).map(Value::int);
        match num {
            SOUND => {
                // 通道不知道：没法记。
                let Some(channel) = int(2) else { return true };
                let name = match args.first().and_then(|v| v.as_ref()) {
                    Some(Value::Str(s)) => Some(s.clone()),
                    // 名字的位置写 0：没有名字（停）。
                    Some(Value::Int(_)) => Some(String::new()),
                    None => None,
                };
                // 名字写成 "0"（参数求值成字符串 0）和写 0 一样：没有声音。
                match (name, int(1)) {
                    (Some(name), Some(mode @ (0 | 1))) if !name.is_empty() && name != "0" => {
                        self.channels.insert(channel, Sound { channel, name, looped: mode == 1 });
                    }
                    // 停掉，或者名字 / 方式算不出来（不知道在放什么）。
                    _ => {
                        self.channels.remove(&channel);
                    }
                }
                true
            }
            MOVIE_LOAD => {
                if let (Some(channel), Some(Some(Value::Str(name)))) = (int(0), args.get(1))
                    && !base_name(name).is_empty()
                {
                    self.loaded.insert(channel, self.uses.len());
                    self.uses.push(Use { script: self.script.to_owned(), movie: base_name(name).to_owned(), looped: None, sounds: self.looping() });
                }
                true
            }
            MOVIE_PLAY => {
                let sounds = self.looping();
                if let Some(&at) = int(0).and_then(|c| self.loaded.get(&c))
                    && let Some(u) = self.uses.get_mut(at)
                    && u.looped.is_none()
                {
                    // 开始播放的这一刻才算数（装载和播放之间可能又换了声音）。
                    u.looped = Some(int(2).unwrap_or(0) != 0);
                    u.sounds = sounds;
                }
                true
            }
            _ => false,
        }
    }
}

/// 顺着全部脚本走一遍，列出每次放影片时正在循环的声音（指定脚本编码，用于沙箱命令 54/58）。
pub fn trace_with(programs: &HashMap<String, Program>, consts: &Consts, cp: crate::text::Codepage) -> Vec<Use> {
    let mut files: Vec<&String> = programs.keys().collect();
    files.sort();
    // 例程（脚本, 标签）→（发出过声音 / 影片命令没有, 连着走到步数上限的次数）。
    let mut routines: HashMap<(String, String), (bool, usize)> = HashMap::new();
    let mut uses = Vec::new();
    for file in files {
        let mut m = Machine::new(programs, consts).with_codepage(cp);
        let mut walk = Walk { script: file, channels: BTreeMap::new(), loaded: HashMap::new(), uses: Vec::new() };
        let constant_index = |index: &Option<Box<Operand>>| match index {
            Some(i) => consts.constant(std::slice::from_ref(i)).map(|v| v.int()),
            None => Some(0),
        };
        let Some(program) = programs.get(file) else { continue };
        for ins in &program.code {
            match ins {
                Ins::Assign { var, expr } => {
                    if let (Some(index), Some(v)) = (constant_index(&var.index), consts.constant(expr)) {
                        m.set(&var.name, index, v);
                    }
                }
                Ins::Cmd { num: 52, args } => {
                    if let (Some(Operand::Str(var)), Some(Operand::Str(value))) = (args.first(), args.get(1))
                        && let Operand::Var(v) = crate::vm::operand(var)
                        && let Some(index) = constant_index(&v.index)
                    {
                        m.set(&v.name, index, Value::Str(value.clone()));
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
                    if programs.get(&target).is_none_or(|p| !p.labels.contains_key(&label.to_lowercase())) {
                        continue;
                    }
                    let stat = routines.entry((target.clone(), label.to_lowercase())).or_default();
                    if !stat.0 && stat.1 >= GIVE_UP {
                        continue;
                    }
                    m.begin();
                    m.run(&target, label, MAX_STEPS);
                    let mut any = false;
                    for Event { num, args } in &m.events {
                        any |= walk.command(*num, args);
                    }
                    stat.0 |= any;
                    stat.1 = if m.timed_out && !any { stat.1 + 1 } else { 0 };
                }
                // 脚本里直接写的声音 / 影片命令：参数是字面量或全游戏的常数才算得出。
                Ins::Cmd { num: num @ (SOUND | MOVIE_LOAD | MOVIE_PLAY), args } => {
                    let values: Vec<Option<Value>> = args
                        .iter()
                        .map(|a| match a {
                            Operand::Int(_) | Operand::Str(_) | Operand::Var(_) => consts.constant(std::slice::from_ref(a)),
                            _ => None,
                        })
                        .collect();
                    walk.command(*num, &values);
                }
                _ => {}
            }
        }
        uses.append(&mut walk.uses);
    }
    uses
}

/// 一个影片的一种配法。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Variant {
    pub sounds: Vec<Sound>,
    pub looped: Option<bool>,
    /// 出现了几次、在哪些脚本里（按名字排，不重复）。
    pub count: usize,
    pub scripts: Vec<String>,
}

impl Variant {
    /// 一行说明：`hse06（通道 4，循环）+ bgm05（通道 0，循环）`；没有声音时是“没有循环的声音”。
    pub fn describe(&self) -> String {
        if self.sounds.is_empty() {
            return tr!("没有循环的声音", "no looping sound").to_owned();
        }
        self.sounds.iter().map(|s| trf!("{}（通道 {}，循环）", "{} (channel {}, looping)", base_name(&s.name), s.channel)).collect::<Vec<_>>().join(" + ")
    }

    /// 出处：`3 处：a.dat、b.dat…`。
    pub fn places(&self) -> String {
        let shown: Vec<&str> = self.scripts.iter().take(3).map(String::as_str).collect();
        let more = if self.scripts.len() > shown.len() { "…" } else { "" };
        let joined = shown.join(tr!("、", ", "));
        tr!(format!("{} 处：{joined}{more}", self.count), format!("{} {}: {joined}{more}", self.count, vnab_core::log::noun(self.count, "uses")))
    }
}

/// 全游戏的“影片 → 配法”。
#[derive(Debug, Default)]
pub struct Links {
    /// 影片文件名（小写）→ (脚本里的写法, 各种配法，出现多的在前)。
    movies: BTreeMap<String, (String, Vec<Variant>)>,
}

impl Links {
    pub fn build(uses: Vec<Use>) -> Self {
        let mut movies: BTreeMap<String, (String, Vec<Variant>)> = BTreeMap::new();
        for u in uses {
            let (_, variants) = movies.entry(u.movie.to_lowercase()).or_insert_with(|| (u.movie.clone(), Vec::new()));
            match variants.iter_mut().find(|v| v.sounds == u.sounds && v.looped == u.looped) {
                Some(v) => {
                    v.count += 1;
                    if !v.scripts.contains(&u.script) {
                        v.scripts.push(u.script);
                    }
                }
                None => variants.push(Variant { sounds: u.sounds, looped: u.looped, count: 1, scripts: vec![u.script] }),
            }
        }
        for (_, variants) in movies.values_mut() {
            for v in variants.iter_mut() {
                v.scripts.sort();
            }
            // 出现多的在前；一样多时有声音的在前，再按内容排（结果稳定）。
            variants.sort_by(|a, b| b.count.cmp(&a.count).then(a.sounds.is_empty().cmp(&b.sounds.is_empty())).then_with(|| a.sounds.cmp(&b.sounds)));
        }
        Self { movies }
    }

    /// 文件 `file_name` 的配法：先按完整的文件名找；没有就找同名、扩展名不同的
    /// （同一段影片存了几种格式、脚本只按设置挑其中一种时）。返回脚本里的写法和各种配法。
    pub fn find(&self, file_name: &str) -> Option<(&str, &[Variant])> {
        let key = base_name(file_name).to_lowercase();
        let hit = self.movies.get(&key).or_else(|| {
            let stem = stem_of(&key);
            self.movies.iter().find(|(k, _)| stem_of(k) == stem).map(|(_, v)| v)
        })?;
        Some((hit.0.as_str(), hit.1.as_slice()))
    }

    pub fn count(&self) -> usize {
        self.movies.len()
    }
}

/// 把几路声音混成一路：采样率取第一路的（不同的跳过）、声道取最多的，长度取最长的，短的循环补满。
pub fn mix(tracks: &[vnab_core::browse::Audio]) -> Option<vnab_core::browse::Audio> {
    let first = tracks.first()?;
    let rate = first.rate;
    let same: Vec<&vnab_core::browse::Audio> = tracks.iter().filter(|t| t.rate == rate && t.frames() > 0).collect();
    if let [one] = same.as_slice() {
        return Some((*one).clone());
    }
    let channels = same.iter().map(|t| t.channels.len()).max()?;
    let frames = same.iter().map(|t| t.frames()).max()?;
    let mut out = vec![vec![0f32; frames]; channels];
    for t in &same {
        let n = t.frames();
        for (c, column) in out.iter_mut().enumerate() {
            let Some(src) = t.channels.get(c % t.channels.len().max(1)) else { continue };
            for (i, s) in column.iter_mut().enumerate() {
                *s += src.get(i % n).copied().unwrap_or(0.0);
            }
        }
    }
    for column in &mut out {
        for s in column.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
    }
    Some(vnab_core::browse::Audio { rate, channels: out, loop_range: None })
}
