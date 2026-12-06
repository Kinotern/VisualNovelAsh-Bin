//! KAG 的宏做什么：照游戏自己的宏、标签处理函数、TJS 函数，跟着参数看它显示在哪。
//!
//! - 从消息层（`ch`、`emb`、`processCh`）写到**正文层以外**的消息层的、单独记进履历（`historyLayer.store`）的：说话人；
//!   写到正文层的、`drawText` 画的、选项（`link` 里的）：要显示的字。没有显示出来的（立绘名、音声名、文件名）不是给人看的。
//! - 宏里有换页、等点击、清掉正文层的：一句话到它为止。
//!
//! 正文层：宏开始时的当前层；宏里换过当前层的，是结束时的当前层。只认 KAG 的标签、消息层的方法和 `kag.current`，
//! 其余照游戏脚本执行（分支都走、循环走一遍）。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail, ensure};

use crate::ks;
use crate::tjs::ast::{Arg, Args, Binary, Expr, Function, Stmt, Unary, Value};
use crate::tjs::{decompile, parser};

/// 最深调用几层。
const DEPTH: usize = 40;
/// 单次宏/标签分析允许执行的最大语句/调用步数（防止大型 KAGEX 类库多态同名方法组合爆炸）。
const MAX_STEPS: usize = 8_000;

/// 等点击、换页、清屏的标签（清屏只算清正文层的）。
const STOPS: [&str; 5] = ["p", "l", "s", "ct", "cm"];

/// 改流程的标签。
const FLOW: [&str; 4] = ["jump", "call", "return", "s"];

/// KAG 自己的标签里给人看的参数。
const SHOWN: [(&str, &str); 8] =
    [("ch", "text"), ("ruby", "text"), ("link", "hint"), ("button", "hint"), ("clickable", "hint"), ("title", "name"), ("input", "prompt"), ("input", "title")];

/// 一个值：从哪些参数来、是什么。
#[derive(Debug, Clone, Default)]
struct Val {
    from: BTreeSet<String>,
    text: Option<String>,
    dict: Option<Arc<BTreeMap<String, Val>>>,
    /// 对象、变量的写法。
    place: Option<String>,
    func: Option<Arc<Function>>,
    /// 字串的开头（后面是算出来的）：`"txt" + n`。
    prefix: Option<String>,
}

impl Val {
    fn text(s: impl Into<String>) -> Self {
        Self { text: Some(s.into()), ..Self::default() }
    }

    fn place(s: String) -> Self {
        Self { place: Some(s), ..Self::default() }
    }

    /// 两个都可能。
    fn either(mut self, o: Self) -> Self {
        self.from.extend(o.from);
        if self.text != o.text {
            self.text = None;
        }
        if self.place != o.place {
            self.place = self.place.or(o.place);
        }
        self.dict = self.dict.or(o.dict);
        self.func = self.func.or(o.func);
        self
    }

    /// 比较用的写法：函数、字典只看是哪一个。
    fn sig(&self) -> String {
        let ptr = |p: Option<usize>| p.unwrap_or(0);
        format!(
            "{:?}|{:?}|{:?}|{:?}|{:x}|{:x}",
            self.from,
            self.text,
            self.place,
            self.prefix,
            ptr(self.func.as_ref().map(|f| Arc::as_ptr(f) as usize)),
            ptr(self.dict.as_ref().map(|d| Arc::as_ptr(d) as usize))
        )
    }

    /// 由它算出来的。
    fn derived(&self) -> Self {
        Self { from: self.from.clone(), ..Self::default() }
    }
}

