//! 移植数据包导出（格式 `vnab-port` v2）。
//!
//! 一切照引擎、KAG / KAGEX 框架和游戏自己的脚本；没有依据的种类、说话人显示名、缩略图、解锁不写，找不到的引用写进
//! `[[unresolved]]`，看不懂的命令原样写成 `native`：
//! - 资源是合并、算上 update 之后的。种类先是 `other`（影片是 `video`），剧本里用到的再定：语音（SCN 正文的语音）、
//!   音乐（KAGEX 的 music 类、KAG 的 `playbgm` 等）、立绘部件（立绘组合的部件）、CG（鉴赏表的图）；几种用法的是 `other`。
//! - 引用按引擎的找法：写了扩展名的按名字找（自动搜索路径），没写的找同名不同扩展名的资源，几个都有的不猜，算找不到。
//! - KAG 剧本：标准标签（游戏没有用宏、标签处理函数改写的）写成核心事件，带 `cond` 的、在 `[if]` 块里的只有条件能解析成
//!   `变量 比较 常量` 的跳转写成 `if`，其余 `native`。条件、`eval` 用 TJS 语法分析（`src/tjs/parser.rs`），读不懂的列在
//!   `ext/krkr/unparsed.toml`。
//! - SCN 剧本（按内容认，见 [`crate::scn`]）：正文、选项、`preevals` / `postevals`（KAGEX `world.doEval`：字串是式子，
//!   `[变量, 值]` 是 `kag.doSet` 直接赋值）、`nexts`（`world.extractNext`：`type` 0 是 `next`，1、3 是 `exit`，2 是
//!   `endrecollection`）。`envupdate` 里声音对象的播放、停止照 KAGEX `world.tjs` 的 `EnvMusicObject` / `EnvSoundObject`，
//!   对象的类从 `["new", 名字, 类]` 和状态记录里来，类的种类从 `envinit.tjs` 的 `classList`（`parent` 继承）来；图层的显示要
//!   照引擎的图片查找规则（`getImageData`），没有做，只留 `native`。
//! - 屏幕大小、标题：`Config.tjs`（文本或字节码）里顶层的 `scWidth = 数;`、`scHeight = 数;`、`System.title = "…";`。
//! - 原文语言：引擎 exe 版本资源的语言（定不了用 `--lang`）。起始场景：启动脚本的 `kag.process`（[`startup_scenarios`]，定不了用 `--entry`）。
//! - 文字：KAG、SCN 的控制码换成规范 §6 的写法（[`kag_text`]、[`scn::markup`]），换不了的 `{native:原文}`；KAG 的句子照正文层
//!   清没清过写 `append`（[`Page`]）。
//! - 鉴赏：KAGEX `sysscn` 的 `cgmode.tjs`、`scenemode.tjs`、`soundmode.tjs` 读 `cglist.csv`、`scenelist.csv`、`soundlist.csv` 的写法。
//!
//! IR 层有全部剧本和 TJS2 的无损内容，原来的 SCN 和文本在 `ext/krkr`。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::sync::Mutex;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::log::{self as console, Cat, Group};
use vnab_core::port::{self, Character, Layout, Line, Part, PortOptions, PortWriter, Resource, Scene, Strings, Unresolved, Variable};

use crate::compose::{self, Cache};
use crate::game::{Game, ext_of, file_name, stem};
use crate::kag::World;
use crate::ks::{self, Item};
use crate::ops::{self, Kind};
use crate::pimg::Pimg;
use crate::psb::{Psb, Value as V};
use crate::sheet::{self, Sheet};
use crate::sinfo::Sinfo;
use crate::tjs::ast::{Binary, Expr, Stmt, Unary, Value as T};
use crate::tjs::{decompile, parser};
use crate::{emote, images, ir, live2d, pimg, scn, text};

/// 一批解码多少个（先并行解，再按次序写）。
const BATCH: usize = 64;
/// 一批最多读多少字节。
const BATCH_BYTES: u64 = 128 << 20;

/// 文件名去掉目录、扩展名（剧本的双扩展名只去最后一个）。
fn leaf(name: &str) -> &str {
    let l = name.rsplit(['/', '\\']).next().unwrap_or(name);
    l.rsplit_once('.').map_or(l, |x| x.0)
}

/// 资源的命名空间：成员名里的目录；在封包根上的是封包名。
fn namespace(game: &Game, a: usize, name: &str) -> String {
    match name.rsplit_once('/') {
        Some((d, _)) => d.to_lowercase(),
        None => game.archives.get(a).map(|x| stem(&x.path).to_lowercase()).unwrap_or_default(),
    }
}

/// 资源的种类：只看内容能定的；别的等剧本里的用法定（[`Uses`]）。
fn kind_of(what: Kind) -> &'static str {
    match what {
        Kind::Video | Kind::Amv => "video",
        _ => "other",
    }
}

/// 资源表：哪种东西。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum Table {
    Image,
    Sound,
    Movie,
}

/// 引擎按名字找的索引。
#[derive(Default)]
struct Index {
    /// 成员 → 资源 id 和表。
    members: HashMap<(usize, usize), (String, Table)>,
    /// (表, 小写文件名去扩展名) → 成员。
    bare: HashMap<(Table, String), Vec<(usize, usize)>>,
    /// 用过的 id（小写：Windows 不分大小写）。
    ids: BTreeSet<String>,
}

impl Index {
    /// 不重复的 id：同名的带扩展名，还重复的报错。
    fn id(&mut self, ns: &str, name: &str, ext: &str) -> Result<String> {
        let plain = port::logical(&format!("{ns}/{name}"));
        let id = if self.ids.contains(&plain.to_lowercase()) { format!("{plain}.{ext}") } else { plain };
        ensure!(self.ids.insert(id.to_lowercase()), "{}", trf!("资源 id {id} 重复（不分大小写）", "duplicate resource id {id} (case-insensitive)"));
        Ok(id)
    }

    fn add(&mut self, g: &Game, m: (usize, usize), id: &str, table: Table) {
        self.members.insert(m, (id.to_owned(), table));
        let name = g.archives.get(m.0).and_then(|a| a.entries.get(m.1)).map(|e| e.name.clone()).unwrap_or_default();
        self.bare.entry((table, leaf(&name).to_lowercase())).or_default().push(m);
    }

    /// 引擎的找法：写了扩展名的按名字找；没写的找同名不同扩展名的，只有一个才算。找不到的给原因。
    fn find(&self, g: &Game, table: Table, name: &str) -> Result<String, String> {
        if name.is_empty() {
            return Err(tr!("名字是空的", "empty name").to_owned());
        }
        if let Some(m) = g.find(name)
            && let Some((id, t)) = self.members.get(&m)
        {
            return if *t == table { Ok(id.clone()) } else { Err(tr!("种类不对", "wrong kind").to_owned()) };
        }
        let l = name.rsplit(['/', '\\']).next().unwrap_or(name).to_lowercase();
        match self.bare.get(&(table, l)).map(Vec::as_slice) {
            Some([m]) => self.members.get(m).map(|x| x.0.clone()).ok_or_default(),
            Some(many) if many.len() > 1 => Err(trf!("有 {} 个同名的，不知道是哪个", "{} files share the name", many.len())),
            _ => Err(tr!("没有这个文件", "no such file").to_owned()),
        }
    }
}

trait OkOrDefault<T> {
    fn ok_or_default(self) -> Result<T, String>;
}

impl<T> OkOrDefault<T> for Option<T> {
    fn ok_or_default(self) -> Result<T, String> {
        self.ok_or_else(|| tr!("没有这个文件", "no such file").to_owned())
    }
}

