//! ERIS（YU-RIS 自带的 AVG 框架，`data\script\eris\*.yst`）的定义：资源目录、立绘目录、音声目录、音乐、
//! CG / 场景鉴赏、人名。脚本里写的是短名字，框架按这些定义拼成虚拟路径。
//!
//! 只认框架的标签名（`es.*`、`ES.*`），不认任何一个游戏的文件名、编号。哪个接口用哪个目录从框架自己的脚本里读：
//!
//! | 接口 | 目录 |
//! |---|---|
//! | `es.SND`（通道, 名字） | 通道的范围 → 目录，读 `es.SND` 里的 `IF 通道 > a & 通道 <= b` + `LET 路径 = $目录表(行, n) + 名字`；音声还有子目录（`es.VO.PATHDEF`） |
//! | `es.SP.CG.SET` `es.SP.ST.SET` `es.SP.ECG.SET`（种类, 名字） | 种类 → 目录，读 `LET $x(种类) = $目录表(行, n)`（`es.SP.INIT.VER` 等）；种类 5 还有子目录（`es.SP.FOLDER.DEF.SET`） |
//! | `es.CGMODE.CG.SET` | 2 号目录 |
//!
//! 别的标签（`MAC.*`、`ES.SCR.*` 等）看它把形参传给了上面哪个接口（[`Flow::targets`]），看不出来的不认。
//! 读不出规则的（框架版本不同）记在 [`Eris::problems`] 里，名字不解析。

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, ensure};
use vnab_core::encoding::{self, Codepage};

use crate::assets::{Assets, Media, Source};
use crate::expr::{self, Token};
use crate::flow::{Flow, Target};
use crate::script::{Arg, Script};
use crate::tables::{Commands, Label};
use crate::version::Version;

/// 一次 `GOSUB` 的常量实参。
#[derive(Debug, Clone, Default)]
pub struct Call {
    /// 调用的标签。
    pub label: String,
    /// 形参名 → 字符串常量。
    pub strings: BTreeMap<String, String>,
    pub ints: BTreeMap<String, i64>,
    /// 除标签外有几个实参。
    pub count: usize,
}

impl Call {
    /// 第 n 个字符串形参（1 起）：`PSTR`、`PSTR2`……；不是常量的是 None。
    pub fn text(&self, n: usize) -> Option<&str> {
        if n <= 1 { self.strings.get("PSTR") } else { self.strings.get(&format!("PSTR{n}")) }.map(String::as_str)
    }

    /// 同上，没有的是空串。
    pub fn pstr(&self, n: usize) -> &str {
        self.text(n).unwrap_or_default()
    }

    pub fn pint(&self, n: usize) -> Option<i64> {
        if n <= 1 { self.ints.get("PINT").copied() } else { self.ints.get(&format!("PINT{n}")).copied() }
    }
}

/// 一条指令是不是对常量标签的 `GOSUB`；是就取出常量实参。
pub fn call(s: &Script, commands: &Commands, op: u8, args: &[Arg], cp: Codepage) -> Result<Option<Call>> {
    if commands.name(op) != Some("GOSUB") {
        return Ok(None);
    }
    let mut c = Call { count: args.len().saturating_sub(1), ..Call::default() };
    for (n, a) in args.iter().enumerate() {
        let v = s.value(a).context(tr!("GOSUB 的参数数据越界", "GOSUB argument data out of range"))?;
        let text = || expr::constant(v, cp).map(|b| encoding::decode(&b, cp));
        if n == 0 {
            match text() {
                Some(l) => c.label = l,
                None => return Ok(None),
            }
            continue;
        }
        let p = u8::try_from(a.id).ok().and_then(|id| commands.param(op, id));
        let p = p.with_context(|| trf!("GOSUB {}：没有第 {} 个形参", "GOSUB {}: no parameter {}", c.label, a.id))?;
        if let Some(t) = text() {
            c.strings.insert(p.name.clone(), t);
        } else if let Some(i) = expr::constant_int(v) {
            c.ints.insert(p.name.clone(), i);
        }
    }
    Ok(Some(c))
}

/// 立绘目录规则。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpriteRule {
    pub prefix: String,
    pub suffix: String,
    pub folder: String,
}

/// 鉴赏里的一格：若干张 CG。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CgGroup {
    pub names: Vec<String>,
}

/// 声音的别名表。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Alias {
    Music,
    Effect,
}

/// `es.SND` 的一段通道。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Channels {
    /// 大于 `above`、不大于 `to`。
    pub above: i64,
    pub to: i64,
    /// 目录编号。
    pub folder: i64,
    /// 音声：再按前缀找子目录。
    pub voice: bool,
    /// 名字先查哪张别名表。
    pub alias: Option<Alias>,
    /// 没写循环次数时的缺省（0 = 一直循环）。
    pub repeat: Option<i64>,
}

/// 名字传给了框架的哪个接口。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Api {
    /// 放声音。
    Sound,
    /// 显示图。
    Picture,
    /// 鉴赏登记的 CG。
    Gallery,
}

/// 框架接口：标签、第几个字符串形参。
pub fn api(label: &str, n: u8) -> Option<Api> {
    Some(match (label, n) {
        ("es.SND", 2) => Api::Sound,
        ("es.SP.CG.SET" | "es.SP.ST.SET", 2) | ("es.SP.ECG.SET", 3) => Api::Picture,
        ("es.CGMODE.CG.SET", 1) => Api::Gallery,
        _ => return None,
    })
}

/// 脚本里的一个名字指的资源。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub api: Api,
    /// 图：种类；声音：通道。
    pub kind: i64,
    pub path: String,
    pub source: Source,
}

/// `Flow::targets` 按 `(标签, 形参序号)` 记忆化的查询缓存（标签外层哈希表避免命中时分配字符串）。
pub type TargetCache = HashMap<String, HashMap<u8, Vec<Target>>>;

/// 框架的定义。
#[derive(Debug, Clone, Default)]
pub struct Eris {
    /// 目录表（`ES.FOLDER.DEFINE`）：编号 → 目录。
    pub folders: BTreeMap<i64, String>,
    pub sprites: Vec<SpriteRule>,
    /// 音声：名字前缀 → 子目录。
    pub voices: Vec<(String, String)>,
    /// 没有匹配前缀的音声的子目录。
    pub other_voice: String,
    /// 音乐别名 → 文件。
    pub music: Vec<(String, String)>,
    /// 音效别名 → 文件。
    pub effects: Vec<(String, String)>,
    /// `es.SND` 的各段通道。
    pub channels: Vec<Channels>,
    /// `es.SND` 的第几个整数形参是循环次数。
    pub repeat_param: Option<u8>,
    /// 图的种类 → 目录编号。
    pub kinds: BTreeMap<i64, i64>,
    pub cg_groups: Vec<CgGroup>,
    /// 场景回想的标签。
    pub scenes: Vec<String>,
    /// 人名：脚本里写的 → 显示的（按定义的次序）。
    pub names: Vec<(String, String)>,
    /// 名字后面的标记（`「` 等）。
    pub marks: Vec<String>,
    /// 别名定义（`es.BGMDEF`、`es.SEDEF`）的调用，按定义的次序。
    pub alias_defs: Vec<(Alias, Call)>,
    /// 别名定义的第几个整数形参是循环次数（`es.SND` 里 `LET 次数 = 数组(@i)`，数组由定义函数从这个形参填）。
    pub alias_repeat: Vec<(Alias, u8)>,
    /// 剧本的 `\GOSUB` 嵌套计数变量：`es.SN.GSBCHK` 里 `LET @n += 1` 的 `@n`。
    pub nest: Option<u16>,
    /// 读不出来的规则。
    pub problems: Vec<String>,
}

/// 目录编号：背景、事件 CG、立绘。
pub const BG: i64 = 1;
pub const EV: i64 = 2;
pub const STAND: i64 = 3;
/// 立绘的种类（`es.SP.FOLDER.DEF.SEARCH` 只对它查子目录）。
const STAND_KIND: i64 = 5;
/// 背景音乐、音声的目录编号。
pub const MUSIC: i64 = 11;
pub const VOICE: i64 = 13;

