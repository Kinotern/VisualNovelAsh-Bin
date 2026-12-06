//! KAGEX 的 .scn 剧本（PSB）：取出要翻译的文字、写回。
//!
//! 根字典的 `scenes` 是场景列表（KAGEX `storagedata.tjs` 的 `StorageData` 读 `data.root.scenes`），场景里：
//! - `title`：标题（字串，或各语言的列表）；`label`：标签；
//! - `texts`：正文，一条是一个列表。布局照 KAGEX `storagedata.tjs` 的 `convertSceneText(text, scene.version)`：
//!   - 场景没有 `version`：`[说话人, 显示名, 正文, 语音, 标志, 状态, 不等待时间, 读音用的, 检索用的]`，
//!     正文也可以是各语言的列表，一种语言是 `[显示名, 正文, 读音用的, 检索用的]`（`convLangText`）；
//!   - 场景有 `version`：`[说话人, [各语言], 语音, 标志, 状态, 不等待时间]`，一种语言是
//!     `[显示名, 正文, 字数, 读音用的, 检索用的]`（`convLangText2`）。
//!
//!   语音是字串，或 `{name, voice, …}` 的列表。读音用的、检索用的、字数是编译剧本时从正文算出来的，没写的引擎拿正文本身。
//! - `selects`：选项，字典的 `text`，别的语言在 `language` 列表里。
//!
//! 不合这两种布局的报错（带位置）。正文里的控制符（`%f字体;`、`#颜色;`、`\n`、`[注音]` 等）原样留着；写回时重算派生的字段，
//! 先拿原文核对：原文算出来和剧本里存的不一样（编译器的写法看不懂），或者有看不懂的控制符，就报错。

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};

use crate::psb::{Psb, Step, Value};

/// 条目的种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    /// 说话人（脚本里的名字，可能也被程序当标识用）。
    Name,
    /// 显示的名字，和说话人分开写的。
    Disp,
    Msg,
    Select,
    Title,
}

/// 正文派生的字段在正文所在列表里的位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Derived {
    /// 字数（只有新布局有）。
    length: Option<usize>,
    speech: usize,
    search: usize,
}

/// 旧布局、正文是字串：在这一条里。
const OLD_TEXT: Derived = Derived { length: None, speech: 7, search: 8 };
/// 旧布局的一种语言。
const OLD_LANG: Derived = Derived { length: None, speech: 2, search: 3 };
/// 新布局的一种语言。
const NEW_LANG: Derived = Derived { length: Some(2), speech: 3, search: 4 };

/// 一条文字。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// 值树里的位置。
    pub path: Vec<Step>,
    pub kind: Kind,
    pub text: String,
    /// 语言的下标（0 是本来的语言）。
    pub lang: usize,
    /// 场景的下标和标签。
    pub scene: usize,
    pub label: String,
    /// 在场景的 `texts`（选项是 `selects`）里的下标；标题是 0。
    pub index: usize,
    /// 说话人（正文）。
    pub speaker: Option<String>,
    /// 显示的名字（正文；这种语言没有写的是 None）。
    pub disp: Option<String>,
    /// 语音（正文）。
    pub voice: Vec<String>,
    /// 正文的派生字段。
    pub derived: Option<Derived>,
}

/// 是不是剧本。
pub fn is_scn(psb: &Psb) -> bool {
    psb.get("scenes").and_then(Value::list).is_some_and(|l| l.iter().all(|s| s.dict().is_some()))
}

fn show(path: &[Step]) -> String {
    path.iter().map(Step::to_string).collect()
}

fn bad(path: &[Step], what: &str) -> anyhow::Error {
    anyhow::anyhow!("{}", trf!("剧本里 {} 处{what}", "{} in the script: {what}", show(path)))
}

/// 可以没有的字串（void、null 都是没有）。
fn opt_str<'a>(v: Option<&'a Value>, path: &[Step]) -> Result<Option<&'a str>> {
    match v {
        None => Ok(None),
        Some(v) if v.is_nil() => Ok(None),
        Some(Value::Str(s)) => Ok(Some(s)),
        Some(_) => Err(bad(path, tr!("应当是字串", "should be a string"))),
    }
}

/// 可以没有的列表。
fn opt_list<'a>(v: Option<&'a Value>, path: &[Step]) -> Result<&'a [Value]> {
    match v {
        None => Ok(&[]),
        Some(v) if v.is_nil() => Ok(&[]),
        Some(Value::List(l)) => Ok(l),
        Some(_) => Err(bad(path, tr!("应当是列表", "should be a list"))),
    }
}

/// 一条正文里的一处文字（位置相对这一条）。
struct Spot {
    lang: usize,
    disp: Option<Vec<usize>>,
    text: Vec<usize>,
    derived: Derived,
}

type At<'a> = &'a dyn Fn(&[usize]) -> Vec<Step>;

/// 一种语言：`[显示名, 正文, …]`；没有的（void）是 None。
fn record(v: &Value, at: Vec<usize>, lang: usize, derived: Derived, path: At<'_>) -> Result<Option<Spot>> {
    if v.is_nil() {
        return Ok(None);
    }
    let l = v.list().ok_or_else(|| bad(&path(&at), tr!("一种语言的正文应当是列表", "one language should be a list")))?;
    let under = |i: usize| [at.as_slice(), &[i]].concat();
    // `arg0.disp = arg1[0] if arg1[0] != ""`
    let disp = opt_str(l.first(), &path(&under(0)))?.filter(|d| !d.is_empty()).map(|_| under(0));
    opt_str(l.get(1), &path(&under(1)))?;
    Ok(Some(Spot { lang, disp, text: under(1), derived }))
}