/// 资源在剧本里的用法（定种类）。
#[derive(Default)]
struct Uses(HashMap<String, BTreeSet<&'static str>>);

impl Uses {
    fn add(&mut self, id: &str, kind: &'static str) {
        self.0.entry(id.to_owned()).or_default().insert(kind);
    }
}

/// 收集的台词等。
#[derive(Default)]
struct Collected {
    lines: Vec<Line>,
    strings: BTreeMap<String, Strings>,
    unresolved: Vec<Unresolved>,
    speakers: BTreeSet<String>,
    vars: BTreeSet<String>,
    /// 读不懂的式子：(位置, 式子, 错误)。
    unparsed: Vec<(String, String, String)>,
    /// 写不成规范文字写法的 KAG 正文：(位置, 原因)，整句写成了 native。
    untext: Vec<(String, String)>,
    uses: Uses,
    /// 剧本名（小写，去掉目录、扩展名）→ 场景 id。KAG 跳转里的 storage 按文件名在自动搜索路径里找。
    scenes: HashMap<String, Vec<String>>,
}

impl Collected {
    /// 跳转里写的剧本 → 场景 id；空的是自己。没有的、几个目录里都有的（不知道引擎找到哪个）记进 unresolved，写原来的名字。
    fn scene(&mut self, storage: &str, at: &str) -> String {
        if storage.is_empty() {
            return String::new();
        }
        let key = scene_name(storage).to_lowercase();
        match self.scenes.get(&key).map(Vec::as_slice) {
            Some([one]) => one.clone(),
            found => {
                let why = match found {
                    Some(many) => trf!("有 {} 个同名的剧本：{}", "{} scenarios share the name: {}", many.len(), many.join("、")),
                    None => tr!("没有这个剧本", "no such scenario").to_owned(),
                };
                self.unresolved.push(Unresolved { reference: format!("{storage}（{why}）"), location: at.to_owned() });
                scene_name(storage)
            }
        }
    }

    /// 找一个资源；找不到的记进 unresolved。
    fn resolve(&mut self, g: &Game, index: &Index, table: Table, name: &str, at: &str) -> Option<String> {
        match index.find(g, table, name) {
            Ok(id) => Some(id),
            Err(why) => {
                self.unresolved.push(Unresolved { reference: format!("{name}（{why}）"), location: at.to_owned() });
                None
            }
        }
    }

    /// 式子里写到的变量（`f.x`、`sf.x`、`tf.x`）；读不懂的记下来。
    fn code(&mut self, code: &str, at: &str) -> Option<Vec<Stmt>> {
        match parser::code(code) {
            Ok(list) => {
                for s in &list {
                    s.each(&mut |e| self.vars.extend(variable(e)));
                }
                Some(list)
            }
            Err(e) => {
                self.unparsed.push((at.to_owned(), code.to_owned(), format!("{e:#}")));
                None
            }
        }
    }
}

/// `f.x`、`sf.x`、`tf.x`（`f["x"]` 也算）。
pub(crate) fn variable(e: &Expr) -> Option<String> {
    let (o, k) = match e {
        Expr::Member(o, k) => (o, k.clone()),
        Expr::Index(o, k) => match k.as_ref() {
            Expr::Const(T::Str(k)) => (o, k.clone()),
            _ => return None,
        },
        _ => return None,
    };
    match o.as_ref() {
        Expr::Symbol(s) if matches!(s.as_str(), "f" | "sf" | "tf") => Some(format!("{s}.{k}")),
        _ => None,
    }
}

/// 常量的值。
fn constant(e: &Expr) -> Option<toml::Value> {
    match e {
        Expr::Const(T::Int(n)) => Some((*n).into()),
        Expr::Const(T::Real(n)) => Some((*n).into()),
        Expr::Const(T::Str(s)) => Some(s.clone().into()),
        Expr::Unary(Unary::Minus, x) => match constant(x)? {
            toml::Value::Integer(n) => Some((-n).into()),
            toml::Value::Float(n) => Some((-n).into()),
            _ => None,
        },
        _ => None,
    }
}

fn s(v: impl Into<String>) -> toml::Value {
    toml::Value::String(v.into())
}

/// `场景:标签` 写法的目标。`scene` 是找到的场景（空的是自己）。
fn target(scene: &str, label: &str, own: &str) -> String {
    let label = label.trim_start_matches('*');
    match (scene.is_empty() || scene == own, label.is_empty()) {
        (true, _) => format!("{own}:{label}"),
        (false, true) => scene.to_owned(),
        (false, false) => format!("{scene}:{label}"),
    }
}

/// 场景的 id：成员名去掉 `.ks`、`.scn`、`.txt`，留着目录（不同目录可以有同名的剧本）。
fn scene_id(member: &str) -> String {
    let (dir, leaf) = member.rsplit_once('/').unwrap_or(("", member));
    let leaf = scene_name(leaf);
    if dir.is_empty() { leaf } else { format!("{dir}/{leaf}") }
}

/// 剧本的场景名：文件名去掉 `.ks`、`.scn`、`.txt`（KAGEX 的 `a.txt.scn` 叫 `a`，跳转里写 `a.txt`）。
fn scene_name(storage: &str) -> String {
    let l = storage.rsplit(['/', '\\']).next().unwrap_or(storage);
    let l = l.strip_suffix(".scn").unwrap_or(l);
    l.strip_suffix(".ks").or_else(|| l.strip_suffix(".txt")).unwrap_or(l).to_owned()
}

/// 条件：TJS 式子是 `变量 比较 常量` 的写成核心层的条件；别的 None（读不懂的记下来）。
fn condition(c: &mut Collected, code: &str, at: &str) -> Option<toml::Value> {
    let e = match parser::expression(code) {
        Ok(e) => e,
        Err(e) => {
            c.unparsed.push((at.to_owned(), code.to_owned(), format!("{e:#}")));
            return None;
        }
    };
    e.each(&mut |x| c.vars.extend(variable(x)));
    let Expr::Binary(op, a, b) = &e else { return None };
    let cmp = match op {
        Binary::Eq => "==",
        Binary::Ne => "!=",
        Binary::Lt => "<",
        Binary::Gt => ">",
        Binary::Le => "<=",
        Binary::Ge => ">=",
        _ => return None,
    };
    let (var, value) = (variable(a)?, constant(b)?);
    Some(toml::Value::Table(toml::Table::from_iter([("var".to_owned(), s(var)), ("cmp".to_owned(), s(cmp)), ("value".to_owned(), value)])))
}

/// `变量 = 常量` 这一句。
fn assignment(list: &[Stmt]) -> Option<(String, toml::Value)> {
    let [one] = list else { return None };
    assignments(std::slice::from_ref(one))?.pop()
}

/// 全是 `变量 = 常量` 的几句（`a = 1, b = 2` 也算）。
fn assignments(list: &[Stmt]) -> Option<Vec<(String, toml::Value)>> {
    fn expr(e: &Expr, out: &mut Vec<(String, toml::Value)>) -> Option<()> {
        match e {
            Expr::Assign(None, l, r) => out.push((variable(l)?, constant(r)?)),
            Expr::Comma(a, b) => {
                expr(a, out)?;
                expr(b, out)?;
            }
            _ => return None,
        }
        Some(())
    }
    let mut out = Vec::new();
    for st in list {
        match st {
            Stmt::Expr(e) => expr(e, &mut out)?,
            Stmt::Empty => {}
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}

fn native(out: &mut Scene, name: &str, args: String, source: &str) {
    out.push("native", [("name", s(name)), ("args", s(args)), ("source", s(source))]);
}

/// 一段式子：`变量 = 常量` 写成 `set`，别的 `native`。
fn eval(out: &mut Scene, c: &mut Collected, code: &str, at: &str) {
    match c.code(code, at).as_deref().and_then(assignment) {
        Some((var, value)) => out.push("set", [("var", s(var)), ("operator", s("=")), ("value", value), ("source", s(at))]),
        None => native(out, "eval", code.to_owned(), at),
    }
}

// ------------------------------------------------------------ SCN

/// KAGEX 的类：名字 → 种类（`envinit.tjs` 的 `classList`）。
#[derive(Default)]
struct Classes {
    types: HashMap<String, String>,
    /// 有按正则找的类：不在表里的看不出种类。
    patterns: bool,
}

impl Classes {
    fn kind(&self, class: &str) -> Option<&str> {
        self.types.get(class).map(String::as_str)
    }
}

/// TJS 值：字典、数组里的项。
pub(crate) fn items(e: &Expr) -> Option<Vec<(Option<String>, &Expr)>> {
    match e {
        Expr::Dict(l) | Expr::ConstDict(l) => l.iter().map(|(k, v)| if let Expr::Const(T::Str(k)) = k { Some((Some(k.clone()), v)) } else { None }).collect(),
        // 空着的项（`[a, , b]`、末尾的逗号）没有值。
        Expr::Array(l) => Some(l.iter().flatten().map(|v| (None, v)).collect()),
        Expr::ConstArray(l) => Some(l.iter().map(|v| (None, v)).collect()),
        _ => None,
    }
}

/// `envinit.tjs`：一个字典的式子；`classList` 照 `initConfigList`（`parent` 是前面已经有的类）、`MatchInfo.init`（名字是字串、数组、
/// 字典；正则的另算）。
fn classes(code: &[Stmt]) -> Result<Classes> {
    let [Stmt::Expr(root) | Stmt::Return(Some(root))] = code else {
        bail!("{}", tr!("envinit.tjs 应当是一个字典的式子", "envinit.tjs should be one dictionary expression"))
    };
    let root = items(root).context(tr!("envinit.tjs 应当是一个字典", "envinit.tjs should be a dictionary"))?;
    let mut out = Classes::default();
    let Some((_, list)) = root.iter().find(|(k, _)| k.as_deref() == Some("classList")) else { return Ok(out) };
    let list = items(list).context(tr!("envinit.tjs 的 classList 应当是数组", "classList in envinit.tjs should be an array"))?;
    // 名字 → 种类（继承过的）。
    let mut defined: HashMap<String, Option<String>> = HashMap::new();
    for (n, (_, item)) in list.iter().enumerate() {
        let Some(fields) = items(item) else { continue };
        let get = |k: &str| fields.iter().find(|f| f.0.as_deref() == Some(k)).map(|f| f.1);
        let text = |k: &str| match get(k) {
            Some(Expr::Const(T::Str(v))) => Some(v.clone()),
            _ => None,
        };
        let mut kind = text("type");
        if let Some(p) = text("parent") {
            let inherited = defined
                .get(&p)
                .with_context(|| trf!("envinit.tjs 的第 {n} 个类：没有前面定义的父类 {p}", "class {n} in envinit.tjs: parent {p} is not defined before it"))?;
            kind = kind.or_else(|| inherited.clone());
        }
        let names: Vec<String> = match get("name") {
            Some(Expr::Const(T::Str(v))) => vec![v.clone()],
            Some(e @ (Expr::Array(_) | Expr::ConstArray(_))) => {
                items(e).unwrap_or_default().iter().filter_map(|(_, v)| if let Expr::Const(T::Str(v)) = v { Some(v.clone()) } else { None }).collect()
            }
            Some(e @ (Expr::Dict(_) | Expr::ConstDict(_))) => items(e).unwrap_or_default().into_iter().filter_map(|(k, _)| k).collect(),
            Some(Expr::RegExp { .. }) => {
                out.patterns = true;
                continue;
            }
            _ => continue,
        };
        if get("regexp").is_some() {
            out.patterns = true;
        }
        for name in names {
            defined.insert(name.clone(), kind.clone());
            if let Some(k) = &kind {
                out.types.insert(name, k.clone());
            }
        }
    }
    Ok(out)
}

/// 读一份 TJS（文本或字节码）。`expression`：文本按一个式子读（`Scripts.evalStorage` 读的数据文件）。
pub(crate) fn tjs(g: &Game, name: &str, expression: bool) -> Result<Option<Vec<Stmt>>> {
    let Some((a, i)) = g.find(name) else { return Ok(None) };
    let bytes = g.archive(a)?.read(i).with_context(|| name.to_owned())?;
    let list = match ops::detect_member(name, &bytes) {
        Kind::Tjs2 => decompile::decompile(&bytes),
        Kind::Text if expression => parser::expression(&text::decode(&bytes, g.encoding)?.text).map(|e| vec![Stmt::Expr(e)]),
        Kind::Text => parser::script(&text::decode(&bytes, g.encoding)?.text),
        _ => bail!("{}", trf!("{name} 不是 TJS", "{name} is not TJS")),
    };
    list.map(Some).with_context(|| name.to_owned())
}

/// 场景里的对象和它的类。
type Objects = HashMap<String, String>;

/// `envupdate` 的一项：声音对象的播放、停止。
fn env_item(out: &mut Scene, x: &V, objects: &mut Objects, env: &Env<'_>, c: &mut Collected, at: &str) {
    if let V::List(l) = x {
        if let (Some("new"), Some(name), Some(class)) = (l.first().and_then(V::as_str), l.get(1).and_then(V::as_str), l.get(2).and_then(V::as_str)) {
            objects.insert(name.to_owned(), class.to_owned());
        }
        return;
    }
    let Some(name) = x.get("name").and_then(V::as_str) else { return };
    let Some(kind) = objects.get(name).and_then(|class| env.classes.kind(class)) else { return };
    let time = x.get("trans").and_then(|t| t.get("time")).and_then(V::as_int);
    let replay = x.get("replay");
    let file = replay.and_then(|r| r.get("filename")).and_then(V::as_str).filter(|f| !f.is_empty());
    let resolve = |c: &mut Collected, f: &str| c.resolve(env.game, env.index, Table::Sound, f, at);
    match kind {
        // EnvMusicObject.update：replay.state 0 停（淡出 trans.time），1 放（淡入 trans.time），2 放（不淡入）。
        "music" => match replay.and_then(|r| r.get("state")).and_then(V::as_int) {
            Some(0) => {
                out.push("music", []);
                if let (Some(ms), Some(e)) = (time.filter(|t| *t > 0), out.events.last_mut()) {
                    e.insert("fade_ms".to_owned(), ms.into());
                }
            }
            Some(state @ (1 | 2)) => {
                // `play(.filename, .loop, …)`：没写的 loop 是 void，不循环。
                let looping = match replay.and_then(|r| r.get("loop")) {
                    None | Some(V::Null | V::Void) => false,
                    Some(V::Bool(b)) => *b,
                    Some(V::Int(n, _)) => *n != 0,
                    Some(_) => return,
                };
                let Some(id) = file.and_then(|f| resolve(c, f)) else { return };
                c.uses.add(&id, "bgm");
                out.push("music", [("resource", s(id)), ("loop", looping.into())]);
                if let (Some(ms), Some(e)) = (time.filter(|t| *t > 0 && state == 1), out.events.last_mut()) {
                    e.insert("fade_ms".to_owned(), ms.into());
                }
            }
            _ => {}
        },
        // EnvSoundObject.update：没有 replay 的 stop 是停，replay 是放（`play(.filename, .volume, .start, .time)`，`.time` 是淡入）；
        // EnvSoundBuffer.play 给声音缓冲的 loop 总是 0：不循环。
        "sound" => match file {
            Some(f) => {
                let Some(id) = resolve(c, f) else { return };
                out.push("sound", [("channel", s(name)), ("resource", s(id)), ("loop", false.into())]);
                if let (Some(ms), Some(e)) = (replay.and_then(|r| r.get("time")).and_then(V::as_int).filter(|t| *t > 0), out.events.last_mut()) {
                    e.insert("fade_ms".to_owned(), ms.into());
                }
            }
            None if replay.is_none() && x.get("stop").is_some() => out.push("sound", [("channel", s(name))]),
            None => {}
        },
        _ => {}
    }
}

/// 转换 SCN 时用到的。
struct Env<'a> {
    game: &'a Game,
    index: &'a Index,
    classes: &'a Classes,
}

/// `[行号, {data: [[名字, 类, …], …]}, …]` 状态记录里的对象。
fn state_objects(l: &[V], objects: &mut Objects) {
    for d in l.get(1).and_then(|v| v.get("data")).and_then(V::list).unwrap_or_default() {
        if let (Some(name), Some(class)) = (d.at(0).and_then(V::as_str), d.at(1).and_then(V::as_str)) {
            objects.insert(name.to_owned(), class.to_owned());
        }
    }
}

fn scalar(v: &V) -> Option<toml::Value> {
    match v {
        V::Int(n, _) => Some((*n).into()),
        V::Bool(b) => Some((*b).into()),
        V::Float(f) => Some(f64::from(*f).into()),
        V::Double(f) => Some((*f).into()),
        V::Str(t) => Some(s(t.clone())),
        _ => None,
    }
}

/// `preevals` / `postevals` 的一项（KAGEX `world.doEval`）。
fn scn_eval(out: &mut Scene, c: &mut Collected, v: &V, at: &str) {
    match v {
        V::Str(code) => eval(out, c, code, at),
        // kag.doSet：`tf.`、`sf.`、`f.` 开头的直接赋值（值不求值）。
        V::List(l) => match (l.first().and_then(V::as_str), l.get(1).and_then(scalar)) {
            (Some(var), Some(value)) if ["tf.", "sf.", "f."].iter().any(|p| var.len() > p.len() && var.starts_with(p)) => {
                c.vars.insert(var.to_owned());
                out.push("set", [("var", s(var)), ("operator", s("=")), ("value", value), ("source", s(at))]);
            }
            _ => native(out, "doSet", ir::compact(v), at),
        },
        _ => native(out, "doEval", ir::compact(v), at),
    }
}

/// 一份 SCN → 场景。
fn scn_scene(name: &str, source: &str, p: &Psb, env: &Env<'_>, c: &mut Collected) -> Result<Scene> {
    let mut out = Scene { scene: name.to_owned(), source: source.to_owned(), events: Vec::new() };
    // (场景, 正文序号) → 各语言的文字。
    let mut texts: HashMap<(usize, usize), Vec<scn::Entry>> = HashMap::new();
    for e in scn::entries(p)? {
        match e.kind {
            scn::Kind::Title => {
                let key = format!("{name}:{}", e.scene);
                c.strings
                    .entry(lang_key(e.lang))
                    .or_default()
                    .titles
                    .insert(key, scn::markup(&e.text).with_context(|| format!("{name}#scenes[{}].title", e.scene))?);
            }
            scn::Kind::Msg => texts.entry((e.scene, e.index)).or_default().push(e),
            _ => {}
        }
    }
    let scenes = p.get("scenes").and_then(V::list).context(tr!("没有 scenes", "no scenes"))?;
    for (n, sc) in scenes.iter().enumerate() {
        let list = |k: &str| sc.get(k).and_then(V::list).unwrap_or_default();
        let here = |k: &str| format!("{name}#scenes[{n}].{k}");
        if let Some(l) = sc.get("label").and_then(V::as_str).filter(|l| !l.trim_start_matches('*').is_empty()) {
            out.push("label", [("name", s(l.trim_start_matches('*')))]);
        }
        if c.strings.values().any(|t| t.titles.contains_key(&format!("{name}:{n}"))) {
            out.push("title", [("id", s(format!("{name}:{n}")))]);
        }
        for (k, v) in list("preevals").iter().enumerate() {
            scn_eval(&mut out, c, v, &here(&format!("preevals[{k}]")));
        }
        // 场景里面的标签：哪一行 → 名字。
        let mut labels: BTreeMap<usize, Vec<&str>> = BTreeMap::new();
        for (l, at) in sc.get("jumplabels").and_then(V::dict).unwrap_or_default() {
            let line = at
                .as_int()
                .and_then(|x| usize::try_from(x).ok())
                .with_context(|| trf!("{} 的 {l} 不是行号", "{l} in {} is not a line number", here("jumplabels")))?;
            if !l.trim_start_matches('*').is_empty() {
                labels.entry(line).or_default().push(l.trim_start_matches('*'));
            }
        }
        let mut objects: Objects = HashMap::new();
        for (k, l) in list("lines").iter().enumerate() {
            for label in labels.get(&k).into_iter().flatten() {
                out.push("label", [("name", s(*label))]);
            }
            let at = here(&format!("lines[{k}]"));
            match l {
                // 正文编号，从 1 数（kagenvplayer.getText 先减 1）。
                V::Int(t, _) => {
                    let i = usize::try_from(*t - 1).with_context(|| trf!("{at}：正文编号 {t} 不对", "{at}: bad text number {t}"))?;
                    let list = texts.get(&(n, i)).with_context(|| trf!("{at}：没有第 {t} 条正文", "{at}: there is no text {t}"))?;
                    let key = format!("{name}:{n}:{i}");
                    for e in list {
                        c.strings.entry(lang_key(e.lang)).or_default().lines.insert(key.clone(), scn::markup(&e.text).with_context(|| at.clone())?);
                        // 显示名逐句、逐语言记。
                        if let Some(d) = &e.disp {
                            native(&mut out, "disp", format!("{} {d}", lang_key(e.lang)), &at);
                        }
                    }
                    let first = list.first().with_context(|| trf!("{at}：没有正文", "{at}: no text"))?;
                    let speaker = first.speaker.clone().unwrap_or_default();
                    if !speaker.is_empty() {
                        c.speakers.insert(speaker.clone());
                    }
                    let mut ids = Vec::new();
                    for v in &first.voice {
                        if let Some(id) = c.resolve(env.game, env.index, Table::Sound, v, &at) {
                            c.uses.add(&id, "voice");
                            ids.push(id);
                        }
                    }
                    c.lines.push(Line { id: key.clone(), speaker, voices: ids, source: at });
                    out.push("line", [("id", s(key))]);
                }
                V::List(cmd) => match cmd.first() {
                    Some(V::Str(op)) => {
                        let arg =
                            |k: &str| cmd.get(1..).unwrap_or_default().chunks(2).find(|p| p.first().and_then(V::as_str) == Some(k)).and_then(|p| p.get(1));
                        let text = || ir::compact(&V::List(cmd.get(1..).unwrap_or_default().to_vec()));
                        match op.as_str() {
                            "envupdate" => {
                                for x in arg("update").and_then(V::list).unwrap_or_default() {
                                    env_item(&mut out, x, &mut objects, env, c, &at);
                                }
                                native(&mut out, op, text(), &at);
                            }
                            _ => native(&mut out, op, text(), &at),
                        }
                    }
                    // 状态记录（kagenvplayer 存档、跳读用）：只取对象的类。
                    Some(V::Int(..)) => state_objects(cmd, &mut objects),
                    _ => bail!("{}", trf!("{at}：未知行 {}", "{at}: unknown line {}", ir::compact(l))),
                },
                // 看过的图的记号（`cg_名字`，enumAllSFlags 数的系统变量）。
                V::Str(mark) => native(&mut out, "mark", mark.clone(), &at),
                _ => bail!("{}", trf!("{at}：未知行 {}", "{at}: unknown line {}", ir::compact(l))),
            }
        }
        for (k, v) in list("postevals").iter().enumerate() {
            scn_eval(&mut out, c, v, &here(&format!("postevals[{k}]")));
        }
        let goto = |c: &mut Collected, v: &V, at: &str| {
            let part = |k: &str| v.get(k).and_then(V::as_str).unwrap_or_default();
            let scene = c.scene(part("storage"), at);
            target(&scene, part("target"), name)
        };
        let choices = list("selects");
        if !choices.is_empty() {
            let id = format!("{name}:{n}");
            let mut options = Vec::new();
            for (k, v) in choices.iter().enumerate() {
                let key = format!("{id}/{k}");
                let mut o = toml::Table::from_iter([("id".to_owned(), s(key.clone())), ("args".to_owned(), s(ir::compact(v)))]);
                if let Some(t) = v.get("text").and_then(V::as_str) {
                    // world.extractSelect：`@` 开头的是不带框的，显示的是后面的字。
                    c.strings
                        .entry(String::new())
                        .or_default()
                        .choices
                        .insert(key, scn::markup(t.strip_prefix('@').unwrap_or(t)).with_context(|| here(&format!("selects[{k}]")))?);
                }
                if v.get("storage").is_some() || v.get("target").is_some() {
                    o.insert("goto".to_owned(), s(goto(c, v, &here(&format!("selects[{k}]")))));
                }
                for code in ["exp", "eval"].iter().filter_map(|k| v.get(k).and_then(V::as_str)) {
                    c.code(code, &here(&format!("selects[{k}]")));
                }
                // 选中时执行的 `exp`（world.extractSelect 照 KAG 的 link）：全是 `变量 = 常量` 的写成 `set`。
                if let Some(sets) = v.get("exp").and_then(V::as_str).and_then(|e| parser::code(e).ok()).as_deref().and_then(assignments) {
                    let sets = sets.into_iter().map(|(var, value)| {
                        toml::Value::Table(toml::Table::from_iter([("var".to_owned(), s(var)), ("operator".to_owned(), s("=")), ("value".to_owned(), value)]))
                    });
                    o.insert("set".to_owned(), toml::Value::Array(sets.collect()));
                }
                options.push(toml::Value::Table(o));
            }
            out.push("choice", [("id", s(id)), ("options", toml::Value::Array(options))]);
        }
        for (k, v) in list("nexts").iter().enumerate() {
            let at = here(&format!("nexts[{k}]"));
            let str_of = |k: &str| v.get(k).and_then(V::as_str);
            for code in ["eval", "exp", "evalstorage"].iter().filter_map(|k| str_of(k)) {
                c.code(code, &at);
            }
            // `next` 标签：eval 成立（和确认）才执行 exp、跳转；只有 eval 的能写成核心层的条件跳转。
            let jumps = v.get("storage").is_some() || v.get("target").is_some();
            let plain = ["exp", "evalstorage", "confirm"].iter().all(|k| v.get(k).is_none_or(V::is_nil));
            let ev = str_of("eval").filter(|e| !e.is_empty());
            match (v.get("type").and_then(V::as_int), ev) {
                (Some(0), None) if plain && jumps => out.push("goto", [("target", s(goto(c, v, &at)))]),
                (Some(0), Some(code)) if plain && jumps => match condition(c, code, &at) {
                    Some(cond) => out.push("if", [("cond", cond), ("goto", s(goto(c, v, &at)))]),
                    None => native(&mut out, "next", ir::compact(v), &at),
                },
                _ => native(&mut out, "next", ir::compact(v), &at),
            }
        }
    }
    Ok(out)
}

/// 语言的键：0 是原文（写到 manifest 的语言里），别的是 `lang1`……（SCN 里只有下标，没有语言名）。
fn lang_key(lang: usize) -> String {
    if lang == 0 { String::new() } else { format!("lang{lang}") }
}

// ------------------------------------------------------------ KAG

/// 正文层的状态（照 KAG3 `MainWindow.tjs`：`p`、`l` 的 `showPageBreak` / `showLineBreak` 只等点击，不清字；清字的是 `cm`、
/// `ct`、正文层上的 `er`）。
#[derive(Default)]
struct Page {
    /// 上一句以后没有清过正文层：下一句接在后面显示（`append`）。
    shown: bool,
    /// 上一句以后还没有等过点击。
    waiting: bool,
}

/// 字面的字：花括号写两个。
fn literal(out: &mut String, t: &str) {
    for ch in t.chars() {
        match ch {
            '{' => out.push_str("{{"),
            '}' => out.push_str("}}"),
            ch => out.push(ch),
        }
    }
}

/// 换不了的原文：`{native:原文}`（原文里不能有花括号）。
fn native_text(out: &mut String, raw: &str) -> Result<()> {
    ensure!(!raw.contains(['{', '}']), "{}", trf!("{raw} 里有花括号，写不成 {{native:…}}", "{raw} contains braces and cannot be written as {{native:…}}"));
    out.push_str("{native:");
    out.push_str(raw);
    out.push('}');
    Ok(())
}

/// `f.x`、`sf.x`、`tf.x` 这样的变量（`{var:…}` 写它）。
fn var_path(code: &str) -> Option<String> {
    parser::expression(code).ok().as_ref().and_then(variable)
}

/// KAG 正文（[`ks::entries`] 的一条）→ 规范的文字写法。照 KAG3 / KAGEX：
/// - 剧本的行尾不显示（KAGParser 不把行尾当字），换行是标准的 `[r]`；行首的 tab 不算字；注释不显示；`[[` 是 `[`。
/// - 注音：KAGEX 的 `[漢字'かんじ]`（[`ks`] 认的写法，`'` 前面是字、后面是读音），KAG3 的 `[ruby text=…]`（注在后面一个字上）。
/// - 标准的 `[ch text=…]` 是字，`[emb exp=变量]` 是 `{var:…}`。
/// - 别的标签（游戏的宏、带式子参数的、演出）：`{native:原文}`。
fn kag_text(body: &str, world: &World) -> Result<String> {
    let mut out = String::with_capacity(body.len());
    // `[ruby]` 等着注在下一个字上。
    let mut ruby: Option<&str> = None;
    let put = |out: &mut String, ruby: &mut Option<&str>, t: &str| -> Result<()> {
        let mut chars = t.chars();
        if let Some(r) = ruby.take() {
            match chars.next() {
                Some(first) if !matches!(first, '{' | '}' | '|') && !r.contains(['{', '}', '|']) => {
                    out.push_str(&format!("{{r:{first}|{r}}}"));
                }
                Some(first) => bail!("{}", trf!("注音 {r} 注不到 {first} 上", "the ruby {r} cannot go on {first}")),
                None => {
                    *ruby = Some(r);
                    return Ok(());
                }
            }
        }
        literal(out, chars.as_str());
        Ok(())
    };
    for (range, item) in ks::items(body) {
        let raw = body.get(range.clone()).unwrap_or_default();
        match item {
            Item::Comment(_) => {}
            Item::Text(t) => {
                // `[[`、KAGEX 的注音。
                let mut rest = t;
                while let Some(i) = rest.find('[') {
                    put(&mut out, &mut ruby, &rest[..i])?;
                    let tail = &rest[i..];
                    if let Some(after) = tail.strip_prefix("[[") {
                        put(&mut out, &mut ruby, "[")?;
                        rest = after;
                        continue;
                    }
                    let end = tail.find(']').with_context(|| trf!("正文里的 [ 没有闭合：{t}", "unclosed [ in the text: {t}"))?;
                    let inner = &tail[1..end];
                    let (word, reading) = inner.split_once('\'').with_context(|| trf!("正文里的 [{inner}] 不是注音", "[{inner}] in the text is not a ruby"))?;
                    ensure!(
                        ruby.is_none() && !word.is_empty() && !reading.is_empty() && !inner.contains(['{', '}', '|']),
                        "{}",
                        trf!("注音 [{inner}] 写不成 {{r:字|读音}}", "the ruby [{inner}] cannot be written as {{r:text|reading}}")
                    );
                    out.push_str(&format!("{{r:{word}|{reading}}}"));
                    rest = &tail[end + 1..];
                }
                put(&mut out, &mut ruby, rest)?;
            }
            Item::Tag { name, args } => {
                let lower = name.to_lowercase();
                let standard = !world.defines(&lower) && !args.iter().any(|(_, v)| v.starts_with(['&', '%']));
                let one = |k: &str| match args.as_slice() {
                    [(n, v)] if n.eq_ignore_ascii_case(k) => Some(*v),
                    _ => None,
                };
                match lower.as_str() {
                    "r" if standard && args.is_empty() => out.push('\n'),
                    "ruby" if standard && one("text").is_some_and(|t| !t.is_empty()) => ruby = one("text"),
                    "ch" if standard && one("text").is_some() => put(&mut out, &mut ruby, one("text").unwrap_or_default())?,
                    "emb" if standard && one("exp").and_then(var_path).is_some() => {
                        out.push_str(&format!("{{var:{}}}", one("exp").and_then(var_path).unwrap_or_default()));
                    }
                    // 宏的内容只有一个标准的 `[emb exp=变量]`（`[macro name="苗字"][emb exp="sf.苗字"][endmacro]`）。
                    _ if args.is_empty() && world.macro_body(&lower).and_then(|b| emb_only(b, world)).is_some() => {
                        out.push_str(&format!("{{var:{}}}", world.macro_body(&lower).and_then(|b| emb_only(b, world)).unwrap_or_default()));
                    }
                    _ => native_text(&mut out, raw)?,
                }
            }
            Item::Label { .. } | Item::Script(_) => native_text(&mut out, raw)?,
        }
    }
    if let Some(r) = ruby {
        native_text(&mut out, &format!("[ruby text={r:?}]"))?;
    }
    Ok(out)
}

/// 宏的内容只有一个标准的 `[emb exp=变量]`（另外只有空白、注释）：那个变量。
fn emb_only(body: &str, world: &World) -> Option<String> {
    let mut found = None;
    for (_, item) in ks::items(body) {
        match item {
            Item::Comment(_) => {}
            Item::Text(t) if t.trim().is_empty() => {}
            Item::Tag { name, args } if found.is_none() && name.eq_ignore_ascii_case("emb") && !world.defines("emb") => match args.as_slice() {
                [(k, v)] if k.eq_ignore_ascii_case("exp") => found = Some(var_path(v)?),
                _ => return None,
            },
            _ => return None,
        }
    }
    found
}

/// KAG 的说话人显示名（[`ks`] 的条目）：参数的字；`&式子`、宏里写死的变量（`{变量}`）是变量的写 `{var:…}`，别的式子
/// `{native:…}`。
fn name_text(who: &str) -> String {
    let code = who.strip_prefix('&').or_else(|| who.strip_prefix('{').and_then(|x| x.strip_suffix('}')));
    let mut out = String::new();
    match code.map(|c| (c, var_path(c))) {
        Some((_, Some(v))) => out = format!("{{var:{v}}}"),
        Some((c, None)) if !c.contains(['{', '}']) => out = format!("{{native:&{c}}}"),
        _ => literal(&mut out, who),
    }
    out
}

/// 一份 KAG 剧本 → 场景。
#[allow(clippy::too_many_arguments)]
fn kag_scene(g: &Game, name: &str, source: &str, t: &str, index: &Index, c: &mut Collected, world: &World) -> Result<Scene> {
    let mut out = Scene { scene: name.to_owned(), source: source.to_owned(), events: Vec::new() };
    let entries = ks::entries(t, world)?;
    // 正文：位置 → (文字, 说话人)。
    let mut messages: Vec<(std::ops::Range<usize>, String, String)> = Vec::new();
    let mut speaker = String::new();
    for e in entries {
        match (e.kind, e.span) {
            (ks::Kind::Name, _) => speaker = e.text,
            (ks::Kind::Msg, Some(r)) => messages.push((r, e.text, std::mem::take(&mut speaker))),
            (ks::Kind::Msg, None) => speaker.clear(),
            _ => {}
        }
    }
    let mut next = 0;
    let mut macros = 0usize;
    let mut page = Page::default();
    // 在几层 `[if]`、`[ignore]` 里。
    let mut branch = 0usize;
    for (range, item) in ks::items(t) {
        while messages.get(next).is_some_and(|m| m.0.end <= range.start) {
            next += 1;
        }
        // 在一句正文里面：只在开头出一条（中间的标签在正文里原样留着）。
        if let Some((r, body, who)) = messages.get(next).filter(|m| range.start >= m.0.start) {
            if range.start == r.start {
                let key = format!("{name}:{next}");
                let source = format!("{name}#{}", r.start);
                let shown = match kag_text(body, world) {
                    Ok(x) => x,
                    // 规范的写法写不了（标签的原文里有花括号等）：整句原样写成 native，记下来。
                    Err(e) => {
                        c.untext.push((source.clone(), format!("{e:#}")));
                        native(&mut out, "text", body.clone(), &source);
                        continue;
                    }
                };
                c.strings.entry(String::new()).or_default().lines.insert(key.clone(), shown);
                if !who.is_empty() {
                    c.speakers.insert(who.clone());
                    c.strings.entry(String::new()).or_default().names.insert(who.clone(), name_text(who));
                }
                c.lines.push(Line { id: key.clone(), speaker: who.clone(), voices: Vec::new(), source });
                out.push("line", [("id", s(key))]);
                if let Some(e) = out.events.last_mut() {
                    // 上一句以后正文层没有清过：接在后面显示（KAG 的 `p`、`l` 只等点击，清掉的是 `cm`、`ct`、`er`）。
                    if page.shown {
                        e.insert("append".to_owned(), true.into());
                    }
                    if branch > 0 {
                        e.insert("in_if".to_owned(), true.into());
                    }
                }
                page.shown = true;
                page.waiting = true;
            }
            continue;
        }
        let at = format!("{name}#{}", range.start);
        match item {
            Item::Comment(_) => {}
            Item::Text(x) if macros > 0 || x.trim().is_empty() => {}
            // 不是正文的字（选项的字、给脚本读的行）：原样留着。
            Item::Text(x) => native(&mut out, "text", x.to_owned(), &at),
            // 名字是空的标号（只有 `*`）跳不到：原样留着。
            Item::Label { name: l, .. } if l.trim_start_matches('*').is_empty() => native(&mut out, "label", l.to_owned(), &at),
            Item::Label { name: l, title } => {
                out.push("label", [("name", s(l.trim_start_matches('*')))]);
                if let Some(x) = title.filter(|x| !x.is_empty()) {
                    let id = format!("{name}:{}", l.trim_start_matches('*'));
                    let mut escaped = String::with_capacity(x.len());
                    literal(&mut escaped, x);
                    c.strings.entry(String::new()).or_default().titles.insert(id.clone(), escaped);
                    out.push("title", [("id", s(id))]);
                }
            }
            Item::Script(code) => {
                if macros == 0 {
                    c.code(code, &at);
                }
                native(&mut out, "iscript", code.to_owned(), &at);
            }
            Item::Tag { name: tag, args } => {
                let lower = tag.to_lowercase();
                // 宏的定义：内容在 IR 里，用到的地方才是流程。
                match lower.as_str() {
                    "macro" => macros += 1,
                    "endmacro" => {
                        macros = macros.saturating_sub(1);
                        continue;
                    }
                    _ => {}
                }
                if macros > 0 {
                    continue;
                }
                match lower.as_str() {
                    "if" | "ignore" => branch += 1,
                    "endif" | "endignore" => branch = branch.saturating_sub(1),
                    _ => {}
                }
                kag_tag(&mut out, g, name, &lower, &args, index, c, &at, branch > 0, world, &mut page)?;
            }
        }
    }
    Ok(out)
}

/// 标签参数当开关用（`elm.x === void ? 默认 : +elm.x`）：没写的是默认，整数是“不是 0”；别的写法（TJS 把字串转成数的规则
/// 没核实）是 None，不写核心事件。
fn flag(v: Option<&str>, default: bool) -> Option<bool> {
    match v {
        None => Some(default),
        Some(t) => t.trim().parse::<i64>().ok().map(|n| n != 0),
    }
}

/// 一个标签：游戏没有改写的 KAG 标准标签写成核心事件（另留 `native`）。
#[allow(clippy::too_many_arguments)]
fn kag_tag(
    out: &mut Scene, g: &Game, scene: &str, tag: &str, args: &[(&str, &str)], index: &Index, c: &mut Collected, at: &str, in_if: bool, world: &World,
    page: &mut Page,
) -> Result<()> {
    let get = |k: &str| args.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|x| x.1);
    let text = || args.iter().map(|(k, v)| if v.is_empty() { (*k).to_owned() } else { format!("{k}={v:?}") }).collect::<Vec<_>>().join(" ");
    for k in ["exp", "cond"] {
        if let Some(code) = get(k).filter(|v| !v.is_empty()) {
            c.code(code, at);
        }
    }
    // 参数里的 `&式子`、`%参数` 是算出来的。
    let computed = args.iter().any(|(_, v)| v.starts_with(['&', '%']));
    let standard = !world.defines(tag) && !computed;
    let cond = get("cond");
    let plain = standard && cond.is_none() && !in_if;
    let only = |keys: &[&str]| args.iter().all(|(k, _)| keys.iter().any(|x| x.eq_ignore_ascii_case(k)));
    let ms = |k: &str| get(k).and_then(|t| t.parse::<i64>().ok());
    let storage = get("storage").unwrap_or_default();
    let before = out.events.len();
    let mut covered = false;
    let goto = |c: &mut Collected| {
        let found = c.scene(storage, at);
        s(target(&found, get("target").unwrap_or_default(), scene))
    };
    match tag {
        "jump" if plain && only(&["storage", "target"]) => out.push("goto", [("target", goto(c))]),
        "jump" if standard && !in_if && only(&["storage", "target", "cond"]) => {
            if let Some(cond) = cond.and_then(|x| condition(c, x, at)) {
                out.push("if", [("cond", cond), ("goto", goto(c))]);
            }
        }
        "call" if plain && only(&["storage", "target"]) => out.push("call", [("target", goto(c))]),
        "return" if plain && args.is_empty() => out.push("return", []),
        "s" if plain && args.is_empty() => out.push("end", []),
        // 等点击：刚显示过的一句已经等了（line 本身等点击），不另写。
        "l" | "p" if plain && args.is_empty() && page.waiting => covered = true,
        "l" | "p" if plain && args.is_empty() => out.push("wait", [("until", s("click"))]),
        "wait" if plain && only(&["time"]) => {
            if let Some(ms) = ms("time") {
                out.push("wait", [("ms", ms.into())]);
            }
        }
        "eval" if plain && only(&["exp"]) => {
            if let Some((var, value)) = get("exp").and_then(|e| c.code(e, at)).as_deref().and_then(assignment) {
                out.push("set", [("var", s(var)), ("operator", s("=")), ("value", value), ("source", s(at))]);
            }
        }
        // KAG3 的 BGM 标签：`bgm.tjs` 的 `loop = elm.loop === void ? true : +elm.loop`；fadeinbgm、xchgbgm 的 time 是淡入。
        "playbgm" | "fadeinbgm" | "xchgbgm" if plain && flag(get("loop"), true).is_some() => {
            if let Some(id) = c.resolve(g, index, Table::Sound, storage, at) {
                c.uses.add(&id, "bgm");
                out.push("music", [("resource", s(id)), ("loop", flag(get("loop"), true).unwrap_or(true).into())]);
                if let (Some(ms), Some(e), true) = (ms("time"), out.events.last_mut(), tag != "playbgm") {
                    e.insert("fade_ms".to_owned(), ms.into());
                }
            }
        }
        "stopbgm" if plain => out.push("music", []),
        "fadeoutbgm" if plain => {
            out.push("music", []);
            if let (Some(ms), Some(e)) = (ms("time"), out.events.last_mut()) {
                e.insert("fade_ms".to_owned(), ms.into());
            }
        }
        // 效果音：buf 默认 0；`se.tjs` 的 `loop = elm.loop === void ? false : +elm.loop`。
        "playse" | "fadeinse" if plain && flag(get("loop"), false).is_some() => {
            if let Some(id) = c.resolve(g, index, Table::Sound, storage, at) {
                out.push("sound", [("channel", s(get("buf").unwrap_or("0"))), ("resource", s(id)), ("loop", flag(get("loop"), false).unwrap_or(false).into())]);
                if let (Some(ms), Some(e), true) = (ms("time"), out.events.last_mut(), tag == "fadeinse") {
                    e.insert("fade_ms".to_owned(), ms.into());
                }
            }
        }
        "stopse" if plain => out.push("sound", [("channel", s(get("buf").unwrap_or("0")))]),
        "fadeoutse" if plain => {
            out.push("sound", [("channel", s(get("buf").unwrap_or("0")))]);
            if let (Some(ms), Some(e)) = (ms("time"), out.events.last_mut()) {
                e.insert("fade_ms".to_owned(), ms.into());
            }
        }
        "playvideo" if plain => {
            if let Some(id) = c.resolve(g, index, Table::Movie, storage, at) {
                out.push("movie", [("resource", s(id))]);
            }
        }
        _ => {}
    }
    native(out, tag, text(), at);
    // 效果已经由核心事件（这里写的，或前面的 line）表达了。
    if (covered || out.events.len() > before + 1)
        && let Some(e) = out.events.last_mut()
    {
        e.insert("core".to_owned(), true.into());
    }
    let shows = world.shows(tag, args)?;
    if shows.stops {
        page.waiting = false;
    }
    if shows.clears {
        page.shown = false;
    }
    Ok(())
}

// ------------------------------------------------------------ 资源

/// 一个成员准备好的资源。
struct Ready {
    resource: Resource,
    data: Vec<u8>,
}

fn size_of(b: &[u8]) -> (Option<u32>, Option<u32>) {
    images::size(b).map_or((None, None), |(w, h)| (Some(w), Some(h)))
}

/// 一张图 → PNG 资源。不导出资源时不解码。
fn image_resource(mut r: Resource, b: Vec<u8>, full: bool) -> Result<Ready> {
    (r.width, r.height) = size_of(&b);
    r.path = format!("{}.png", r.id);
    r.format = "png".into();
    let data = if !full || images::detect(&b) == Some(images::Format::Png) { b } else { images::to_png(&images::decode(&b)?)? };
    Ok(Ready { resource: r, data })
}

fn raw_resource(mut r: Resource, name: &str, b: Vec<u8>) -> Ready {
    let ext = ext_of(name);
    // 没有扩展名的（Hxv4 封包里没认出名字的成员是哈希）不加点。
    r.path = if ext.is_empty() { r.id.clone() } else { format!("{}.{ext}", r.id) };
    r.format = ext;
    Ready { resource: r, data: b }
}

/// 一个成员处理的结果。
enum Done {
    Resources(Vec<Ready>),
    /// SCN 剧本（按内容认的）。
    Scn,
}

/// 引擎 exe 版本资源的语言 → 语言标记。
fn lang_of(id: u32) -> Result<&'static str> {
    Ok(match (id & 0x3FF, id) {
        (0x11, _) => "ja",
        (0x12, _) => "ko",
        (0x04, 0x0404 | 0x0C04 | 0x1404) => "zh-Hant",
        (0x04, _) => "zh-Hans",
        (0x09, _) => "en",
        _ => bail!("{}", trf!("未知的 exe 语言 0x{id:04X}", "unknown exe language 0x{id:04X}")),
    })
}