/// 一个标签的一段指令（到下一个无条件的 RETURN / END 为止，不含流程里面的）。
struct Body<'a> {
    s: &'a Script,
    commands: &'a Commands,
    from: usize,
    to: usize,
}

/// 一条指令：名字和各参数的记号串。
struct Row<'a> {
    name: &'a str,
    args: Vec<(&'a str, Vec<Token<'a>>)>,
    /// 第一个参数的赋值运算（`LET` 的 0 `=`、1 `+=`、2 `-=`……）。
    oper: u8,
}

impl<'a> Body<'a> {
    fn find(scripts: &'a [(u32, Script)], commands: &'a Commands, labels: &[Label], name: &str) -> Option<Self> {
        let l = labels.iter().find(|l| l.name == name)?;
        let (_, s) = scripts.iter().find(|(id, _)| *id == u32::from(l.script))?;
        Some(Self { s, commands, from: l.instruction as usize, to: s.insts.len() })
    }

    /// 从标签到第一个 RETURN / END（流程外面的：前面的 IF、LOOP 都闭合了）。
    fn rows(&self) -> Vec<Row<'a>> {
        let mut out = Vec::new();
        let mut depth = 0i32;
        for (at, i, _, args) in self.s.each() {
            if at < self.from || at >= self.to {
                continue;
            }
            let name = self.commands.name(i.op).unwrap_or_default();
            match name {
                "IF" | "LOOP" => depth += 1,
                "IFEND" | "LOOPEND" => depth -= 1,
                _ => {}
            }
            let list = args.iter().enumerate().filter(|(k, a)| crate::asm::has_data(name, *k, a));
            let list = list.map(|(_, a)| {
                let p = u8::try_from(a.id).ok().and_then(|id| self.commands.param(i.op, id)).map(|p| p.name.as_str()).unwrap_or_default();
                (p, self.s.value(a).and_then(expr::tokens).unwrap_or_default())
            });
            out.push(Row { name, args: list.collect(), oper: args.first().map_or(0, |a| a.oper) });
            if depth <= 0 && matches!(name, "RETURN" | "END") {
                break;
            }
        }
        out
    }
}

fn var(t: &Token<'_>) -> Option<u16> {
    match (t.code, t.data) {
        (b'H' | b'V', [_, lo, hi]) => Some(u16::from_le_bytes([*lo, *hi])),
        _ => None,
    }
}