/// 一条正文：各语言的文字、语音。
fn spots(t: &[Value], versioned: bool, path: At<'_>) -> Result<(Vec<Spot>, Vec<String>)> {
    opt_str(t.first(), &path(&[0]))?;
    let mut out = Vec::new();
    let voice_at = if versioned {
        let langs = t.get(1).and_then(Value::list).ok_or_else(|| bad(&path(&[1]), tr!("各语言的正文应当是列表", "the languages should be a list")))?;
        for (i, v) in langs.iter().enumerate() {
            out.extend(record(v, vec![1, i], i, NEW_LANG, path)?);
        }
        2
    } else {
        let disp = opt_str(t.get(1), &path(&[1]))?.filter(|d| !d.is_empty()).map(|_| vec![1]);
        match t.get(2) {
            None => {}
            Some(v) if v.is_nil() => {}
            Some(Value::Str(_)) => out.push(Spot { lang: 0, disp, text: vec![2], derived: OLD_TEXT }),
            Some(Value::List(langs)) => {
                for (i, v) in langs.iter().enumerate() {
                    let mut s = record(v, vec![2, i], i, OLD_LANG, path)?;
                    // 外面的显示名是第一种语言的（这种语言自己写了的优先）。
                    if let Some(s) = s.as_mut().filter(|s| s.lang == 0 && s.disp.is_none()) {
                        s.disp.clone_from(&disp);
                    }
                    out.extend(s);
                }
            }
            Some(_) => return Err(bad(&path(&[2]), tr!("正文应当是字串或各语言的列表", "the text should be a string or a list of languages"))),
        }
        3
    };
    let voice = match t.get(voice_at) {
        None => Vec::new(),
        Some(v) if v.is_nil() => Vec::new(),
        Some(Value::Str(s)) => vec![s.clone()],
        Some(Value::List(l)) => {
            let mut list = Vec::new();
            for (k, v) in l.iter().enumerate() {
                let at = path(&[voice_at, k]);
                ensure!(v.dict().is_some(), "{}", bad(&at, tr!("语音应当是字典", "a voice should be a dictionary")));
                list.extend(opt_str(v.get("voice"), &at)?.map(str::to_owned));
            }
            list
        }
        Some(_) => return Err(bad(&path(&[voice_at]), tr!("语音应当是字串或列表", "the voice should be a string or a list"))),
    };
    Ok((out, voice))
}

/// 剧本的全部条目，按场景、正文的顺序；一条正文是说话人、（每种语言的）显示名、正文。不合布局的报错。
pub fn entries(psb: &Psb) -> Result<Vec<Entry>> {
    let mut out = Vec::new();
    let Some(Value::List(scenes)) = psb.get("scenes") else {
        bail!("{}", tr!("不是 SCN 剧本：根上没有 scenes 列表", "not an SCN script: no scenes list at the root"))
    };
    for (scene, s) in scenes.iter().enumerate() {
        let base = |key: &str| vec![Step::Key("scenes".into()), Step::At(scene), Step::Key(key.into())];
        ensure!(s.dict().is_some(), "{}", bad(&[Step::Key("scenes".into()), Step::At(scene)], tr!("场景应当是字典", "a scene should be a dictionary")));
        let label = opt_str(s.get("label"), &base("label"))?.unwrap_or_default();
        // `scene.version === void` 是旧布局。
        let versioned = !matches!(s.get("version"), None | Some(Value::Void));
        let mut put =
            |path: Vec<Step>, kind: Kind, lang: usize, index: usize, who: (Option<&str>, Option<&str>), voice: &[String], derived: Option<Derived>| {
                let Some(text) = psb.root.pick(&path).and_then(Value::as_str).filter(|t| !t.is_empty()) else { return };
                out.push(Entry {
                    text: text.to_owned(),
                    path,
                    kind,
                    lang,
                    scene,
                    label: label.to_owned(),
                    index,
                    speaker: who.0.map(str::to_owned),
                    disp: who.1.map(str::to_owned),
                    voice: voice.to_vec(),
                    derived,
                });
            };
        match s.get("title") {
            None => {}
            Some(v) if v.is_nil() => {}
            Some(Value::Str(_)) => put(base("title"), Kind::Title, 0, 0, (None, None), &[], None),
            Some(Value::List(l)) => {
                for (lang, v) in l.iter().enumerate() {
                    let path = [base("title"), vec![Step::At(lang)]].concat();
                    opt_str(Some(v), &path)?;
                    put(path, Kind::Title, lang, 0, (None, None), &[], None);
                }
            }
            Some(_) => bail!("{}", bad(&base("title"), tr!("标题应当是字串或各语言的列表", "the title should be a string or a list of languages"))),
        }
        for (i, t) in opt_list(s.get("texts"), &base("texts"))?.iter().enumerate() {
            let at = |p: &[usize]| [base("texts"), vec![Step::At(i)], p.iter().map(|&x| Step::At(x)).collect()].concat();
            let list = t.list().ok_or_else(|| bad(&at(&[]), tr!("一条正文应当是列表", "a text should be a list")))?;
            let (found, voice) = spots(list, versioned, &at)?;
            let speaker = list.first().and_then(Value::as_str);
            put(at(&[0]), Kind::Name, 0, i, (None, None), &[], None);
            for f in found {
                let disp = f.disp.as_ref().and_then(|p| psb.root.pick(&at(p))).and_then(Value::as_str);
                if let Some(d) = &f.disp {
                    put(at(d), Kind::Disp, f.lang, i, (speaker, None), &[], None);
                }
                put(at(&f.text), Kind::Msg, f.lang, i, (speaker, disp), &voice, Some(f.derived));
            }
        }
        for (i, o) in opt_list(s.get("selects"), &base("selects"))?.iter().enumerate() {
            let at = [base("selects"), vec![Step::At(i)]].concat();
            ensure!(o.dict().is_some(), "{}", bad(&at, tr!("选项应当是字典", "a choice should be a dictionary")));
            let key = |k: &str| [at.clone(), vec![Step::Key(k.into())]].concat();
            opt_str(o.get("text"), &key("text"))?;
            put(key("text"), Kind::Select, 0, i, (None, None), &[], None);
            for (lang, v) in opt_list(o.get("language"), &key("language"))?.iter().enumerate() {
                let here = [key("language"), vec![Step::At(lang)]].concat();
                if v.is_nil() {
                    continue;
                }
                ensure!(v.dict().is_some(), "{}", bad(&here, tr!("应当是字典", "should be a dictionary")));
                let path = [here, vec![Step::Key("text".into())]].concat();
                opt_str(v.get("text"), &path)?;
                put(path, Kind::Select, lang, i, (None, None), &[], None);
            }
        }
    }
    Ok(out)
}