/// 层。
#[derive(Debug, Clone, PartialEq, Eq)]
enum Layer {
    /// 宏开始时的当前层。
    Entry,
    Named(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Way {
    /// 消息层的字。
    Ch,
    /// 画在图层上。
    Draw,
    /// 选项。
    Link,
    /// 只进履历。
    History,
}

/// 一处显示。
#[derive(Debug, Clone)]
struct Sink {
    value: Val,
    way: Way,
    layer: Layer,
    /// 走到这里的条件（写着参数的）。
    conds: Vec<(Expr, bool)>,
}

/// 一个宏做什么。
#[derive(Debug, Default)]
struct Info {
    stops: bool,
    clears: bool,
    flows: bool,
    jumps: bool,
    sinks: Vec<Sink>,
    /// 结束时的当前层。
    last: Option<Layer>,
    /// 没有定义的函数（传了参数给它）。
    unknown: Vec<String>,
}

/// 一次使用显示什么。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Shows {
    /// 一句话到它为止。
    pub stops: bool,
    /// 清掉正文层（`cm`、`ct`、正文层上的 `er`）：后面的字从空白的层开始。
    pub clears: bool,
    /// 一定跳走：到下一个标号为止的字不会执行到，是给脚本逐行读的。
    pub jumps: bool,
    /// 说话人。
    pub name: Option<Name>,
    /// 给人看的参数。
    pub texts: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Name {
    /// 哪个参数。
    Arg(String),
    /// 宏里写死的、变量。
    Fixed(String),
}

#[derive(Debug, Clone)]
struct Macro {
    /// 哪份剧本、从哪到哪。
    body: Arc<str>,
}

#[derive(Debug, Clone)]
struct FuncEntry {
    func: Arc<Function>,
    /// 所属类名（顶层函数与闭包为 None）。
    class: Option<String>,
    /// 静态可达性：该函数或其调用链是否可能触及文本显示、当前层切换、标签处理函数或动态求值。
    reaches_display: bool,
}

/// 并行解析单个 `.ks` 或 `.tjs` 成员后产出的中间定义，按确定顺序合并进 [`World`]。
#[derive(Default)]
pub(crate) struct ParsedMember {
    story: Option<(String, Arc<str>)>,
    stmts: Vec<Stmt>,
    macros: Vec<(String, Arc<str>)>,
    computed: Vec<(String, Arc<str>)>,
    broken: Vec<String>,
}

fn contains_ascii_ci(hay: &str, needle: &[u8]) -> bool {
    hay.as_bytes().windows(needle.len()).any(|w| w.eq_ignore_ascii_case(needle))
}

fn ks_may_define(text: &str) -> bool {
    contains_ascii_ci(text, b"macro") || contains_ascii_ci(text, b"iscript") || contains_ascii_ci(text, b"eval")
}

pub(crate) fn parse_tjs_member(name: &str, text: &str) -> ParsedMember {
    let mut out = ParsedMember::default();
    match parser::script(text) {
        Ok(list) => out.stmts = list,
        // 一个式子的数据文件：里面没有定义。
        Err(_) if parser::expression(text).is_ok() => {}
        Err(e) => out.broken.push(format!("{name}: {e:#}")),
    }
    out
}

pub(crate) fn parse_bytecode_member(name: &str, bytes: &[u8], task: Option<&vnab_core::Task>) -> Result<ParsedMember> {
    let mut out = ParsedMember::default();
    match decompile::decompile_for_analysis(bytes, task) {
        Ok(list) => out.stmts = list,
        Err(e) if vnab_core::task::is_cancelled(&e) => return Err(e),
        Err(e) => out.broken.push(format!("{name}: {e:#}")),
    }
    Ok(out)
}

pub(crate) fn parse_ks_member(name: &str, text: &str) -> ParsedMember {
    let mut out = ParsedMember::default();
    let leaf = name.rsplit(['/', '\\']).next().unwrap_or(name).to_lowercase();
    out.story = Some((leaf, text.into()));
    if !ks_may_define(text) {
        return out;
    }
    // 正在定义的宏：名字和从哪开始。
    let mut open: Option<(String, usize)> = None;
    for (range, item) in ks::items(text) {
        match item {
            ks::Item::Script(code) if open.is_none() => match parser::script(code) {
                Ok(list) => out.stmts.extend(list),
                Err(_) if parser::expression(code).is_ok() => {}
                Err(e) => out.broken.push(format!("{name}: {e:#}")),
            },
            ks::Item::Tag { name: tag, args } => {
                let value = |k: &str| args.iter().find(|a| a.0.eq_ignore_ascii_case(k)).map(|a| a.1);
                match tag.to_ascii_lowercase().as_str() {
                    "macro" if open.is_none() => open = value("name").map(|n| (n.to_owned(), range.end)),
                    "endmacro" => {
                        if let Some((n, from)) = open.take() {
                            let body: Arc<str> = text.get(from..range.start).unwrap_or_default().into();
                            match n.strip_prefix('&') {
                                Some(code) => out.computed.push((code.to_owned(), body)),
                                None => out.macros.push((n.to_lowercase(), body)),
                            }
                        }
                    }
                    "eval" if open.is_none() => {
                        if let Some(code) = value("exp") {
                            match parser::code(code) {
                                Ok(list) => out.stmts.extend(list),
                                Err(e) => out.broken.push(format!("{name}: {code}: {e:#}")),
                            }
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    out
}

/// 游戏的全部宏、函数。
#[derive(Debug, Default)]
pub struct World {
    macros: HashMap<String, Macro>,
    /// 剧本名（小写叶名）→ 内容。
    stories: HashMap<String, Arc<str>>,
    functions: HashMap<String, Vec<FuncEntry>>,
    handlers: HashMap<String, Arc<Function>>,
    /// 写死的值。
    globals: HashMap<String, Val>,
    /// 类的直接继承关系（类名 → 父类名列表）。
    supers: HashMap<String, Vec<String>>,
    /// 每个类的同族集合（自身、祖先与派生类），用于在类方法内无接收者调用时过滤无关类。
    related_classes: HashMap<String, HashSet<String>>,
    /// 名字是算出来的宏：(式子, 内容)。
    computed: Vec<(String, Arc<str>)>,
    /// 读不了的脚本。
    broken: Vec<String>,
    /// 赋过值的名字（引用引擎自己的函数等）。
    assigned: BTreeSet<String>,
    cache: Mutex<HashMap<String, Arc<Info>>>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ValWire {
    from: BTreeSet<String>,
    text: Option<String>,
    dict: Option<BTreeMap<String, ValWire>>,
    place: Option<String>,
    func: Option<Function>,
    prefix: Option<String>,
}

impl From<&Val> for ValWire {
    fn from(v: &Val) -> Self {
        Self {
            from: v.from.clone(),
            text: v.text.clone(),
            dict: v.dict.as_ref().map(|d| d.iter().map(|(k, x)| (k.clone(), ValWire::from(x))).collect()),
            place: v.place.clone(),
            func: v.func.as_ref().map(|f| (**f).clone()),
            prefix: v.prefix.clone(),
        }
    }
}

impl From<ValWire> for Val {
    fn from(w: ValWire) -> Self {
        Self {
            from: w.from,
            text: w.text,
            dict: w.dict.map(|d| Arc::new(d.into_iter().map(|(k, x)| (k, Val::from(x))).collect())),
            place: w.place,
            func: w.func.map(Arc::new),
            prefix: w.prefix,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct FuncEntryWire {
    func: Function,
    class: Option<String>,
    reaches_display: bool,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct WorldWire {
    macros: Vec<(String, String)>,
    stories: Vec<(String, String)>,
    functions: Vec<(String, Vec<FuncEntryWire>)>,
    handlers: Vec<(String, Function)>,
    globals: Vec<(String, ValWire)>,
    supers: Vec<(String, Vec<String>)>,
    related_classes: Vec<(String, Vec<String>)>,
    broken: Vec<String>,
    assigned: Vec<String>,
}

impl World {
    /// 合并并行解析出的单个脚本成员。
    pub(crate) fn merge_member(&mut self, m: ParsedMember) {
        if let Some((leaf, text)) = m.story {
            self.stories.insert(leaf, text);
        }
        if !m.stmts.is_empty() {
            self.define(&m.stmts);
        }
        for (k, body) in m.macros {
            self.macros.insert(k, Macro { body });
        }
        self.computed.extend(m.computed);
        self.broken.extend(m.broken);
    }

    /// 加一份 TJS 脚本。读不了的记下来，用到里面的东西才算错。
    #[cfg(test)]
    pub fn add_tjs(&mut self, name: &str, text: &str) {
        self.merge_member(parse_tjs_member(name, text));
    }

    /// 加一份剧本：宏的定义、`iscript`、宏外面的 `eval`。
    #[cfg(test)]
    pub fn add_ks(&mut self, name: &str, text: &str) {
        self.merge_member(parse_ks_member(name, text));
    }

    /// 全部加完：构建类继承索引与静态显示可达性排序，并算出名字是式子的宏。
    pub fn finish(&mut self) -> Result<()> {
        self.build_class_relations();
        self.compute_display_reachability();
        for (code, body) in std::mem::take(&mut self.computed) {
            let e = parser::expression(&code).with_context(|| trf!("宏的名字无法解析：{code}", "cannot parse the macro name: {code}"))?;
            let v = Run::new(self).eval(&e, &mut Frame::default());
            // 没有值的（数组没有这么多项）：这个宏没有名字，引擎里也用不到。
            if let Some(n) = v.text {
                self.macros.insert(n.to_lowercase(), Macro { body });
            }
        }
        Ok(())
    }

    /// 保守裁剪从未被任何宏 `@call` 引用的剧本原文，避免将数十 MB 无关剧情剧本序列化进磁盘缓存。
    pub(crate) fn prune_unused_stories(&mut self) {
        if self.stories.is_empty() {
            return;
        }
        // 若宏或脚本经由 `tagHandlers` 动态派发，可能间接调用 `call`，保守保留全部剧本。
        if self.macros.values().any(|m| contains_ascii_ci(&m.body, b"taghandlers"))
            || self.handlers.values().any(|f| stmts_may_call_taghandler_call(&f.body))
            || self.functions.values().flatten().any(|e| stmts_may_call_taghandler_call(&e.func.body))
        {
            return;
        }
        let mut keep: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<Arc<str>> = self.macros.values().map(|m| m.body.clone()).collect();
        while let Some(body) = queue.pop_front() {
            if !contains_ascii_ci(&body, b"call") {
                continue;
            }
            for (_, item) in ks::items(&body) {
                let ks::Item::Tag { name, args } = item else { continue };
                if !name.eq_ignore_ascii_case("call") {
                    continue;
                }
                let Some((_, storage)) = args.iter().find(|a| a.0.eq_ignore_ascii_case("storage")) else { continue };
                if storage.starts_with(['&', '%']) {
                    // 动态计算目标剧本名，保守保留全部剧本。
                    return;
                }
                let leaf = storage.rsplit(['/', '\\']).next().unwrap_or(storage).to_lowercase();
                if let Some(story) = self.stories.get(&leaf)
                    && keep.insert(leaf)
                {
                    queue.push_back(story.clone());
                }
            }
        }
        self.stories.retain(|k, _| keep.contains(k));
    }

    /// 序列化为压缩字节流，供本地磁盘缓存快速热加载。
    pub(crate) fn to_cache_bytes(&self) -> Result<Vec<u8>> {
        use std::io::Write as _;
        let wire = WorldWire {
            macros: self.macros.iter().map(|(k, m)| (k.clone(), m.body.to_string())).collect(),
            stories: self.stories.iter().map(|(k, s)| (k.clone(), s.to_string())).collect(),
            functions: self
                .functions
                .iter()
                .map(|(k, list)| {
                    (
                        k.clone(),
                        list.iter().map(|e| FuncEntryWire { func: (*e.func).clone(), class: e.class.clone(), reaches_display: e.reaches_display }).collect(),
                    )
                })
                .collect(),
            handlers: self.handlers.iter().map(|(k, f)| (k.clone(), (**f).clone())).collect(),
            globals: self.globals.iter().map(|(k, v)| (k.clone(), ValWire::from(v))).collect(),
            supers: self.supers.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
            related_classes: self.related_classes.iter().map(|(k, v)| (k.clone(), v.iter().cloned().collect())).collect(),
            broken: self.broken.clone(),
            assigned: self.assigned.iter().cloned().collect(),
        };
        let raw = rmp_serde::to_vec(&wire)?;
        let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        enc.write_all(&raw)?;
        Ok(enc.finish()?)
    }

    /// 从磁盘缓存字节流恢复 [`World`]。
    pub(crate) fn from_cache_bytes(bytes: &[u8]) -> Result<Self> {
        use std::io::Read as _;
        let mut raw = Vec::new();
        flate2::read::ZlibDecoder::new(bytes).read_to_end(&mut raw)?;
        let wire: WorldWire = rmp_serde::from_slice(&raw)?;
        Ok(Self {
            macros: wire.macros.into_iter().map(|(k, body)| (k, Macro { body: body.into() })).collect(),
            stories: wire.stories.into_iter().map(|(k, s)| (k, s.into())).collect(),
            functions: wire
                .functions
                .into_iter()
                .map(|(k, list)| {
                    (k, list.into_iter().map(|e| FuncEntry { func: Arc::new(e.func), class: e.class, reaches_display: e.reaches_display }).collect())
                })
                .collect(),
            handlers: wire.handlers.into_iter().map(|(k, f)| (k, Arc::new(f))).collect(),
            globals: wire.globals.into_iter().map(|(k, v)| (k, Val::from(v))).collect(),
            supers: wire.supers.into_iter().collect(),
            related_classes: wire.related_classes.into_iter().map(|(k, v)| (k, v.into_iter().collect())).collect(),
            computed: Vec::new(),
            broken: wire.broken,
            assigned: wire.assigned.into_iter().collect(),
            cache: Mutex::default(),
        })
    }

    fn build_class_relations(&mut self) {
        let mut all_classes: HashSet<String> = HashSet::new();
        let mut children: HashMap<String, Vec<String>> = HashMap::new();
        for (sub, parents) in &self.supers {
            all_classes.insert(sub.clone());
            for p in parents {
                all_classes.insert(p.clone());
                children.entry(p.clone()).or_default().push(sub.clone());
            }
        }
        for list in self.functions.values() {
            for e in list {
                if let Some(c) = &e.class {
                    all_classes.insert(c.clone());
                }
            }
        }
        self.related_classes.clear();
        for cls in all_classes {
            let mut set = HashSet::new();
            set.insert(cls.clone());
            // 全部祖先类（继承调用父类方法）。
            let mut q = VecDeque::from([cls.clone()]);
            while let Some(cur) = q.pop_front() {
                if let Some(ps) = self.supers.get(&cur) {
                    for p in ps {
                        if set.insert(p.clone()) {
                            q.push_back(p.clone());
                        }
                    }
                }
            }
            // 全部派生类（父类虚调用子类重写方法）。
            let mut q = VecDeque::from([cls.clone()]);
            while let Some(cur) = q.pop_front() {
                if let Some(cs) = children.get(&cur) {
                    for ch in cs {
                        if set.insert(ch.clone()) {
                            q.push_back(ch.clone());
                        }
                    }
                }
            }
            self.related_classes.insert(cls, set);
        }
    }

    /// 单遍 AST 扫描 + 反向调用图 BFS：标出可能触及显示/层切换/标签处理的函数，并将其排在同名方法前部。
    fn compute_display_reachability(&mut self) {
        let mut direct_names: Vec<String> = Vec::new();
        let mut reverse: HashMap<String, Vec<(String, usize)>> = HashMap::new();
        let mut direct_flags: Vec<(String, usize)> = Vec::new();
        for (name, list) in &self.functions {
            for (idx, entry) in list.iter().enumerate() {
                let (direct, callees) = scan_display_calls(&entry.func.body, &self.functions, &self.assigned);
                if direct {
                    direct_flags.push((name.clone(), idx));
                    direct_names.push(name.clone());
                }
                for callee in callees {
                    reverse.entry(callee).or_default().push((name.clone(), idx));
                }
            }
        }
        for (name, idx) in direct_flags {
            if let Some(e) = self.functions.get_mut(&name).and_then(|l| l.get_mut(idx)) {
                e.reaches_display = true;
            }
        }
        let mut seen_names: HashSet<String> = HashSet::new();
        let mut queue: VecDeque<String> = VecDeque::new();
        for n in direct_names {
            if seen_names.insert(n.clone()) {
                queue.push_back(n);
            }
        }
        while let Some(callee) = queue.pop_front() {
            if let Some(callers) = reverse.get(&callee) {
                for (caller_name, idx) in callers {
                    if let Some(e) = self.functions.get_mut(caller_name).and_then(|l| l.get_mut(*idx)) {
                        e.reaches_display = true;
                    }
                    if seen_names.insert(caller_name.clone()) {
                        queue.push_back(caller_name.clone());
                    }
                }
            }
        }
        for list in self.functions.values_mut() {
            if list.len() > 1 {
                list.sort_by_key(|e| !e.reaches_display);
            }
        }
    }

    /// 函数、类的方法、标签处理函数、写死的值。
    fn define(&mut self, list: &[Stmt]) {
        for s in list {
            match s {
                Stmt::Function(f) => self.function_in(f.name.clone().unwrap_or_default(), f.clone(), None),
                Stmt::Class(c) => {
                    let parents: Vec<String> = c.extends.iter().filter_map(path).map(|p| p.rsplit('.').next().unwrap_or(&p).to_owned()).collect();
                    if !parents.is_empty() {
                        self.supers.entry(c.name.clone()).or_default().extend(parents);
                    }
                    for m in &c.body {
                        if let Stmt::Function(f) = m {
                            self.function_in(f.name.clone().unwrap_or_default(), f.clone(), Some(c.name.clone()));
                        }
                    }
                }
                Stmt::Block(b) => self.define(b),
                Stmt::If(_, a, b) => {
                    self.define(std::slice::from_ref(a));
                    if let Some(b) = b {
                        self.define(std::slice::from_ref(b));
                    }
                }
                Stmt::Try(a, _, b) => {
                    self.define(std::slice::from_ref(a));
                    self.define(std::slice::from_ref(b));
                }
                Stmt::Var(list) => {
                    for (n, e) in list {
                        if let Some(e) = e {
                            self.assign(n.clone(), e);
                        }
                    }
                }
                Stmt::Expr(e) => self.define_expr(e),
                _ => {}
            }
        }
    }

    fn define_expr(&mut self, e: &Expr) {
        match e {
            Expr::Assign(None, l, r) => {
                if let Expr::Index(o, k) = l.as_ref()
                    && path(o).is_some_and(|p| p.ends_with("tagHandlers"))
                    && let Expr::Const(Value::Str(k)) = k.as_ref()
                {
                    if let Some(f) = closure(r) {
                        self.handlers.insert(k.to_lowercase(), Arc::new(f.clone()));
                    }
                    return;
                }
                let Some(p) = path(l) else { return };
                if let Some(f) = closure(r) {
                    if let Some((o, k)) = p.rsplit_once('.')
                        && o.ends_with("tagHandlers")
                    {
                        self.handlers.insert(k.to_lowercase(), Arc::new(f.clone()));
                    }
                    self.function_in(p.rsplit('.').next().unwrap_or(&p).to_owned(), f.clone(), None);
                    return;
                }
                self.assign(p, r);
            }
            Expr::Comma(a, b) => {
                self.define_expr(a);
                self.define_expr(b);
            }
            _ => {}
        }
    }

    fn function_in(&mut self, name: String, f: Function, class: Option<String>) {
        self.functions.entry(name).or_default().push(FuncEntry { func: Arc::new(f), class, reaches_display: false });
    }

    fn assign(&mut self, path: String, e: &Expr) {
        // 赋过几次的不是写死的。
        if !self.assigned.insert(path.clone()) {
            self.globals.remove(&path);
            return;
        }
        let v = constant(e);
        if v.text.is_some() || v.dict.is_some() {
            self.globals.insert(path, v);
        }
    }

    /// 宏的内容（KAG 剧本原文）；不是宏的（标准标签、标签处理函数）是 None。
    pub fn macro_body(&self, tag: &str) -> Option<&str> {
        self.macros.get(&tag.to_lowercase()).map(|m| &*m.body)
    }

    /// 游戏自己定义了这个标签（宏、标签处理函数）：意思照游戏的，不是 KAG 的标准标签。
    pub fn defines(&self, tag: &str) -> bool {
        let tag = tag.to_lowercase();
        self.macros.contains_key(&tag) || self.handlers.contains_key(&tag)
    }

    /// 标签的这次使用显示什么。`args`：参数名和值。
    pub fn shows(&self, tag: &str, args: &[(&str, &str)]) -> Result<Shows> {
        let tag = tag.to_lowercase();
        if !self.macros.contains_key(&tag) && !self.handlers.contains_key(&tag) {
            let texts = args.iter().filter(|a| SHOWN.iter().any(|s| s.0 == tag && a.0.eq_ignore_ascii_case(s.1))).map(|a| a.0.to_owned()).collect();
            let stops = STOPS.contains(&tag.as_str()) || FLOW.contains(&tag.as_str()) || tag == "er";
            let clears = matches!(tag.as_str(), "cm" | "ct" | "er");
            let jumps = tag == "jump" && !args.iter().any(|a| a.0.eq_ignore_ascii_case("cond"));
            return Ok(Shows { stops, clears, jumps, name: None, texts });
        }
        let info = self.info(&tag)?;
        // 看不到的脚本里可能有这个函数：看不出显示什么。
        if !info.unknown.is_empty() && !self.broken.is_empty() {
            bail!(
                "{}",
                trf!(
                    "看不出宏 {tag} 显示什么：函数 {} 没有找到，有看不到的脚本：{}",
                    "cannot tell what macro {tag} shows: function {} not found, unreadable scripts: {}",
                    info.unknown.join(" "),
                    self.broken.iter().take(5).cloned().collect::<Vec<_>>().join("；")
                )
            );
        }
        let text_layer = info.last.clone().unwrap_or(Layer::Entry);
        let mut out = Shows { stops: info.stops || info.flows, clears: info.clears, jumps: info.jumps, ..Shows::default() };
        // 正文层的字、别的消息层和履历的、画出来的。
        let (mut body, mut names, mut drawn): (Vec<String>, Vec<Name>, Vec<String>) = Default::default();
        for s in &info.sinks {
            // 写成式子的参数看不出来；没写的是 void。
            let arg = |n: &str| match args.iter().find(|a| a.0 == n) {
                Some((_, v)) if v.starts_with(['&', '%']) => None,
                Some((_, v)) => Some(Some((*v).to_owned())),
                None => Some(None),
            };
            if !s.conds.iter().all(|(e, want)| holds(e, &arg).is_none_or(|v| v == *want)) {
                continue;
            }
            // `txt*`：这样开头、后面是数的参数。
            let is = |f: &str, a: &str| match f.strip_suffix('*') {
                Some(p) => a.strip_prefix(p).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())),
                None => f == a,
            };
            let given = args.iter().map(|a| a.0).filter(|a| s.value.from.iter().any(|f| is(f, a))).map(str::to_owned);
            match s.way {
                Way::Ch if s.layer == text_layer => body.extend(given),
                Way::Link => body.extend(given),
                Way::Draw => drawn.extend(given),
                Way::Ch | Way::History => {
                    let given: Vec<Name> = given.map(Name::Arg).collect();
                    if given.is_empty() && s.value.from.is_empty() && s.way == Way::Ch {
                        names.extend(s.value.text.clone().or_else(|| s.value.place.clone().map(|p| format!("{{{p}}}"))).map(Name::Fixed));
                    }
                    names.extend(given);
                }
            }
        }
        names.retain(|n| !matches!(n, Name::Arg(a) if body.contains(a)));
        names.sort_by_key(|n| format!("{n:?}"));
        names.dedup();
        out.texts = body;
        match names.as_slice() {
            [one] => {
                drawn.retain(|d| *one != Name::Arg(d.clone()));
                out.name = Some(one.clone());
            }
            // 一次写好几样的（邮件等）不是说话人。
            many => out.texts.extend(many.iter().filter_map(|n| if let Name::Arg(a) = n { Some(a.clone()) } else { None })),
        }
        out.texts.extend(drawn);
        out.texts.sort();
        out.texts.dedup();
        Ok(out)
    }

    fn info(&self, tag: &str) -> Result<Arc<Info>> {
        if let Ok(c) = self.cache.lock()
            && let Some(i) = c.get(tag)
        {
            return Ok(i.clone());
        }
        let mut run = Run::new(self);
        run.tag(tag, None, &[])?;
        let last = run.cur.clone();
        let info = Arc::new(Info { stops: run.stops, clears: run.clears, flows: run.flows, jumps: run.jumps, sinks: run.sinks, last, unknown: run.unknown });
        if let Ok(mut c) = self.cache.lock() {
            c.insert(tag.to_owned(), info.clone());
        }
        Ok(info)
    }
}

/// 递归扫描语句体中是否存在对 `tagHandlers` 的 `call` 或动态索引调用（用于保守决定是否裁剪 `stories`）。
fn stmts_may_call_taghandler_call(stmts: &[Stmt]) -> bool {
    fn expr_hits(e: &Expr) -> bool {
        let mut hit = false;
        e.each(&mut |sub| {
            if hit {
                return;
            }
            match sub {
                Expr::Func(f) => hit |= stmts_may_call_taghandler_call(&f.body),
                Expr::Call(callee, _) => match callee.as_ref() {
                    Expr::Member(o, n) if n.eq_ignore_ascii_case("call") && path(o).is_some_and(|p| p.ends_with("tagHandlers")) => hit = true,
                    Expr::Index(o, k) if path(o).is_some_and(|p| p.ends_with("tagHandlers")) => {
                        hit |= !matches!(k.as_ref(), Expr::Const(Value::Str(s)) if !s.eq_ignore_ascii_case("call"));
                    }
                    _ => {}
                },
                _ => {}
            }
        });
        hit
    }
    stmts.iter().any(|s| match s {
        Stmt::Function(f) => stmts_may_call_taghandler_call(&f.body),
        Stmt::Class(c) => stmts_may_call_taghandler_call(&c.body),
        Stmt::Property(p) => {
            p.getter.as_ref().is_some_and(|b| stmts_may_call_taghandler_call(b)) || p.setter.as_ref().is_some_and(|(_, b)| stmts_may_call_taghandler_call(b))
        }
        other => {
            let mut hit = false;
            other.each(&mut |e| {
                if !hit {
                    hit = expr_hits(e);
                }
            });
            hit
        }
    })
}

/// 扫描函数体：是否直接触及显示/层切换/标签处理/动态求值/未知裸函数，以及它调用的全部函数/方法名。
fn scan_display_calls(stmts: &[Stmt], known_fns: &HashMap<String, Vec<FuncEntry>>, assigned: &BTreeSet<String>) -> (bool, Vec<String>) {
    fn visit_expr(e: &Expr, known_fns: &HashMap<String, Vec<FuncEntry>>, assigned: &BTreeSet<String>, direct: &mut bool, callees: &mut HashSet<String>) {
        e.each(&mut |sub| match sub {
            Expr::Func(f) => visit_stmts(&f.body, known_fns, assigned, direct, callees),
            Expr::Assign(_, l, _) => {
                if path(l).is_some_and(|p| is_current(&p)) {
                    *direct = true;
                }
            }
            Expr::Unary(Unary::Eval, _) => *direct = true,
            Expr::Call(callee, _) => match callee.as_ref() {
                Expr::Member(o, n) => {
                    if n == "processCh"
                        || n == "drawText"
                        || (n == "store" && path(o).is_some_and(|p| p.ends_with("historyLayer")))
                        || path(o).is_some_and(|p| p.ends_with("tagHandlers"))
                    {
                        *direct = true;
                    } else {
                        callees.insert(n.clone());
                    }
                }
                Expr::Index(o, k) => {
                    if path(o).is_some_and(|p| p.ends_with("tagHandlers")) {
                        *direct = true;
                    } else if let Expr::Const(Value::Str(n)) = k.as_ref() {
                        callees.insert(n.clone());
                    } else {
                        *direct = true;
                    }
                }
                Expr::Symbol(s) => {
                    if !known_fns.contains_key(s) && !assigned.contains(s) {
                        *direct = true;
                    } else {
                        callees.insert(s.clone());
                    }
                }
                _ => *direct = true,
            },
            _ => {}
        });
    }
    fn visit_stmts(stmts: &[Stmt], known_fns: &HashMap<String, Vec<FuncEntry>>, assigned: &BTreeSet<String>, direct: &mut bool, callees: &mut HashSet<String>) {
        for s in stmts {
            match s {
                Stmt::Function(f) => visit_stmts(&f.body, known_fns, assigned, direct, callees),
                Stmt::Class(c) => visit_stmts(&c.body, known_fns, assigned, direct, callees),
                Stmt::Property(p) => {
                    if let Some(b) = &p.getter {
                        visit_stmts(b, known_fns, assigned, direct, callees);
                    }
                    if let Some((_, b)) = &p.setter {
                        visit_stmts(b, known_fns, assigned, direct, callees);
                    }
                }
                other => other.each(&mut |e| visit_expr(e, known_fns, assigned, direct, callees)),
            }
        }
    }
    let mut direct = false;
    let mut callees = HashSet::new();
    visit_stmts(stmts, known_fns, assigned, &mut direct, &mut callees);
    (direct, callees.into_iter().collect())
}

/// 占位（`\u{1}第几个实参`）换回实参的来源。
fn actual(v: &Val, args: &[Val]) -> Val {
    let mut out = v.clone();
    if v.from.iter().any(|s| s.starts_with('\u{1}')) {
        out.from = v
            .from
            .iter()
            .flat_map(|s| match s.strip_prefix('\u{1}').and_then(|n| n.parse::<usize>().ok()) {
                Some(n) => args.get(n).map(|a| a.from.clone()).unwrap_or_default(),
                None => BTreeSet::from([s.clone()]),
            })
            .collect();
    }
    if let Some(d) = &v.dict
        && d.values().any(|x| x.from.iter().any(|s| s.starts_with('\u{1}')))
    {
        out.dict = Some(Arc::new(d.iter().map(|(k, x)| (k.clone(), actual(x, args))).collect()));
    }
    out
}

/// `a.b.c` 的写法。
fn path(e: &Expr) -> Option<String> {
    match e {
        Expr::Symbol(s) => Some(s.clone()),
        Expr::Global => Some("global".into()),
        Expr::This => Some("this".into()),
        Expr::Member(o, n) => {
            let o = path(o)?;
            Some(if o == "global" { n.clone() } else { format!("{o}.{n}") })
        }
        Expr::Index(o, k) => match k.as_ref() {
            Expr::Const(Value::Str(k)) => Some(format!("{}.{k}", path(o)?)),
            Expr::Const(Value::Int(k)) => Some(format!("{}.{k}", path(o)?)),
            _ => None,
        },
        _ => None,
    }
}

/// 当前层：`kag.current`、`incontextof kag` 里的 `current`。
fn is_current(p: &str) -> bool {
    matches!(p, "kag.current" | "current" | "this.current")
}

fn closure(e: &Expr) -> Option<&Function> {
    match e {
        Expr::Func(f) => Some(f),
        Expr::Binary(Binary::Incontextof, f, _) => closure(f),
        _ => None,
    }
}

fn shown(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.clone()),
        Value::Int(n) => Some(n.to_string()),
        _ => None,
    }
}

/// 写死的值。
fn constant(e: &Expr) -> Val {
    let dict = |m: BTreeMap<String, Val>| Val { dict: Some(Arc::new(m)), ..Val::default() };
    match e {
        Expr::Const(v) => Val { text: shown(v), ..Val::default() },
        Expr::Array(list) => dict(list.iter().enumerate().filter_map(|(n, e)| Some((n.to_string(), constant(e.as_ref()?)))).collect()),
        Expr::ConstArray(list) => dict(list.iter().enumerate().map(|(n, e)| (n.to_string(), constant(e))).collect()),
        Expr::Dict(list) | Expr::ConstDict(list) => dict(list.iter().filter_map(|(k, v)| Some((constant(k).text?, constant(v)))).collect()),
        _ => Val::default(),
    }
}

/// 条件成不成立：只看参数，看不出来的是 None。
fn holds(e: &Expr, arg: &dyn Fn(&str) -> Option<Option<String>>) -> Option<bool> {
    let truth = |v: &Option<String>| v.as_ref().is_some_and(|s| !s.is_empty() && s != "0");
    match e {
        Expr::Unary(Unary::Not, a) => holds(a, arg).map(|v| !v),
        Expr::Binary(Binary::Or, a, b) => match (holds(a, arg), holds(b, arg)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
        Expr::Binary(Binary::And, a, b) => match (holds(a, arg), holds(b, arg)) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        Expr::Binary(op @ (Binary::Eq | Binary::DiscEq | Binary::Ne | Binary::DiscNe), a, b) => {
            let same = concrete(a, arg)? == concrete(b, arg)?;
            Some(same == matches!(op, Binary::Eq | Binary::DiscEq))
        }
        _ => concrete(e, arg).map(|v| truth(&v)),
    }
}

/// 参数、常量的值（void 是 Some(None)）。
fn concrete(e: &Expr, arg: &dyn Fn(&str) -> Option<Option<String>>) -> Option<Option<String>> {
    match e {
        Expr::Void => Some(None),
        Expr::Const(v) => Some(shown(v)),
        Expr::Member(o, n) if path(o).as_deref() == Some("mp") => arg(n),
        Expr::Member(o, n) if n == "length" => concrete(o, arg)?.map(|s| Some(s.encode_utf16().count().to_string())),
        Expr::Call(c, Args::List(list)) => {
            let Expr::Member(o, n) = c.as_ref() else { return None };
            let s = concrete(o, arg)??;
            match (n.as_str(), list.as_slice()) {
                ("charAt", [Arg::Plain(Some(k))]) => {
                    let k: usize = concrete(k, arg)??.parse().ok()?;
                    Some(Some(s.chars().nth(k).map(String::from).unwrap_or_default()))
                }
                ("indexOf", [Arg::Plain(Some(x))]) => {
                    let x = concrete(x, arg)??;
                    Some(Some(s.find(&x).map_or(-1, |n| s.get(..n).unwrap_or_default().encode_utf16().count() as i64).to_string()))
                }
                _ => None,
            }
        }
        _ => None,
    }
}

/// 条件里写到的参数。
fn mentions(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::Unary(_, a) => mentions(a, out),
        Expr::Binary(_, a, b) => {
            mentions(a, out);
            mentions(b, out);
        }
        Expr::Member(o, n) if path(o).as_deref() == Some("mp") => out.push(n.clone()),
        Expr::Member(o, _) => mentions(o, out),
        Expr::Call(c, Args::List(list)) => {
            mentions(c, out);
            for a in list {
                if let Arg::Plain(Some(e)) = a {
                    mentions(e, out);
                }
            }
        }
        _ => {}
    }
}

/// 函数里的变量。
#[derive(Debug, Default, Clone)]
struct Frame {
    vars: HashMap<String, Val>,
    result: Val,
}

/// 一次函数调用做了什么（条件只记它里面的）：同样的调用再来时照着重放。
#[derive(Debug)]
struct Effect {
    result: Val,
    sinks: Vec<Sink>,
    cur: Option<Layer>,
    link: bool,
    stops: bool,
    clears: bool,
    flows: bool,
    jumps: bool,
    unknown: Vec<String>,
    heap: Vec<(String, Val)>,
}

/// 执行一个宏。
struct Run<'a> {
    world: &'a World,
    /// 宏的参数（`mp`）。
    args: Vec<HashMap<String, Val>>,
    /// 最外面的宏：没写的参数都算它的。
    heap: HashMap<String, Val>,
    /// `run_call` 嵌套写回日志（按写操作数还原，避免每次调用整表克隆 `heap`）。
    heap_log: Vec<(String, Option<Val>)>,
    heap_depth: usize,
    cur: Option<Layer>,
    link: bool,
    stops: bool,
    clears: bool,
    flows: bool,
    jumps: bool,
    sinks: Vec<Sink>,
    conds: Vec<(Expr, bool)>,
    stack: Vec<String>,
    /// 正在执行的 TJS 函数指针集合（O(1) 防递归，避免每次调用分配格式化字符串）。
    active_fns: HashSet<usize>,
    /// 当前 TJS 方法调用栈所属类名（供无接收者调用按类继承族过滤无关类）。
    class_stack: Vec<Option<String>>,
    /// 已执行步数（受 [`MAX_STEPS`] 预算约束，防大型 KAGEX 多态调用爆炸）。
    steps: usize,
    unknown: Vec<String>,
    /// 在几层看不出走不走的分支里。
    branch: usize,
    /// 算过的调用：（函数、实参、当前层、是否在链接里）→ 它做了什么。
    done: HashMap<(usize, String), Arc<Effect>>,
    /// 记过的显示。
    seen: HashSet<String>,
    /// TJS 求值里回调标签时遇到的首个错误（防止吞错）。
    err: Option<anyhow::Error>,
}

impl<'a> Run<'a> {
    fn new(world: &'a World) -> Self {
        Self {
            world,
            args: Vec::new(),
            heap: HashMap::new(),
            heap_log: Vec::new(),
            heap_depth: 0,
            cur: None,
            link: false,
            stops: false,
            clears: false,
            flows: false,
            jumps: false,
            sinks: Vec::new(),
            conds: Vec::new(),
            stack: Vec::new(),
            active_fns: HashSet::new(),
            class_stack: Vec::new(),
            steps: 0,
            unknown: Vec::new(),
            branch: 0,
            done: HashMap::new(),
            seen: HashSet::new(),
            err: None,
        }
    }

    fn call_depth(&self) -> usize {
        self.stack.len() + self.active_fns.len()
    }

    fn tick(&mut self) -> bool {
        if self.steps >= MAX_STEPS {
            return false;
        }
        self.steps += 1;
        true
    }

    fn write_heap(&mut self, k: String, v: Val) {
        let prev = self.heap.insert(k.clone(), v);
        if self.heap_depth > 0 {
            self.heap_log.push((k, prev));
        }
    }

    fn layer(&self) -> Layer {
        self.cur.clone().unwrap_or(Layer::Entry)
    }

    fn sink(&mut self, value: Val, way: Way, layer: Layer) {
        let conds = self.conds.clone();
        self.put(Sink { value, way, layer, conds });
    }

    /// 记一处显示；一样的只记一次。
    fn put(&mut self, s: Sink) {
        if self.seen.insert(format!("{}|{:?}|{:?}|{:?}", s.value.sig(), s.way, s.layer, s.conds)) {
            self.sinks.push(s);
        }
    }

    /// 参数：最外面的宏里没写的也算参数。
    fn arg(&self, n: &str) -> Val {
        match self.args.last() {
            Some(a) => match a.get(n) {
                Some(v) => v.clone(),
                None if self.args.len() == 1 => Val { from: BTreeSet::from([n.to_owned()]), ..Val::default() },
                None => Val::default(),
            },
            None => Val::default(),
        }
    }

    /// 标签的参数值：`%a`、`%a|b`、`&式子`。
    fn attr(&mut self, v: &str) -> Result<Val> {
        if let Some(n) = v.strip_prefix('%') {
            let (n, other) = n.split_once('|').map_or((n, None), |(n, o)| (n, Some(o)));
            let a = self.arg(n);
            return Ok(match other {
                Some(o) => a.either(Val::text(o)),
                None => a,
            });
        }
        if let Some(code) = v.strip_prefix('&') {
            return self.code(code);
        }
        Ok(Val::text(v))
    }

    /// 执行一个标签。`given`：在宏里写的参数；没有的是最外面。
    fn tag(&mut self, tag: &str, given: Option<HashMap<String, Val>>, raw: &[(&str, &str)]) -> Result<()> {
        let tag = tag.to_lowercase();
        ensure!(self.call_depth() < DEPTH, "{}", trf!("宏套得太深：{}", "macros nested too deeply: {}", self.stack.join(" > ")));
        if !self.tick() {
            return Ok(());
        }
        if let Some(m) = self.world.macros.get(&tag) {
            if self.stack.contains(&tag) {
                return Ok(());
            }
            self.stack.push(tag.clone());
            self.args.push(given.unwrap_or_default());
            let r = self.body(&m.body).with_context(|| trf!("宏 {tag}", "macro {tag}"));
            self.args.pop();
            self.stack.pop();
            return r;
        }
        if let Some(f) = self.world.handlers.get(&tag) {
            if self.stack.contains(&tag) {
                return Ok(());
            }
            self.stack.push(tag);
            let dict = match given {
                Some(g) => Val { dict: Some(Arc::new(g.into_iter().collect())), ..Val::default() },
                // 最外面：参数都是它的。
                None => Val::place("\0elm".into()),
            };
            self.call(f, None, vec![dict]);
            self.stack.pop();
            if let Some(e) = self.err.take() {
                return Err(e);
            }
            return Ok(());
        }
        let given = given.unwrap_or_default();
        let get = |k: &str| given.iter().find(|a| a.0.eq_ignore_ascii_case(k)).map(|a| a.1.clone());
        match tag.as_str() {
            "ch" => {
                let way = if self.link { Way::Link } else { Way::Ch };
                if let Some(v) = get("text") {
                    let l = self.layer();
                    self.sink(v, way, l);
                }
            }
            "emb" | "eval" => {
                if let Some((_, code)) = raw.iter().find(|a| a.0.eq_ignore_ascii_case("exp")) {
                    // 式子整个是参数、展不开：值从这个参数来。
                    let v = match self.expand(code)? {
                        Some(code) => self.code(&code)?,
                        None => self.attr(code)?.derived(),
                    };
                    if tag == "emb" {
                        let l = self.layer();
                        self.sink(v, if self.link { Way::Link } else { Way::Ch }, l);
                    }
                }
            }
            "link" => self.link = true,
            "endlink" => self.link = false,
            "current" => {
                if let Some(v) = get("layer") {
                    let n = v
                        .text
                        .or(v.place)
                        .unwrap_or_else(|| raw.iter().find(|a| a.0.eq_ignore_ascii_case("layer")).map(|a| a.1.to_owned()).unwrap_or_default());
                    self.cur = Some(Layer::Named(format!("layer {n}")));
                }
            }
            "er" => {
                self.stops |= self.cur.is_none();
                self.clears |= self.cur.is_none();
            }
            "cm" | "ct" => {
                self.stops = true;
                self.clears = true;
            }
            t if STOPS.contains(&t) => self.stops = true,
            t if FLOW.contains(&t) && t != "call" => {
                self.flows = true;
                self.jumps |= t == "jump" && self.conds.is_empty() && self.branch == 0;
            }
            "call" => {
                let (Some(storage), target) = (get("storage"), get("target")) else { return Ok(()) };
                // 算出来的剧本名：看不出去哪。
                let Some(storage) = storage.text else { return Ok(()) };
                let leaf = storage.rsplit(['/', '\\']).next().unwrap_or(&storage).to_lowercase();
                let Some(t) = self.world.stories.get(&leaf) else { return Ok(()) };
                let key = format!("{leaf}{}", target.as_ref().and_then(|t| t.text.clone()).unwrap_or_default());
                if self.stack.contains(&key) {
                    return Ok(());
                }
                let t = t.clone();
                let from = match target.and_then(|t| t.text) {
                    Some(label) => after_label(&t, &label).with_context(|| trf!("{leaf} 里没有标号 {label}", "no label {label} in {leaf}"))?,
                    None => 0,
                };
                self.stack.push(key);
                let r = self.body(t.get(from..).unwrap_or_default());
                self.stack.pop();
                r?;
            }
            _ => {}
        }
        Ok(())
    }

    /// 展开 `%a`、`%a|b`、`&式子`；看不出是什么的是 None。
    fn expand(&mut self, v: &str) -> Result<Option<String>> {
        let Some(name) = v.strip_prefix('%') else {
            return Ok(match v.starts_with('&') {
                true => self.attr(v)?.text,
                false => Some(v.to_owned()),
            });
        };
        let (n, other) = name.split_once('|').map_or((name, ""), |(n, o)| (n, o));
        let a = self.arg(n);
        Ok(match a.text {
            Some(t) if a.from.is_empty() => Some(t),
            // 里面的宏没写这个参数。
            None if a.from.is_empty() => Some(other.to_owned()),
            _ => None,
        })
    }

    /// 走不走这个条件：看得出来的照走，最外面的宏里看参数的记下来（用的时候再看），别的当会走。
    fn take(&mut self, e: &Expr, want: bool) -> bool {
        let outer = self.args.len() == 1;
        let last = self.args.last();
        let arg = |n: &str| match last.and_then(|a| a.get(n)) {
            Some(v) if v.from.is_empty() && v.text.is_some() => Some(v.text.clone()),
            Some(_) => None,
            None if outer => None,
            None => Some(None),
        };
        if let Some(v) = holds(e, &arg) {
            return v == want;
        }
        let mut names = Vec::new();
        mentions(e, &mut names);
        if outer && names.iter().all(|n| !last.is_some_and(|a| a.contains_key(n))) {
            self.conds.push((e.clone(), want));
        }
        true
    }

    /// `exp=`、`&` 后面的：引擎按脚本执行，值是最后一个式子。
    fn code(&mut self, code: &str) -> Result<Val> {
        let list = parser::code(code).with_context(|| trf!("式子无法解析：{code}", "cannot parse: {code}"))?;
        let mut f = Frame::default();
        let mut last = Val::default();
        for s in &list {
            match s {
                Stmt::Expr(e) => last = self.eval(e, &mut f),
                s => self.stmt(s, &mut f),
            }
            if let Some(e) = self.err.take() {
                return Err(e);
            }
        }
        Ok(last)
    }

    /// 宏的内容，或者剧本从某处起到 `return`。
    fn body(&mut self, text: &str) -> Result<()> {
        let base = self.conds.len();
        // 每层 if：条件从哪开始、之前各分支的条件、这个分支走不走。
        let mut ifs: Vec<(usize, Vec<Expr>, bool)> = Vec::new();
        for (_, item) in ks::items(text) {
            if !self.tick() {
                break;
            }
            let (name, raw) = match item {
                ks::Item::Script(code) => {
                    let list = parser::script(code).with_context(|| trf!("iscript 无法解析", "cannot parse iscript"))?;
                    let mut f = Frame::default();
                    self.block(&list, &mut f);
                    if let Some(e) = self.err.take() {
                        return Err(e);
                    }
                    continue;
                }
                ks::Item::Tag { name, args } => (name, args),
                _ => continue,
            };
            let lower = name.to_ascii_lowercase();
            let value = |k: &str| raw.iter().find(|a| a.0.eq_ignore_ascii_case(k)).map(|a| a.1);
            // 参数先展开；展不开的当看不出来（引擎自己的变量）。
            let cond = |run: &mut Self, code: Option<&str>| -> Result<Option<Expr>> {
                let Some(code) = code else { return Ok(None) };
                let Some(code) = run.expand(code)? else { return Ok(Some(Expr::Global)) };
                // 空的式子是 void。
                if code.trim().is_empty() {
                    return Ok(Some(Expr::Void));
                }
                let e = parser::expression(&code).with_context(|| trf!("条件无法解析：{code}", "cannot parse the condition: {code}"))?;
                Ok(Some(e))
            };
            let idle = ifs.iter().any(|i| !i.2);
            match lower.as_str() {
                "if" | "ignore" => {
                    let e = if idle { None } else { cond(self, value("exp"))? };
                    let mark = self.conds.len();
                    let go = e.as_ref().is_none_or(|e| self.take(e, lower == "if"));
                    self.branch += 1;
                    ifs.push((mark, e.into_iter().collect(), go));
                    continue;
                }
                "elsif" | "else" => {
                    let outer = ifs.iter().rev().skip(1).any(|i| !i.2);
                    let Some((mark, mut seen, _)) = ifs.pop() else { continue };
                    self.conds.truncate(mark);
                    let e = if outer { None } else { cond(self, value("exp"))? };
                    let mut go = !outer;
                    for s in &seen {
                        go = go && self.take(s, false);
                    }
                    if let Some(e) = e {
                        go = go && self.take(&e, true);
                        seen.push(e);
                    }
                    ifs.push((mark, seen, go));
                    continue;
                }
                "endif" | "endignore" => {
                    if let Some((mark, ..)) = ifs.pop() {
                        self.conds.truncate(mark);
                        self.branch -= 1;
                    }
                    continue;
                }
                _ if idle => continue,
                "return" => break,
                _ => {}
            }
            let only = cond(self, value("cond"))?;
            let mark = self.conds.len();
            let unsure = usize::from(only.is_some());
            if only.is_some_and(|e| !self.take(&e, true)) {
                self.conds.truncate(mark);
                continue;
            }
            let mut given: HashMap<String, Val> = HashMap::new();
            for (k, v) in &raw {
                if *k == "*" {
                    if let Some(a) = self.args.last() {
                        given.extend(a.clone());
                    }
                    // 最外面的宏的参数全转过去。
                    if self.args.len() == 1 {
                        given.insert("*".into(), Val::default());
                    }
                } else if !matches!(*k, "exp" | "cond") {
                    let v = self.attr(v)?;
                    given.insert((*k).to_owned(), v);
                }
            }
            self.branch += unsure;
            let r = self.pass(&lower, given, &raw);
            self.branch -= unsure;
            r?;
            self.conds.truncate(mark);
        }
        self.branch -= ifs.len();
        self.conds.truncate(base);
        Ok(())
    }

    /// 宏里的标签；`*` 把外面的参数全转过去（外面没写明的也算）。
    fn pass(&mut self, tag: &str, mut given: HashMap<String, Val>, raw: &[(&str, &str)]) -> Result<()> {
        if given.remove("*").is_none() {
            return self.tag(tag, Some(given), raw);
        }
        // 里面的宏没写的参数还是外面的：当作还在最外面，写明的优先。
        let outer = std::mem::take(&mut self.args);
        let r = match self.world.macros.get(tag) {
            Some(m) if !self.stack.contains(&tag.to_owned()) => {
                self.stack.push(tag.to_owned());
                self.args = vec![given];
                let r = self.body(&m.body).with_context(|| trf!("宏 {tag}", "macro {tag}"));
                self.stack.pop();
                r
            }
            _ => self.tag(tag, Some(given), raw),
        };
        self.args = outer;
        r
    }

    // ───────────────────────────── TJS ─────────────────────────────

    fn call(&mut self, f: &Arc<Function>, class: Option<&str>, args: Vec<Val>) -> Val {
        let ptr = Arc::as_ptr(f) as usize;
        if self.call_depth() >= DEPTH || self.err.is_some() || self.active_fns.contains(&ptr) || !self.tick() {
            return Val::default();
        }
        // 实参的来源换成占位（第几个实参）：别的一样的调用做的事一样，算一次，以后照着重放，
        // 重放时占位换回这次实参的来源、外面的条件加在前面。
        let formal: Vec<Val> = args
            .iter()
            .enumerate()
            .map(|(n, a)| Val { from: if a.from.is_empty() { BTreeSet::new() } else { BTreeSet::from([format!("\u{1}{n}")]) }, ..a.clone() })
            .collect();
        let mut sig = String::new();
        for a in &formal {
            sig.push(';');
            val_key(a, &mut sig, 0);
        }
        use std::fmt::Write as _;
        let _ = write!(sig, "|{:?}|{}", self.cur, self.link);
        let key = (ptr, sig);
        let effect = match self.done.get(&key) {
            Some(x) => x.clone(),
            None => {
                let x = Arc::new(self.run_call(f, class, formal));
                if self.err.is_none() && self.steps < MAX_STEPS {
                    self.done.insert(key, x.clone());
                }
                x
            }
        };
        let real = |v: &Val| actual(v, &args);
        for s in &effect.sinks {
            let mut conds = self.conds.clone();
            conds.extend(s.conds.iter().cloned());
            self.put(Sink { conds, value: real(&s.value), ..s.clone() });
        }
        self.cur.clone_from(&effect.cur);
        self.link = effect.link;
        self.stops |= effect.stops;
        self.clears |= effect.clears;
        self.flows |= effect.flows;
        self.jumps |= effect.jumps;
        for u in &effect.unknown {
            if !self.unknown.contains(u) {
                self.unknown.push(u.clone());
            }
        }
        for (k, v) in &effect.heap {
            self.write_heap(k.clone(), real(v));
        }
        real(&effect.result)
    }

    /// 真正执行一次调用，记下它做了什么；执行前后的状态还原成调用前的。
    fn run_call(&mut self, f: &Arc<Function>, class: Option<&str>, args: Vec<Val>) -> Effect {
        let conds = std::mem::take(&mut self.conds);
        let sinks = std::mem::take(&mut self.sinks);
        let seen = std::mem::take(&mut self.seen);
        let unknown = std::mem::take(&mut self.unknown);
        let (cur, link) = (self.cur.clone(), self.link);
        let flags = (std::mem::take(&mut self.stops), std::mem::take(&mut self.flows), std::mem::take(&mut self.jumps));
        let clears = std::mem::take(&mut self.clears);
        let heap_mark = self.heap_log.len();
        self.heap_depth += 1;
        let ptr = Arc::as_ptr(f) as usize;
        self.active_fns.insert(ptr);
        self.class_stack.push(class.map(str::to_owned));
        let mut frame = Frame::default();
        let mut given = args.into_iter();
        for p in &f.params {
            let v = given.next().unwrap_or_default();
            frame.vars.insert(p.name.clone(), v);
        }
        if let Some(crate::tjs::ast::Collapse::Named(n)) = &f.rest {
            let mut all = Val::default();
            given.for_each(|v| all.from.extend(v.from));
            frame.vars.insert(n.clone(), all);
        }
        self.block(&f.body, &mut frame);
        self.class_stack.pop();
        self.active_fns.remove(&ptr);
        self.heap_depth -= 1;
        let mut changed: Vec<(String, Val)> = Vec::new();
        if self.heap_log.len() > heap_mark {
            let mut orig: HashMap<String, Option<Val>> = HashMap::new();
            for (k, prev) in &self.heap_log[heap_mark..] {
                orig.entry(k.clone()).or_insert_with(|| prev.clone());
            }
            for (k, prev) in &orig {
                if let Some(cur_val) = self.heap.get(k)
                    && prev.as_ref().is_none_or(|o| o.sig() != cur_val.sig())
                {
                    changed.push((k.clone(), cur_val.clone()));
                }
            }
            for (k, prev) in self.heap_log.drain(heap_mark..).rev() {
                match prev {
                    Some(v) => {
                        self.heap.insert(k, v);
                    }
                    None => {
                        self.heap.remove(&k);
                    }
                }
            }
        }
        let effect = Effect {
            result: frame.result,
            sinks: std::mem::replace(&mut self.sinks, sinks),
            cur: std::mem::replace(&mut self.cur, cur),
            link: std::mem::replace(&mut self.link, link),
            stops: std::mem::replace(&mut self.stops, flags.0),
            clears: std::mem::replace(&mut self.clears, clears),
            flows: std::mem::replace(&mut self.flows, flags.1),
            jumps: std::mem::replace(&mut self.jumps, flags.2),
            unknown: std::mem::replace(&mut self.unknown, unknown),
            heap: changed,
        };
        self.conds = conds;
        self.seen = seen;
        effect
    }

    fn block(&mut self, list: &[Stmt], f: &mut Frame) {
        for s in list {
            if self.err.is_some() || self.steps >= MAX_STEPS {
                break;
            }
            self.stmt(s, f);
        }
    }

    fn stmt(&mut self, s: &Stmt, f: &mut Frame) {
        if !self.tick() {
            return;
        }
        match s {
            Stmt::Expr(e) | Stmt::Throw(e) | Stmt::Case(Some(e)) => {
                self.eval(e, f);
            }
            Stmt::Var(list) => {
                for (n, e) in list {
                    let v = e.as_ref().map(|e| self.eval(e, f)).unwrap_or_default();
                    f.vars.insert(n.clone(), v);
                }
            }
            Stmt::Block(b) => self.block(b, f),
            Stmt::If(c, a, b) => {
                self.eval(c, f);
                self.stmt(a, f);
                if let Some(b) = b {
                    self.stmt(b, f);
                }
            }
            Stmt::While(c, b) | Stmt::DoWhile(b, c) => {
                forget(s, f);
                self.eval(c, f);
                self.stmt(b, f);
            }
            Stmt::With(c, b) => {
                self.eval(c, f);
                self.stmt(b, f);
            }
            Stmt::For(a, c, p, b) => {
                if let Some(a) = a {
                    self.stmt(a, f);
                }
                forget(s, f);
                for e in [c, p].into_iter().flatten() {
                    self.eval(e, f);
                }
                self.stmt(b, f);
            }
            Stmt::Switch(c, b) => {
                self.eval(c, f);
                self.block(b, f);
            }
            Stmt::Try(a, _, b) => {
                self.stmt(a, f);
                self.stmt(b, f);
            }
            Stmt::Return(Some(e)) => {
                let v = self.eval(e, f);
                f.result = std::mem::take(&mut f.result).either(v);
            }
            Stmt::Function(x) => {
                if let Some(n) = &x.name {
                    f.vars.insert(n.clone(), Val { func: Some(Arc::new(x.clone())), ..Val::default() });
                }
            }
            _ => {}
        }
    }

    /// 变量、成员的值。
    fn read(&self, p: &str) -> Val {
        let p = p.strip_prefix("this.").unwrap_or(p);
        match self.heap.get(p).or_else(|| self.world.globals.get(p)) {
            Some(v) => Val { place: Some(p.to_owned()), ..v.clone() },
            None => Val::place(p.to_owned()),
        }
    }

    fn member(&self, o: &Val, n: &str) -> Val {
        if o.place.as_deref() == Some("mp") {
            return self.arg(n);
        }
        // 最外面的标签处理函数的参数。
        if o.place.as_deref() == Some("\0elm") {
            return Val { from: BTreeSet::from([n.to_owned()]), ..Val::default() };
        }
        if let Some(v) = o.dict.as_ref().and_then(|d| d.get(n)) {
            return v.clone();
        }
        let mut v = match &o.place {
            Some(p) if p == "global" => self.read(n),
            Some(p) => self.read(&format!("{p}.{n}")),
            None => Val::default(),
        };
        // 字典里没有这一项的是 void；别的对象的成员可能由它来。
        if o.dict.is_none() {
            v.from.extend(o.from.iter().cloned());
        }
        v
    }

    fn eval(&mut self, e: &Expr, f: &mut Frame) -> Val {
        match e {
            Expr::Const(v) => Val { text: shown(v), ..Val::default() },
            Expr::Void | Expr::Super => Val::default(),
            Expr::This => Val::place("this".into()),
            Expr::Global => Val::place("global".into()),
            Expr::Symbol(s) => match f.vars.get(s) {
                Some(v) => v.clone(),
                None if s == "mp" => Val::place("mp".into()),
                None => self.read(s),
            },
            Expr::Func(x) => Val { func: Some(Arc::new((**x).clone())), ..Val::default() },
            Expr::Array(list) => {
                let m: BTreeMap<String, Val> = list.iter().enumerate().filter_map(|(n, e)| Some((n.to_string(), self.eval(e.as_ref()?, f)))).collect();
                Val { dict: Some(Arc::new(m)), ..Val::default() }
            }
            Expr::Dict(list) => {
                let mut m = BTreeMap::new();
                for (k, v) in list {
                    let k = self.eval(k, f).text;
                    let v = self.eval(v, f);
                    if let Some(k) = k {
                        m.insert(k, v);
                    }
                }
                Val { dict: Some(Arc::new(m)), ..Val::default() }
            }
            Expr::ConstArray(_) | Expr::ConstDict(_) => constant(e),
            Expr::RegExp { .. } => Val::default(),
            Expr::Unary(op, a) => {
                let v = self.eval(a, f);
                match op {
                    Unary::Inc | Unary::Dec | Unary::PostInc | Unary::PostDec => {
                        self.store(a, v.derived(), f);
                        Val::default()
                    }
                    Unary::Str | Unary::IgnoreProp => v,
                    Unary::Int | Unary::Real | Unary::Plus | Unary::Minus | Unary::Chr => v.derived(),
                    Unary::Eval => match &v.text {
                        Some(code) => {
                            let code = code.clone();
                            match self.code(&code) {
                                Ok(v) => v,
                                Err(e) => {
                                    self.unknown.push(format!("{e:#}"));
                                    Val::default()
                                }
                            }
                        }
                        None => v.derived(),
                    },
                    _ => Val::default(),
                }
            }
            Expr::Binary(op, a, b) => {
                let a = self.eval(a, f);
                let b = self.eval(b, f);
                match op {
                    Binary::Add => {
                        let text = match (&a.text, &b.text) {
                            (Some(x), Some(y)) if a.from.is_empty() && b.from.is_empty() => Some(format!("{x}{y}")),
                            _ => None,
                        };
                        let place = match (&a.place, &b.place) {
                            (Some(p), None) | (None, Some(p)) if text.is_none() => Some(p.clone()),
                            _ => None,
                        };
                        let prefix = if text.is_none() { a.text.clone() } else { None };
                        Val { from: a.from.union(&b.from).cloned().collect(), text, place, prefix, ..Val::default() }
                    }
                    Binary::Or | Binary::And => Val { from: a.from.union(&b.from).cloned().collect(), ..Val::default() },
                    Binary::Incontextof => a,
                    _ => Val::default(),
                }
            }
            Expr::Assign(op, l, r) => {
                let v = self.eval(r, f);
                let v = match op {
                    Some(_) => {
                        let old = self.eval(l, f);
                        Val { from: old.from.union(&v.from).cloned().collect(), ..Val::default() }
                    }
                    None => v,
                };
                self.store(l, v.clone(), f);
                v
            }
            Expr::Swap(a, b) => {
                self.eval(a, f);
                self.eval(b, f);
                Val::default()
            }
            Expr::Cond(c, a, b) => {
                self.eval(c, f);
                let a = self.eval(a, f);
                let b = self.eval(b, f);
                a.either(b)
            }
            Expr::Comma(a, b) => {
                self.eval(a, f);
                self.eval(b, f)
            }
            Expr::If(a, c) => {
                self.eval(c, f);
                self.eval(a, f)
            }
            Expr::Member(o, n) => {
                let o = self.eval(o, f);
                self.member(&o, n)
            }
            Expr::WithMember(n) => Val::place(n.clone()),
            Expr::Index(o, k) => {
                let o = self.eval(o, f);
                let k = self.eval(k, f);
                match (&k.text, &k.prefix) {
                    (Some(n), _) => self.member(&o, n),
                    // 参数名是拼出来的：这样开头的都算。
                    (None, Some(p)) if o.place.as_deref() == Some("mp") => self.arg(&format!("{p}*")),
                    // 拿参数当键查表：查出来的不是参数本身。
                    _ => Val { from: o.from, ..Val::default() },
                }
            }
            Expr::New(_, args) => {
                let mut v = Val::default();
                for a in self.list(args, f) {
                    v.from.extend(a.from);
                }
                v
            }
            Expr::Call(callee, args) => self.invoke(callee, args, f),
        }
    }

    fn list(&mut self, args: &Args, f: &mut Frame) -> Vec<Val> {
        match args {
            Args::Omit => f.vars.values().cloned().collect(),
            Args::List(l) => l
                .iter()
                .map(|a| match a {
                    Arg::Plain(Some(e)) | Arg::Expand(Some(e)) => self.eval(e, f),
                    _ => Val::default(),
                })
                .collect(),
        }
    }

    fn store(&mut self, l: &Expr, v: Val, f: &mut Frame) {
        if let Expr::Symbol(s) = l
            && f.vars.contains_key(s)
        {
            let old = f.vars.remove(s).unwrap_or_default();
            f.vars.insert(s.clone(), old.either(v));
            return;
        }
        let Some(p) = path(l) else { return };
        if is_current(&p) {
            let n = v.place.unwrap_or_else(|| "?".into());
            self.cur = Some(Layer::Named(n));
            return;
        }
        if let Some(n) = p.strip_prefix("mp.") {
            let old = self.arg(n);
            if let Some(a) = self.args.last_mut() {
                a.insert(n.to_owned(), old.either(v));
            }
            return;
        }
        // 执行的先后、次数看不准：变量里只记来源，不记是什么；无污点/字典/函数的普通赋值不写入堆表。
        let old = self.heap.get(&p).cloned();
        let merged = Val { text: None, prefix: None, ..old.clone().unwrap_or_default().either(v) };
        if old.is_none() && merged.from.is_empty() && merged.dict.is_none() && merged.func.is_none() && !self.world.globals.contains_key(&p) {
            return;
        }
        self.write_heap(p, merged);
    }

    fn invoke(&mut self, callee: &Expr, args: &Args, f: &mut Frame) -> Val {
        if self.steps >= MAX_STEPS || self.err.is_some() {
            return Val::default();
        }
        let given = self.list(args, f);
        let all = || -> BTreeSet<String> { given.iter().flat_map(|v| v.from.iter().cloned()).collect() };
        let (owner, name) = match callee {
            Expr::Symbol(s) => (None, s.clone()),
            Expr::Member(o, n) => (Some(self.eval(o, f)), n.clone()),
            Expr::Index(o, k) => {
                let o = self.eval(o, f);
                match self.eval(k, f).text {
                    Some(n) => (Some(o), n),
                    None => return Val { from: all(), ..Val::default() },
                }
            }
            e => {
                let v = self.eval(e, f);
                return match v.func {
                    Some(x) => self.call(&x, None, given),
                    None => Val { from: all(), ..Val::default() },
                };
            }
        };
        let place = owner.as_ref().and_then(|o| o.place.clone()).unwrap_or_default();
        // 标签处理函数。
        if place.ends_with("tagHandlers") {
            let dict = given.first().and_then(|v| v.dict.clone());
            let g = dict.map(|d| d.iter().map(|(k, v)| (k.clone(), v.clone())).collect());
            // 看不出参数的（转手的 mp）：参数全转过去。
            let g = g.unwrap_or_else(|| self.args.last().cloned().unwrap_or_default());
            if let Err(e) = self.tag(&name, Some(g), &[])
                && self.err.is_none()
            {
                self.err = Some(e);
            }
            return Val::default();
        }
        match name.as_str() {
            "processCh" => {
                let layer = match place.as_str() {
                    p if is_current(p) => self.layer(),
                    p => Layer::Named(p.to_owned()),
                };
                if let Some(v) = given.first() {
                    let way = if self.link { Way::Link } else { Way::Ch };
                    self.sink(v.clone(), way, layer);
                }
                return Val::default();
            }
            "drawText" => {
                if let Some(v) = given.get(2) {
                    self.sink(v.clone(), Way::Draw, Layer::Named(place));
                }
                return Val::default();
            }
            "store" if place.ends_with("historyLayer") => {
                if let Some(v) = given.first() {
                    let l = self.layer();
                    self.sink(v.clone(), Way::History, l);
                }
                return Val::default();
            }
            _ => {}
        }
        if let Some(x) = f.vars.get(&name).and_then(|v| v.func.clone())
            && owner.is_none()
        {
            return self.call(&x, None, given);
        }
        let own: BTreeSet<String> = owner.as_ref().map(|o| o.from.clone()).unwrap_or_default();
        let tainted = given.iter().any(|v| carries_arg(v, 0));
        // 自己的函数总执行；对象的方法传了参数（含直接透传 `elm` / `mp` 或含污点的字典）才执行（类方法内无接收者调用按同族继承关系过滤，减少跨类无关扇出）。
        let list = self.world.functions.get(&name).filter(|_| owner.is_none() || tainted);
        match list {
            Some(list) => {
                let mut out = Val { from: own, ..Val::default() };
                let cur_class = self.class_stack.last().and_then(|c| c.clone());
                let related = if owner.is_none() { cur_class.as_deref().and_then(|c| self.world.related_classes.get(c)) } else { None };
                for x in list {
                    if self.steps >= MAX_STEPS || self.err.is_some() {
                        break;
                    }
                    if owner.is_none()
                        && let Some(c) = cur_class.as_deref()
                        && let Some(fc) = &x.class
                    {
                        let same_family = related.map_or_else(|| fc == c, |set| set.contains(fc));
                        if !same_family {
                            continue;
                        }
                    }
                    let ptr = Arc::as_ptr(&x.func) as usize;
                    if !self.active_fns.contains(&ptr) {
                        let v = self.call(&x.func, x.class.as_deref(), given.clone());
                        out = out.either(v);
                    }
                }
                out
            }
            None => {
                if owner.is_none() && tainted && !self.world.assigned.contains(&name) && !self.unknown.contains(&name) {
                    self.unknown.push(name);
                }
                Val { from: own.into_iter().chain(all()).collect(), ..Val::default() }
            }
        }
    }
}

/// 值是否携带或透传了外部标签参数（直接来源、`elm`/`mp` 句柄或嵌套字典内含参数来源）。
fn carries_arg(v: &Val, depth: usize) -> bool {
    !v.from.is_empty()
        || matches!(v.place.as_deref(), Some("\0elm" | "mp"))
        || (depth < 4 && v.dict.as_ref().is_some_and(|d| d.values().any(|x| carries_arg(x, depth + 1))))
}

/// 把 [`Val`]（含递归字典内容与 `place`）编码成记忆化键，避免字典不同内容或不同接收者误命中缓存。
fn val_key(v: &Val, out: &mut String, depth: usize) {
    use std::fmt::Write as _;
    let _ = write!(out, "({:?},{:?},{:?},{:?},{:?},", v.from, v.text, v.place, v.prefix, v.func.as_ref().map(|f| Arc::as_ptr(f) as usize));
    match &v.dict {
        Some(d) if depth < 8 => {
            out.push('{');
            for (k, mv) in d.iter() {
                let _ = write!(out, "{k:?}:");
                val_key(mv, out, depth + 1);
                out.push(',');
            }
            out.push('}');
        }
        Some(_) => out.push_str("{...}"),
        None => out.push('-'),
    }
    out.push(')');
}

/// 循环里改的局部变量：不知道是第几次，值不算写死的。
fn forget(s: &Stmt, f: &mut Frame) {
    s.each(&mut |e| {
        let l = match e {
            Expr::Assign(_, l, _) | Expr::Unary(Unary::Inc | Unary::Dec | Unary::PostInc | Unary::PostDec, l) => l,
            _ => return,
        };
        if let Expr::Symbol(n) = l.as_ref()
            && let Some(v) = f.vars.get_mut(n)
        {
            (v.text, v.prefix) = (None, None);
        }
    });
}

/// 标号后面。
fn after_label(text: &str, label: &str) -> Option<usize> {
    let want = label.trim_start_matches('*');
    ks::items(text).into_iter().find_map(|(r, i)| match i {
        ks::Item::Label { name, .. } if name.trim_start_matches('*') == want => Some(r.end),
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn world(ks: &str, tjs: &str) -> World {
        let mut w = World::default();
        w.add_tjs("a.tjs", tjs);
        w.add_ks("macro.ks", ks);
        w.finish().unwrap();
        w
    }

    const KS: &str = "@macro name=opt\n@ch text=%a cond=\"%show|true\"\n@endmacro\n@macro name=opt2\n@opt a=%a show=false\n@endmacro\n@macro name=mmsg\n@np\n@jump target=%target\n@endmacro\n@macro name=maybe\n@if exp=x\n@jump target=*a\n@endif\n@endmacro\n@macro name=log\n@eval exp=\"kag.historyLayer.store(mp.t); frame(mp.t)\"\n@endmacro\n@macro name=nm\n@eval exp=\"mp.t = sf.x + mp.t\" cond=\"mp.add\"\n@eval exp=\"f.speaker = (mp.rt != void) ? mp.rt : mp.t\"\n@eval exp=\"nameDraw(mp.t, 'left')\"\n@eval exp=\"setMessage()\"\n@endmacro\n@macro name=np\n@if exp=\"kag.auto\"\n@wait\n@else\n@p\n@endif\n@endmacro\n@macro name=over\n@call storage=\"macro.ks\" target=\"*over\"\n@endmacro\n*over\n[ch text=%txt1][r][ch text=\"&mp.txt2\"]\n@return\n@macro name=chr_del\n@eval exp=\"del(mp.name)\"\n@endmacro\n@macro name=name\n@ct\n@ignore exp=\"mp.chara=='地' || mp.chara==void\"\n@current layer=message2\n@er\n@ch text=\"&mp.chara\"\n@endignore\n@current layer=message1\n@endmacro\n@macro name=nm2\n@nm *\n@endmacro\n@macro name=mail\n@current layer=message3\n[ch text=%from][ch text=%sub]\n@current layer=message0\n@endmacro\n@macro name=\"&tf.names[1]\"\n@nm t=\"&tf.names[1]\"\n@endmacro\n@macro name=sel\n[link][ch text=%txt][endlink]\n@endmacro\n@macro name=many\n@eval exp=\"tf.n = 1; while(tf.n < 9) { kag.current.processCh(mp['txt' + tf.n]); tf.n++; }\"\n@endmacro\n@macro name=who\n@current layer=message2\n@if exp=\"mp.text.charAt(0) == '【'\"\n@else\n@ch text=\"&'【' + mp.text + '】'\"\n@endif\n@current layer=message0\n@endmacro\n@macro name=who2\n@who3 text=\"&'【' + tf.names[1] + '】'\" *\n@endmacro\n@macro name=who3\n@current layer=message2\n@if exp=\"mp.text.charAt(0) == '【'\"\n@ch text=%text\n@else\n@ch text=\"&'＜' + mp.text\"\n@endif\n@current layer=message0\n@endmacro\n";
    const TJS: &str = "function nameDraw(name, align) { kag.historyLayer.store('【' + name + '】'); if(x) { kag.current = kag.nameLayer; kag.nameLayer.processCh(name); } }\nfunction setMessage() { kag.current = kag.messageLayer; }\nfunction frame(n) { w = font.getTextWidth(n); }\nfunction del(n) { layers[n].visible = false; }\ntf.names = ['甲', '乙'];\nkag.tagHandlers['card'] = function(elm) { lay.drawText(0, 0, elm.title, 0xffffff); } incontextof kag;";

    #[test]
    fn follows_the_arguments() {
        let w = world(KS, TJS);
        let s = |tag: &str, args: &[(&str, &str)]| w.shows(tag, args).unwrap();
        let arg = |a: &str| Some(Name::Arg(a.to_owned()));
        assert_eq!(s("nm", &[("t", "聖良"), ("rt", "莉瑠")]), Shows { name: arg("t"), ..Shows::default() });
        assert_eq!(s("log", &[("t", "甲")]).name, arg("t"));
        assert_eq!(s("nm2", &[("t", "聖良")]).name, arg("t"));
        assert_eq!(s("np", &[]), Shows { stops: true, ..Shows::default() });
        assert_eq!(s("over", &[("txt1", "「一」"), ("txt2", "「二」")]).texts, ["txt1", "txt2"]);
        assert!(
            s("mmsg", &[("target", "*a")]).jumps && !s("np", &[]).jumps && s("jump", &[]).jumps && !s("jump", &[("cond", "x")]).jumps && !s("maybe", &[]).jumps
        );
        assert_eq!((s("opt", &[("a", "甲")]).texts, s("opt2", &[("a", "甲")]).texts), (vec!["a".to_owned()], vec![]));
        assert_eq!(s("many", &[("txt1", "一"), ("txt12", "二"), ("txtx", "三")]).texts, ["txt1", "txt12"]);
        assert_eq!((s("who", &[("text", "甲")]).name, s("who", &[("text", "【甲】")]).name), (arg("text"), None));
        assert_eq!(s("who2", &[]).name, Some(Name::Fixed("【乙】".into())));
        assert_eq!(s("over", &[("txt1", "「一」")]).name, None);
        assert_eq!(s("chr_del", &[("name", "聖良")]), Shows::default());
        assert_eq!((s("name", &[("chara", "愛莉")]).name, s("name", &[("chara", "愛莉")]).stops), (arg("chara"), true));
        assert_eq!(s("name", &[("chara", "地")]).name, None);
        assert_eq!(s("mail", &[("from", "甲"), ("sub", "件名")]), Shows { texts: vec!["from".into(), "sub".into()], ..Shows::default() });
        assert_eq!(s("乙", &[]).name, Some(Name::Fixed("乙".into())));
        assert_eq!(s("sel", &[("txt", "外")]).texts, ["txt"]);
        assert_eq!(s("card", &[("title", "第一章")]).texts, ["title"]);
        assert_eq!(s("link", &[("hint", "説明"), ("target", "*a")]).texts, ["hint"]);
        assert!(s("p", &[]).stops && s("jump", &[]).stops && !s("r", &[]).stops);
        // 清正文层：`cm`、`ct`、`er`；宏里的 `ct` 算，换到别的层以后的 `er` 不算。
        assert!(s("cm", &[]).clears && s("ct", &[]).clears && s("er", &[]).clears && !s("p", &[]).clears && !s("l", &[]).clears);
        assert!(s("name", &[("chara", "愛莉")]).clears && !s("np", &[]).clears && !s("mail", &[]).clears);
        // 记忆化键区分字典内容（同一函数两次传不同字段的字典不能误命中缓存）且传播 tagHandlers 错误。
        let w2 = world(
            "@macro name=call2\n@eval exp=\"useDict(%[text: mp.a]); useDict(%[text: mp.b]);\"\n@endmacro\n@macro name=bad_tag\n@call storage=\"macro.ks\" target=\"*missing\"\n@endmacro\n@macro name=bad_call\n@eval exp=\"kag.tagHandlers.bad_tag(%[])\"\n@endmacro\n",
            "function useDict(d) { kag.current.processCh(d.text); }\n",
        );
        assert_eq!(w2.shows("call2", &[("a", "一"), ("b", "二")]).unwrap().texts, ["a", "b"]);
        assert!(w2.shows("bad_call", &[]).is_err());
    }

    #[test]
    fn world_cache_roundtrip_and_story_pruning() {
        let mut w = World::default();
        w.add_tjs("a.tjs", TJS);
        w.add_ks("macro.ks", KS);
        w.add_ks("ep01.ks", "*start\n「こんにちは」[np]\n");
        w.finish().unwrap();
        w.prune_unused_stories();
        assert!(w.stories.contains_key("macro.ks"));
        assert!(!w.stories.contains_key("ep01.ks"));
        let bytes = w.to_cache_bytes().unwrap();
        let restored = World::from_cache_bytes(&bytes).unwrap();
        assert_eq!(restored.shows("nm", &[("t", "聖良")]).unwrap(), w.shows("nm", &[("t", "聖良")]).unwrap());
        assert_eq!(restored.shows("over", &[("txt1", "「一」"), ("txt2", "「二」")]).unwrap().texts, ["txt1", "txt2"]);
        assert_eq!(restored.shows("card", &[("title", "第一章")]).unwrap().texts, ["title"]);
        assert_eq!(restored.shows("乙", &[]).unwrap().name, Some(Name::Fixed("乙".into())));
    }

    #[test]
    fn polymorphic_fanout_stays_fast_and_preserves_display_sinks() {
        // 构造 30 个含同名 update/clear/assign/command 互相调用的类 + 1 个真正输出台词的类，确保不发生指数爆炸且优先命中显示路径。
        let mut tjs = String::new();
        for i in 0..30 {
            tjs.push_str(&format!(
                "class Noise{i} {{ function command(elm) {{ update(elm); clear(elm); assign(elm); }} \
                 function update(elm) {{ clear(elm); assign(elm); }} \
                 function clear(elm) {{ assign(elm); this.dirty = 1; }} \
                 function assign(elm) {{ this.flag = elm.x; }} }}\n"
            ));
        }
        tjs.push_str(
            "class SpeakerLayer { function command(elm) { drawSpeaker(elm.who); } \
             function drawSpeaker(n) { kag.current = kag.nameLayer; kag.nameLayer.processCh(n); kag.current = kag.messageLayer; } }\n\
             kag.tagHandlers['envcmd'] = function(elm) { env.command(elm); } incontextof kag;\n",
        );
        let w = world("", &tjs);
        let started = std::time::Instant::now();
        let s = w.shows("envcmd", &[("who", "花子"), ("x", "1")]).unwrap();
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "took {:?}", started.elapsed());
        assert_eq!(s.name, Some(Name::Arg("who".into())));
    }
}