/// 原文的语言：游戏目录里引擎 exe 的版本资源（RT_VERSION）的语言，要有而且一致。引擎 exe 是版本资源的 InternalName
/// 是引擎自己的 `tvp2/win32` 的（吉里吉里 2、Z 都是；加了壳、改了名字的也留着它，样本里配套的工具都不是）。
///
/// 定不了（没有这样的 exe、几个不一样）时用 `given`（`--lang`）；定得了又给了不一样的报错。
fn source_lang(root: &Path, given: Option<&str>) -> Result<String> {
    let found = exe_lang(root);
    match (found, given) {
        (Ok(l), Some(g)) if l != g => {
            bail!("{}", trf!("--lang {g} 和引擎 exe 的语言 {l} 不一样", "--lang {g} differs from the engine executable's language {l}"))
        }
        (Ok(l), _) => Ok(l.to_owned()),
        (Err(_), Some(g)) => Ok(g.to_owned()),
        (Err(e), None) => Err(e.context(tr!("用 --lang 指定原文的语言", "give the source language with --lang"))),
    }
}

fn exe_lang(root: &Path) -> Result<&'static str> {
    const RT_VERSION: u32 = 16;
    let mark: Vec<u8> = "tvp2/win32\0".encode_utf16().flat_map(u16::to_le_bytes).collect();
    let mut langs: BTreeMap<&'static str, Vec<String>> = BTreeMap::new();
    for e in std::fs::read_dir(root).with_context(|| root.display().to_string())? {
        let p = e?.path();
        if !p.is_file() || ext_of(&file_name(&p)) != "exe" {
            continue;
        }
        let Some(b) = crate::pe::read_pe(&p)? else { continue };
        let Some(pe) = crate::pe::Image::parse(&b) else { continue };
        for (lang, data) in pe.resource_languages(RT_VERSION, 1) {
            if data.windows(mark.len()).any(|w| w == mark) {
                langs.entry(lang_of(lang).with_context(|| file_name(&p))?).or_default().push(file_name(&p));
            }
        }
    }
    let list: Vec<_> = langs.into_iter().collect();
    match list.as_slice() {
        [(lang, _)] => Ok(lang),
        [] => bail!(
            "{}",
            tr!(
                "游戏目录里没有带版本资源的引擎 exe（InternalName 是 tvp2/win32），不知道原文是什么语言",
                "no engine exe with a version resource (InternalName tvp2/win32) in the game directory, so the source language is unknown"
            )
        ),
        many => bail!(
            "{}",
            trf!(
                "几个引擎 exe 的语言不同：{}",
                "the engine executables have different languages: {}",
                many.iter().map(|(l, f)| format!("{l}（{}）", f.join("、"))).collect::<Vec<_>>().join("；")
            )
        ),
    }
}