/// 正文里的一个记号。
enum Token<'a> {
    Char(char),
    /// 换行。
    Break,
    /// 变量 `$名字;`。
    Var(&'a str),
    /// 注音 `[读音]`（覆盖后面 1 个字）或 `[读音,n]`（覆盖后面 `n + 1` 个字，见 KAGEX `TextTagConverter.tjs::processRuby`）。
    Ruby(&'a str, usize),
    /// 不显示的控制符：`%字号;`、`%;`（复位字号）、`%f字体;`、`%p…;`、`#颜色;`、`#;`（复位颜色）。
    Code,
}

/// KAGEX `system/TagTextConverter.tjs` 与 `TextTagConverter.tjs` 生成读音串（`speechtext`）时对注音读音的过滤规则。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpeechRuby {
    /// 新版 KAGEX `TagTextConverter.tjs`：`reIgnoreRuby = new RegExp("[・\\s]+", "g")`。
    StripDotSpace,
    /// 旧版 KAGEX `TagTextConverter.tjs` 笔误写法：`reIgnoreRuby = new RegExp("[・s]+", "g")`（未转义 `\s`，保留全角空格）。
    StripDotAsciiS,
    /// 运行时 `TextTagConverter.tjs`：`speechtext += currentRuby`（原样保留）。
    Keep,
}

fn filter_ruby(reading: &str, rule: SpeechRuby) -> String {
    match rule {
        SpeechRuby::StripDotSpace => reading.chars().filter(|&c| c != '・' && !c.is_whitespace()).collect(),
        SpeechRuby::StripDotAsciiS => reading.chars().filter(|&c| c != '・' && c != 's').collect(),
        SpeechRuby::Keep => reading.to_owned(),
    }
}

/// 拆正文。写法照 KAGEX `TagTextConverter.tjs` / `TextTagConverter.tjs`：`\n`、`%数;`、`%;`、`%f…;`、`%p…;`、`#十六进制;`、
/// `#;`、`$变量;`、`[注音]`（覆盖后面 1 个字）、`[注音,n]`（覆盖后面 `n + 1` 个字）。其余未知控制符报错。
fn tokens(text: &str) -> Result<Vec<Token<'_>>> {
    let mut out = Vec::new();
    let mut rest = text;
    let mut active_ruby: Option<(&str, usize, usize)> = None;
    let unclosed = |c: char, end: char| anyhow::anyhow!("{}", trf!("正文里的 {c} 没有 {end} 结尾：{text}", "{c} without a closing {end} in the text: {text}"));
    while let Some(c) = rest.chars().next() {
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
        let mut ruby_raw = None;
        let token = match c {
            '\\' => match rest.strip_prefix('n') {
                Some(next) => {
                    rest = next;
                    Token::Break
                }
                None => bail!(
                    "{}",
                    trf!(
                        "正文中包含未知转义 \\{}：{text}",
                        "unknown escape \\{} in the text: {text}",
                        rest.chars().next().map(String::from).unwrap_or_default()
                    )
                ),
            },
            '%' => {
                let (body, next) = rest.split_once(';').ok_or_else(|| unclosed('%', ';'))?;
                let known = match body.chars().next() {
                    Some('f' | 'p') => true,
                    Some(_) => body.bytes().all(|b| b.is_ascii_digit()),
                    // `%;`：KAGEX `TagTextConverter.tjs::parseFont` / `TextTagConverter.tjs::convert` 的默认字号复位符（与 `#;` 同类）。
                    None => true,
                };
                ensure!(known, "{}", trf!("正文中包含未知控制符 %{body};：{text}", "unknown control code %{body}; in the text: {text}"));
                rest = next;
                Token::Code
            }
            '#' => {
                let (body, next) = rest.split_once(';').ok_or_else(|| unclosed('#', ';'))?;
                ensure!(
                    body.bytes().all(|b| b.is_ascii_hexdigit()),
                    "{}",
                    trf!("正文里的颜色 #{body}; 不是十六进制：{text}", "the color #{body}; in the text is not hex: {text}")
                );
                rest = next;
                Token::Code
            }
            '$' => {
                let (body, next) = rest.split_once(';').ok_or_else(|| unclosed('$', ';'))?;
                rest = next;
                Token::Var(body)
            }
            '[' => {
                let (body, next) = rest.split_once(']').ok_or_else(|| unclosed('[', ']'))?;
                let (reading, extra) = match body.split_once(',') {
                    Some((r, k)) => {
                        let k = k.trim();
                        ensure!(
                            !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()),
                            "{}",
                            trf!("注音 [{body}] 的字数不是非负整数：{text}", "the count of the ruby [{body}] is not a non-negative integer: {text}")
                        );
                        let n = k
                            .parse::<usize>()
                            .with_context(|| trf!("注音 [{body}] 的字数超出范围：{text}", "the count of the ruby [{body}] is out of range: {text}"))?;
                        (r, n)
                    }
                    None => (body, 0),
                };
                ensure!(!reading.is_empty(), "{}", trf!("注音 [{body}] 没有读音：{text}", "the ruby [{body}] has no reading: {text}"));
                let span = extra.checked_add(1).ok_or_else(|| {
                    anyhow::anyhow!("{}", trf!("注音 [{body}] 的字数超出范围：{text}", "the count of the ruby [{body}] is out of range: {text}"))
                })?;
                rest = next;
                ruby_raw = Some(body);
                Token::Ruby(reading, span)
            }
            c => Token::Char(c),
        };
        if let Some((body, need, got)) = active_ruby.as_mut() {
            match token {
                Token::Char(_) => {
                    *got += 1;
                    if *got == *need {
                        active_ruby = None;
                    }
                }
                _ => {
                    if *got == 0 {
                        bail!("{}", trf!("注音 [{body}] 后面没有字：{text}", "the ruby [{body}] has no character after it: {text}"));
                    }
                    bail!(
                        "{}",
                        trf!(
                            "注音 [{body}] 覆盖的 {need} 个字中间出现控制符（仅收到 {got} 个字）：{text}",
                            "control code interrupts the {need} characters covered by ruby [{body}] (only {got} received): {text}"
                        )
                    );
                }
            }
        } else if let (Token::Ruby(_, span), Some(body)) = (&token, ruby_raw) {
            active_ruby = Some((body, *span, 0));
        }
        out.push(token);
    }
    if let Some((body, need, got)) = active_ruby {
        if got == 0 {
            bail!("{}", trf!("注音 [{body}] 后面没有字：{text}", "the ruby [{body}] has no character after it: {text}"));
        }
        bail!(
            "{}",
            trf!(
                "注音 [{body}] 后面的字不够（需要 {need} 个字，仅有 {got} 个字）：{text}",
                "the ruby [{body}] has too few characters after it (needs {need}, has {got}): {text}"
            )
        );
    }
    Ok(out)
}