/// `$x(行, 列)`：变量、行、列（都是常量）。
fn cell(ts: &[Token<'_>]) -> Option<(u16, i64, i64)> {
    let [v, row, sep, col, end] = ts else { return None };
    (v.code == b'V' && sep.code == b',' && end.code == b')').then_some(())?;
    Some((var(v)?, expr::integer(row)?, expr::integer(col)?))
}

/// `通道 > a & 通道 <= b`。
fn range(ts: &[Token<'_>]) -> Option<(u16, i64, i64)> {
    let [x, a, gt, y, b, le, and] = ts else { return None };
    (x.code == b'H' && y.code == b'H' && gt.code == b'>' && le.code == b'S' && and.code == b'&').then_some(())?;
    (var(x)? == var(y)?).then_some((var(x)?, expr::integer(a)?, expr::integer(b)?))
}

/// `@a | @b | …`：各变量（一个也行）。
fn any_of(ts: &[Token<'_>]) -> Option<Vec<u16>> {
    ts.iter().all(|t| t.code == b'H' || t.code == b'|').then(|| ts.iter().filter(|t| t.code == b'H').filter_map(var).collect())
}

impl Eris {
    /// 从全部脚本收集。`scripts`：(脚本编号, 脚本)；按编号从小到大。
    pub fn collect(scripts: &[(u32, Script)], commands: &Commands, labels: &[Label], version: &Version, cp: Codepage) -> Result<Self> {
        let mut e = Eris { nest: Body::find(scripts, commands, labels, "es.SN.GSBCHK").and_then(|b| nest_var(&b.rows())), ..Eris::default() };
        let table = e.folder_table(scripts, commands, labels, cp)?;
        if let Some((matrix, row)) = table {
            e.picture_kinds(scripts, commands, matrix, row);
            if let Some(b) = Body::find(scripts, commands, labels, "es.SND") {
                e.sound_rules(&b.rows(), scripts, commands, labels, version, (matrix, row));
            }
        }
        for (id, s) in scripts {
            let mut prefixes: Vec<String> = Vec::new();
            let mut folder = String::new();
            let mut group = CgGroup::default();
            for (_, inst, _, args) in s.each() {
                let Some(c) = call(s, commands, inst.op, args, cp).with_context(|| trf!("脚本 {id}", "script {id}"))? else { continue };
                match c.label.as_str() {
                    "es.SP.FOLDER.DEF.SET" if !c.pstr(1).is_empty() => {
                        e.sprites.push(SpriteRule { prefix: c.pstr(1).to_lowercase(), suffix: c.pstr(2).to_lowercase(), folder: c.pstr(3).to_owned() });
                    }
                    "es.VO.PATH.STR.SET" => {
                        prefixes = (1..=4).map(|n| c.pstr(n).to_owned()).filter(|p| !p.is_empty()).collect();
                    }
                    "es.VO.PATH.FOLDER.SET" => c.pstr(1).clone_into(&mut folder),
                    "es.VO.PATHDEF" => {
                        e.voices.extend(prefixes.drain(..).map(|p| (p, folder.clone())));
                        folder.clear();
                    }
                    "es.VO.OTHER.PATH.FOLDER.SET" => c.pstr(1).clone_into(&mut e.other_voice),
                    "es.BGMDEF" => {
                        e.music.push((c.pstr(1).to_owned(), c.pstr(2).to_owned()));
                        e.alias_defs.push((Alias::Music, c.clone()));
                    }
                    "es.SEDEF" => {
                        e.effects.push((c.pstr(1).to_owned(), c.pstr(2).to_owned()));
                        e.alias_defs.push((Alias::Effect, c.clone()));
                    }
                    "es.CGMODE.CG.SET" if !c.pstr(1).is_empty() => group.names.push(c.pstr(1).to_owned()),
                    "es.CGMODE.DEF.SET" if !group.names.is_empty() => e.cg_groups.push(std::mem::take(&mut group)),
                    "es.RPMODE.LABEL.SET" if !c.pstr(1).is_empty() => e.scenes.push(c.pstr(1).to_owned()),
                    "es.CHAR.NAME" => e.names.push((c.pstr(1).to_owned(), c.pstr(2).to_owned())),
                    "es.CHAR.NAME.MARK.SET" => e.marks.push(c.pstr(1).to_owned()),
                    _ => {}
                }
            }
        }
        // 框架按定义的次序找第一个：后面重复的用不上。
        let mut seen = std::collections::HashSet::new();
        e.names.retain(|n| seen.insert(n.0.clone()));
        let mut seen = std::collections::HashSet::new();
        e.marks.retain(|m| seen.insert(m.clone()));
        Ok(e)
    }

    /// `ES.FOLDER.DEFINE` 标签处的 `LET $矩阵(行, n) = "目录"`，到第一个 RETURN / END；返回（矩阵, 行）。
    fn folder_table(&mut self, scripts: &[(u32, Script)], commands: &Commands, labels: &[Label], cp: Codepage) -> Result<Option<(u16, i64)>> {
        let Some(body) = Body::find(scripts, commands, labels, "ES.FOLDER.DEFINE") else { return Ok(None) };
        let mut place: Option<(u16, i64)> = None;
        for r in body.rows().iter().filter(|r| r.name == "LET") {
            let [(_, d), (_, v)] = r.args.as_slice() else { continue };
            let Some((matrix, row, n)) = cell(d) else { continue };
            let [t] = v.as_slice() else { continue };
            let Some(path) = (t.code == b'M').then(|| expr::string_bytes(t.data, cp)).flatten() else { continue };
            ensure!(
                place.is_none_or(|p| p == (matrix, row)),
                "{}",
                tr!("ES.FOLDER.DEFINE 写了不止一张目录表，框架版本不同", "ES.FOLDER.DEFINE fills more than one table; a different framework version")
            );
            place = Some((matrix, row));
            self.folders.insert(n, encoding::decode(&path, cp));
        }
        Ok(place)
    }

    /// 图的种类 → 目录编号：`LET $x(种类) = $矩阵(行, n)`，种类是连着的常量。
    fn picture_kinds(&mut self, scripts: &[(u32, Script)], commands: &Commands, matrix: u16, row: i64) {
        // 变量 → 各下标的目录编号。
        let mut found: BTreeMap<u16, BTreeMap<i64, i64>> = BTreeMap::new();
        for (_, s) in scripts {
            for (_, i, _, args) in s.each() {
                let ("LET", [d, v]) = (commands.name(i.op).unwrap_or_default(), args) else { continue };
                let (Some(d), Some(v)) = (s.value(d).and_then(expr::tokens), s.value(v).and_then(expr::tokens)) else { continue };
                let ([x, k, end], Some((m, r, n))) = (d.as_slice(), cell(&v)) else { continue };
                if (m, r) == (matrix, row)
                    && (x.code, end.code) == (b'V', b')')
                    && let (Some(x), Some(k)) = (var(x), expr::integer(k))
                {
                    found.entry(x).or_default().insert(k, n);
                }
            }
        }
        // 种类表里背景、事件 CG、立绘都有；鉴赏等别的表没有。
        let mut tables = found.into_values().filter(|t| t.get(&1) == Some(&BG) && t.get(&2) == Some(&EV) && t.get(&STAND_KIND) == Some(&STAND));
        match (tables.next(), tables.next()) {
            (Some(t), None) => self.kinds = t,
            _ => self.problems.push(
                tr!(
                    "框架里没找到图的种类和目录的对应，图的名字不解析",
                    "the table of picture kinds was not found in the framework; picture names are not resolved"
                )
                .to_owned(),
            ),
        }
    }

    /// `es.SND` 里通道和目录、别名、循环次数的对应。
    fn sound_rules(&mut self, rows: &[Row<'_>], scripts: &[(u32, Script)], commands: &Commands, labels: &[Label], version: &Version, table: (u16, i64)) {
        // 标志变量 → 通道范围；音声的目录变量 → 目录编号；形参。
        let mut flags: HashMap<u16, (i64, i64)> = HashMap::new();
        let mut voice_dirs: HashMap<u16, i64> = HashMap::new();
        let mut params: HashMap<u16, u8> = HashMap::new();
        let mut channel: Option<u16> = None;
        let mut list: BTreeMap<(i64, i64), (i64, bool)> = BTreeMap::new();
        let mut clash = false;
        let folder_of = |ts: &[Token<'_>]| cell(ts.get(..5)?).filter(|c| (c.0, c.1) == table).map(|c| c.2);
        for (n, r) in rows.iter().enumerate() {
            match (r.name, r.args.as_slice()) {
                ("INT", [(_, d), (_, v)]) => {
                    let ([d], v) = (d.as_slice(), v.as_slice()) else { continue };
                    let Some(d) = var(d) else { continue };
                    if let Some((c, a, b)) = range(v) {
                        flags.insert(d, (a, b));
                        channel = channel.or(Some(c));
                    }
                    if let [p, k, _] = v
                        && var(p) == Some(version.pint)
                        && let Some(k) = expr::integer(k).and_then(|k| u8::try_from(k).ok())
                    {
                        params.insert(d, k);
                    }
                }
                ("LET", [(_, d), (_, v)]) => {
                    let [d] = d.as_slice() else { continue };
                    let Some(d) = var(d) else { continue };
                    if v.len() == 5
                        && let Some(n) = folder_of(v)
                    {
                        voice_dirs.insert(d, n);
                    }
                    // `IF 通道 > a & 通道 <= b` 紧接着的赋值。
                    let Some(("IF", [(_, cond), ..])) = n.checked_sub(1).and_then(|p| rows.get(p)).map(|p| (p.name, p.args.as_slice())) else { continue };
                    let Some((c, a, b)) = range(cond) else { continue };
                    if channel.is_some_and(|x| x != c) {
                        continue;
                    }
                    let place = match v.as_slice() {
                        [x] => var(x).and_then(|x| voice_dirs.get(&x)).map(|n| (*n, true)),
                        [.., plus] if v.len() == 7 && plus.code == b'+' => folder_of(v).map(|n| (n, false)),
                        _ => None,
                    };
                    if let Some(p) = place {
                        clash |= list.insert((a, b), p).is_some_and(|old| old != p);
                    }
                }
                _ => {}
            }
        }
        if list.is_empty() || clash {
            let text = tr!("es.SND 的写法无法识别，跳过音频名解析", "es.SND is written differently; sound names are not resolved");
            self.problems.push(text.to_owned());
            return;
        }
        let alias = |r: (i64, i64)| alias_of(rows, &flags, r, scripts, commands, labels, version);
        let (repeat, param) = repeats(rows, &flags, &params);
        self.repeat_param = param;
        self.alias_repeat = alias_repeats(rows, scripts, commands, labels, version);
        // 缺省的循环次数可以先用别的函数改（`IF @z(类) > -1` + `LET 次数 = @z(类)`）：有脚本调用那个函数时缺省的就不作数。
        let repeat = if changes_repeat(rows, scripts, commands, labels) { HashMap::new() } else { repeat };
        self.channels = list
            .into_iter()
            .map(|((above, to), (folder, voice))| Channels { above, to, folder, voice, alias: alias((above, to)), repeat: repeat.get(&(above, to)).copied() })
            .collect();
    }

    pub fn folder(&self, n: i64) -> Option<&str> {
        self.folders.get(&n).map(String::as_str)
    }

    /// 通道属于哪一段。
    pub fn channel(&self, n: i64) -> Option<&Channels> {
        self.channels.iter().find(|c| n > c.above && n <= c.to)
    }

    /// 图的名字 → 虚拟路径（不带扩展名）。
    pub fn picture_path(&self, kind: i64, name: &str) -> Option<String> {
        let dir = self.folder(*self.kinds.get(&kind)?)?;
        // `a>b` 是两张图（`es.SP.PRO.CHECKCG`）。
        if name.contains('>') {
            return None;
        }
        let low = name.to_lowercase();
        let rule = self.sprites.iter().find(|r| low.starts_with(&r.prefix) && low.ends_with(&r.suffix)).filter(|_| kind == STAND_KIND);
        Some(format!("{dir}{}{name}", rule.map(|r| r.folder.as_str()).unwrap_or_default()))
    }

    /// 声音的名字 → 虚拟路径（不带扩展名）。
    pub fn sound_path(&self, channel: i64, name: &str) -> Option<String> {
        let c = self.channel(channel)?;
        let dir = self.folder(c.folder)?;
        if c.voice {
            let sub = self.voices.iter().find(|(p, _)| name.starts_with(p.as_str())).map_or(self.other_voice.as_str(), |(_, f)| f);
            return Some(format!("{dir}{sub}{name}"));
        }
        Some(format!("{dir}{}", self.alias(c.alias, name).unwrap_or(name)))
    }

    /// `es.SND` 这次放几遍（0 = 一直循环），照 `es.SND`：循环形参不是 -1 时用它（负的再换成通道的缺省）；是 -1 时用别名定义里写的
    /// （不小于 0 的），再不然是通道的缺省。不知道的（形参不是常量、定义里不是常量、框架的写法不认识）是 None。
    pub fn repeat_of(&self, c: &Call, rule: &Channels, name: &str) -> Option<i64> {
        let given = c.pint(usize::from(self.repeat_param?))?;
        if given >= 0 {
            return Some(given);
        }
        if given == -1
            && let Some(alias) = rule.alias.filter(|a| self.alias(Some(*a), name).is_some())
        {
            let k = self.alias_repeat.iter().find(|x| x.0 == alias)?.1;
            let def = &self.alias_defs.iter().find(|(a, d)| *a == alias && d.pstr(1) == name)?.1;
            let v = def.pint(usize::from(k))?;
            if v >= 0 {
                return Some(v);
            }
        }
        rule.repeat
    }

    /// 别名 → 文件。
    pub fn alias(&self, table: Option<Alias>, name: &str) -> Option<&str> {
        let list = match table? {
            Alias::Music => &self.music,
            Alias::Effect => &self.effects,
        };
        list.iter().find(|(a, _)| a == name).map(|(_, f)| f.as_str())
    }

    /// 传给接口的名字指哪个资源；不知道是哪个目录的（种类、通道不是常量，或者框架的表里没有）是 None，找不到文件的是 Some(None)。
    fn resolve(&self, assets: &Assets, api: Api, kind: Option<i64>, name: &str) -> Option<Option<Found>> {
        let (kind, path, media) = match api {
            Api::Sound => (kind?, self.sound_path(kind?, name)?, Media::Sound),
            Api::Picture => (kind?, self.picture_path(kind?, name)?, Media::Image),
            Api::Gallery => (EV, format!("{}{name}", self.folder(EV)?), Media::Image),
        };
        Some(assets.locate(&path, media).map(|(path, source)| Found { api, kind, path, source }))
    }

    /// 一次调用用到的资源：(形参名, 写的名字, 指的资源；接口认得但找不到的是 None)。同一个名字到了几处、指的不一样的不认。
    pub fn uses(&self, assets: &Assets, flow: &Flow, c: &Call) -> Vec<(String, String, Option<Found>)> {
        let mut cache = TargetCache::new();
        self.uses_with_cache(assets, flow, c, &mut cache)
    }

    /// 同 [`Self::uses`]，跨调用复用 `Flow::targets` 缓存（高频调用宏时避免重复 DFS）。
    pub fn uses_with_cache(&self, assets: &Assets, flow: &Flow, c: &Call, cache: &mut TargetCache) -> Vec<(String, String, Option<Found>)> {
        self.uses_with_lookup(assets, flow, c, |label, n| {
            if let Some(hit) = cache.get(label).and_then(|m| m.get(&n)) {
                return hit.clone();
            }
            let list = flow.targets(label, n, &|l, m| api(l, m).is_some());
            cache.entry(label.to_owned()).or_default().insert(n, list.clone());
            list
        })
    }

    /// 同 [`Self::uses`]，由调用方提供 `(label, param) -> Vec<Target>` 查询（便于跨脚本共享缓存）。
    pub(crate) fn uses_with_lookup(
        &self, assets: &Assets, flow: &Flow, c: &Call, mut targets_of: impl FnMut(&str, u8) -> Vec<Target>,
    ) -> Vec<(String, String, Option<Found>)> {
        let mut out = Vec::new();
        for (param, name) in &c.strings {
            let Some(n) = param.strip_prefix("PSTR").and_then(|n| if n.is_empty() { Some(1) } else { n.parse::<u8>().ok() }) else { continue };
            if name.is_empty() {
                continue;
            }
            let found: Vec<Option<Found>> = match api(&c.label, n) {
                Some(a) => self.resolve(assets, a, c.pint(1), name).into_iter().collect(),
                None => targets_of(&c.label, n)
                    .iter()
                    .filter_map(|t| {
                        let Target { site, param, prefix, suffix } = t;
                        let s = flow.site(*site)?;
                        let a = api(&s.label, *param)?;
                        self.resolve(assets, a, s.ints.get(&1).copied(), &format!("{prefix}{name}{suffix}"))
                    })
                    .collect(),
            };
            let mut list: Vec<Option<Found>> = Vec::new();
            for f in found {
                if !list.contains(&f) {
                    list.push(f);
                }
            }
            if let [one] = list.as_slice() {
                out.push((param.clone(), name.clone(), one.clone()));
            }
        }
        out
    }

    /// 正文开头的名字：框架的 `es.CHAR.NAME.SEARCH`——按定义的次序，第一个“名字 + 一个字的标记”和正文开头相同的；
    /// 返回名字的字节范围和后面的正文从哪开始。
    pub fn speaker(&self, text: &str) -> Option<(std::ops::Range<usize>, usize)> {
        let key = self.names.iter().map(|(k, _)| k.as_str()).find(|k| {
            let mut rest = text.strip_prefix(*k).map(str::chars);
            let next = rest.as_mut().and_then(Iterator::next).map(String::from);
            next.is_some_and(|c| self.marks.contains(&c))
        })?;
        (!key.is_empty()).then_some((0..key.len(), key.len()))
    }

    pub(crate) fn to_cache_bytes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let push_str = |buf: &mut Vec<u8>, s: &str| {
            buf.extend_from_slice(&(s.len() as u64).to_le_bytes());
            buf.extend_from_slice(s.as_bytes());
        };
        let push_alias = |buf: &mut Vec<u8>, a: Alias| {
            buf.push(match a {
                Alias::Music => 0,
                Alias::Effect => 1,
            });
        };
        let push_pairs = |buf: &mut Vec<u8>, list: &[(String, String)]| {
            buf.extend_from_slice(&(list.len() as u64).to_le_bytes());
            for (a, b) in list {
                push_str(buf, a);
                push_str(buf, b);
            }
        };
        out.extend_from_slice(&(self.folders.len() as u64).to_le_bytes());
        for (&k, v) in &self.folders {
            out.extend_from_slice(&k.to_le_bytes());
            push_str(&mut out, v);
        }
        out.extend_from_slice(&(self.sprites.len() as u64).to_le_bytes());
        for r in &self.sprites {
            push_str(&mut out, &r.prefix);
            push_str(&mut out, &r.suffix);
            push_str(&mut out, &r.folder);
        }
        push_pairs(&mut out, &self.voices);
        push_str(&mut out, &self.other_voice);
        push_pairs(&mut out, &self.music);
        push_pairs(&mut out, &self.effects);
        out.extend_from_slice(&(self.channels.len() as u64).to_le_bytes());
        for c in &self.channels {
            out.extend_from_slice(&c.above.to_le_bytes());
            out.extend_from_slice(&c.to.to_le_bytes());
            out.extend_from_slice(&c.folder.to_le_bytes());
            out.push(u8::from(c.voice));
            match c.alias {
                Some(a) => {
                    out.push(1);
                    push_alias(&mut out, a);
                }
                None => out.push(0),
            }
            match c.repeat {
                Some(r) => {
                    out.push(1);
                    out.extend_from_slice(&r.to_le_bytes());
                }
                None => out.push(0),
            }
        }
        match self.repeat_param {
            Some(p) => {
                out.push(1);
                out.push(p);
            }
            None => out.push(0),
        }
        out.extend_from_slice(&(self.kinds.len() as u64).to_le_bytes());
        for (&k, &v) in &self.kinds {
            out.extend_from_slice(&k.to_le_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(&(self.cg_groups.len() as u64).to_le_bytes());
        for g in &self.cg_groups {
            out.extend_from_slice(&(g.names.len() as u64).to_le_bytes());
            for n in &g.names {
                push_str(&mut out, n);
            }
        }
        out.extend_from_slice(&(self.scenes.len() as u64).to_le_bytes());
        for s in &self.scenes {
            push_str(&mut out, s);
        }
        push_pairs(&mut out, &self.names);
        out.extend_from_slice(&(self.marks.len() as u64).to_le_bytes());
        for m in &self.marks {
            push_str(&mut out, m);
        }
        out.extend_from_slice(&(self.alias_defs.len() as u64).to_le_bytes());
        for (a, c) in &self.alias_defs {
            push_alias(&mut out, *a);
            push_str(&mut out, &c.label);
            out.extend_from_slice(&(c.strings.len() as u64).to_le_bytes());
            for (k, v) in &c.strings {
                push_str(&mut out, k);
                push_str(&mut out, v);
            }
            out.extend_from_slice(&(c.ints.len() as u64).to_le_bytes());
            for (k, &v) in &c.ints {
                push_str(&mut out, k);
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(&(c.count as u64).to_le_bytes());
        }
        out.extend_from_slice(&(self.alias_repeat.len() as u64).to_le_bytes());
        for &(a, k) in &self.alias_repeat {
            push_alias(&mut out, a);
            out.push(k);
        }
        match self.nest {
            Some(v) => {
                out.push(1);
                out.extend_from_slice(&v.to_le_bytes());
            }
            None => out.push(0),
        }
        out.extend_from_slice(&(self.problems.len() as u64).to_le_bytes());
        for p in &self.problems {
            push_str(&mut out, p);
        }
        out
    }

    pub(crate) fn from_cache_bytes(mut raw: &[u8]) -> Option<Self> {
        let take_u8 = |r: &mut &[u8]| -> Option<u8> {
            let (&b, rest) = r.split_first()?;
            *r = rest;
            Some(b)
        };
        let take_u16 = |r: &mut &[u8]| -> Option<u16> {
            let (head, rest) = r.split_first_chunk::<2>()?;
            *r = rest;
            Some(u16::from_le_bytes(*head))
        };
        let take_u64 = |r: &mut &[u8]| -> Option<u64> {
            let (head, rest) = r.split_first_chunk::<8>()?;
            *r = rest;
            Some(u64::from_le_bytes(*head))
        };
        let take_i64 = |r: &mut &[u8]| -> Option<i64> {
            let (head, rest) = r.split_first_chunk::<8>()?;
            *r = rest;
            Some(i64::from_le_bytes(*head))
        };
        let take_str = |r: &mut &[u8]| -> Option<String> {
            let n = usize::try_from(take_u64(r)?).ok()?;
            if n > r.len() {
                return None;
            }
            let (head, rest) = r.split_at(n);
            *r = rest;
            std::str::from_utf8(head).ok().map(str::to_owned)
        };
        let take_alias = |r: &mut &[u8]| -> Option<Alias> {
            match take_u8(r)? {
                0 => Some(Alias::Music),
                1 => Some(Alias::Effect),
                _ => None,
            }
        };
        let take_pairs = |r: &mut &[u8]| -> Option<Vec<(String, String)>> {
            let len = usize::try_from(take_u64(r)?).ok()?;
            let mut out = Vec::with_capacity(len.min(1 << 16));
            for _ in 0..len {
                out.push((take_str(r)?, take_str(r)?));
            }
            Some(out)
        };

        let mut folders = BTreeMap::new();
        for _ in 0..usize::try_from(take_u64(&mut raw)?).ok()? {
            folders.insert(take_i64(&mut raw)?, take_str(&mut raw)?);
        }
        let sprite_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut sprites = Vec::with_capacity(sprite_len.min(1 << 16));
        for _ in 0..sprite_len {
            sprites.push(SpriteRule { prefix: take_str(&mut raw)?, suffix: take_str(&mut raw)?, folder: take_str(&mut raw)? });
        }
        let voices = take_pairs(&mut raw)?;
        let other_voice = take_str(&mut raw)?;
        let music = take_pairs(&mut raw)?;
        let effects = take_pairs(&mut raw)?;
        let ch_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut channels = Vec::with_capacity(ch_len.min(1 << 16));
        for _ in 0..ch_len {
            let above = take_i64(&mut raw)?;
            let to = take_i64(&mut raw)?;
            let folder = take_i64(&mut raw)?;
            let voice = match take_u8(&mut raw)? {
                0 => false,
                1 => true,
                _ => return None,
            };
            let alias = match take_u8(&mut raw)? {
                0 => None,
                1 => Some(take_alias(&mut raw)?),
                _ => return None,
            };
            let repeat = match take_u8(&mut raw)? {
                0 => None,
                1 => Some(take_i64(&mut raw)?),
                _ => return None,
            };
            channels.push(Channels { above, to, folder, voice, alias, repeat });
        }
        let repeat_param = match take_u8(&mut raw)? {
            0 => None,
            1 => Some(take_u8(&mut raw)?),
            _ => return None,
        };
        let mut kinds = BTreeMap::new();
        for _ in 0..usize::try_from(take_u64(&mut raw)?).ok()? {
            kinds.insert(take_i64(&mut raw)?, take_i64(&mut raw)?);
        }
        let cg_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut cg_groups = Vec::with_capacity(cg_len.min(1 << 16));
        for _ in 0..cg_len {
            let n = usize::try_from(take_u64(&mut raw)?).ok()?;
            let mut names = Vec::with_capacity(n.min(1 << 16));
            for _ in 0..n {
                names.push(take_str(&mut raw)?);
            }
            cg_groups.push(CgGroup { names });
        }
        let scenes_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut scenes = Vec::with_capacity(scenes_len.min(1 << 16));
        for _ in 0..scenes_len {
            scenes.push(take_str(&mut raw)?);
        }
        let names = take_pairs(&mut raw)?;
        let marks_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut marks = Vec::with_capacity(marks_len.min(1 << 16));
        for _ in 0..marks_len {
            marks.push(take_str(&mut raw)?);
        }
        let def_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut alias_defs = Vec::with_capacity(def_len.min(1 << 16));
        for _ in 0..def_len {
            let a = take_alias(&mut raw)?;
            let label = take_str(&mut raw)?;
            let mut strings = BTreeMap::new();
            for _ in 0..usize::try_from(take_u64(&mut raw)?).ok()? {
                strings.insert(take_str(&mut raw)?, take_str(&mut raw)?);
            }
            let mut ints = BTreeMap::new();
            for _ in 0..usize::try_from(take_u64(&mut raw)?).ok()? {
                ints.insert(take_str(&mut raw)?, take_i64(&mut raw)?);
            }
            let count = usize::try_from(take_u64(&mut raw)?).ok()?;
            alias_defs.push((a, Call { label, strings, ints, count }));
        }
        let rep_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut alias_repeat = Vec::with_capacity(rep_len.min(1 << 16));
        for _ in 0..rep_len {
            alias_repeat.push((take_alias(&mut raw)?, take_u8(&mut raw)?));
        }
        let nest = match take_u8(&mut raw)? {
            0 => None,
            1 => Some(take_u16(&mut raw)?),
            _ => return None,
        };
        let prob_len = usize::try_from(take_u64(&mut raw)?).ok()?;
        let mut problems = Vec::with_capacity(prob_len.min(1 << 16));
        for _ in 0..prob_len {
            problems.push(take_str(&mut raw)?);
        }
        raw.is_empty().then_some(Self {
            folders,
            sprites,
            voices,
            other_voice,
            music,
            effects,
            channels,
            repeat_param,
            kinds,
            cg_groups,
            scenes,
            names,
            marks,
            alias_defs,
            alias_repeat,
            nest,
            problems,
        })
    }
}

/// 一段通道的名字先查哪张别名表：`IF @标志 | @标志…` 紧接着 `LOOP` 比较别名表，或 `GOSUB es.BGMDEF.GET` / `es.SEDEF.GET`。
fn alias_of(
    rows: &[Row<'_>], flags: &HashMap<u16, (i64, i64)>, channels: (i64, i64), scripts: &[(u32, Script)], commands: &Commands, labels: &[Label],
    version: &Version,
) -> Option<Alias> {
    // 定义函数把第一个字符串形参存进哪个变量。
    let table = |name: &str| -> Option<u16> {
        let body = Body::find(scripts, commands, labels, name)?;
        body.rows().iter().filter(|r| r.name == "LET").find_map(|r| {
            let [(_, d), (_, v)] = r.args.as_slice() else { return None };
            let [p, k, _] = v.as_slice() else { return None };
            (var(p) == Some(version.pstr) && expr::integer(k) == Some(1)).then(|| d.first().and_then(var)).flatten()
        })
    };
    for (n, r) in rows.iter().enumerate().filter(|(_, r)| r.name == "IF") {
        let Some(list) = r.args.first().and_then(|(_, c)| any_of(c)) else { continue };
        if !list.iter().any(|f| flags.get(f) == Some(&channels)) {
            continue;
        }
        let Some(next) = rows.get(n + 1) else { continue };
        if next.name == "GOSUB" {
            let label = next.args.first().and_then(|(_, t)| t.first()).map(|t| t.data).unwrap_or_default();
            if label == b"\"es.BGMDEF.GET\"" {
                return Some(Alias::Music);
            }
            if label == b"\"es.SEDEF.GET\"" {
                return Some(Alias::Effect);
            }
        }
        let Some(cond) = rows.get(n + 2).filter(|x| next.name == "LOOP" && x.name == "IF").and_then(|x| x.args.first()) else { continue };
        let [_, x, .., eq] = cond.1.as_slice() else { continue };
        if eq.code != b'=' {
            continue;
        }
        match var(x) {
            v if v.is_some() && v == table("es.BGMDEF") => return Some(Alias::Music),
            v if v.is_some() && v == table("es.SEDEF") => return Some(Alias::Effect),
            _ => {}
        }
    }
    None
}

/// 各段通道缺省的循环次数，和第几个整数形参写循环次数：`SOUND` 的 `LOOP` 用的变量，`IF 变量 < 0` 里按标志各赋的常量。
fn repeats(rows: &[Row<'_>], flags: &HashMap<u16, (i64, i64)>, params: &HashMap<u16, u8>) -> (HashMap<(i64, i64), i64>, Option<u8>) {
    let mut out = HashMap::new();
    let Some(v) = repeat_var(rows) else { return (out, None) };
    let sets = |r: &Row<'_>| match r.args.as_slice() {
        [(_, d), (_, x)] if r.name == "LET" && d.len() == 1 && d.first().and_then(var) == Some(v) => match x.as_slice() {
            [t] => Some((var(t), expr::integer(t))),
            _ => Some((None, None)),
        },
        _ => None,
    };
    let param = rows.iter().find_map(|r| sets(r).and_then(|x| params.get(&x.0?).copied()));
    let start = rows.iter().position(|r| {
        r.name == "IF"
            && matches!(r.args.first().map(|a| a.1.as_slice()), Some([x, z, lt]) if var(x) == Some(v) && expr::integer(z) == Some(0) && lt.code == b'<')
    });
    for (n, r) in rows.iter().enumerate().skip(start.unwrap_or(rows.len())) {
        let (Some((_, Some(x))), Some(prev)) = (sets(r), n.checked_sub(1).and_then(|p| rows.get(p))) else { continue };
        if let Some([f]) = prev.args.first().filter(|_| prev.name == "IF").and_then(|(_, c)| any_of(c)).as_deref()
            && let Some(range) = flags.get(f)
        {
            out.insert(*range, x);
        }
    }
    (out, param)
}

/// 有没有脚本调用了改缺省循环次数的函数（见 [`Eris::sound_rules`]）。
fn changes_repeat(rows: &[Row<'_>], scripts: &[(u32, Script)], commands: &Commands, labels: &[Label]) -> bool {
    let Some(v) = repeat_var(rows) else { return false };
    let table = rows.iter().find_map(|r| match r.args.as_slice() {
        [(_, d), (_, x)] if r.name == "LET" && d.first().and_then(var) == Some(v) => {
            let [z, _, end] = x.as_slice() else { return None };
            (z.code == b'V' && end.code == b')').then(|| var(z)).flatten().filter(|z| {
                rows.iter().any(|i| i.name == "IF" && matches!(i.args.first().map(|a| a.1.as_slice()), Some([a, ..]) if a.code == b'V' && var(a) == Some(*z)))
            })
        }
        _ => None,
    });
    let Some(table) = table else { return false };
    let mut setters: Vec<(&str, u32)> = Vec::new();
    for (id, s) in scripts {
        for (n, i, _, args) in s.each() {
            let ("LET", [d, x]) = (commands.name(i.op).unwrap_or_default(), args) else { continue };
            let (Some(d), Some(x)) = (s.value(d).and_then(expr::tokens), s.value(x).and_then(expr::tokens)) else { continue };
            if d.first().and_then(var) == Some(table) && !x.iter().all(|t| expr::integer(t).is_some() || t.code == b'R') {
                let own = labels.iter().filter(|l| u32::from(l.script) == *id && l.instruction as usize <= n).max_by_key(|l| l.instruction);
                setters.extend(own.map(|l| (l.name.as_str(), *id)));
            }
        }
    }
    if setters.is_empty() {
        return false;
    }
    scripts.iter().any(|(id, s)| {
        s.each().any(|(_, i, _, args)| {
            commands.name(i.op) == Some("GOSUB")
                && args.first().and_then(|a| s.value(a)).and_then(expr::tokens).is_some_and(|t| {
                    let [t] = t.as_slice() else { return false };
                    setters.iter().any(|(l, own)| own != id && t.data.get(1..t.data.len().saturating_sub(1)) == Some(l.as_bytes()))
                })
        })
    })
}

/// 别名定义的哪个整数形参是循环次数：`es.SND` 里 `LET 次数 = X(@i)`（找到别名后取定义里的值），`X` 是定义函数
/// （`es.BGMDEF`、`es.SEDEF`）里 `LET X(…) = 整数形参(k)` 填的。
fn alias_repeats(rows: &[Row<'_>], scripts: &[(u32, Script)], commands: &Commands, labels: &[Label], version: &Version) -> Vec<(Alias, u8)> {
    let Some(v) = repeat_var(rows) else { return Vec::new() };
    let arrays: Vec<u16> = rows
        .iter()
        .filter_map(|r| match (r.name, r.oper, r.args.as_slice()) {
            ("LET", 0, [(_, d), (_, x)]) if d.len() == 1 && d.first().and_then(var) == Some(v) => match x.as_slice() {
                [a, i, end] if a.code == b'V' && i.code == b'H' && end.code == b')' => var(a),
                _ => None,
            },
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    for (label, alias) in [("es.BGMDEF", Alias::Music), ("es.SEDEF", Alias::Effect)] {
        let Some(body) = Body::find(scripts, commands, labels, label) else { continue };
        let found: Vec<u8> = body
            .rows()
            .iter()
            .filter_map(|r| {
                let ("LET", 0, [(_, d), (_, x)]) = (r.name, r.oper, r.args.as_slice()) else { return None };
                let (Some(a), [p, k, end]) = (d.first().filter(|a| a.code == b'V').and_then(var), x.as_slice()) else { return None };
                (arrays.contains(&a) && var(p) == Some(version.pint) && p.code == b'V' && end.code == b')').then_some(())?;
                expr::integer(k).and_then(|k| u8::try_from(k).ok())
            })
            .collect();
        // 只认一处。
        if let [k] = found.as_slice() {
            out.push((alias, *k));
        }
    }
    out
}

/// `es.SN.GSBCHK`（剧本的 `\GOSUB`）里加一的计数变量：唯一一个 `LET @n += 1`。
fn nest_var(rows: &[Row<'_>]) -> Option<u16> {
    let mut found = rows.iter().filter_map(|r| match (r.name, r.oper, r.args.as_slice()) {
        ("LET", 1, [(_, d), (_, x)]) => match (d.as_slice(), x.as_slice()) {
            ([n], [one]) if n.code == b'H' && expr::integer(one) == Some(1) => var(n),
            _ => None,
        },
        _ => None,
    });
    match (found.next(), found.next()) {
        (Some(n), None) => Some(n),
        _ => None,
    }
}

/// `SOUND` 的 `LOOP` 用的变量。
fn repeat_var(rows: &[Row<'_>]) -> Option<u16> {
    rows.iter().filter(|r| r.name == "SOUND").find_map(|r| match r.args.iter().find(|a| a.0 == "LOOP")?.1.as_slice() {
        [t] => var(t),
        _ => None,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::asm::{self, tests::commands};
    use crate::assets::tests::pack;

    /// 框架和定义：目录表、图的种类、`es.SND`（音乐、音效、音声各一段）、各种定义。
    pub const DEFS: &str = concat!(
        ".version 555\n.encoding cp932\nLABEL ES.FOLDER.DEFINE\n",
        "1 LET s:$1164(38, 1) = s:\"cg/bg/\"\n",
        "1 LET s:$1164(38, 2) = s:\"cg/ev/\"\n",
        "1 LET s:$1164(38, 3) = s:\"cg/st/\"\n",
        "1 LET s:$1164(38, 11) = s:\"bgm/\"\n",
        "1 LET s:$1164(38, 12) = s:\"se/\"\n",
        "1 LET s:$1164(38, 13) = s:\"voice/\"\n",
        "1 RETURN\n",
        "1 LET s:$1164(38, 2) = s:\"no/\"\n",
        "LABEL es.SP.INIT.VER\n",
        "2 LET s:$4756(1) = s:$1164(38, 1)\n",
        "2 LET s:$4756(2) = s:$1164(38, 2)\n",
        "2 LET s:$4756(5) = s:$1164(38, 3)\n",
        "2 RETURN\n",
        "LABEL es.SP.CG.SET\n",
        "2 LET s:$4667(@4674) = s:$55(2)\n",
        "2 RETURN\n",
        "LABEL es.SND\n",
        "3 INT SET:s=@4362, SET:i=@53(1)\n",
        "3 INT SET:s=@4368, SET:i=@53(5)\n",
        "3 INT SET:s=@4372, SET:i=@4362 > 0 & @4362 <= 10\n",
        "3 INT SET:s=@4373, SET:i=@4362 > 10 & @4362 <= 20\n",
        "3 INT SET:s=@4374, SET:i=@4362 > 20 & @4362 <= 30\n",
        "3 INT SET:s=@4375, SET:i=@4362 > 30 & @4362 <= 40\n",
        "3 LET s:$4398 = s:$1164(38, 13)\n",
        "3 LET s:$4398 += s:$62(1) + $4364\n",
        "3 IF cond:i=@4372 | @4375, else=none, end=L1\n",
        "3 LOOP cond:i=@4317, end=L2\n",
        "3 IF cond:i=$4364 == $4318(@48), else=none, end=L3\n",
        "3 LET s:$4365 = s:$4319(@48)\n",
        "3 LET i:@4392 = i:@4322(@48)\n",
        "L3:\n3 IFEND\n",
        "L2:\n3 LOOPEND\n",
        "L1:\n3 IFEND\n",
        "3 LET i:@4392 = i:@4368\n",
        "3 IF cond:i=@4392 < 0, else=none, end=L4\n",
        "3 IF cond:i=@4372, else=none, end=L5\n",
        "3 LET i:@4392 = i:0\n",
        "L5:\n3 IFEND\n",
        "3 IF cond:i=@4373, else=none, end=L6\n",
        "3 LET i:@4392 = i:1\n",
        "L6:\n3 IFEND\n",
        "L4:\n3 IFEND\n",
        "3 IF cond:i=@4362 > 0 & @4362 <= 10, else=none, end=L7\n",
        "3 LET s:$4403 = s:$1164(38, 11) + $4365\n",
        "L7:\n3 IFEND\n",
        "3 IF cond:i=@4362 > 10 & @4362 <= 20, else=none, end=L8\n",
        "3 LET s:$4403 = s:$1164(38, 12) + $4365\n",
        "L8:\n3 IFEND\n",
        "3 IF cond:i=@4362 > 20 & @4362 <= 30, else=none, end=L9\n",
        "3 LET s:$4403 = s:$4398\n",
        "L9:\n3 IFEND\n",
        "3 SOUND ID:s=\"SND\", FILE:s=$4403, LOOP:i=@4392\n",
        "3 RETURN\n",
        "LABEL es.BGMDEF\n",
        "4 LET s:$4318(@1192(0) - 1) = s:$55(1)\n",
        "4 LET s:$4319(@1192(0) - 1) = s:$55(2)\n",
        "4 LET i:@4322(@1192(0) - 1) = i:@53(4)\n",
        "4 RETURN\n",
        "LABEL es.SN.GSBCHK\n",
        "4 LET i:@1008 += i:1\n",
        "4 RETURN\n",
        "LABEL MAC.BG\n",
        "5 STR SET:s=$5000, SET:s=$55(1)\n",
        "5 GOSUB #0:s=\"es.SP.CG.SET\", PINT:i=1, PSTR2:s=$5000\n",
        "5 RETURN\n",
        "LABEL ES.SCR.T1\n",
        "5 GOSUB #0:s=\"es.SP.CG.SET\", PINT:i=5, PSTR2:s=$55(1)\n",
        "5 RETURN\n",
        "LABEL MAC.TWO\n",
        "5 GOSUB #0:s=\"es.SP.CG.SET\", PINT:i=5, PSTR2:s=$55(1)\n",
        "5 GOSUB #0:s=\"es.SP.CG.SET\", PINT:i=1, PSTR2:s=\"../\" + $55(1)\n",
        "5 RETURN\n",
        "LABEL DEFS\n",
        "6 GOSUB #0:s=\"es.SP.FOLDER.DEF.SET\", PSTR:s=\"A_L_\", PSTR2:s=\"_a\", PSTR3:s=\"L/ch_a/\"\n",
        "6 GOSUB #0:s=\"es.VO.PATH.STR.SET\", PSTR:s=\"YUR_\", PSTR2:s=''\n",
        "6 GOSUB #0:s=\"es.VO.PATH.FOLDER.SET\", PSTR:s=\"03_yur/\"\n",
        "6 GOSUB #0:s=\"es.VO.PATHDEF\", PINT:i=1\n",
        "6 GOSUB #0:s=\"es.BGMDEF\", PSTR:s=\"朝\", PSTR2:s=\"m01\", PINT3:i=-1, PINT4:i=0\n",
        "6 GOSUB #0:s=\"es.BGMDEF\", PSTR:s=\"夜\", PSTR2:s=\"m02\", PINT3:i=-1, PINT4:i=3\n",
        "6 GOSUB #0:s=\"es.CGMODE.CG.SET\", PSTR:s=\"ev1a\"\n",
        "6 GOSUB #0:s=\"es.CGMODE.CG.SET\", PSTR:s=\"ev1b\"\n",
        "6 GOSUB #0:s=\"es.CGMODE.CG.SET\", PSTR:s=\"ev1c\"\n",
        "6 GOSUB #0:s=\"es.CGMODE.DEF.SET\", PINT:i=1\n",
        "6 GOSUB #0:s=\"es.CHAR.NAME\", PSTR:s=\"ユリ\", PSTR2:s=\"Yuri\"\n",
        "6 GOSUB #0:s=\"es.CHAR.NAME\", PSTR:s=\"ユリナ\", PSTR2:s=\"Yurina\"\n",
        "6 GOSUB #0:s=\"es.CHAR.NAME.MARK.SET\", PSTR:s=\"「\"\n",
        "6 RETURN\n",
    );

    #[test]
    fn definitions_resolve_names() {
        let c = commands();
        let a = asm::assemble(DEFS, &c).unwrap();
        let labels: Vec<Label> = a.labels.iter().map(|(n, i)| Label { name: n.clone(), instruction: *i, script: 7, if_depth: 0, loop_depth: 0 }).collect();
        let v = Version::of(555).unwrap();
        let scripts = [(7, a.script)];
        let e = Eris::collect(&scripts, &c, &labels, v, Codepage::Cp932).unwrap();
        let flow = Flow::build(&[(7, &scripts[0].1)], &c, &labels, v, Codepage::Cp932).unwrap();
        assert!(e.problems.is_empty(), "{:?}", e.problems);
        assert_eq!(e.folders.len(), 6);
        assert_eq!(e.picture_path(5, "A_L_b_01_A").unwrap(), "cg/st/L/ch_a/A_L_b_01_A");
        assert_eq!(e.picture_path(1, "A_L_b_01_A").unwrap(), "cg/bg/A_L_b_01_A");
        assert!(e.picture_path(5, "a>b").is_none() && e.picture_path(9, "a").is_none());
        // 前缀分大小写（框架就是直接比较）。
        assert_eq!((e.sound_path(21, "YUR_1").unwrap(), e.sound_path(30, "yur_1").unwrap()), ("voice/03_yur/YUR_1".into(), "voice/yur_1".into()));
        assert_eq!((e.sound_path(1, "朝").unwrap(), e.sound_path(11, "朝").unwrap()), ("bgm/m01".into(), "se/朝".into()));
        assert!(e.sound_path(31, "x").is_none());
        let ch: Vec<_> = e.channels.iter().map(|c| (c.above, c.to, c.folder, c.voice, c.alias, c.repeat)).collect();
        assert_eq!(ch, [(0, 10, 11, false, Some(Alias::Music), Some(0)), (10, 20, 12, false, None, Some(1)), (20, 30, 13, true, None, None)]);
        assert_eq!(e.repeat_param, Some(5));
        // 循环次数：形参 > 别名定义 > 通道的缺省；定义里的次数在第 4 个整数形参（es.BGMDEF 填的数组）。
        assert_eq!((e.alias_repeat.as_slice(), e.nest), ([(Alias::Music, 4)].as_slice(), Some(1008)));
        let snd = |ints: &[(&str, i64)], name: &str| {
            let c = Call { label: "es.SND".into(), ints: ints.iter().map(|(k, v)| ((*k).to_owned(), *v)).collect(), ..Call::default() };
            e.repeat_of(&c, e.channel(ints.first().map_or(0, |x| x.1)).unwrap(), name)
        };
        assert_eq!(snd(&[("PINT", 1), ("PINT5", 2)], "朝"), Some(2));
        assert_eq!((snd(&[("PINT", 1), ("PINT5", -1)], "朝"), snd(&[("PINT", 1), ("PINT5", -1)], "夜")), (Some(0), Some(3)));
        // 不是别名的、负的：通道的缺省；循环形参不是常量：不知道。
        assert_eq!((snd(&[("PINT", 1), ("PINT5", -1)], "m09"), snd(&[("PINT", 11), ("PINT5", -2)], "x")), (Some(0), Some(1)));
        assert_eq!(snd(&[("PINT", 1)], "朝"), None);
        assert_eq!(e.cg_groups, [CgGroup { names: vec!["ev1a".into(), "ev1b".into(), "ev1c".into()] }]);

        let t = crate::samples::TempDir::new("eris");
        pack(
            &t.0.join("pac").join("a.ypf"),
            &[
                ("cg\\st\\l\\ch_a\\a_l_b_01_a.png", b"1"),
                ("voice\\03_yur\\yur_1.ogg", b"2"),
                ("bgm\\m01.ogg", b"3"),
                ("cg\\bg\\room.png", b"4"),
                ("cg\\ef\\x.png", b"5"),
            ],
        );
        let assets = Assets::open(&t.0, &t.0.join("workplace")).unwrap();
        let path = |label: &str, ints: &[i64], strings: &[(&str, &str)]| -> Option<Option<String>> {
            let ints = ints.iter().enumerate().map(|(n, i)| (if n == 0 { "PINT".to_owned() } else { format!("PINT{}", n + 1) }, *i)).collect();
            let strings = strings.iter().map(|(a, b)| ((*a).to_owned(), (*b).to_owned())).collect();
            let c = Call { label: label.into(), strings, ints, count: 2 };
            e.uses(&assets, &flow, &c).pop().map(|u| u.2.map(|f| f.path))
        };
        assert_eq!(path("ES.SCR.T1", &[], &[("PSTR", "A_L_b_01_a")]).unwrap().unwrap(), "cg\\st\\l\\ch_a\\a_l_b_01_a.png");
        assert_eq!(path("es.SND", &[21], &[("PSTR2", "YUR_1")]).unwrap().unwrap(), "voice\\03_yur\\yur_1.ogg");
        assert_eq!(path("es.SND", &[1], &[("PSTR2", "朝")]).unwrap().unwrap(), "bgm\\m01.ogg");
        assert_eq!(path("MAC.BG", &[], &[("PSTR", "room")]).unwrap().unwrap(), "cg\\bg\\room.png");
        assert_eq!(path("MAC.BG", &[], &[("PSTR", "../ef/x")]).unwrap().unwrap(), "cg\\ef\\x.png");
        // 找不到的；不知道是什么的；到了两处、指的不一样的；通道不是常量的。
        assert_eq!(path("MAC.BG", &[], &[("PSTR", "nothing")]), Some(None));
        assert_eq!((path("es.BGMDEF", &[], &[("PSTR2", "room")]), path("NOPE", &[], &[("PSTR", "room")])), (None, None));
        assert_eq!(path("MAC.TWO", &[], &[("PSTR", "bg/room")]), None);
        assert_eq!(path("es.SND", &[], &[("PSTR2", "YUR_1")]), None);
        // 说话人：按定义的次序，名字后面要有标记；没有定义的不认。
        assert_eq!(e.speaker("ユリナ「やあ").map(|s| s.0), Some(0..9));
        assert!(e.speaker("ユリナは").is_none() && e.speaker("【聖一】「お").is_none() && e.speaker("ユリナ").is_none());
        // 磁盘缓存序列化往返：所有关键字段保持一致。
        let rt = Eris::from_cache_bytes(&e.to_cache_bytes()).unwrap();
        assert_eq!(rt.folders, e.folders);
        assert_eq!(rt.sprites, e.sprites);
        assert_eq!(rt.voices, e.voices);
        assert_eq!(rt.other_voice, e.other_voice);
        assert_eq!(rt.music, e.music);
        assert_eq!(rt.effects, e.effects);
        assert_eq!(rt.channels, e.channels);
        assert_eq!(rt.repeat_param, e.repeat_param);
        assert_eq!(rt.kinds, e.kinds);
        assert_eq!(rt.cg_groups, e.cg_groups);
        assert_eq!(rt.scenes, e.scenes);
        assert_eq!(rt.names, e.names);
        assert_eq!(rt.marks, e.marks);
        assert_eq!(rt.alias_repeat, e.alias_repeat);
        assert_eq!(rt.nest, e.nest);
        assert_eq!(rt.problems, e.problems);
        assert_eq!(rt.alias_defs.len(), e.alias_defs.len());
        drop(assets);
    }

    /// 框架的写法不认识：记下来，不解析。
    #[test]
    fn unknown_frameworks_are_reported() {
        let c = commands();
        let v = Version::of(555).unwrap();
        let collect = |src: &str| {
            let a = asm::assemble(src, &c).unwrap();
            let labels: Vec<Label> = a.labels.iter().map(|(n, i)| Label { name: n.clone(), instruction: *i, script: 7, if_depth: 0, loop_depth: 0 }).collect();
            Eris::collect(&[(7, a.script)], &c, &labels, v, Codepage::Cp932)
        };
        let e = collect(&DEFS.replace("@4362 > 0 & @4362 <= 10, else=none, end=L7", "@4362 == 1, else=none, end=L7").replace("$4756(5)", "$4756(6)")).unwrap();
        assert_eq!((e.problems.len(), e.channels.len(), e.sound_path(1, "a")), (1, 2, None));
        let e = collect(&DEFS.replace("LET s:$4403 = ", "LET s:$4403 += ").replace("@4362 <=", "@4362 <")).unwrap();
        assert_eq!((e.problems.len(), e.channels.len()), (1, 0));
        assert!(collect(&DEFS.replace("$1164(38, 3) = s:\"cg", "$1164(39, 3) = s:\"cg")).is_err());
        // 没有框架。
        let e = collect(".version 555\n.encoding cp932\n1 END\n").unwrap();
        assert!(e.problems.is_empty() && e.folders.is_empty());
    }
}