/// 屏幕大小、标题：`Config.tjs` 顶层或 `KAGWindow_config` 里的 `scWidth = 数;`、`scHeight = 数;`、`System.title = "…";`
/// （KAG 的 Config.tjs 的写法）。
fn config(list: &[Stmt]) -> Result<(u32, u32, Option<Expr>)> {
    let mut found: HashMap<&str, Vec<&Expr>> = HashMap::new();
    // KAG3 的 Config.tjs 把窗口的设定写在 `function KAGWindow_config()` 里（MainWindow.tjs 在窗口里调用它）。
    let window = list.iter().find_map(|s| match s {
        Stmt::Function(f) if f.name.as_deref() == Some("KAGWindow_config") => Some(f.body.as_slice()),
        _ => None,
    });
    for st in list.iter().chain(window.unwrap_or_default()) {
        let Stmt::Expr(Expr::Assign(None, l, r)) = st else { continue };
        let key = match l.as_ref() {
            Expr::Symbol(n) if n == "scWidth" || n == "scHeight" => n.as_str(),
            Expr::Member(o, n) if n == "title" && matches!(o.as_ref(), Expr::Symbol(x) if x == "System") => "System.title",
            _ => continue,
        };
        found.entry(key).or_default().push(r);
    }
    let one = |k: &str| -> Result<Option<&Expr>> {
        match found.get(k).map(Vec::as_slice) {
            None => Ok(None),
            Some([e]) => Ok(Some(*e)),
            Some(_) => bail!("{}", trf!("Config.tjs 里 {k} 赋值了几次", "{k} is assigned several times in Config.tjs")),
        }
    };
    let size = |k: &str| -> Result<u32> {
        match one(k)? {
            Some(Expr::Const(T::Int(n))) => Ok(u32::try_from(*n)?),
            Some(_) => bail!("{}", trf!("Config.tjs 里的 {k} 不是整数常量", "{k} in Config.tjs is not an integer constant")),
            None => bail!("{}", trf!("Config.tjs 里没有 {k}", "Config.tjs has no {k}")),
        }
    };
    // 标题：常量，或启动脚本里写死的全局变量（`global.appTitle`，见 [`Startup`]）；别的式子、没有的是空的。
    let title = one("System.title")?.cloned();
    Ok((size("scWidth")?, size("scHeight")?, title))
}

/// 常量的字串参数。
fn str_args(a: &crate::tjs::ast::Args) -> Option<Vec<String>> {
    use crate::tjs::ast::{Arg, Args};
    let Args::List(l) = a else { return None };
    l.iter()
        .map(|x| match x {
            Arg::Plain(Some(Expr::Const(T::Str(s)))) => Some(s.clone()),
            _ => None,
        })
        .collect()
}

/// 启动时执行的脚本里看到的（[`startup_scenarios`]）。
#[derive(Default)]
struct Startup {
    /// `kag.process` 的 (剧本, 标签)，按执行的先后。
    process: Vec<(String, String)>,
    /// 写死成字串常量的全局变量：`var x = "…"`、`x = "…"`、`global.x = "…"`、`with (global) { .x = "…" }` → 各次的值。
    strings: HashMap<String, Vec<String>>,
    /// 赋过值的全局变量（不管值是什么）。
    assigned: BTreeSet<String>,
    /// `System.title = 式子`，按执行的先后；带着它所在的 `if (typeof global.x != "undefined")` 的 x。
    titles: Vec<(Expr, Option<String>)>,
    /// 看过的脚本（小写）。
    seen: BTreeSet<String>,
}

/// `typeof global.x != "undefined"`（或 `typeof x`）的 x。
fn defined_check(e: &Expr) -> Option<String> {
    let Expr::Binary(Binary::Ne | Binary::DiscNe, a, b) = e else { return None };
    let (Expr::Unary(Unary::Typeof, x), Expr::Const(T::Str(u))) = (a.as_ref(), b.as_ref()) else { return None };
    (u == "undefined").then(|| global_name(x)).flatten()
}