fn plain_with(text: &str, ruby: Option<SpeechRuby>) -> Result<String> {
    let toks = tokens(text)?;
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while let Some(t) = toks.get(i) {
        i += 1;
        match *t {
            Token::Char(c) => out.push(c),
            Token::Var(v) => {
                out.push_str("${");
                out.push_str(v);
                out.push('}');
            }
            Token::Ruby(r, span) => {
                let base_slice = toks.get(i..i + span).unwrap_or_default();
                i += span;
                match ruby {
                    Some(rule) => {
                        let cleaned = filter_ruby(r, rule);
                        if !cleaned.is_empty() {
                            out.push_str(&cleaned);
                        } else {
                            // `TagTextConverter.tjs::addSpeech`：`arg1 != "" ? arg1 : arg0`
                            for bt in base_slice {
                                if let Token::Char(c) = *bt {
                                    out.push(c);
                                }
                            }
                        }
                    }
                    None => {
                        for bt in base_slice {
                            if let Token::Char(c) = *bt {
                                out.push(c);
                            }
                        }
                    }
                }
            }
            Token::Break | Token::Code => {}
        }
    }
    Ok(out)
}

/// 去掉控制符的正文（编译器的写法：变量写成 `${名字}`）。`ruby`：有注音的字换成注音（读音用的，照 KAGEX `reIgnoreRuby = /[・\s]+/g` 剥离中点与空白），否则留原字（检索用的）。
pub fn plain(text: &str, ruby: bool) -> Result<String> {
    plain_with(text, ruby.then_some(SpeechRuby::StripDotSpace))
}

/// 正文的字数：控制符、换行、注音不算，一个变量算一个字。
pub fn length(text: &str) -> Result<usize> {
    Ok(tokens(text)?.iter().filter(|t| matches!(t, Token::Char(_) | Token::Var(_))).count())
}

/// 正文 → 移植包的文字写法。照 KAGEX `system/TextTagConverter.tjs` 的 `convert`（引擎把 SCN 的正文换成
/// KAG 标签的地方）逐字读：
/// - `\n`、换行字符是 `r`（换行）；`\k` 是 `l`（等点击，`{wait}`）；`\t` 是字 tab；`\` 加别的字是那个字本身；`\i`、`\r`、`\w`、`\x`
///   （缩进、取消缩进、`sp`、`nul`）写 `{native:原文}`。
/// - `[读音]` 注在后面一个字上，`[读音,n]` 注在后面 n+1 个字上（`processRuby` / `processCh`）：`{r:字|读音}`。
/// - `$式子;` 是 `embex`：式子是变量（`f.x`、`sf.x`、`tf.x`）的写 `{var:…}`，别的 `{native:原文}`。
/// - `&图;`（行内图）、`#颜色;`、`%…;`（字号、字体、粗细、对齐、速度、等待、链接……，各自读到哪里照 `convert`）写 `{native:原文}`。
/// - 字面的花括号写两个。注音盖住的字中间夹着别的记号的（引擎会把记号挪到字前面），报错。
pub fn markup(text: &str) -> Result<String> {
    let c: Vec<char> = text.chars().collect();
    let n = c.len();
    let mut out = String::with_capacity(text.len());
    // 等着的注音：读音、还要再收几个字、收到的字。
    let mut ruby: Option<(String, usize, String)> = None;
    let mut i = 0;
    let raw = |from: usize, to: usize| c.get(from..to).unwrap_or_default().iter().collect::<String>();
    // 读到 `;`（吃掉）或结尾为止。
    let to_semicolon = |i: &mut usize| {
        while *i < n {
            *i += 1;
            if c.get(*i - 1) == Some(&';') {
                break;
            }
        }
    };
    // 读合 `ok` 的字，遇到 `;` 吃掉停下，遇到别的不吃停下。
    let digits = |i: &mut usize, ok: fn(char) -> bool| {
        while let Some(&x) = c.get(*i) {
            if x == ';' {
                *i += 1;
                break;
            }
            if !ok(x) {
                break;
            }
            *i += 1;
        }
    };
    while i < n {
        let start = i;
        let x = c.get(i).copied().unwrap_or_default();
        i += 1;
        // 字（`processCh`）、写好的规范写法。
        let mut ch: Option<char> = None;
        let mut put: Option<String> = None;
        match x {
            // 末尾单独的 `\` 什么都不做。
            '\\' => {
                if let Some(d) = c.get(i).copied() {
                    i += 1;
                    match d {
                        'n' => put = Some("\n".into()),
                        't' => ch = Some('\t'),
                        'k' => put = Some("{wait}".into()),
                        'i' | 'r' | 'w' | 'x' => put = Some(native_raw(&raw(start, i), text)?),
                        d => ch = Some(d),
                    }
                }
            }
            '\n' => put = Some("\n".into()),
            '&' | '$' => {
                to_semicolon(&mut i);
                let body: String = raw(start + 1, i).trim_end_matches(';').to_owned();
                if !body.is_empty() {
                    let var = if x == '$' { crate::tjs::parser::expression(&body).ok().as_ref().and_then(crate::port::variable) } else { None };
                    put = Some(match var {
                        Some(v) => format!("{{var:{v}}}"),
                        None => native_raw(&raw(start, i), text)?,
                    });
                }
            }
            '#' => {
                to_semicolon(&mut i);
                put = Some(native_raw(&raw(start, i), text)?);
            }
            '%' => {
                if let Some(d) = c.get(i).copied() {
                    i += 1;
                    match d {
                        d if d.is_ascii_digit() => digits(&mut i, |x| x.is_ascii_digit()),
                        ';' | 'r' | 'B' | 'S' | 'C' | 'R' | 'L' => {}
                        'b' | 'i' => i = (i + 1).min(n),
                        's' | 'e' => {
                            if c.get(i) == Some(&'#') {
                                i += 1;
                                to_semicolon(&mut i);
                            } else {
                                i = (i + 1).min(n);
                            }
                        }
                        'p' | 'n' => digits(&mut i, |x| x.is_ascii_digit() || x == '-'),
                        'd' | 'a' => digits(&mut i, |x| x.is_ascii_digit()),
                        _ => to_semicolon(&mut i),
                    }
                }
                put = Some(native_raw(&raw(start, i), text)?);
            }
            '[' => {
                while i < n {
                    i += 1;
                    if c.get(i - 1) == Some(&']') {
                        break;
                    }
                }
                let body = raw(start + 1, i);
                let body = body.strip_suffix(']').unwrap_or(&body);
                if !body.is_empty() {
                    ensure!(
                        ruby.is_none(),
                        "{}",
                        trf!("注音 [{body}] 前面的注音还没有注完：{text}", "the ruby [{body}] starts before the previous one ends: {text}")
                    );
                    let (reading, count) = match body.split_once(',') {
                        Some((r, k)) => (
                            r,
                            k.trim()
                                .parse::<usize>()
                                .with_context(|| trf!("注音 [{body}] 的字数不是数：{text}", "the count of the ruby [{body}] is not a number: {text}"))?,
                        ),
                        None => (body, 0),
                    };
                    ensure!(
                        !reading.is_empty() && !reading.contains(['{', '}', '|']),
                        "{}",
                        trf!("注音 [{body}] 写不成 {{r:字|读音}}：{text}", "the ruby [{body}] cannot be written as {{r:text|reading}}: {text}")
                    );
                    ruby = Some((reading.to_owned(), count, String::new()));
                }
            }
            x => ch = Some(x),
        }
        match (ch, ruby.as_mut()) {
            (Some(x), Some((reading, left, covered))) => {
                ensure!(!matches!(x, '{' | '}' | '|'), "{}", trf!("注音 [{reading}] 盖住的字里有 {x}：{text}", "the ruby [{reading}] covers {x}: {text}"));
                covered.push(x);
                if *left == 0 {
                    out.push_str(&format!("{{r:{covered}|{reading}}}"));
                    ruby = None;
                } else {
                    *left -= 1;
                }
            }
            (Some('{'), None) => out.push_str("{{"),
            (Some('}'), None) => out.push_str("}}"),
            (Some(x), None) => out.push(x),
            (None, _) => {
                if let Some(p) = put {
                    ensure!(
                        ruby.as_ref().is_none_or(|r| r.2.is_empty()),
                        "{}",
                        trf!("注音盖住的字中间有记号 {}：{text}", "a code {} sits among the characters a ruby covers: {text}", raw(start, i))
                    );
                    out.push_str(&p);
                }
            }
        }
    }
    ensure!(ruby.is_none(), "{}", trf!("注音后面的字不够：{text}", "the ruby has too few characters after it: {text}"));
    Ok(out)
}