impl Startup {
    /// 执行一份脚本：照次序看每一句，遇到执行别的脚本（`Scripts.execStorage`、KAGEX 的 `KAGLoadScript`）就先看那一份。
    /// 没有的脚本里不会有什么（引擎执行它会出错，游戏是先查 `isExistentStorage` 再执行的）。
    fn run(&mut self, g: &Game, name: &str) -> Result<()> {
        if !self.seen.insert(name.to_lowercase()) {
            return Ok(());
        }
        let Some(list) = tjs(g, name, false)? else {
            ensure!(name != "startup.tjs", "{}", tr!("游戏里没有 startup.tjs", "the game has no startup.tjs"));
            return Ok(());
        };
        for st in &list {
            self.stmt(g, st, None, false)?;
        }
        Ok(())
    }

    /// 顶层的一句（不进函数、类）。`guard`：在 `if (typeof global.x != "undefined")` 里；`other`：在别的条件、循环里。
    fn stmt(&mut self, g: &Game, st: &Stmt, guard: Option<&str>, other: bool) -> Result<()> {
        match st {
            Stmt::Var(list) => {
                for (n, e) in list {
                    self.assign(n, e.as_ref());
                }
            }
            Stmt::Expr(e) => self.expr(g, e, guard, other)?,
            Stmt::Block(list) => {
                for s in list {
                    self.stmt(g, s, guard, other)?;
                }
            }
            Stmt::If(c, a, b) => {
                let check = defined_check(c);
                match (&check, guard, other) {
                    (Some(x), None, false) => self.stmt(g, a, Some(x), false)?,
                    _ => self.stmt(g, a, guard, true)?,
                }
                if let Some(b) = b {
                    self.stmt(g, b, guard, true)?;
                }
            }
            Stmt::Try(a, _, _) => self.stmt(g, a, guard, other)?,
            Stmt::With(o, body) if self.is_global(o) => {
                body.each(&mut |e| {
                    if let Expr::Assign(None, l, r) = e
                        && let Expr::WithMember(n) = l.as_ref()
                    {
                        self.assign(n, Some(r));
                    }
                });
            }
            Stmt::While(_, b) | Stmt::DoWhile(b, _) | Stmt::For(.., b) | Stmt::With(_, b) => self.stmt(g, b, guard, true)?,
            _ => {}
        }
        Ok(())
    }

    fn assign(&mut self, n: &str, e: Option<&Expr>) {
        self.assigned.insert(n.to_owned());
        if let Some(Expr::Const(T::Str(v))) = e {
            self.strings.entry(n.to_owned()).or_default().push(v.clone());
        }
    }

    /// `with` 的对象是全局：`global`，或 `typeof global.x == "Object" ? global.x : global` 而启动脚本里没给 x 赋过值。
    fn is_global(&self, o: &Expr) -> bool {
        match o {
            Expr::Global => true,
            Expr::Cond(c, _, b) if matches!(b.as_ref(), Expr::Global) => match c.as_ref() {
                Expr::Binary(Binary::Eq | Binary::DiscEq, t, k) => match (t.as_ref(), k.as_ref()) {
                    (Expr::Unary(Unary::Typeof, x), Expr::Const(T::Str(_))) => global_name(x).is_some_and(|x| !self.assigned.contains(&x)),
                    _ => false,
                },
                _ => false,
            },
            _ => false,
        }
    }

    fn expr(&mut self, g: &Game, e: &Expr, guard: Option<&str>, other: bool) -> Result<()> {
        if let Expr::Assign(None, l, r) = e {
            match l.as_ref() {
                Expr::Member(o, m) if m == "title" && matches!(o.as_ref(), Expr::Symbol(s) if s == "System") => {
                    if !other {
                        self.titles.push((r.as_ref().clone(), guard.map(str::to_owned)));
                    }
                }
                l => {
                    if let Some(n) = global_name(l) {
                        self.assign(&n, Some(r));
                    }
                }
            }
        }
        let mut run = Vec::new();
        e.each(&mut |x| {
            let Expr::Call(f, a) = x else { return };
            let args = str_args(a);
            match (f.as_ref(), args.as_deref()) {
                (Expr::Symbol(f), Some([file, ..])) if f == "KAGLoadScript" => run.push(file.clone()),
                (Expr::Member(o, m), args) => match (o.as_ref(), m.as_str(), args) {
                    (Expr::Symbol(o), "execStorage", Some([file, ..])) if o == "Scripts" => run.push(file.clone()),
                    (Expr::Symbol(o), "process", Some([file])) if o == "kag" => self.process.push((file.clone(), String::new())),
                    (Expr::Symbol(o), "process", Some([file, label])) if o == "kag" => self.process.push((file.clone(), label.clone())),
                    _ => {}
                },
                _ => {}
            }
        });
        for file in run {
            self.run(g, &file)?;
        }
        Ok(())
    }

    /// 只赋过一种字串的全局变量。
    fn string(&self, name: &str) -> Option<&String> {
        let mut values: Vec<&String> = self.strings.get(name).into_iter().flatten().collect();
        values.dedup();
        match values.as_slice() {
            [one] => Some(*one),
            _ => None,
        }
    }

    /// 标题：最后执行的 `System.title = …`（不在条件里的，或在 `typeof` 检查里、检查的变量有值的；命令行参数等别的条件下的不算）。
    /// 值是常量或只赋过一种字串的全局变量；算出来的报错。
    fn title(&self) -> Result<String> {
        let last = self.titles.iter().rev().find(|(_, guard)| guard.as_deref().is_none_or(|x| self.string(x).is_some()));
        let Some((e, _)) = last else {
            bail!("{}", tr!("启动脚本里没有给 System.title 赋值，不知道游戏的标题", "the startup scripts never set System.title, so the game title is unknown"))
        };
        if let Expr::Const(T::Str(t)) = e {
            return Ok(t.clone());
        }
        let show = || crate::tjs::print::expression(e);
        let name = global_name(e).with_context(|| trf!("System.title 是算出来的：{}", "System.title is computed: {}", show()))?;
        self.string(&name).cloned().with_context(|| {
            trf!("System.title = {}：启动脚本里没有给它写死一种字串", "System.title = {}: the startup scripts give it no single constant string", show())
        })
    }
}

/// `x`、`global.x` 的名字。
fn global_name(e: &Expr) -> Option<String> {
    match e {
        Expr::Symbol(n) => Some(n.clone()),
        Expr::Member(o, n) if matches!(o.as_ref(), Expr::Global) => Some(n.clone()),
        _ => None,
    }
}

/// 启动时执行的：照引擎从 `startup.tjs` 执行起，跟着顶层（不进函数、类）执行别的脚本的地方走，记下 `kag.process("剧本"[, "标签"])`
/// （KAG3 的 `system/Initialize.tjs` 最后 `kag.process("first.ks")`）、`System.title` 的赋值和写死的全局字串。
fn startup_scenarios(g: &Game) -> Result<Startup> {
    let mut out = Startup::default();
    out.run(g, "startup.tjs")?;
    Ok(out)
}

/// 起始场景：启动脚本的 `kag.process`（[`startup_scenarios`]）只有一个、指着剧本的开头时就是它；定不了的要 `--entry`，
/// 给了又和游戏的不一样的报错。
fn entry(found: &[(String, String)], c: &mut Collected, given: Option<&str>) -> Result<String> {
    let scenes: Vec<String> = found.iter().filter(|(_, l)| l.is_empty()).map(|(f, _)| c.scene(f, "startup.tjs")).collect();
    match (found, scenes.as_slice(), given) {
        ([_], [one], Some(g)) if !g.eq_ignore_ascii_case(one) => {
            bail!("{}", trf!("--entry {g} 和游戏启动时的剧本 {one} 不一样", "--entry {g} differs from the scenario the game starts with, {one}"))
        }
        ([_], [one], _) => Ok(one.clone()),
        (_, _, Some(g)) => Ok(g.to_owned()),
        _ => bail!(
            "{}",
            trf!(
                "启动脚本里开始的剧本定不了（kag.process：{}），用 --entry 指定起始场景",
                "the scenario the game starts with cannot be determined from the startup scripts (kag.process: {}); give the starting scene with --entry",
                if found.is_empty() { tr!("没有", "none").to_owned() } else { found.iter().map(|(f, l)| format!("{f} {l}")).collect::<Vec<_>>().join("、") }
            )
        ),
    }
}