/// `{native:原文}`；原文里不能有花括号。
fn native_raw(raw: &str, text: &str) -> Result<String> {
    ensure!(!raw.contains(['{', '}']), "{}", trf!("控制符 {raw} 里有花括号：{text}", "the control code {raw} contains braces: {text}"));
    Ok(format!("{{native:{raw}}}"))
}

/// 改一条文字；正文连同编译剧本时从它算出来的字段一起改。
fn set(psb: &mut Psb, path: &[Step], new: &str, derived: Option<Derived>) -> Result<()> {
    let slot = psb.root.pick_mut(path).ok_or_else(|| bad(path, tr!("没有文字", "no text")))?;
    let Value::Str(old) = slot else { bail!("{}", bad(path, tr!("没有文字", "no text"))) };
    if old == new {
        return Ok(());
    }
    let old = std::mem::replace(old, new.to_owned());
    let (Some(d), Some((_, up))) = (derived, path.split_last()) else { return Ok(()) };
    let Some(Value::List(rec)) = psb.root.pick_mut(up) else { bail!("{}", bad(up, tr!("应当是列表", "should be a list"))) };
    let at = |i: usize| [up, &[Step::At(i)]].concat();
    let context = || trf!("{} 处的原文：{old}", "the original at {}: {old}", show(path));
    // 字数：没写的引擎拿正文的长度，不用管。
    if let Some(i) = d.length {
        match rec.get_mut(i) {
            None => {}
            Some(slot @ Value::Int(..)) => {
                let want = length(&old).with_context(context)?;
                let have = slot.as_int().unwrap_or(-1);
                ensure!(
                    usize::try_from(have).is_ok_and(|n| n == want),
                    "{}",
                    trf!(
                        "{} 处存的字数 {have} 和原文算出来的 {want} 不一样，不知道编译器怎么数",
                        "the stored length {have} at {} differs from {want} counted from the original; the compiler's rule is unknown",
                        show(&at(i))
                    )
                );
                *slot = Value::int(i64::try_from(length(new)?)?);
            }
            Some(_) => bail!("{}", bad(&at(i), tr!("字数应当是整数", "the length should be an integer"))),
        }
    }
    let search = plain(new, false)?;
    match (rec.get(d.speech), rec.get(d.search)) {
        (Some(Value::Str(s)), Some(Value::Str(q))) => {
            let want_search = plain(&old, false).with_context(context)?;
            let mut matched_rule = None;
            for rule in [SpeechRuby::StripDotSpace, SpeechRuby::StripDotAsciiS, SpeechRuby::Keep] {
                if plain_with(&old, Some(rule)).with_context(context)? == s.as_str() {
                    matched_rule = Some(rule);
                    break;
                }
            }
            let Some(rule) = matched_rule.filter(|_| q.as_str() == want_search.as_str()) else {
                bail!(
                    "{}",
                    trf!(
                        "{} 处存的读音、检索文字（{s} / {q}）和原文算出来的不一样，不知道编译器怎么算",
                        "the speech / search text stored at {} ({s} / {q}) differs from what the original gives; the compiler's rule is unknown",
                        show(up)
                    )
                );
            };
            let speech = plain_with(new, Some(rule))?;
            rec[d.speech] = Value::Str(speech);
            rec[d.search] = Value::Str(search);
        }
        // 没写的：编译器只在去掉控制符后和正文不同时才写（样本里全是这样）。
        (None, None) => {
            let speech = plain(new, true)?;
            if speech == new && search == new {
                // 仍然无控制符，不补派生字段。
            } else if rec.len() == d.speech {
                rec.extend([Value::Str(speech), Value::Str(search)]);
            } else {
                bail!("{}", bad(up, tr!("读音、检索文字的位置不对，写不回去", "the speech / search fields are not where expected; cannot write back")));
            }
        }
        _ => bail!("{}", bad(up, tr!("读音、检索文字的位置不对，写不回去", "the speech / search fields are not where expected; cannot write back"))),
    }
    Ok(())
}