/// 导出整个数据包；返回一行总结。
pub fn export(g: &Game, out: &Path, options: &PortOptions, task: &Task) -> Result<String> {
    let mut w = PortWriter::new(out, "krkr", &file_name(&g.root), options.clone());
    let lang = source_lang(&g.root, options.language.as_deref())?;
    let lang = lang.as_str();
    let mut starts = startup_scenarios(g)?;
    let config_tjs =
        tjs(g, "Config.tjs", false)?.context(tr!("游戏里没有 Config.tjs，屏幕大小不知道", "the game has no Config.tjs, so the screen size is unknown"))?;
    let (width, height, title) = config(&config_tjs)?;
    w.manifest.screen = port::Screen { width, height };
    // 启动脚本里没执行到 Config.tjs 的（框架别处执行它）：用 Config.tjs 里的。
    if starts.titles.is_empty()
        && let Some(t) = title
    {
        starts.titles.push((t, None));
    }
    w.manifest.source.title = starts.title()?;

    let mut index = Index::default();
    let mut col = Collected::default();
    let members: Vec<(usize, usize)> = g.members().into_values().collect();
    let name_of = |&(a, i): &(usize, usize)| g.archives.get(a).and_then(|x| x.entries.get(i)).map(|e| e.name.clone()).unwrap_or_default();
    // 没有签名的文本按名字认（引擎当文本读的扩展名）。
    let detect = |m: &(usize, usize)| -> Result<Kind> {
        let a = g.archive(m.0)?;
        Ok(ops::detect_member(&a.entry(m.1)?.name, &a.head(m.1, 64)?))
    };
    let kinds: Vec<Option<Kind>> = members.par_iter().map(|m| task.each(name_of(m), || detect(m))).collect::<Result<_, _>>()?;
    let members: Vec<((usize, usize), Kind)> = members.into_iter().zip(kinds).filter_map(|(m, k)| Some((m, k?))).collect();

    // 资源（共用一份 compose::Cache 避免重复解析同一 PSB/图层表）。
    let cache = Cache::default();
    let mut list: Vec<&((usize, usize), Kind)> = Vec::new();
    for x in &members {
        let (m, k) = x;
        let keep = match k {
            Kind::Image(_) | Kind::Ogg | Kind::Opus | Kind::Wav | Kind::Audio | Kind::Video | Kind::Amv | Kind::Psb => true,
            Kind::Text => ext_of(&name_of(m)) == "dref" || sheet::is_table(g, m.0, m.1)?,
            // 数据包：是图层表的才是图（界面的布局等别的数据包是数据，在 ext 里）。
            // 读不了的照样当图，下面拼的时候报这一项。
            Kind::DataPack => sheet::open(g, &cache, m.0, m.1).map_or(true, |s| s.is_some()),
            Kind::Other => ext_of(&name_of(m)) == "l2d",
            Kind::Tjs2 | Kind::Font => false,
        };
        if keep {
            list.push(x);
        }
    }
    // 认不出内容的成员：不导出，列在 ext 里。
    let unknown: Vec<toml::Value> = members.iter().filter(|(m, k)| *k == Kind::Other && ext_of(&name_of(m)) != "l2d").map(|(m, _)| s(name_of(m))).collect();
    // 同名的：图片、合成的图占短的 id，装图片的 PSB 让开。
    list.sort_by_key(|(_, k)| match k {
        Kind::Text | Kind::DataPack => 1,
        Kind::Psb => 2,
        _ => 0,
    });
    task.stage(tr!("资源", "Resources"), list.len() as u64);
    let size = |m: &(usize, usize)| g.archives.get(m.0).and_then(|a| a.entries.get(m.1)).map_or(0, |e| e.size);
    let scns: Mutex<Vec<(usize, usize)>> = Mutex::new(Vec::new());
    let mut left = list.as_slice();
    while !left.is_empty() {
        // 一批的总大小有限（影片一次一个）。
        let mut sum = 0;
        let n = left
            .iter()
            .take(BATCH)
            .take_while(|(m, _)| {
                let first = sum == 0;
                sum += size(m).max(1);
                first || sum <= BATCH_BYTES
            })
            .count();
        let (chunk, rest) = left.split_at(n.max(1));
        left = rest;
        task.check()?;
        // id 按次序定，解码并行。
        let mut planned = Vec::new();
        for (m, k) in chunk {
            let name = name_of(m);
            let ns = namespace(g, m.0, &name);
            let id = match index.id(&ns, leaf(&name), &ext_of(&name)) {
                Ok(id) => id,
                Err(e) => {
                    task.item_failed(&name, &e)?;
                    continue;
                }
            };
            let path = g.archives.get(m.0).map(|a| g.rel(&a.path)).unwrap_or_default();
            let r = Resource { id, source: format!("{path}:{name}"), kind: kind_of(*k).into(), ..Default::default() };
            planned.push((*m, *k, name, r));
        }
        let ready: Vec<Option<Done>> = planned
            .par_iter()
            .map(|(m, k, name, r)| {
                let done = task.each(name, || -> Result<Done> {
                    // 不写资源时只看开头（图片的大小）。
                    let arc = g.archive(m.0)?;
                    let whole = options.resources || matches!(k, Kind::Psb | Kind::Text | Kind::DataPack | Kind::Other);
                    let b = if whole { arc.read(m.1)? } else { arc.head(m.1, 4096)? };
                    Ok(Done::Resources(match k {
                        Kind::Image(_) => vec![image_resource(r.clone(), b, options.resources)?],
                        Kind::Text | Kind::DataPack => {
                            let plan = compose::plan(g, &cache, m.0, m.1)?.with_context(|| trf!("{name} 拼不成图", "{name} cannot be composed"))?;
                            let png = if options.resources { images::to_png(&compose::render(g, &cache, &plan)?)? } else { b };
                            let mut r = r.clone();
                            (r.width, r.height) = (Some(plan.width), Some(plan.height));
                            r.path = format!("{}.png", r.id);
                            r.format = "png".into();
                            vec![Ready { resource: r, data: png }]
                        }
                        Kind::Other => package_resources(r, name, b, options.resources)?,
                        Kind::Psb => {
                            let p = g.parse_psb(&b)?;
                            if scn::is_scn(&p) {
                                scns.lock().map_err(|_| anyhow::anyhow!("{}", tr!("内部互斥锁已损坏", "internal mutex poisoned")))?.push(*m);
                                return Ok(Done::Scn);
                            }
                            ensure!(ext_of(name) != "scn", "{}", trf!("{name} 叫 .scn，内容不是 SCN 剧本", "{name} is named .scn but is not an SCN script"));
                            psb_resources(r, name, b, p, options.resources)?
                        }
                        _ => vec![raw_resource(r.clone(), name, b)],
                    }))
                });
                task.advance(1);
                done
            })
            .collect::<Result<_, _>>()?;
        for ((m, k, _, r), done) in planned.into_iter().zip(ready) {
            let Some(Done::Resources(list)) = done else { continue };
            let table = match k {
                Kind::Ogg | Kind::Opus | Kind::Wav | Kind::Audio => Some(Table::Sound),
                Kind::Video | Kind::Amv => Some(Table::Movie),
                _ if list.iter().any(|x| x.resource.id == r.id && x.resource.format == "png") => Some(Table::Image),
                _ => None,
            };
            if let Some(t) = table {
                index.add(g, m, &r.id, t);
            }
            for x in list {
                let item = x.resource.source.clone();
                if let Err(e) = w.resource(x.resource, &x.data) {
                    task.item_failed(&item, &e)?;
                }
            }
        }
    }
    let scns: BTreeSet<(usize, usize)> =
        scns.into_inner().map_err(|_| anyhow::anyhow!("{}", tr!("内部互斥锁已损坏", "internal mutex poisoned")))?.into_iter().collect();
    task.end_quiet();

    // 立绘的组合。
    let people = characters(g, &cache, &members, &mut index, task)?;
    w.characters = people;
    for p in w.characters.iter().flat_map(|c| &c.layouts).flat_map(|l| &l.parts) {
        col.uses.add(&p.resource, "sprite-part");
    }

    // KAGEX 的类（有 SCN 剧本才要）。
    let classes = if scns.is_empty() {
        Classes::default()
    } else {
        let code = tjs(g, "envinit.tjs", true)?
            .context(tr!("有 SCN 剧本，但没有 envinit.tjs（KAGEX 的类定义）", "there are SCN scripts but no envinit.tjs (KAGEX class definitions)"))?;
        classes(&code).context("envinit.tjs")?
    };

    // 剧本、IR。
    let scripts: Vec<&((usize, usize), Kind)> = members
        .iter()
        .filter(|(m, k)| match k {
            Kind::Tjs2 | Kind::Text | Kind::DataPack => true,
            Kind::Psb => scns.contains(m),
            _ => false,
        })
        .collect();
    task.stage(tr!("剧本和文本", "Scenarios and text"), scripts.len() as u64);
    let mut table = Vec::new();
    // 场景 id 不分大小写不能重；跳转按剧本名找。
    let mut scene_ids: HashMap<String, String> = HashMap::new();
    for (m, k) in &scripts {
        let name = name_of(m);
        if *k == Kind::Psb || (*k == Kind::Text && ext_of(&name) == "ks") {
            let id = scene_id(&name);
            if let Some(other) = scene_ids.insert(id.to_lowercase(), name.clone()) {
                bail!("{}", trf!("场景 id {id} 和 {other} 的重了（不分大小写）", "scene id {id} clashes with {other} (case-insensitive)"));
            }
            col.scenes.entry(scene_name(&name).to_lowercase()).or_default().push(id);
        }
    }
    let env = Env { game: g, index: &index, classes: &classes };
    // 有没闭合的 [ 的 .ks：KAG 读不了，不当剧本。
    let mut unclosed: Vec<String> = Vec::new();
    for (m, k) in scripts {
        task.check()?;
        let name = name_of(m);
        let done = task.each(&name, || -> Result<&'static str> {
            let arc = g.archive(m.0)?;
            let bytes = arc.read(m.1)?;
            let source = format!("{}:{name}", g.rel(&arc.path));
            let is_scene = *k == Kind::Psb || (*k == Kind::Text && ext_of(&name) == "ks");
            match k {
                Kind::Tjs2 => {
                    if options.ir {
                        w.ir(&name, &ir::tjs2(&bytes)?)?;
                    }
                    Ok("tjs2")
                }
                Kind::Psb => {
                    let p = g.parse_psb(&bytes)?;
                    w.scene(&scn_scene(&scene_id(&name), &source, &p, &env, &mut col)?)?;
                    if options.ir {
                        w.ir(&name, &ir::scn(&p)?)?;
                    }
                    w.ext_file(&format!("scn/{name}"), &bytes)?;
                    Ok("scn")
                }
                _ => {
                    let t = ops::to_text_named(&name, &bytes, g.encoding)?.0;
                    if let Some(row) = ks::unclosed(&t).filter(|_| is_scene) {
                        // KAGParser 读不了：不是剧本（给脚本读的数据），不写场景，原文在 ext 里。
                        unclosed.push(trf!("{name}，第 {row} 行", "{name}, line {row}"));
                        w.ext_file(&format!("text/{name}"), t.as_bytes())?;
                        return Ok("data");
                    }
                    if is_scene {
                        let world = g.world()?;
                        w.scene(&kag_scene(g, &scene_id(&name), &source, &t, &index, &mut col, &world)?)?;
                        if options.ir {
                            w.ir(&name, &ir::kag(&t, &world))?;
                        }
                    }
                    w.ext_file(&format!("text/{name}"), t.as_bytes())?;
                    Ok("text")
                }
            }
        })?;
        if let Some(format) = done {
            table.push(toml::Value::Table(toml::Table::from_iter([("name".to_owned(), s(name)), ("format".to_owned(), s(format))])));
        }
        task.advance(1);
    }
    task.end_quiet();
    if !unclosed.is_empty() {
        let text = trf!(
            "{} 个 .ks 里有没闭合的 [，KAG 无法解析，不视为剧本 — 原文在 ext/krkr/text",
            "{} .ks files have an unclosed [ that KAG cannot read; not scenarios — the text is in ext/krkr/text",
            console::count(unclosed.len())
        );
        task.warn_list(Cat::Port, text, &unclosed);
    }

    // 鉴赏。
    gallery(g, &index, &mut w, &mut col, task)?;
    w.manifest.source.entry = entry(&starts.process, &mut col, options.entry.as_deref())?;

    // 资源的种类：剧本里只有一种用法的；几种用法的图是 `image`。
    for r in &mut w.resources {
        // 导出成 PNG 的都是图（拼好的、图层、动作的部件），用法不明的是 `image`。
        if r.kind == "other" && r.format == "png" {
            "image".clone_into(&mut r.kind);
        }
        if let Some(kinds) = col.uses.0.get(&r.id) {
            r.kind = match kinds.iter().collect::<Vec<_>>().as_slice() {
                [one] => (**one).to_owned(),
                _ if r.format == "png" => "image".to_owned(),
                _ => "other".to_owned(),
            };
        }
    }

    // 角色：台词里出现的，和立绘定义里的。名字只有 KAG 剧本里显示出来的说话人有（就是参数本身）。
    let mut strings = col.strings.remove("").unwrap_or_default();
    for who in &col.speakers {
        if !w.characters.iter().any(|x| x.id == *who) {
            w.characters.push(Character { id: who.clone(), ..Default::default() });
        }
    }
    for x in &mut w.characters {
        if let Some(shown) = strings.names.get(&x.id) {
            x.names.insert(lang.to_owned(), shown.clone());
        }
    }
    strings.names.retain(|k, _| col.speakers.contains(k));
    let others: Vec<String> = col.strings.keys().cloned().collect();
    *w.strings(lang) = strings;
    for (k, v) in col.strings {
        *w.strings(&k) = v;
    }
    w.lines = col.lines;
    w.unresolved = col.unresolved;
    // KAG：sf 是系统变量（跨周目），f 是游戏变量，tf 是临时变量（不存档，也算本周目）。
    let scope = |v: &str| if v.starts_with("sf.") { "system" } else { "game" };
    w.variables = col.vars.iter().map(|v| Variable { id: v.clone(), name: v.clone(), scope: scope(v).into(), values: BTreeMap::new() }).collect();
    w.manifest.text =
        port::TextInfo { source_lang: lang.into(), languages: std::iter::once(lang.to_owned()).chain(others).collect(), player_names: Vec::new() };

    // 引擎扩展段。
    let archives = g.archives.iter().map(|a| {
        let scheme = a.scheme.as_ref().map_or_else(|| "unknown".to_owned(), |x| x.detail());
        toml::Value::Table(toml::Table::from_iter([("path".to_owned(), s(g.rel(&a.path))), ("filter".to_owned(), s(scheme))]))
    });
    let engine = toml::Table::from_iter([("archive".to_owned(), toml::Value::Array(archives.collect()))]);
    w.ext_toml("engine.toml", &engine)?;
    w.ext_toml("scripts.toml", &toml::Table::from_iter([("script".to_owned(), toml::Value::Array(table))]))?;
    w.ext_toml("unexported.toml", &toml::Table::from_iter([("member".to_owned(), toml::Value::Array(unknown))]))?;
    let report = out.join("ext").join("krkr").join("unparsed.toml");
    let shown = console::path(&report, &g.bases());
    if !col.unparsed.is_empty() {
        let text = trf!("{} 处式子无法解析，原样写成 native", "{} expressions could not be parsed; kept as native", console::count(col.unparsed.len()));
        task.put(Group::new(console::Line::warn(Cat::Port, text)).report(shown.clone(), &report));
    }
    let unparsed = col.unparsed.iter().map(|(at, code, e)| {
        toml::Value::Table(toml::Table::from_iter([
            ("where".to_owned(), s(at.clone())),
            ("code".to_owned(), s(code.clone())),
            ("error".to_owned(), s(e.clone())),
        ]))
    });
    if !col.untext.is_empty() {
        let w = console::noun(col.untext.len(), "lines");
        let text = trf!(
            "{} 句正文写不成规范的文字写法，整句原样写成 native text",
            "{} {w} cannot be written in the standard text markup; kept whole as native text",
            console::count(col.untext.len())
        );
        task.put(Group::new(console::Line::warn(Cat::Port, text)).report(shown, &report));
    }
    let untext =
        col.untext.iter().map(|(at, e)| toml::Value::Table(toml::Table::from_iter([("where".to_owned(), s(at.clone())), ("error".to_owned(), s(e.clone()))])));
    w.ext_toml(
        "unparsed.toml",
        &toml::Table::from_iter([("expression".to_owned(), toml::Value::Array(unparsed.collect())), ("text".to_owned(), toml::Value::Array(untext.collect()))]),
    )?;
    let summary = w.finish(task)?;
    task.summary()?;
    Ok(summary)
}

// ------------------------------------------------------------ 鉴赏

/// CSV 的一行（csvParser 插件的写法：逗号分隔，双引号括起来的可以有逗号，`""` 是引号）。
fn csv_row(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cell.push('"');
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(std::mem::take(&mut cell)),
            c => cell.push(c),
        }
    }
    out.push(cell);
    out
}

/// 表的各行：`readCsvDoLine` 跳过空行和第一格 `#` 开头的；`:` 开头的是分页、`*` 开头的是空位（`GalleryMode.doLine`）。
fn table_rows(t: &str) -> Vec<(usize, Vec<String>)> {
    t.lines()
        .enumerate()
        .map(|(n, l)| (n + 1, csv_row(l.trim_end_matches('\r'))))
        .filter(|(_, r)| r.first().is_some_and(|c| !c.is_empty() && !c.starts_with(['#', ':', '*'])))
        .collect()
}

/// KAGEX 的鉴赏表（`sysscn/cgmode.tjs`、`scenemode.tjs`、`soundmode.tjs` 读它们的写法）。
fn gallery(g: &Game, index: &Index, w: &mut PortWriter, c: &mut Collected, task: &Task) -> Result<()> {
    let read = |name: &str| -> Result<Option<String>> {
        let Some((a, i)) = g.find(name) else { return Ok(None) };
        Ok(Some(text::decode(&g.archive(a)?.read(i)?, g.encoding).with_context(|| name.to_owned())?.text))
    };
    // CG：第一格是缩略图，后面每格一张（`文件|部件…?标记`，`*` 开头的部件是本体）；
    // 看过没有：标记 `@x` 是 sf.x，别的是 sf.cg_标记的大写（`isSeenItem`）。
    if let Some(t) = read("cglist.csv")? {
        for (n, row) in table_rows(&t) {
            let at = format!("cglist.csv:{n}");
            let mut members = Vec::new();
            let mut unlock = Vec::new();
            for cell in row.iter().skip(1).map(|x| x.trim()).filter(|x| !x.is_empty()) {
                let (body, flag) = cell.split_once('?').map_or((cell, None), |(b, f)| (b, Some(f.trim())));
                let mut parts = body.split('|').map(str::trim);
                let mut file = parts.next().unwrap_or_default().to_owned();
                let mut flag = flag.filter(|f| !f.is_empty()).map(str::to_owned);
                for p in parts.filter(|p| !p.is_empty()) {
                    if let Some(own) = p.strip_prefix('*') {
                        file = own.split(':').next().unwrap_or(own).to_owned();
                        flag = Some(file.clone());
                    }
                }
                if file.is_empty() {
                    continue;
                }
                if let Some(id) = c.resolve(g, index, Table::Image, &file, &at) {
                    c.uses.add(&id, "cg");
                    members.push(s(id));
                }
                let flag = flag.unwrap_or_else(|| file.clone());
                unlock.push(s(match flag.strip_prefix('@') {
                    Some(x) => format!("sf.{x}"),
                    None => format!("sf.cg_{}", flag.to_uppercase()),
                }));
            }
            let mut e = toml::Table::from_iter([("id".to_owned(), s(format!("cg:{n}"))), ("members".to_owned(), toml::Value::Array(members))]);
            if let Some(id) = row.first().and_then(|x| c.resolve(g, index, Table::Image, x.trim(), &at)) {
                e.insert("thumbnail".to_owned(), s(id));
            }
            e.insert("unlock_by".to_owned(), toml::Value::Array(unlock));
            w.gallery.cg_groups.push(e);
        }
    }
    // 回想：缩略图、原图、`剧本*标签*跳读到`、标记。
    if let Some(t) = read("scenelist.csv")? {
        for (n, row) in table_rows(&t) {
            let at = format!("scenelist.csv:{n}");
            let cell = |k: usize| row.get(k).map_or("", |x| x.trim());
            let mut parts = cell(2).split('*').map(str::trim);
            let storage = parts.next().unwrap_or_default();
            if storage.is_empty() {
                task.item_failed(&at, &anyhow::anyhow!("{}", tr!("没有剧本", "no scenario")))?;
                continue;
            }
            let mut e = toml::Table::from_iter([("id".to_owned(), s(format!("replay:{n}"))), ("scene".to_owned(), s(c.scene(storage, &at)))]);
            if let Some(l) = parts.next().filter(|l| !l.is_empty()) {
                e.insert("label".to_owned(), s(l));
            }
            if let Some(id) = c.resolve(g, index, Table::Image, cell(0), &at) {
                e.insert("thumbnail".to_owned(), s(id));
            }
            w.gallery.replays.push(e);
        }
    }
    // 音乐：文件、标题、标签、看过的标记（没写的是 bgm_文件名的大写）。
    if let Some(t) = read("soundlist.csv")? {
        for (n, row) in table_rows(&t) {
            let at = format!("soundlist.csv:{n}");
            let cell = |k: usize| row.get(k).map_or("", |x| x.trim());
            let Some(id) = c.resolve(g, index, Table::Sound, cell(0), &at) else { continue };
            c.uses.add(&id, "bgm");
            let flag = if cell(3).is_empty() { format!("bgm_{}", cell(0).to_uppercase()) } else { cell(3).to_owned() };
            w.gallery.music.push(toml::Table::from_iter([
                ("resource".to_owned(), s(id)),
                ("title".to_owned(), s(row.get(1).cloned().unwrap_or_default())),
                ("unlock_by".to_owned(), s(format!("sf.{flag}"))),
            ]));
        }
    }
    Ok(())
}