/// 写回：位置 → 新文字。位置必须是 [`entries`] 给出的。
pub fn apply(psb: &mut Psb, changes: &BTreeMap<Vec<Step>, String>) -> Result<()> {
    let list = entries(psb)?;
    let known: BTreeMap<&[Step], Option<Derived>> = list.iter().map(|e| (e.path.as_slice(), e.derived)).collect();
    let mut todo = Vec::new();
    for (p, t) in changes {
        let Some(d) = known.get(p.as_slice()) else { bail!("{}", bad(p, tr!("没有要翻译的文字", "no translatable text"))) };
        todo.push((p, t, *d));
    }
    todo.into_iter().try_for_each(|(p, t, d)| set(psb, p, t, d))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两种布局的正文，测试用。
    const TEXT: &str = r#"{
      scenes: [
        { label: "*a", version: 1.0d, title: ["題", null, "标题"], texts: [
            ["甲", [["？？？", "あ\\nい%f字;#ff00ff00;♥%fuser;#;", 3, "あい♥", "あい♥"], null, [null, "ab", 2]], [{ voice: "v1", type: 0 }, { voice: "v2" }], 208, {}]
            [null, [[null, "地の文", 3]], null, 208]
            ["己", [["", "[かれん,1]華恋", 2, "かれん", "華恋"]]]
        ] }
        { label: "*o", texts: [
            ["乙", "表示", "旧い", "o1", 0]
            [null, null, "旧い%150;地", null, 0, null, null, "旧い地", "旧い地"]
            ["丙", null, [["", "日"], ["英名", "英"]], [{ voice: "o2" }]]
            ["丁", "二つ目", null, null]
        ] }
        { label: "*b", title: "二", selects: [{ text: "はい", target: "*x" }, { selidx: 0 }, { text: "no", language: [null, { text: "不" }] }] }
        { lines: [1] }
      ]
      name: "x"
    }"#;

    fn psb(t: &str) -> Psb {
        Psb::new(3, Value::from_text(t).unwrap())
    }

    fn path_of(p: &Psb, text: &str) -> Vec<Step> {
        entries(p).unwrap().into_iter().find(|e| e.text == text).unwrap().path
    }

    #[test]
    fn extract() {
        let p = psb(TEXT);
        assert!(is_scn(&p) && !is_scn(&Psb::new(3, Value::Null)));
        let list = entries(&p).unwrap();
        let show: Vec<String> =
            list.iter().map(|e| format!("{:?}{} {} {}", e.kind, e.lang, e.text, e.path.iter().skip(1).map(Step::to_string).collect::<String>())).collect();
        assert_eq!(
            show,
            [
                "Title0 題 [0].title[0]",
                "Title2 标题 [0].title[2]",
                "Name0 甲 [0].texts[0][0]",
                "Disp0 ？？？ [0].texts[0][1][0][0]",
                "Msg0 あ\\nい%f字;#ff00ff00;♥%fuser;#; [0].texts[0][1][0][1]",
                "Msg2 ab [0].texts[0][1][2][1]",
                "Msg0 地の文 [0].texts[1][1][0][1]",
                "Name0 己 [0].texts[2][0]",
                "Msg0 [かれん,1]華恋 [0].texts[2][1][0][1]",
                "Name0 乙 [1].texts[0][0]",
                "Disp0 表示 [1].texts[0][1]",
                "Msg0 旧い [1].texts[0][2]",
                "Msg0 旧い%150;地 [1].texts[1][2]",
                "Name0 丙 [1].texts[2][0]",
                "Msg0 日 [1].texts[2][2][0][1]",
                "Disp1 英名 [1].texts[2][2][1][0]",
                "Msg1 英 [1].texts[2][2][1][1]",
                "Name0 丁 [1].texts[3][0]",
                "Title0 二 [2].title",
                "Select0 はい [2].selects[0].text",
                "Select0 no [2].selects[2].text",
                "Select1 不 [2].selects[2].language[1].text",
            ]
        );
        let m = &list[4];
        assert_eq!((m.speaker.as_deref(), m.disp.as_deref(), m.label.as_str(), m.index), (Some("甲"), Some("？？？"), "*a", 0));
        assert_eq!(m.voice, ["v1", "v2"]);
        assert_eq!((list[11].voice.clone(), list[11].disp.as_deref()), (vec!["o1".to_owned()], Some("表示")));
        assert_eq!((list[16].voice.clone(), list[16].disp.as_deref()), (vec!["o2".to_owned()], Some("英名")));
    }

    /// 不合布局的报出位置。
    #[test]
    fn wrong_shapes_are_errors() {
        for (bad, at) in [
            (r#"{ scenes: [{ version: 1, texts: [["甲", "旧い"]] }] }"#, "scenes[0].texts[0][1]"),
            (r#"{ scenes: [{ texts: [["甲", null, 5]] }] }"#, "scenes[0].texts[0][2]"),
            (r#"{ scenes: [{ texts: ["x"] }] }"#, "scenes[0].texts[0]"),
            (r#"{ scenes: [{ version: 1, texts: [[null, [[null, 1]]]] }] }"#, "scenes[0].texts[0][1][0][1]"),
            (r#"{ scenes: [{ texts: [["甲", null, "x", [1]]] }] }"#, "scenes[0].texts[0][3][0]"),
            (r#"{ scenes: [{ title: 1 }] }"#, "scenes[0].title"),
            (r#"{ scenes: [{ selects: [1] }] }"#, "scenes[0].selects[0]"),
            (r#"{ scenes: 1 }"#, "scenes"),
        ] {
            let e = entries(&psb(bad)).map(|_| ()).unwrap_err();
            assert!(format!("{e:#}").contains(at), "{bad}: {e:#}");
        }
    }

    #[test]
    fn write_back() {
        let mut p = psb(TEXT);
        let list = entries(&p).unwrap();
        // 补不上派生字段的旧布局字串正文先不改；`[かれん,1]華恋` 现已完整支持。
        let skip = |e: &Entry| e.text == "旧い";
        let changes: BTreeMap<_, _> = list.iter().filter(|e| !skip(e)).map(|e| (e.path.clone(), format!("新%150;{}", e.text))).collect();
        apply(&mut p, &changes).unwrap();
        let q = Psb::parse(&p.build().unwrap()).unwrap();
        assert!(entries(&q).unwrap().iter().filter(|e| !skip(e)).all(|e| changes[&e.path] == e.text));
        let pick = |p: &str| q.root.pick(&p.split('/').map(|s| s.parse().map_or_else(|_| Step::Key(s.into()), Step::At)).collect::<Vec<_>>()).cloned();
        let rec = |i: usize| pick(&format!("scenes/0/texts/{i}/1/0")).unwrap();
        assert_eq!(rec(0).at(2), Some(&Value::int(4)));
        assert_eq!((rec(0).at(3).and_then(Value::as_str), rec(0).at(4).and_then(Value::as_str)), (Some("新あい♥"), Some("新あい♥")));
        // 没写读音、检索文字的，有了控制符就补上。
        assert_eq!((rec(1).at(2), rec(1).list().unwrap().len(), rec(1).at(4).and_then(Value::as_str)), (Some(&Value::int(4)), 5, Some("新地の文")));
        // `[かれん,1]華恋` 改写后重算字数、读音、检索文字。
        assert_eq!(rec(2).at(2), Some(&Value::int(3)));
        assert_eq!((rec(2).at(3).and_then(Value::as_str), rec(2).at(4).and_then(Value::as_str)), (Some("新かれん"), Some("新華恋")));
        // 旧布局：正文是字串的在这一条的 7、8 项。
        assert_eq!(pick("scenes/1/texts/1/8").as_ref().and_then(Value::as_str), Some("新旧い地"));
        // 位置不对、改不了的。
        for bad in [vec![], vec![Step::Key("none".into())], vec![Step::Key("scenes".into())]] {
            assert!(apply(&mut p, &BTreeMap::from([(bad, "x".to_owned())])).is_err());
        }
        let p = psb(TEXT);
        let one = |path: Vec<Step>, t: &str| apply(&mut psb(TEXT), &BTreeMap::from([(path, t.to_owned())]));
        // `[かれん,1]華恋` 改为无注音译文时重算派生字段。
        let mut p_ruby = psb(TEXT);
        apply(&mut p_ruby, &BTreeMap::from([(path_of(&p, "[かれん,1]華恋"), "华恋登场".to_owned())])).unwrap();
        let r2 = p_ruby.root.pick(&[Step::Key("scenes".into()), Step::At(0), Step::Key("texts".into()), Step::At(2), Step::At(1), Step::At(0)]).unwrap();
        assert_eq!(r2.at(2), Some(&Value::int(4)));
        assert_eq!((r2.at(3).and_then(Value::as_str), r2.at(4).and_then(Value::as_str)), (Some("华恋登场"), Some("华恋登场")));
        assert!(one(path_of(&p, "ab"), "[る").is_err());
        // 旧布局的字串正文、只有 5 项：补不上读音、检索文字。
        assert!(one(path_of(&p, "旧い"), "x%150;").is_err());
        one(path_of(&p, "旧い"), "x").unwrap();
        // 存的字数和原文对不上的。
        let wrong = psb(&TEXT.replace("\"地の文\", 3", "\"地の文\", 9"));
        let at = path_of(&wrong, "地の文");
        assert!(apply(&mut wrong.clone(), &BTreeMap::from([(at, "x".to_owned())])).is_err());
    }

    #[test]
    fn control_codes() {
        assert_eq!(plain("[かん]漢字だ$f.name;\\n%150;大%;%f字;#00ff80c0;太#;%p-1;", false).unwrap(), "漢字だ${f.name}大太");
        assert_eq!(plain("[かん]漢字だ[ひ]日", true).unwrap(), "かん字だひ");
        assert_eq!(plain("%150;全然ありですっ！%;　間違っていませんっ！！", true).unwrap(), "全然ありですっ！　間違っていませんっ！！");
        assert_eq!(length("%150;全然ありですっ！%;　間違っていませんっ！！").unwrap(), 20);
        assert_eq!(plain("[そうよう,1]掻痒感", true).unwrap(), "そうよう感");
        assert_eq!(plain("[そうよう,1]掻痒感", false).unwrap(), "掻痒感");
        assert_eq!(length("[そうよう,1]掻痒感").unwrap(), 3);
        assert_eq!(plain("[ましょうせき,2]魔焼石で", true).unwrap(), "ましょうせきで");
        assert_eq!(plain("[ましょうせき,2]魔焼石で", false).unwrap(), "魔焼石で");
        assert_eq!(length("[ましょうせき,2]魔焼石で").unwrap(), 4);
        assert_eq!(plain("[サーティ・ラヴ,3]３０－０", true).unwrap(), "サーティラヴ");
        assert_eq!(plain("[サーティ・ラヴ,3]３０－０", false).unwrap(), "３０－０");
        assert_eq!(length("[サーティ・ラヴ,3]３０－０").unwrap(), 4);
        assert_eq!(plain("[Ｄｏｎ’ｔ　ｔｈｉｎｋ，　ｆｅｅｌ．,9]考えるな、感じろっ！　説明", true).unwrap(), "Ｄｏｎ’ｔｔｈｉｎｋ，ｆｅｅｌ．　説明");
        assert_eq!(plain("[Ｄｏｎ’ｔ　ｔｈｉｎｋ，　ｆｅｅｌ．,9]考えるな、感じろっ！　説明", false).unwrap(), "考えるな、感じろっ！　説明");
        assert_eq!(length("[Ｄｏｎ’ｔ　ｔｈｉｎｋ，　ｆｅｅｌ．,9]考えるな、感じろっ！　説明").unwrap(), 13);
        assert_eq!((length("あ\\n%150;い%;[る]字$x;").unwrap(), length("").unwrap()), (4, 0));
        for bad in ["%", "%x;", "#xx;", "\\t", "\\", "[る", "[る]", "[る,2]字", "[る,1]字\\n字", "[る,x]字", "[,1]漢字", "[]字", "[あ][い]字", "$x"]
        {
            assert!(plain(bad, true).is_err(), "{bad}");
        }
        assert_eq!(plain("a&b;", true).unwrap(), "a&b;");
    }

    #[test]
    fn write_back_size_reset_and_multi_char_ruby() {
        let raw = r#"{
          scenes: [
            { label: "*v1", version: 1.0d, texts: [
                ["甲", [[null, "%150;全然ありですっ！%;　間違っていませんっ！！", 20, "全然ありですっ！　間違っていませんっ！！", "全然ありですっ！　間違っていませんっ！！"]]]
                ["乙", [[null, "「そうね、[サーティ・ラヴ,3]３０－０ってところ」", 15, "「そうね、サーティラヴってところ」", "「そうね、３０－０ってところ」"]]]
                ["丙", [[null, "[Ｄｏｎ’ｔ　ｔｈｉｎｋ，　ｆｅｅｌ．,9]考えるな、感じろっ！　説明", 13, "Ｄｏｎ’ｔｔｈｉｎｋ，ｆｅｅｌ．　説明", "考えるな、感じろっ！　説明"]]]
                ["丁", [[null, "激しく[　しゅん　]蠢[　どう]動する", 7, "激しく　しゅん　　どうする", "激しく蠢動する"]]]
                ["戊", [[null, "[そうよう,1]掻痒感", 3, "不一致读音", "掻痒感"]]]
            ] }
            { label: "*v0", texts: [
                ["甲", null, "「%150;テスト%;だ」", null, 192, {}, null, "「テストだ」", "「テストだ」"]
            ] }
          ]
        }"#;
        let mut p = psb(raw);
        let changes = BTreeMap::from([
            (path_of(&p, "%150;全然ありですっ！%;　間違っていませんっ！！"), "%150;完全可以！%;　没错！！".to_owned()),
            (path_of(&p, "「そうね、[サーティ・ラヴ,3]３０－０ってところ」"), "「是啊，30比0呢」".to_owned()),
            (path_of(&p, "[Ｄｏｎ’ｔ　ｔｈｉｎｋ，　ｆｅｅｌ．,9]考えるな、感じろっ！　説明"), "别思考，去感受！　说明".to_owned()),
            (path_of(&p, "激しく[　しゅん　]蠢[　どう]動する"), "剧烈蠢动着".to_owned()),
            (path_of(&p, "「%150;テスト%;だ」"), "「%150;测试%;啦」".to_owned()),
        ]);
        apply(&mut p, &changes).unwrap();
        let rec = |scene: usize, i: usize| {
            p.root.pick(&[Step::Key("scenes".into()), Step::At(scene), Step::Key("texts".into()), Step::At(i), Step::At(1), Step::At(0)]).unwrap()
        };
        assert_eq!(rec(0, 0).at(2), Some(&Value::int(10)));
        assert_eq!(
            (rec(0, 0).at(3).and_then(Value::as_str), rec(0, 0).at(4).and_then(Value::as_str)),
            (Some("完全可以！　没错！！"), Some("完全可以！　没错！！"))
        );
        assert_eq!(rec(0, 1).at(2), Some(&Value::int(10)));
        assert_eq!((rec(0, 1).at(3).and_then(Value::as_str), rec(0, 1).at(4).and_then(Value::as_str)), (Some("「是啊，30比0呢」"), Some("「是啊，30比0呢」")));
        assert_eq!(rec(0, 2).at(2), Some(&Value::int(11)));
        assert_eq!(
            (rec(0, 2).at(3).and_then(Value::as_str), rec(0, 2).at(4).and_then(Value::as_str)),
            (Some("别思考，去感受！　说明"), Some("别思考，去感受！　说明"))
        );
        assert_eq!(rec(0, 3).at(2), Some(&Value::int(5)));
        assert_eq!((rec(0, 3).at(3).and_then(Value::as_str), rec(0, 3).at(4).and_then(Value::as_str)), (Some("剧烈蠢动着"), Some("剧烈蠢动着")));
        let old_rec = p.root.pick(&[Step::Key("scenes".into()), Step::At(1), Step::Key("texts".into()), Step::At(0)]).unwrap();
        assert_eq!((old_rec.at(7).and_then(Value::as_str), old_rec.at(8).and_then(Value::as_str)), (Some("「测试啦」"), Some("「测试啦」")));
        // 存的读音与全部已知编译器规则均不匹配时仍然严格报错。
        let bad_at = path_of(&p, "[そうよう,1]掻痒感");
        assert!(apply(&mut p.clone(), &BTreeMap::from([(bad_at, "瘙痒感".to_owned())])).is_err());
    }

    /// 移植包的写法：换行、注音换掉，表达不了的 `{native:原文}`，花括号写两个；结果合规范。
    #[test]
    fn markup_for_port() {
        let cases = [
            ("[かん]漢字{だ}$f.name;\\n%150;大%f字;#00ff80c0;太", "{r:漢|かん}字{{だ}}{var:f.name}\n{native:%150;}大{native:%f字;}{native:#00ff80c0;}太"),
            // `[读音,n]` 盖 n+1 个字；`\k` 等点击；`%15x` 的数字读到不是数字为止；`$式子;` 不是变量的 native；`\$` 是字。
            ("姉の[かれん,1]華恋\\kだ%15x$a+1;\\$", "姉の{r:華恋|かれん}{wait}だ{native:%15}x{native:$a+1;}$"),
            ("%bx%s#ff;y%p-2;z\\i\nw[]", "{native:%bx}{native:%s#ff;}y{native:%p-2;}z{native:\\i}\nw"),
        ];
        for (from, to) in cases {
            let got = markup(from).unwrap();
            assert_eq!(got, to, "{from}");
            vnab_core::port::check_text(&got).unwrap();
        }
        for bad in ["[a|b]字", "[る]{", "%f{;", "[る", "[る,1]字", "[る,x]字", "[る,1]字\\n字", "[あ][い]字"] {
            assert!(markup(bad).is_err(), "{bad}");
        }
    }
}