/// E-mote、动作：原样的文件、默认姿势的图、各部件的图（PNG）。
fn motion_resources(r: &Resource, name: &str, b: Vec<u8>, psb: Psb, full: bool) -> Result<Vec<Ready>> {
    let p = emote::Package { model: emote::Model::open(&psb)?, psb: std::sync::Arc::new(psb) };
    let mut out = Vec::new();
    let png = |id: String, source: String, i: Option<images::Image>| -> Result<Ready> {
        let x = Resource { path: format!("{id}.png"), id, kind: "other".into(), format: "png".into(), source, ..Default::default() };
        Ok(match i {
            Some(i) => {
                Ready { resource: Resource { width: Some(i.width), height: Some(i.height), ..x }, data: if full { images::to_png(&i)? } else { Vec::new() } }
            }
            None => Ready { resource: x, data: Vec::new() },
        })
    };
    // 默认姿势：不写资源时也列上（要画出来才知道大小，只在写资源时画）。
    if let Some((_, play)) = p.model.plays().first() {
        let i =
            if full { Some(p.still(play, u32::MAX, &Task::silent()).context(tr!("默认姿势画不出来", "cannot draw the default pose"))?) } else { None };
        out.push(png(format!("{}.layers/_pose", r.id), r.source.clone(), i)?);
    }
    for icon in &p.model.icons {
        // 不写资源时也解开，量出大小。
        let t = icon.decode(&p.psb)?;
        let i = Some(images::Image { width: t.width, height: t.height, rgba: t.rgba });
        let id = port::logical(&format!("{}.layers/{}", r.id, icon.name));
        out.push(png(id, format!("{}:{}", r.source, icon.name), i)?);
    }
    out.push(raw_resource(r.clone(), name, b));
    Ok(out)
}

/// Live2D 的包：原样的包、默认姿势的图、各张贴图（PNG）。
fn package_resources(r: &Resource, name: &str, b: Vec<u8>, full: bool) -> Result<Vec<Ready>> {
    let p = live2d::Package::open(b.clone())?;
    let mut out = Vec::new();
    if p.model3()?.is_some() {
        let id = format!("{}.layers/_pose", r.id);
        let x = Resource { path: format!("{id}.png"), id, kind: "other".into(), format: "png".into(), source: r.source.clone(), ..Default::default() };
        let (width, height, data) = if full {
            let i = live2d::still(&p, None, u32::MAX)?;
            (Some(i.width), Some(i.height), images::to_png(&i)?)
        } else {
            (None, None, Vec::new())
        };
        out.push(Ready { resource: Resource { width, height, ..x }, data });
    }
    for (key, data) in p.pictures() {
        let id = port::logical(&format!("{}.layers/{key}", r.id));
        let x = Resource { id, kind: "other".into(), source: format!("{}:{key}", r.source), ..Default::default() };
        out.push(image_resource(x, data?, full)?);
    }
    out.push(raw_resource(r.clone(), name, b));
    Ok(out)
}

/// PSB 资源：PIMG 是拼好的图，再加各图层；装着图片的是里面的图；别的（E-mote 等）原样。
fn psb_resources(r: &Resource, name: &str, b: Vec<u8>, psb: Psb, full: bool) -> Result<Vec<Ready>> {
    if emote::is_motion(&psb) {
        return motion_resources(r, name, b, psb, full);
    }
    let pictures = psb.root.dict().unwrap_or_default().iter().filter_map(|(k, v)| Some((k, psb.resource(v)?)));
    let mut out = Vec::new();
    if pimg::is_pimg(&psb) {
        let p = Pimg::parse(&psb)?;
        let mut x = r.clone();
        (x.width, x.height) = (Some(p.width), Some(p.height));
        x.path = format!("{}.png", x.id);
        x.format = "png".into();
        let data = if full {
            let rgba = p.compose(&psb, &p.shown(), &|b| images::decode(b).map(|i| (i.width, i.height, i.rgba)))?;
            images::to_png(&images::Image { width: p.width, height: p.height, rgba })?
        } else {
            b.clone()
        };
        out.push(Ready { resource: x, data });
    }
    let pics: Vec<(&String, &[u8])> = pictures.filter(|(_, d)| images::detect(d).is_some()).collect();
    let stem = |k: &str| k.rsplit_once('.').map_or(k, |x| x.0).to_lowercase();
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (k, _) in &pics {
        *counts.entry(stem(k)).or_default() += 1;
    }
    for (k, data) in pics {
        // 同干不同后缀（如 a.png 与 a.tlg）保留后缀防资源 id 碰撞。
        let key = if counts.get(&stem(k)).copied().unwrap_or(0) > 1 { k.as_str() } else { k.rsplit_once('.').map_or(k.as_str(), |x| x.0) };
        let id = port::logical(&format!("{}.layers/{key}", r.id));
        let x = Resource { id, kind: "other".into(), source: format!("{}:{k}", r.source), ..Default::default() };
        out.push(image_resource(x, data.to_vec(), full)?);
    }
    if out.is_empty() {
        out.push(raw_resource(r.clone(), name, b));
    }
    Ok(out)
}

/// 有立绘定义的 PIMG、图层表：各种服装、表情的组合。角色的 id 是立绘定义的名字（`.sinfo` 的文件名）。
fn characters(g: &Game, cache: &Cache, members: &[((usize, usize), Kind)], index: &mut Index, task: &Task) -> Result<Vec<Character>> {
    let mut out: BTreeMap<String, Character> = BTreeMap::new();
    for (m, _) in members.iter().filter(|(_, k)| matches!(k, Kind::Psb | Kind::DataPack | Kind::Text)) {
        task.check()?;
        let arc = g.archive(m.0)?;
        let e = arc.entry(m.1)?;
        if ext_of(&e.name) != "pimg" && !sheet::is_table(g, m.0, m.1)? {
            continue;
        }
        let Some((sinfo, base)) = crate::viewer::stand_info(g, &e.name)? else { continue };
        let name = leaf(&e.name).to_owned();
        task.each(&e.name, || -> Result<()> {
            let (id, _) = index.members.get(m).cloned().with_context(|| trf!("{name} 没有导出成图", "{name} was not exported as an image"))?;
            let sheet = sheet::open(g, cache, m.0, m.1)?.with_context(|| trf!("{name} 无法打开图层", "cannot open the layers of {name}"))?;
            let person = out.entry(base.clone()).or_insert_with(|| Character { id: base.clone(), prefix: base.clone(), ..Default::default() });
            person.layouts.extend(layouts(g, index, &sinfo, &sheet, &name, &id)?);
            Ok(())
        })?;
    }
    Ok(out.into_values().collect())
}

fn layouts(g: &Game, index: &Index, sinfo: &Sinfo, sheet: &Sheet, name: &str, id: &str) -> Result<Vec<Layout>> {
    let or = |v: Vec<(String, String)>| if v.is_empty() { vec![(String::new(), String::new())] } else { v };
    let file = |m: (usize, usize)| -> Result<String> {
        let n = g.archives.get(m.0).and_then(|a| a.entries.get(m.1)).map(|e| e.name.clone()).unwrap_or_default();
        index.members.get(&m).map(|x| x.0.clone()).with_context(|| trf!("部件 {n} 没有导出成图", "the part {n} was not exported as an image"))
    };
    let int = |v: i64| i32::try_from(v).with_context(|| trf!("位置 {v} 太大", "offset {v} is too large"));
    let mut out = Vec::new();
    for (dress, diff) in or(sinfo.dresses()) {
        let faces = match sinfo.faces(&dress, &diff) {
            f if f.is_empty() => vec![String::new()],
            f => f,
        };
        for face in &faces {
            let plan = sheet.plan(g, &sinfo.shown(&sheet.pimg, &dress, &diff, face)?)?;
            let mut parts = Vec::new();
            for x in &plan.parts {
                let resource = match x.member() {
                    Some(m) => file(m)?,
                    None => port::logical(&format!("{id}.layers/{}", x.image_key().context(tr!("图层缺少图像资源键", "layer has no image key"))?)),
                };
                parts.push(Part { resource, role: String::new(), offset: Some([int(x.left)?, int(x.top)?]) });
            }
            let names = [name, &dress, &diff, face];
            let layout = Layout {
                name: String::new(),
                id: names.iter().filter(|n| !n.is_empty()).copied().collect::<Vec<_>>().join("/"),
                canvas: Some([plan.width, plan.height]),
                parts,
            };
            out.push(layout);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;

    #[test]
    fn package_has_every_layer() {
        let t = make("port");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let out = vnab_core::workplace::PORT.under(&t.0.join("workplace"));
        // 没有引擎 exe：不知道原文语言。
        assert!(export(&g, &out, &PortOptions::default(), &Task::silent()).is_err());
    }

    /// 样本：不写资源，剧本、IR 全部转换；看解析不到的、核心层的占比。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_convert() {
        // 只跑第几个样本：KRKR_SAMPLE=n。
        let only = std::env::var("KRKR_SAMPLE").ok().and_then(|x| x.parse::<usize>().ok());
        for (n, root) in crate::samples::games().into_iter().enumerate() {
            if only.is_some_and(|o| o != n) {
                continue;
            }
            let t = crate::samples::TempDir::new("port");
            let g = Game::open(Some(root.clone()), None).unwrap();
            // 留下导出的包看：KRKR_PORT_KEEP=目录（每个游戏一个子目录）。
            let keep = std::env::var_os("KRKR_PORT_KEEP").map(|d| Path::new(&d).join(n.to_string()));
            let at = std::time::Instant::now();
            // 带资源跑：KRKR_PORT_RESOURCES=1。
            let options = PortOptions { resources: std::env::var_os("KRKR_PORT_RESOURCES").is_some(), ir: true, ..PortOptions::default() };
            struct Print;
            impl vnab_core::task::Sink for Print {
                fn stage(&self, title: &str, total: u64) {
                    println!("  stage {title} {total} {:?}", std::time::SystemTime::now());
                }
                fn record(&self, r: &vnab_core::log::Record) {
                    for (level, title, text) in r.flatten() {
                        if matches!(level, vnab_core::task::Level::Warn | vnab_core::task::Level::Error) {
                            println!("  {level:?} {title}: {}", text.chars().take(300).collect::<String>());
                        }
                    }
                }
            }
            let dir = keep.clone().unwrap_or_else(|| t.0.clone());
            if let Some(k) = &keep {
                for e in std::fs::read_dir(k).into_iter().flatten().flatten().filter(|e| e.file_name() != "_src") {
                    let _ = if e.path().is_dir() { std::fs::remove_dir_all(e.path()) } else { std::fs::remove_file(e.path()) };
                }
                if !k.join("_src").exists() {
                    dump_sources(&g, &k.join("_src"));
                }
            }
            let r = export(&g, &dir, &options, &Task::new(Print));
            let size = |d: &str| walk(&dir.join(d)).iter().map(|x| x.1).sum::<u64>() / 1024;
            let mut ops: BTreeMap<String, usize> = BTreeMap::new();
            let mut natives: BTreeMap<String, usize> = BTreeMap::new();
            let mut cores = 0;
            for (f, _) in walk(&dir.join("scenes")) {
                let v: toml::Table = std::fs::read_to_string(&f).unwrap().parse().unwrap_or_else(|e| panic!("{}: {e}", f.display()));
                for e in v.get("event").and_then(toml::Value::as_array).into_iter().flatten() {
                    let op = e.get("op").and_then(toml::Value::as_str).unwrap_or_default();
                    *ops.entry(op.to_owned()).or_default() += 1;
                    if op == "native" {
                        cores += usize::from(e.get("core").is_some());
                        *natives.entry(e.get("name").and_then(toml::Value::as_str).unwrap_or_default().to_owned()).or_default() += 1;
                    }
                }
            }
            let mut natives: Vec<_> = natives.into_iter().collect();
            natives.sort_by_key(|x| std::cmp::Reverse(x.1));
            natives.truncate(25);
            let index = std::fs::read_to_string(dir.join("resources/index.toml")).unwrap_or_default();
            let lost: Vec<&str> = index.lines().filter(|l| l.starts_with("ref = ")).take(12).collect();
            println!(
                "== {}\n{:?} {:.1?}\n{ops:?}\n{natives:?}\n未解析 {} {lost:?}",
                root.display(),
                r.as_ref().map_err(|e| format!("{e:#}")),
                at.elapsed(),
                index.matches("\nref = ").count()
            );
            println!(
                "scenes {}K ir {}K ext {}K characters {}K gallery {}K",
                size("scenes"),
                size("ir"),
                size("ext"),
                size("characters.toml"),
                size("gallery.toml")
            );
            // 带 {native:…} 的文字有几条。
            let mut marked = 0;
            for (f, _) in walk(&dir.join("text")) {
                let v: toml::Table = std::fs::read_to_string(&f).unwrap().parse().unwrap();
                for t in v.values().filter_map(toml::Value::as_table) {
                    marked += t.values().filter(|x| x.as_str().is_some_and(|x| x.contains("{native:"))).count();
                }
            }
            println!("native {} core {cores} 带 native 的文字 {marked}", ops.get("native").copied().unwrap_or(0));
            println!("{}", std::fs::read_to_string(dir.join("manifest.toml")).unwrap_or_default());
        }
    }

    /// 看框架用：TJS（字节码反编译）、文本成员写到 `dir`。
    fn dump_sources(g: &Game, dir: &Path) {
        for (a, i) in g.members().into_values() {
            let arc = g.archive(a).unwrap();
            let name = arc.entry(i).unwrap().name.clone();
            let Ok(b) = arc.read(i) else { continue };
            let t = match ops::detect_member(&name, &b) {
                Kind::Tjs2 => decompile::decompile(&b).map(|l| crate::tjs::print::script(&l)).unwrap_or_else(|e| format!("// {e:#}")),
                Kind::Text => match ops::to_text_named(&name, &b, g.encoding) {
                    Ok(t) => t.0,
                    Err(_) => continue,
                },
                _ => continue,
            };
            let p = dir.join(port::logical(&name));
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        }
    }

    fn walk(d: &Path) -> Vec<(std::path::PathBuf, u64)> {
        if d.is_file() {
            return vec![(d.to_path_buf(), d.metadata().unwrap().len())];
        }
        std::fs::read_dir(d).into_iter().flatten().flatten().flat_map(|e| walk(&e.path())).collect()
    }

    fn collected() -> Collected {
        Collected::default()
    }

    #[test]
    fn conditions_and_assignments() {
        let mut c = collected();
        let cond = condition(&mut c, "f.a == 1", "x").unwrap();
        assert_eq!(cond.get("cmp").and_then(toml::Value::as_str), Some("=="));
        assert_eq!(condition(&mut c, "sf.b != \"x\"", "x").unwrap().get("value").and_then(toml::Value::as_str), Some("x"));
        assert_eq!(condition(&mut c, "f.a >= -2", "x").unwrap().get("value").and_then(toml::Value::as_integer), Some(-2));
        // 两边都是变量、不是比较的、和 true 比的：不写成核心层的条件。
        for code in ["f.a == f.b", "f.a && f.b", "f.a == g()", "x.a == 1"] {
            assert!(condition(&mut c, code, "x").is_none(), "{code}");
        }
        assert!(c.unparsed.is_empty());
        assert!(condition(&mut c, "f.a ==", "where").is_none());
        assert_eq!(c.unparsed.len(), 1);
        // 式子里的变量：字串里的、别的对象的不算。
        let mut c = collected();
        c.code("f.a = 1; sf.b++; tf['c'] = \"f.d\"; x.f.e = 1; var y = f; y.g = 2;", "x");
        assert_eq!(c.vars.iter().map(String::as_str).collect::<Vec<_>>(), ["f.a", "sf.b", "tf.c"]);
        assert_eq!(assignment(&parser::code("f.a = 3").unwrap()), Some(("f.a".to_owned(), 3.into())));
        for code in ["f.a = random(5)", "f.a += 1", "f.a = f.b", "f.a = 1; f.b = 2"] {
            assert!(assignment(&parser::code(code).unwrap()).is_none(), "{code}");
        }
        assert_eq!(scene_name("a.txt.scn"), "a");
        assert_eq!(target("b", "*x", "a"), "b:x");
        assert_eq!((scene_id("d/b.txt.scn"), scene_id("b.ks")), ("d/b".to_owned(), "b".to_owned()));
        let mut c = collected();
        c.scenes.insert("b".into(), vec!["d/b".into()]);
        c.scenes.insert("e".into(), vec!["e".into(), "d/e".into()]);
        assert_eq!((c.scene("B.ks", "x"), c.scene("e.ks", "x"), c.scene("z", "x"), c.unresolved.len()), ("d/b".into(), "e".into(), "z".into(), 2));
        assert_eq!(target("", "*x", "a"), "a:x");
        assert_eq!(target("b", "", "a"), "b");
    }

    fn kag_world() -> World {
        let mut w = World::default();
        w.add_ks("macro.ks", "@macro name=c\n[p][er]\n@endmacro\n@macro name=wl\n[l]\n@endmacro\n@macro name=r2\n[r]\n@endmacro\n[macro name=\"苗字\"][emb exp=\"sf.苗字\"][endmacro]\n[macro name=\"呼び名\"][emb exp=\"getNickName()\"][endmacro]\n");
        w.finish().unwrap();
        w
    }

    /// KAG 正文的控制码换成规范的写法；换不了的 `{native:…}`；结果都合 §6。
    #[test]
    fn kag_text_markup() {
        let w = kag_world();
        let cases = [
            ("一[r]二", "一\n二"),
            ("行末\n\t次の行", "行末次の行"),
            ("[百合'ゆり]の花", "{r:百合|ゆり}の花"),
            ("[ruby text=\"じ\"]字と{x}[ruby text=か]", "{r:字|じ}と{{x}}{native:[ruby text=\"か\"]}"),
            ("[[括弧]と{波}", "[括弧]と{{波}}"),
            ("「[emb exp=\"sf.名前\"]」[ch text=\"字\"]", "「{var:sf.名前}」字"),
            ("あ[r2]い[wait time=1]\n;注\n@chr name=莉瑠\nう", "あ{native:[r2]}い{native:[wait time=1]}{native:@chr name=莉瑠}う"),
            ("[emb exp=\"f.a + 1\"][r cond=x]", "{native:[emb exp=\"f.a + 1\"]}{native:[r cond=x]}"),
            ("[苗字]と[呼び名]", "{var:sf.苗字}と{native:[呼び名]}"),
        ];
        for (from, to) in cases {
            let got = kag_text(from, &w).unwrap_or_else(|e| panic!("{from}: {e:#}"));
            assert_eq!(got, to, "{from}");
            port::check_text(&got).unwrap();
        }
        // `[ruby]` 注不到字上的（后面是花括号）、原文有花括号写不成 native 的、没闭合的注音：报错。
        for bad in ["[ruby text=x]{", "[x a=\"{\"]", "[字'じ"] {
            assert!(kag_text(bad, &w).is_err(), "{bad}");
        }
        assert_eq!(name_text("綾{1}"), "綾{{1}}");
        assert_eq!(name_text("&f.name"), "{var:f.name}");
        assert_eq!(name_text("{sf.名前}"), "{var:sf.名前}");
        assert_eq!(name_text("&f.a + f.b"), "{native:&f.a + f.b}");
    }

    /// 正文层：`p`、`l` 不清字，下一句接着显示；`er`、`cm` 清了的不接；刚显示过的一句后面的 `[p]` 不另写 wait。
    #[test]
    fn kag_lines_and_waits() {
        let t = crate::game::tests::make("port_kag");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let w = kag_world();
        let mut c = collected();
        let text = "一[p]\n二[l]三[c]\n四[p][cm]\n[p]\n[jump target=*a]\n@eval exp=\"f.a = 1\"\n@eval exp=\"f.a = f.b\"\n*a\n";
        let sc = kag_scene(&g, "s", "s.ks", text, &Index::default(), &mut c, &w).unwrap();
        let ev: Vec<String> = sc
            .events
            .iter()
            .map(|e| {
                let op = e.get("op").and_then(toml::Value::as_str).unwrap_or_default();
                let mut x = match op {
                    "native" => format!("native:{}", e.get("name").and_then(toml::Value::as_str).unwrap_or_default()),
                    "wait" => format!("wait:{}", e.get("until").and_then(toml::Value::as_str).unwrap_or_default()),
                    op => op.to_owned(),
                };
                if e.get("append").is_some() {
                    x.push('+');
                }
                if e.get("core").is_some() {
                    x.push('*');
                }
                x
            })
            .collect();
        assert_eq!(
            ev,
            [
                "line",
                "native:p*",
                "line+",
                "native:l*",
                "line+",
                "native:c",
                "line",
                "native:p*",
                "native:cm",
                "wait:click",
                "native:p*",
                "goto",
                "native:jump*",
                "set",
                "native:eval*",
                "native:eval",
                "label"
            ]
        );
        for e in &sc.events {
            port::check_event(e).unwrap();
        }
    }

    /// 写不成规范写法的一句：整句 native text，记进 untext，不算台词。
    #[test]
    fn kag_line_that_cannot_be_marked_up() {
        let t = crate::game::tests::make("port_kag_untext");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let mut c = collected();
        let sc = kag_scene(&g, "s", "s.ks", "字[x a=\"{\"]字[p]\n", &Index::default(), &mut c, &kag_world()).unwrap();
        assert_eq!(sc.events.first().and_then(|e| e.get("name")).and_then(toml::Value::as_str), Some("text"));
        assert_eq!((c.lines.len(), c.untext.len()), (0, 1));
    }

    #[test]
    fn loop_flags() {
        assert_eq!((flag(None, true), flag(Some("0"), true), flag(Some(" 1"), false), flag(Some("true"), false)), (Some(true), Some(false), Some(true), None));
    }

    #[test]
    fn startup_entry() {
        let mut c = collected();
        c.scenes.insert("first".into(), vec!["first".into()]);
        c.scenes.insert("title".into(), vec!["sys/title".into()]);
        let one = [("first.ks".to_owned(), String::new())];
        assert_eq!(entry(&one, &mut c, None).unwrap(), "first");
        assert_eq!(entry(&one, &mut c, Some("FIRST")).unwrap(), "first");
        // 和游戏的不一样、定不了又没给的报错；定不了时用给的。
        assert!(entry(&one, &mut c, Some("title")).is_err());
        assert!(entry(&[], &mut c, None).is_err());
        let two = [("first.ks".to_owned(), String::new()), ("title.ks".to_owned(), String::new())];
        assert!(entry(&two, &mut c, None).is_err());
        assert_eq!(entry(&two, &mut c, Some("sys/title")).unwrap(), "sys/title");
        assert!(entry(&[("first.ks".to_owned(), "*x".to_owned())], &mut c, None).is_err());
        let list = parser::script(
            "Scripts.execStorage(\"a.tjs\");\nfunction f() { kag.process(\"no.ks\"); }\nkag.process(\"first.ks\", \"*start\");\nScripts.execStorage(name);",
        )
        .unwrap();
        let mut found = Vec::new();
        for st in &list {
            st.each(&mut |e| {
                if let Expr::Call(_, a) = e {
                    found.push(str_args(a));
                }
            });
        }
        assert_eq!(found, [Some(vec!["a.tjs".to_owned()]), Some(vec!["first.ks".to_owned(), "*start".to_owned()]), None]);
    }

    #[test]
    fn config_and_classes() {
        let c = parser::script(";System.title = \"題\";\n// ;scWidth = 1;\n;scWidth = 1280;\n;scHeight = 720;\nfunction f() { scWidth = 2; }").unwrap();
        let (w, h, t) = config(&c).unwrap();
        let mut startup = Startup::default();
        startup.titles.push((t.unwrap(), None));
        assert_eq!((w, h, startup.title().unwrap()), (1280, 720, "題".to_owned()));
        let kag3 = parser::script(";System.title = global.appTitle;\nfunction KAGWindow_config()\n{\n;scWidth = 640;\n;scHeight = 480;\n}\n").unwrap();
        let (w, h, _) = config(&kag3).unwrap();
        assert_eq!((w, h), (640, 480));
        assert!(Startup::default().title().is_err());
    }

    /// 启动脚本：照执行的次序看 `System.title`；写死的全局字串（`var`、`global.x`、`with (global)`）；条件里的只认 typeof 检查。
    #[test]
    fn startup_title() {
        let t = crate::game::tests::make("port_startup");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let run = |code: &str| {
            let mut s = Startup::default();
            for st in parser::script(code).unwrap() {
                s.stmt(&g, &st, None, false).unwrap();
            }
            s
        };
        let base = "var appTitle = \"題\";\nfunction f() { appTitle = \"别的\"; System.title = \"别的\"; }\n;System.title = \"吉里吉里\";\n";
        assert_eq!(run(base).title().unwrap(), "吉里吉里");
        let env = "with (typeof global.ENV_context == \"Object\" ? global.ENV_context : global) { .ENV_GameName = \"名\"; }\n";
        let guarded = "if (typeof global.ENV_GameName != \"undefined\") { System.title = global.ENV_GameName; }\nif (arg != \"\") System.title = \"体験版\";\n";
        assert_eq!(run(&format!("{base}{env}{guarded}")).title().unwrap(), "名");
        // 检查的变量没有值：那一句不算；with 的对象可能不是全局的：不算。
        assert_eq!(run(&format!("{base}{guarded}")).title().unwrap(), "吉里吉里");
        assert_eq!(run(&format!("global.ENV_context = %[];\n{base}{env}{guarded}")).title().unwrap(), "吉里吉里");
        assert_eq!(run(&format!("{base}System.title = appTitle;")).title().unwrap(), "題");
        assert!(run(&format!("{base}appTitle = \"二\"; System.title = appTitle;")).title().is_err());
        assert!(run("System.title = a + b;").title().is_err());
        let s = run("Scripts.execStorage(\"none.tjs\");\nkag.process(\"first.ks\") if !x;\nfunction g() { kag.process(\"no.ks\"); }");
        assert_eq!(s.process, [("first.ks".to_owned(), String::new())]);
        for bad in [
            ";scWidth = 1280;",
            ";scWidth = 1; scWidth = 2; scHeight = 3;",
            ";scWidth = a; scHeight = 3;",
            "function KAGWindow_config() { scWidth = 1; } scWidth = 2; scHeight = 3;",
        ] {
            assert!(config(&parser::script(bad).unwrap()).is_err(), "{bad}");
        }
        let env = parser::expression(
            "%[ \"classList\" => [ %[\"name\",\"bgm\",\"type\",\"music\"], %[\"name\",\"se\",\"type\",\"sound\"], %[\"name\",\"hse\",\"parent\",\"se\"], %[\"name\",[\"a\",\"b\"],\"type\",\"layer\"], %[\"name\",/x/] ] ]",
        )
        .unwrap();
        let k = classes(&[Stmt::Expr(env)]).unwrap();
        assert_eq!((k.kind("bgm"), k.kind("hse"), k.kind("b"), k.kind("x"), k.patterns), (Some("music"), Some("sound"), Some("layer"), None, true));
        assert!(classes(&[Stmt::Expr(parser::expression("%[ \"classList\" => [ %[\"name\",\"a\",\"parent\",\"z\"] ] ]").unwrap())]).is_err());
        assert!(classes(&parser::script("1; 2;").unwrap()).is_err());
        assert_eq!(csv_row("a, \"b,c\" ,\"d\"\"e\""), ["a", " b,c ", "d\"e"]);
        assert_eq!(table_rows("#x\n:,1\n*\n,a\nthum,ev1|*ev1b:1:2?fl,ev2?@seen\n").iter().map(|r| r.0).collect::<Vec<_>>(), [5]);
    }

    /// KAG：`span: None` 清空前一句说话人；标签标题里的 `{}` 经 `literal()` 转义；`psb_resources` 同干不同后缀不撞 id。
    #[test]
    fn kag_speaker_reset_title_escape_and_psb_same_stem() {
        let t = make("port_kag_fixes");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let mut c = collected();
        // `【綾】` 由无名自定义宏触发或直接跟带 `{}` 的节标题。
        let ks = "*chap|第{1}章\n「セリフ」[p]\n地の文[p]\n";
        let sc = kag_scene(&g, "s", "s.ks", ks, &Index::default(), &mut c, &kag_world()).unwrap();
        assert!(sc.events.iter().any(|e| e.get("op").and_then(toml::Value::as_str) == Some("title")));
        let title = c.strings.get("").and_then(|s| s.titles.get("s:chap")).map(String::as_str);
        assert_eq!(title, Some("第{{1}}章"));
        port::check_text(title.unwrap()).unwrap();
        // 两条台词的说话人互相独立（未设置说话人时保持空）。
        assert!(c.lines.iter().all(|l| l.speaker.is_empty()));

        // psb_resources：同干不同后缀 `a.png` + `a.tlg` 生成不同 id。
        let png = crate::images::to_png(&crate::images::Image { width: 1, height: 1, rgba: vec![1, 2, 3, 255] }).unwrap();
        let mut psb = crate::psb::Psb::new(2, V::Dict(vec![("a.png".into(), V::Res(0)), ("a.tlg".into(), V::Res(1))]));
        psb.resources = vec![png.clone(), png];
        let raw = psb.build().unwrap();
        psb = crate::psb::Psb::parse(&raw).unwrap();
        let base = Resource { id: "img/pack".into(), source: "data.xp3:pack.dpak".into(), kind: "image".into(), ..Default::default() };
        let list = psb_resources(&base, "pack.dpak", raw, psb, false).unwrap();
        let ids: Vec<&str> = list.iter().map(|x| x.resource.id.as_str()).collect();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
        assert!(ids.iter().any(|i| i.ends_with("a.png")) && ids.iter().any(|i| i.ends_with("a.tlg")), "{ids:?}");
    }
}
