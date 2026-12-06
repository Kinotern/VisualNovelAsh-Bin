//! 移植数据包导出（`vnab-port` v2）：CatSystem2 游戏 → 引擎中立的核心层 + IR 保真层 + `ext/cs/`。
//!
//! 一切从引擎和游戏数据推出；没有依据的不写（写 `image` / `other` 或留空），找不到的引用写进 `[[unresolved]]`：
//! * 资源按 `config\startup.xml` 的类别找（补丁包、散文件目录、封包的次序，见 [`crate::merged`]），命名空间就是类别名。
//! * 声音的种类：startup.xml 里这个类别的 `<VOICE>` 通道所属声音组的种类（`bgm` / `se` / `voice`），没写的是 `other`。
//!   图片的种类：image 类别里 CG 鉴赏表、立绘配置、背景表点名的图，一种表点名的是那一种，其余 `image`。影片是 movie 类别的。
//! * 多帧图只给各帧（不带时长）；`.anm` 是程序（有变量、随机），不展平，也不按名字配给图，反汇编在 `ext/cs`。
//! * 台词按 CST 的输入组：引擎只在 `input` / `page` 记录上等点击（系统脚本 sscript 读记录的循环），一组里的正文都显示在同一个框里，
//!   所以一组是一句；说话人记录作用于后面的那一句。文字的控制码按 [`crate::markup`] 换。语音、图片与台词的关系由系统脚本的命令定，
//!   命令原样写成 `native`，不猜哪句配哪个语音、哪个词是哪个资源。
//! * 选项是选择命令后面的命令（见 [`crate::cst::choices`]）；`#编号 = 整数` 是变量赋值。起始剧本见 [`crate::boot`]。
//!
//! 单个资源 / 脚本失败记进 `task` 接着做，最后命令失败并汇总。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::log::Cat;
use vnab_core::port::{AnimFrame, Character, Layout, Line, Part, PortOptions, PortWriter, Resource, Scene, Unresolved, Variable};

use crate::cst::{Choice, Record};
use crate::game::file_name;
use crate::kinds::{self, Kind};
use crate::merged::{File, Merged, Src};
use crate::tables::Detector;
use crate::text::Codepage;
use crate::viewer::IMAGE;
use crate::vpath::Table;

/// 引擎取剧本、影片时写死的类别名（原版 cs2.exe `0x480C3B`、`0x47EB1F`）。
const SCENE: &str = "scene";
const MOVIE: &str = "movie";

// ---------------------------------------------------------------- manifest

/// exe 版本资源的语言 → 语言标记；不认识的报错。
fn lang_of(id: u32) -> Result<&'static str> {
    Ok(match (id & 0x3FF, id) {
        (0x11, _) => "ja",
        (0x12, _) => "ko",
        (0x04, 0x0404 | 0x0C04 | 0x1404) => "zh-Hant",
        (0x04, _) => "zh-Hans",
        (0x09, _) => "en",
        (0x07, _) => "de",
        (0x0A, _) => "es",
        (0x0C, _) => "fr",
        (0x10, _) => "it",
        (0x19, _) => "ru",
        _ => bail!("{}", trf!("未知的 exe 语言 0x{id:04X}", "unknown exe language 0x{id:04X}")),
    })
}

/// 源语言：exe 版本资源的语言（要有而且一致）；定不了时用 `--lang`，定得了而 `--lang` 不同报错。
fn source_lang(exe: &[&'static str], given: Option<&str>) -> Result<String> {
    match (exe, given) {
        ([l], None) => Ok((*l).to_owned()),
        ([l], Some(g)) if g == *l => Ok(g.to_owned()),
        ([l], Some(g)) => bail!(
            "{}",
            trf!("--lang {g} 和引擎 exe 版本资源的语言 {l} 不一致", "--lang {g} differs from the language {l} of the engine exe's version resource")
        ),
        (list, Some(g)) if list.is_empty() || list.contains(&g) => Ok(g.to_owned()),
        ([], None) => bail!(
            "{}",
            tr!(
                "引擎 exe 没有版本资源，不知道原文是什么语言，用 --lang 指定",
                "the engine exe has no version resource, so the source language is unknown; give --lang"
            )
        ),
        (list, _) => bail!(
            "{}",
            trf!(
                "几个引擎 exe 的语言不同（{}），用 --lang 指定其中一个",
                "the engine executables have different languages ({}); give one of them with --lang",
                list.join(", ")
            )
        ),
    }
}

/// 引擎 exe 的版本（几个 exe 一致时才有）和语言（各 exe 版本资源里的，去重）。
fn exe_info(root: &Path, task: &Task) -> Result<(String, Vec<&'static str>)> {
    let mut versions: BTreeSet<String> = BTreeSet::new();
    let mut langs: BTreeSet<&'static str> = BTreeSet::new();
    for (p, b) in crate::kcs::natives::engine_exes(root)? {
        let at = || p.display().to_string();
        if let Some((v, l)) = crate::int::exe_version(&b).with_context(at)? {
            versions.insert(v);
            langs.insert(lang_of(l).with_context(at)?);
        }
    }
    let list: Vec<&'static str> = langs.into_iter().collect();
    let version = match versions.len() {
        1 => versions.pop_first().unwrap_or_default(),
        0 => String::new(),
        _ => {
            let v: Vec<String> = versions.into_iter().collect();
            task.warn(
                Cat::Port,
                trf!(
                    "几个引擎 exe 的版本不同，没有写引擎版本 — {}",
                    "The engine executables have different versions; no engine version written — {}",
                    v.join(tr!("，", ", "))
                ),
            );
            String::new()
        }
    };
    Ok((version, list))
}

// ---------------------------------------------------------------- 资源

/// 表格点名的图：小写的图名（不带扩展名）→ 种类；几种表都点名的是 `image`（是图片，用法不止一种）。
fn image_kinds(t: &crate::gallery::Tables) -> HashMap<String, &'static str> {
    let mut out: HashMap<String, &'static str> = HashMap::new();
    let mut put = |name: String, kind: &'static str| {
        let e = out.entry(name.to_lowercase()).or_insert(kind);
        if *e != kind {
            *e = "image";
        }
    };
    for v in t.cg.iter().flat_map(|g| &g.variants) {
        v.files_with(&v.base).into_iter().for_each(|f| put(f, "cg"));
    }
    for p in t.chars.iter().flat_map(|c| &c.categories).flat_map(|c| &c.presets) {
        preset_layers(p).into_iter().for_each(|f| put(f, "sprite-part"));
    }
    for b in t.bg_list.iter().flatten() {
        put(b.clone(), "bg");
    }
    out
}

/// 预设写明要显示的图层名（不带扩展名）：帧代码的第 n 个字符是槽 n 的选项，`@`（不变）、`0`（不显示）不算。
fn preset_layers(p: &crate::charlist::Preset) -> Vec<String> {
    p.frame.chars().enumerate().filter(|(_, c)| !matches!(c, '@' | '0')).map(|(k, c)| format!("{}_{}{c}", p.group, "0".repeat(k))).collect()
}

/// 准备好的资源：索引项、主文件内容、附带的帧文件。
struct Ready {
    res: Resource,
    data: Vec<u8>,
    extra: Vec<(String, Vec<u8>)>,
}

/// 一个 HG：单帧是一张 PNG；多帧的是帧序列 `<名字>/0000.png …`（按文件里的顺序，不带时长）。
fn hg_resource(f: &File, bytes: &[u8], kind: &str, encode: bool) -> Result<Ready> {
    let image = crate::hg::Image::parse(bytes)?;
    let first = image.frames.first().context(tr!("没有帧", "No frames"))?;
    let canvas = image.frames.iter().fold((0u32, 0u32), |(w, h), x| (w.max(x.canvas_width), h.max(x.canvas_height)));
    let id = f.id();
    let png = |i: usize| -> Result<Vec<u8>> {
        let fr = image.frames.get(i).context("frame")?;
        if !encode {
            return Ok(Vec::new());
        }
        crate::hg::png_encode(&image.decode(i)?, fr.width, fr.height)
    };
    let offset = |fr: &crate::hg::Frame| -> Result<Option<[i32; 2]>> { Ok(Some([i32::try_from(fr.offset_x)?, i32::try_from(fr.offset_y)?])) };
    let mut res = Resource {
        id: id.clone(),
        path: format!("{id}.png"),
        kind: kind.to_owned(),
        format: "png".into(),
        width: Some(first.width),
        height: Some(first.height),
        offset: offset(first)?,
        canvas: Some([canvas.0, canvas.1]),
        scale: Some(1),
        source: f.source(),
        ..Default::default()
    };
    if image.frames.len() == 1 {
        let data = if encode { png(0)? } else { Vec::new() };
        return Ok(Ready { res, data, extra: Vec::new() });
    }
    let mut extra = Vec::new();
    for (i, fr) in image.frames.iter().enumerate() {
        let p = format!("{id}/{i:04}.png");
        extra.push((p.clone(), png(i)?));
        // HG 的帧没有时长（放不放、怎么放由 .anm 程序或脚本定）：delay_ms 不写。
        res.frames.push(AnimFrame { path: p, delay_ms: None, offset: offset(fr)? });
    }
    // 主文件是第一帧（缩略、静态显示用）。
    let data = if encode { extra.first().map(|e| e.1.clone()).context("frame")? } else { Vec::new() };
    Ok(Ready { res, data, extra })
}

/// 原样导出的资源（声音、影片、PNG）。
fn raw_resource(f: &File, bytes: Vec<u8>, kind: &str) -> Ready {
    let ext = f.ext();
    let id = f.id();
    // id 带扩展名的（有只差扩展名的文件）路径不再加一次。
    let path = if id.to_lowercase().ends_with(&format!(".{ext}")) { id.clone() } else { format!("{id}.{ext}") };
    let res = Resource { id, path, kind: kind.to_owned(), format: ext, source: f.source(), ..Default::default() };
    Ready { res, data: bytes, extra: Vec::new() }
}

/// 声音的种类。
fn sound_kind(table: &Table, ns: &str) -> &'static str {
    match table.find(ns).and_then(|c| c.sound.as_deref()) {
        Some("bgm") => "bgm",
        Some("se") => "se",
        Some("voice") => "voice",
        _ => "other",
    }
}

const MEDIA: [&str; 10] = ["hg3", "hg2", "png", "ogg", "wav", "mpg", "mpeg", "wmv", "avi", "mp4"];

// ---------------------------------------------------------------- 场景

/// 剧本名 → 场景名（小写的剧本名）。
#[derive(Default)]
struct Names {
    scenes: HashMap<String, String>,
    /// 说话人记录里的 `＠` 分开角色和显示名（系统脚本里有这么处理的代码）。
    split_speaker: bool,
}

/// 系统脚本有没有在字符串里找 `＠` 的代码：KCS 的 `native 49`（找子串，原版 cs2.exe `0x48B840`）前一条压的是常量 `＠`
/// （如系统脚本中取说话人记录里 `＠` 后面的显示名去查名称表）。同时返回已解析的 KCS 供后续 IR / 反汇编复用。
fn speaker_mark(merged: &Merged, cp: Codepage) -> Result<(bool, HashMap<String, crate::kcs::Script>)> {
    const FIND: u32 = 49;
    let kcs_files: Vec<_> = merged.files.iter().filter(|f| !f.extra && f.ext() == "kcs").collect();
    if !kcs_files.is_empty() {
        crate::kcs::natives::verify_ordinary_id(&merged.root, FIND, tr!("查找子串", "find substring"))?;
    }
    let mut cached: HashMap<String, crate::kcs::Script> = HashMap::new();
    for f in kcs_files {
        let b = f.read()?;
        if !crate::kcs::is_kcs(&b) {
            continue;
        }
        let (s, found) = (|| -> Result<(crate::kcs::Script, bool)> {
            let s = crate::kcs::Script::parse(&b)?;
            let mark = crate::text::encode("＠", cp)?;
            let addrs: BTreeSet<u32> = s.strings.iter().filter(|x| x.bytes == mark).map(|x| x.address).collect();
            let insns = crate::kcs::decode_all(&s.code)?;
            let imm = |a: &crate::kcs::Operand| (a.flag == crate::kcs::Operand::IMM).then_some(a.value);
            let hit = insns
                .array_windows::<2>()
                .any(|[p, n]| n.op == 0x2B && imm(&n.args[0]) == Some(FIND) && p.op == 0x25 && imm(&p.args[0]).is_some_and(|a| addrs.contains(&a)));
            Ok((s, hit))
        })()
        .with_context(|| f.source())?;
        cached.insert(f.source(), s);
        if found {
            return Ok((true, cached));
        }
    }
    Ok((false, cached))
}

/// `#编号 = 整数`（空白随意）→ (编号, 值)。
fn simple_set(cmd: &str) -> Option<(u32, i64)> {
    let rest = cmd.trim().strip_prefix('#')?;
    let (var, value) = rest.split_once('=')?;
    let var = var.trim();
    let value = value.trim();
    if var.is_empty() || !var.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((var.parse().ok()?, value.parse().ok()?))
}

/// 表达式里的变量编号（`#123`）。
fn vars_in(expr: &str, out: &mut BTreeSet<u32>) {
    for part in expr.split('#').skip(1) {
        let n = part.bytes().take_while(u8::is_ascii_digit).count();
        out.extend(part[..n].parse::<u32>().ok());
    }
}

/// 命令里是表达式的部分：赋值命令（`#` 开头）的整条，`if` 的条件。别的命令参数里的 `#` 不知道是不是变量。
fn expressions(cmd: &str) -> Vec<&str> {
    let t = crate::cst::tokens(cmd);
    let word = |i: usize| t.get(i).map(|r| &cmd[r.clone()]);
    if cmd.trim_start().starts_with('#') {
        return vec![cmd];
    }
    if word(0) == Some("if") {
        let mut out: Vec<&str> = word(1).into_iter().collect();
        out.extend(t.get(2).map(|r| &cmd[r.start..]).filter(|c| c.starts_with('#')));
        return out;
    }
    Vec::new()
}

/// 说话人：台词的 `speaker`（角色 id）、显示的名字、`＠` 前面的人物（和 id 不同时）。
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Speaker {
    id: String,
    shown: String,
    person: Option<String>,
}

/// 说话人记录 → [`Speaker`]。`split` 时按 `＠` 分：`＠` 前面是人物（sscript fn_3440 拿它查名称表配表情），后面是显示的名字
/// （fn_0FCE、fn_0074 拿它查名称表、显示名字图）。显示名和人物不同的（`姫乃＠少女`）整个记录是一个角色 id，
/// 这样每句的显示名都在 `text/` 的 `[names]` 里；人物记在 `ext/cs/speakers.toml`。
fn speaker(raw: &str, split: bool) -> Speaker {
    match raw.split_once('＠') {
        Some((who, shown)) if split && !who.is_empty() && who != shown => Speaker { id: raw.to_owned(), shown: shown.to_owned(), person: Some(who.to_owned()) },
        Some((who, _)) if split && !who.is_empty() => Speaker { id: who.to_owned(), shown: who.to_owned(), person: None },
        _ => Speaker { id: raw.to_owned(), shown: raw.to_owned(), person: None },
    }
}

/// 一个场景的导出结果。
struct SceneOut {
    scene: Scene,
    /// 台词和正文（原文，控制码还没换）。
    lines: Vec<(Line, String)>,
    speakers: BTreeSet<Speaker>,
    choices: Vec<(String, String)>,
    commands: Vec<String>,
    vars: BTreeSet<u32>,
    unresolved: Vec<Unresolved>,
}

fn convert_scene(name: &str, source: &str, s: &crate::cst::Scene, names: &Names) -> Result<SceneOut> {
    let mut out = SceneOut {
        scene: Scene { scene: name.to_owned(), source: source.to_owned(), events: Vec::new() },
        lines: Vec::new(),
        speakers: BTreeSet::new(),
        choices: Vec::new(),
        commands: Vec::new(),
        vars: BTreeSet::new(),
        unresolved: Vec::new(),
    };
    let src = |i: usize| toml::Value::String(format!("{source}#{i}"));
    let recs = &s.records;
    // 开选项的命令 → 它的选项；选项命令自己不再单列。
    let mut options: BTreeMap<usize, Vec<(usize, Choice)>> = BTreeMap::new();
    let mut is_option: BTreeSet<usize> = BTreeSet::new();
    for (i, c) in crate::cst::choices(recs)? {
        is_option.insert(i);
        options.entry(c.opener).or_default().push((i, c));
    }
    let mut who: Option<Speaker> = None;
    // 这一组的台词（out.lines 里的下标）：组里后面的正文接在它后面（同一个框，sscript 只在 input / page 上等点击）。
    let mut open: Option<usize> = None;
    let mut i = 0;
    while i < recs.len() {
        match &recs[i] {
            Record::Name(n) => who = Some(speaker(n, names.split_speaker)),
            Record::Message(m) => match open {
                Some(k) => out.lines[k].1.push_str(m),
                None => {
                    let id = format!("m:{name}/{i}");
                    let sp = who.take();
                    let line = Line {
                        id: id.clone(),
                        speaker: sp.as_ref().map(|s| s.id.clone()).unwrap_or_default(),
                        voices: Vec::new(),
                        source: format!("{source}#{i}"),
                    };
                    out.speakers.extend(sp);
                    open = Some(out.lines.len());
                    out.lines.push((line, m.clone()));
                    out.scene.push("line", [("id", id.into()), ("source", src(i))]);
                }
            },
            // 有台词的组：台词本身就等点击。没有台词的才是单独的停顿。
            Record::Input | Record::Page => {
                if open.take().is_none() {
                    out.scene.push("wait", [("until", "click".into()), ("source", src(i))]);
                }
                if matches!(recs[i], Record::Page) {
                    // 换页：下一句换掉这一句，已由 line 表达。
                    out.scene.push("native", [("name", "page".into()), ("args", toml::Value::Array(Vec::new())), ("core", true.into()), ("source", src(i))]);
                }
            }
            Record::Command(_) if is_option.contains(&i) => {}
            Record::Command(c) => {
                for e in expressions(c) {
                    vars_in(e, &mut out.vars);
                }
                if let Some(list) = options.get(&i) {
                    let id = format!("c:{name}/{i}");
                    let mut opts: Vec<toml::Value> = Vec::new();
                    for (k, o) in list {
                        let cmd = recs[*k].text();
                        let oid = format!("{id}/{k}");
                        out.choices.push((oid.clone(), cmd[o.text.clone()].to_owned()));
                        let mut opt = toml::Table::new();
                        opt.insert("id".into(), oid.into());
                        opt.insert("number".into(), o.number.clone().into());
                        if let Some(cond) = &o.cond {
                            vars_in(cond, &mut out.vars);
                            opt.insert("cond".into(), cond.clone().into());
                        }
                        match names.scenes.get(&o.target.to_lowercase()) {
                            Some(sc) => {
                                opt.insert("goto".into(), sc.clone().into());
                            }
                            None => out.unresolved.push(Unresolved { reference: o.target.clone(), location: format!("{source}#{k}") }),
                        }
                        opts.push(toml::Value::Table(opt));
                    }
                    // 选择命令自己（参数原样）。
                    out.scene.push("choice", [("id", id.into()), ("options", toml::Value::Array(opts)), ("command", c.clone().into()), ("source", src(i))]);
                } else if let Some((var, value)) = simple_set(c) {
                    out.scene.push("set", [("var", var.to_string().into()), ("operator", "=".into()), ("value", value.into()), ("source", src(i))]);
                } else {
                    let words: Vec<&str> = crate::cst::tokens(c).into_iter().map(|r| &c[r]).collect();
                    let (cmd, args) = words.split_first().map_or(("", &[][..]), |(a, b)| (*a, b));
                    out.commands.push(cmd.to_owned());
                    let args: Vec<toml::Value> = args.iter().map(|a| toml::Value::String((*a).to_owned())).collect();
                    out.scene.push("native", [("name", cmd.to_owned().into()), ("args", toml::Value::Array(args)), ("source", src(i))]);
                }
            }
            Record::Debug { .. } => {}
            Record::Other { kind, text } => {
                out.scene
                    .push("native", [("name", format!("raw_{kind:02x}").into()), ("args", vec![toml::Value::String(text.clone())].into()), ("source", src(i))]);
            }
        }
        i += 1;
    }
    out.scene.push("end", [("source", toml::Value::String(source.to_owned()))]);
    Ok(out)
}

/// 剧本的场景名：scene 类别、补丁包新增的（引擎按名字都找得到）是剧本名，别处的带命名空间。
fn scene_name(f: &File) -> String {
    if f.patch || f.ns.eq_ignore_ascii_case(SCENE) { f.stem() } else { format!("{}/{}", f.ns, f.stem()) }
}

/// 有解不出的字节：报出来（正文会带转义）。
fn check_bytes(task: &Task, f: &File, bad: Option<String>, cp: Codepage) -> Result<()> {
    if let Some(t) = bad {
        let e = anyhow::anyhow!("{}", trf!("有不是 {} 的字节 {t}，用读取编码设置指定", "bytes {t} are not {}; set the read encoding", cp.name()));
        task.item_failed(f.source(), &e)?;
    }
    Ok(())
}

// ---------------------------------------------------------------- 导出

/// 导出移植数据包。`read` 是读取编码（None = `auto`：游戏文字的编码，见 [`crate::game::text_codepage`]）。
pub fn export(root: &Path, out: &Path, options: &PortOptions, read: Option<Codepage>, task: &Task) -> Result<String> {
    let cp = match read {
        Some(cp) => cp,
        None => crate::game::text_codepage(root)?,
    };
    let table = crate::game::load_vpaths(root)?;
    let game = file_name(root);
    let mut w = PortWriter::new(out, "cs", &game, options.clone());

    // manifest
    task.stage(tr!("读游戏信息", "Reading game info"), 0);
    let (width, height) = table.screen.context(tr!("startup.xml 没有 <SCREEN><width> / <height>", "startup.xml has no <SCREEN><width> / <height>"))?;
    (w.manifest.screen.width, w.manifest.screen.height) = (width, height);
    w.manifest.source.title = match table.title.as_deref() {
        Some(t) if !t.trim().is_empty() => t.to_owned(),
        _ => bail!("{}", tr!("startup.xml 没有 <APP><title>（游戏的标题）", "startup.xml has no <APP><title> (the game's title)")),
    };
    w.manifest.source.brand = table.brand.clone().unwrap_or_default();
    let (version, langs) = exe_info(root, task)?;
    w.manifest.source.engine_version = version;
    let lang = source_lang(&langs, options.language.as_deref())?;
    w.manifest.text.source_lang = lang.clone();
    w.manifest.text.languages = vec![lang.clone()];
    w.manifest.time.native_tick = match table.fps {
        Some(0) => bail!("{}", tr!("startup.xml 的 <fps> 是 0", "<fps> in startup.xml is 0")),
        f => f.map(|f| 1000.0 / f64::from(f)),
    };

    let merged = Merged::build(root, &table, task)?;
    let detector = Detector::of_game_with_merged(root, &merged)?;
    let files = &merged.files;
    task.check()?;
    let mut ids: BTreeSet<String> = BTreeSet::new();
    for f in files.iter().filter(|f| !f.extra) {
        ensure!(ids.insert(f.id().to_lowercase()), "{}", trf!("资源 id {} 重复", "duplicate resource id {}", f.id()));
    }

    // 表格（立绘配置、CG 鉴赏表、背景表、名称表）：图片的种类、角色、鉴赏都用它（复用已建好的 Merged，跳过未用到的 .cst 引用扫描）。
    task.stage(tr!("读表格", "Reading tables"), 0);
    let (tables, _) = crate::viewer::raw_tables_with(root, &table, &merged, cp, false, task)?;
    let image_kind = image_kinds(&tables);

    // ---- 资源
    let is_media = |f: &File| MEDIA.contains(&f.ext().as_str());
    // 不属于任何类别的封包：引擎找不到，不导出，列出来。
    for f in files.iter().filter(|f| f.extra && is_media(f)) {
        w.unresolved.push(Unresolved { reference: f.name.clone(), location: f.source() });
    }
    let media: Vec<&File> = files.iter().filter(|f| !f.extra && is_media(f)).collect();
    // image 类别（和补丁包新增的）里成员名 → 资源 id。
    let mut image_ids: HashMap<String, String> = HashMap::new();
    task.stage(tr!("导出资源", "Exporting resources"), media.len() as u64);
    // 分批：并行解码 / 编码，按顺序写，内存里只留一批。
    for chunk in media.chunks(256) {
        task.check()?;
        let ready: Vec<Option<Ready>> = chunk
            .par_iter()
            .map(|f| {
                let r = task.each(f.source(), || -> Result<Ready> {
                    // 是图片，但表格没点名（或不在 image 类别里）的：用法不明，`image`。
                    let image = if f.ns.eq_ignore_ascii_case(IMAGE) || f.patch {
                        image_kind.get(&f.stem().to_lowercase()).copied().unwrap_or("image")
                    } else {
                        "image"
                    };
                    match f.ext().as_str() {
                        "hg3" | "hg2" => {
                            let bytes = f.read()?;
                            hg_resource(f, &bytes, image, options.resources)
                        }
                        "png" => {
                            let bytes = f.read()?;
                            let (_, w2, h2) = crate::hg::png_decode(&bytes)?;
                            let mut r = raw_resource(f, if options.resources { bytes } else { Vec::new() }, image);
                            (r.res.width, r.res.height) = (Some(w2), Some(h2));
                            Ok(r)
                        }
                        "ogg" | "wav" => {
                            // --no-resources 不写音视频文件，跳过读盘。
                            let bytes = if options.resources { f.read()? } else { Vec::new() };
                            Ok(raw_resource(f, bytes, sound_kind(&table, &f.ns)))
                        }
                        _ => {
                            let bytes = if options.resources { f.read()? } else { Vec::new() };
                            Ok(raw_resource(f, bytes, if f.ns.eq_ignore_ascii_case(MOVIE) { "video" } else { "other" }))
                        }
                    }
                });
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        for (f, r) in chunk.iter().zip(ready) {
            let Some(r) = r else { continue };
            let id = r.res.id.clone();
            let item = r.res.source.clone();
            if f.ns.eq_ignore_ascii_case(IMAGE) || f.patch {
                image_ids.insert(f.name.to_lowercase(), id);
            }
            for (p, d) in &r.extra {
                if let Err(e) = w.resource_file(p, d) {
                    task.item_failed(&item, &e)?;
                }
            }
            if let Err(e) = w.resource(r.res, &r.data) {
                task.item_failed(&item, &e)?;
            }
        }
    }
    task.end(vnab_core::log::Line::ok(Cat::Export, crate::many(w.resources.len(), "资源", "resources")));

    // ---- 场景（CST）与台词
    let scenes: Vec<&File> = files.iter().filter(|f| f.ext() == "cst").collect();
    let (split_speaker, mut kcs_cache) = speaker_mark(&merged, cp)?;
    let mut names = Names { split_speaker, ..Names::default() };
    let mut scene_names: BTreeSet<String> = BTreeSet::new();
    for f in &scenes {
        let n = scene_name(f);
        ensure!(scene_names.insert(n.to_lowercase()), "{}", trf!("有两个剧本叫 {n}（{}）", "two scenes are named {n} ({})", f.source()));
        // 引擎按名字在 scene 类别（补丁包优先）里找。
        if f.patch || f.ns.eq_ignore_ascii_case(SCENE) {
            names.scenes.insert(f.stem().to_lowercase(), n);
        }
    }
    let parsed: Vec<(&File, crate::cst::Scene)> = {
        task.stage(tr!("读剧本", "Reading scenes"), scenes.len() as u64);
        let v: Vec<Option<(&File, crate::cst::Scene)>> = scenes
            .par_iter()
            .map(|f| {
                let r = task.each(f.source(), || Ok((*f, crate::cst::Scene::parse_with(&f.read()?, cp)?)));
                task.advance(1);
                r
            })
            .collect::<Result<_, _>>()?;
        v.into_iter().flatten().collect()
    };

    // 起始剧本（crate::boot）：定得出时以游戏数据为准，--entry 不同报错；定不出才用 --entry。
    let found = (|| -> Result<String> {
        let var = crate::boot::boot_var(root, &table, cp)?;
        let list: Vec<String> = crate::boot::candidates(&merged, cp, var, &parsed)?.into_iter().collect();
        let [one] = list.as_slice() else {
            bail!(
                "{}",
                trf!(
                    "脚本给起始剧本的变量 $str{var} 赋的常量不是正好一个（{}）",
                    "the scripts do not assign exactly one constant to the starting-scene variable $str{var} ({})",
                    list.join(", ")
                )
            )
        };
        names
            .scenes
            .get(&one.to_lowercase())
            .cloned()
            .with_context(|| trf!("起始剧本 {one}（$str{var}）不是游戏里的剧本", "the starting scene {one} ($str{var}) is not a scene of the game"))
    })();
    w.manifest.source.entry = match (found, &options.entry) {
        (Ok(e), Some(g)) if !g.eq_ignore_ascii_case(&e) => {
            bail!("{}", trf!("--entry {g} 和游戏数据里的起始剧本 {e} 不一致", "--entry {g} differs from the starting scene {e} in the game data"))
        }
        (Ok(e), _) => e,
        (Err(_), Some(g)) => names.scenes.get(&g.to_lowercase()).cloned().unwrap_or_else(|| g.clone()),
        (Err(e), None) => {
            return Err(e.context(tr!("定不出起始剧本，用 --entry 指定", "cannot tell the starting scene; give --entry")));
        }
    };

    task.stage(tr!("转换场景", "Converting scenes"), parsed.len() as u64);
    let mut speakers: BTreeMap<String, Speaker> = BTreeMap::new();
    let mut commands: BTreeMap<String, usize> = BTreeMap::new();
    let mut all_vars: BTreeSet<u32> = BTreeSet::new();
    for (f, s) in &parsed {
        task.check()?;
        task.advance(1);
        check_bytes(task, f, s.undecodable(), cp)?;
        let Some(o) = task.each(f.source(), || convert_scene(&scene_name(f), &f.source(), s, &names))? else { continue };
        if let Err(e) = w.scene(&o.scene) {
            task.item_failed(f.source(), &e)?;
        }
        // 文字换成 §6 的写法；换不了的（控制码里有花括号）那一条失败、不写。
        for (line, text) in o.lines {
            match crate::markup::convert(&text) {
                Ok(t) => {
                    w.strings(&lang).lines.insert(line.id.clone(), t);
                }
                Err(e) => task.item_failed(&line.source, &e)?,
            }
            w.lines.push(line);
        }
        for sp in o.speakers {
            speakers.entry(sp.id.clone()).or_insert(sp);
        }
        for (id, text) in o.choices {
            match crate::markup::convert(&text) {
                Ok(t) => {
                    w.strings(&lang).choices.insert(id, t);
                }
                Err(e) => task.item_failed(format!("{} {id}", f.source()), &e)?,
            }
        }
        for c in o.commands {
            *commands.entry(c).or_default() += 1;
        }
        all_vars.extend(o.vars);
        w.unresolved.extend(o.unresolved);
    }
    task.end(vnab_core::log::Line::ok(
        Cat::Export,
        format!("{}{}{}", vnab_core::log::items(parsed.len(), "个场景", "scenes"), tr!("，", ", "), crate::many(w.lines.len(), "句台词", "lines")),
    ));

    // ---- 角色：剧本里的说话人；立绘配置的人物（编号，表里没有名字，不和说话人对）
    let canvases: HashMap<String, [u32; 2]> = w.resources.iter().filter_map(|r| Some((r.id.clone(), r.canvas?))).collect();
    let offsets: HashMap<String, [i32; 2]> = w.resources.iter().filter_map(|r| Some((r.id.clone(), r.offset?))).collect();
    let layer_res = |layer: &str| image_ids.get(&format!("{layer}.{}", tables.ext).to_lowercase()).cloned();
    let mut chars: BTreeMap<String, Character> = BTreeMap::new();
    let mut speaker_ext = toml::Table::new();
    for (sid, sp) in &speakers {
        // 显示名是说话人记录里显示的部分（见 speaker）：每个角色 id 只有一种。
        let mut c = Character { id: sid.clone(), ..Default::default() };
        match crate::markup::convert(&sp.shown) {
            Ok(d) => {
                c.names.insert(lang.clone(), d.clone());
                w.strings(&lang).names.insert(sid.clone(), d);
            }
            Err(e) => task.item_failed(trf!("说话人 {sid}", "speaker {sid}"), &e)?,
        }
        if let Some(p) = &sp.person {
            let mut t = toml::Table::new();
            t.insert("person".into(), p.clone().into());
            t.insert("shown".into(), sp.shown.clone().into());
            speaker_ext.insert(sid.clone(), toml::Value::Table(t));
        }
        chars.insert(sid.clone(), c);
    }
    for ch in &tables.chars {
        let id = format!("chtable/{}", ch.owner_id);
        let mut layouts: Vec<Layout> = Vec::new();
        for cat in &ch.categories {
            for (k, p) in cat.presets.iter().enumerate() {
                let lid = format!("{id}/{}/{}/{k}", ch.id, cat.id);
                let mut parts: Vec<Part> = Vec::new();
                let mut canvas = [0u32, 0];
                for l in preset_layers(p) {
                    let Some(rid) = layer_res(&l) else {
                        w.unresolved.push(Unresolved { reference: l, location: format!("{} {lid} {}", ch.file, p.name) });
                        continue;
                    };
                    if let Some(cv) = canvases.get(&rid) {
                        canvas = [canvas[0].max(cv[0]), canvas[1].max(cv[1])];
                    }
                    // 各图层的画布同一个原点（HG 帧头的偏移就是图在画布上的位置），所以资源的 offset 就是部件在组合画布上的绝对位置。
                    let offset = offsets.get(&rid).copied();
                    parts.push(Part { resource: rid, role: String::new(), offset });
                }
                if !parts.is_empty() {
                    // name：立绘配置给预设起的名字（“通常”“制服”……）。
                    layouts.push(Layout { id: lid, name: p.name.clone(), canvas: (canvas != [0, 0]).then_some(canvas), parts });
                }
            }
        }
        ensure!(
            !speakers.contains_key(&id),
            "{}",
            trf!("说话人 {id} 和立绘配置的人物 id 相同", "speaker {id} has the same id as a sprite-configuration character")
        );
        chars.entry(id.clone()).or_insert_with(|| Character { id, ..Default::default() }).layouts.extend(layouts);
    }
    for c in chars.values() {
        let mut seen = BTreeSet::new();
        for l in &c.layouts {
            ensure!(seen.insert(&l.id), "{}", trf!("立绘组合 {} 重复", "duplicate layout {}", l.id));
        }
    }
    w.characters = chars.into_values().collect();

    // ---- 鉴赏：CG 鉴赏表的组，一个差分一项。缩略图、解锁条件由系统脚本定，不写。
    for grp in &tables.cg {
        let mut members: Vec<toml::Value> = Vec::new();
        for v in &grp.variants {
            let mut parts: Vec<toml::Value> = Vec::new();
            for l in v.files_with(&v.base) {
                match layer_res(&l) {
                    Some(rid) => parts.push(rid.into()),
                    None => w.unresolved.push(Unresolved { reference: l, location: format!("cglist:{}/{}", grp.name, v.text) }),
                }
            }
            let mut t = toml::Table::new();
            t.insert("id".into(), v.text.clone().into());
            t.insert("parts".into(), toml::Value::Array(parts));
            members.push(toml::Value::Table(t));
        }
        let mut t = toml::Table::new();
        t.insert("id".into(), grp.name.clone().into());
        t.insert("members".into(), toml::Value::Array(members));
        w.gallery.cg_groups.push(t);
    }

    // ---- 变量：startup.xml 的 <flag> 段给出本周目（local）和跨周目（global）的范围
    // 不在任何段里的：引擎数据里看不出，scope = unknown。
    for v in &all_vars {
        let scope = match table.flags.iter().find(|f| *v >= f.start && *v < f.start.saturating_add(f.count)) {
            Some(f) if f.is_global() => "system",
            Some(_) => "game",
            None => "unknown",
        };
        w.variables.push(Variable { id: v.to_string(), name: format!("#{v}"), scope: scope.into(), values: BTreeMap::new() });
    }

    // ---- 保真层：CST、KCS 的 IR；ext/cs：系统脚本、界面脚本、数据表，其余文件原样（复用已解析的 CST 与 KCS）
    let mut parsed_cst: HashMap<String, crate::cst::Scene> = parsed.into_iter().map(|(f, s)| (f.source(), s)).collect();
    let others: Vec<&File> = files.iter().filter(|f| !is_media(f)).collect();
    task.stage(tr!("导出脚本与数据", "Exporting scripts and data"), others.len() as u64);
    let mut ir_count = 0usize;
    let mut ext_count = 0usize;
    let mut unknown: Vec<Unresolved> = Vec::new();
    for f in others {
        let done = task.each(f.source(), || -> Result<(bool, bool)> {
            let rel = vnab_core::port::logical(&format!("{}/{}", f.ns.to_lowercase(), f.name.replace('\\', "/")));
            if f.ext() == "cst"
                && let Some(scene) = parsed_cst.remove(&f.source())
            {
                if options.ir {
                    w.ir(&rel, &scene.to_ir()?)?;
                    return Ok((true, false));
                }
                return Ok((false, false));
            }
            let bytes = f.read()?;
            let int = match &f.src {
                Src::Member(a, _) => Some(a.name()),
                Src::Loose(_) => table.find(&f.ns).map(|c| c.int.clone()),
            };
            let kind = detector.kind(int.as_deref(), &f.name, &bytes);
            let mut ir = false;
            match kind {
                Kind::Cst => {
                    if options.ir {
                        w.ir(&rel, &crate::cst::Scene::parse_with(&bytes, cp)?.to_ir()?)?;
                        ir = true;
                    }
                    return Ok((ir, false));
                }
                Kind::Kcs => {
                    let s = match kcs_cache.remove(&f.source()) {
                        Some(cached) => cached,
                        None => crate::kcs::Script::parse(&bytes)?,
                    };
                    if options.ir {
                        w.ir(&rel, &s.to_ir()?)?;
                        ir = true;
                    }
                    let label = format!("{}:{}", f.ns, f.name);
                    let kcs_tbl = kinds::kcs_table(&label, &table);
                    let text = s.disasm_full(cp, &label, kcs_tbl)?;
                    check_bytes(task, f, crate::text::undecodable_export(&text, cp), cp)?;
                    w.ext_file(&format!("{}/{rel}.{}", ext_dir(kind), kinds::text_ext(kind)), text.as_bytes())?;
                    return Ok((ir, true));
                }
                _ => {}
            }
            // 引擎专有：反汇编 / 导出文本（FES、ANM、数据表），别的原样。
            let label = format!("{}:{}", f.ns, f.name);
            match kinds::to_text_with(kind, &label, &bytes, crate::text::Read::Given(cp), &table)? {
                Some((text, _)) => {
                    check_bytes(task, f, crate::text::undecodable_export(&text, cp), cp)?;
                    w.ext_file(&format!("{}/{rel}.{}", ext_dir(kind), kinds::text_ext(kind)), text.as_bytes())?;
                }
                None if options.resources || f.ext() == "xml" => w.ext_file(&format!("files/{rel}"), &bytes)?,
                None => {
                    unknown.push(Unresolved { reference: f.name.clone(), location: f.source() });
                    return Ok((ir, false));
                }
            }
            Ok((ir, true))
        })?;
        if let Some((i, e)) = done {
            ir_count += usize::from(i);
            ext_count += usize::from(e);
        }
        task.advance(1);
    }
    w.unresolved.extend(unknown);
    task.end(vnab_core::log::Line::ok(
        Cat::Export,
        format!("{} · {}", crate::many(ir_count, "IR", "IR files"), crate::many(ext_count, "引擎专有文件", "engine-specific files")),
    ));

    // ---- ext/cs 的表
    let mut cats = toml::Table::new();
    let list: Vec<toml::Value> = table
        .categories
        .iter()
        .map(|c| {
            let mut t = toml::Table::new();
            t.insert("slot".into(), (c.slot as i64).into());
            t.insert("name".into(), c.name.clone().into());
            t.insert("int".into(), c.int.clone().into());
            t.insert("ext".into(), c.ext.clone().into());
            t.insert("dir".into(), c.dir.clone().into());
            if let Some(v) = &c.voice {
                t.insert("voice".into(), v.clone().into());
            }
            if let Some(v) = &c.sound {
                t.insert("sound".into(), v.clone().into());
            }
            toml::Value::Table(t)
        })
        .collect();
    cats.insert("category".into(), toml::Value::Array(list));
    let flags: Vec<toml::Value> = table
        .flags
        .iter()
        .map(|f| {
            let mut t = toml::Table::new();
            t.insert("name".into(), f.name.clone().into());
            t.insert("start".into(), i64::from(f.start).into());
            t.insert("count".into(), i64::from(f.count).into());
            t.insert("global".into(), f.is_global().into());
            toml::Value::Table(t)
        })
        .collect();
    cats.insert("flag".into(), toml::Value::Array(flags));
    w.ext_toml("startup.toml", &cats)?;
    let mut cmd_table = toml::Table::new();
    for (k, n) in &commands {
        cmd_table.insert(k.clone(), (*n as i64).into());
    }
    let mut t = toml::Table::new();
    t.insert("commands".into(), toml::Value::Table(cmd_table));
    w.ext_toml("scene_commands.toml", &t)?;
    let mut t = toml::Table::new();
    t.insert("speaker".into(), toml::Value::Table(speaker_ext));
    w.ext_toml("speakers.toml", &t)?;
    let patches: Vec<toml::Value> = files
        .iter()
        .filter(|f| f.extra)
        .map(|f| {
            let mut t = toml::Table::new();
            t.insert("archive".into(), f.ns.clone().into());
            t.insert("member".into(), f.name.clone().into());
            toml::Value::Table(t)
        })
        .collect();
    let mut t = toml::Table::new();
    t.insert("member".into(), toml::Value::Array(patches));
    w.ext_toml("extra_archives.toml", &t)?;

    let summary = w.finish(task)?;
    task.summary()?;
    Ok(summary)
}

/// 移植包 `ext/cs/` 里导出文本的目录：反汇编 `scr/`，数据表 `data/`，存档 `save/`（和工作目录的分类一样）。
fn ext_dir(kind: kinds::Kind) -> &'static str {
    match kinds::text_dir(kind) {
        vnab_core::workplace::Text::Data => "data",
        vnab_core::workplace::Text::Save => "save",
        _ => "scr",
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers() {
        assert_eq!(simple_set("#300=0 "), Some((300, 0)));
        assert_eq!(simple_set("#300=#301+1"), None);
        let vars = |cmd: &str| {
            let mut v = BTreeSet::new();
            expressions(cmd).into_iter().for_each(|e| vars_in(e, &mut v));
            v.into_iter().collect::<Vec<_>>()
        };
        assert_eq!(vars("if (#12==1) #300=#4"), [4, 12, 300]);
        assert_eq!(vars("#5 = #6"), [5, 6]);
        // 别的命令参数里的 `#`、条件后面命令的参数不知道是不是变量。
        assert_eq!(vars("str 1 #77"), Vec::<u32>::new());
        assert_eq!(vars("if (#12==1) str 1 #77"), [12]);
        assert_eq!(
            speaker("姫乃＠少女", true),
            Speaker { id: "姫乃＠少女".into(), shown: "少女".into(), person: Some("姫乃".into()) },
            "显示名不同：整个记录是角色，显示名进 names"
        );
        assert_eq!(speaker("光理＠光理", true), Speaker { id: "光理".into(), shown: "光理".into(), person: None });
        assert_eq!(speaker("姫乃＠少女", false), Speaker { id: "姫乃＠少女".into(), shown: "姫乃＠少女".into(), person: None });
        assert_eq!(speaker("a@b", true).shown, "a@b", "半角 @ 没有依据");
        assert_eq!(speaker("＠少女", true).id, "＠少女");
        assert_eq!(lang_of(0x0411).unwrap(), "ja");
        assert_eq!((lang_of(0x0804).unwrap(), lang_of(0x0404).unwrap()), ("zh-Hans", "zh-Hant"));
        assert!(lang_of(0).is_err());
    }

    #[test]
    fn source_language() {
        assert_eq!(source_lang(&["ja"], None).unwrap(), "ja");
        assert_eq!(source_lang(&["ja"], Some("ja")).unwrap(), "ja");
        assert!(source_lang(&["ja"], Some("en")).is_err(), "和 exe 不一致");
        assert!(source_lang(&[], None).is_err());
        assert_eq!(source_lang(&[], Some("ja")).unwrap(), "ja");
        assert!(source_lang(&["ja", "zh-Hans"], None).is_err());
        assert_eq!(source_lang(&["ja", "zh-Hans"], Some("zh-Hans")).unwrap(), "zh-Hans");
        assert!(source_lang(&["ja", "zh-Hans"], Some("en")).is_err());
    }

    /// 必填项缺了报错：没有屏幕大小、没有标题、没有引擎 exe（不知道语言）。
    #[test]
    fn required_fields() {
        let tmp = crate::samples::temp_dir("port-required");
        std::fs::create_dir_all(tmp.0.join("config")).unwrap();
        std::fs::write(tmp.0.join("a.exe"), b"CatScene").unwrap();
        let xml = "<INT><int00><name>image</name><int>image.int</int><ext>hg3</ext><dir>image</dir></int00></INT>";
        let run = |x: &str| {
            std::fs::write(tmp.0.join("config").join("startup.xml"), x).unwrap();
            format!("{:#}", export(&tmp.0, &tmp.0.join("out"), &PortOptions::default(), Some(Codepage::Cp932), &Task::silent()).unwrap_err())
        };
        assert!(run(xml).contains("<SCREEN>"));
        let screen = "<SCREEN><width>1</width><height>1</height></SCREEN>";
        assert!(run(&format!("{xml}{screen}")).contains("<APP><title>"));
        let e = run(&format!("{xml}{screen}<APP><title>T</title></APP>"));
        assert!(e.contains(tr!("版本资源", "version resource")), "{e}");
    }

    /// 图片种类：只有表格点名的；两种表都点名的、没点名的是 other。
    #[test]
    fn image_kinds_come_from_tables() {
        use crate::charlist::{Category, Character as Ch, Preset};
        let p = Preset { id: 0, name: "n".into(), group: "ca".into(), frame: "1@0a".into() };
        assert_eq!(preset_layers(&p), ["ca_1", "ca_000a"]);
        let t = crate::gallery::Tables {
            chars: vec![Ch {
                file: "x".into(),
                owner: 0,
                owner_id: 0,
                id: 0,
                person: String::new(),
                variant: String::new(),
                categories: vec![Category { id: 0, presets: vec![p] }],
            }],
            cg: vec![crate::cglist::CgGroup { name: "g".into(), variants: vec![crate::cglist::CgVariant::parse("ev,1,2".into())] }],
            bg_list: Some(vec!["bg1".into(), "ev_1".into()]),
            ..Default::default()
        };
        let k = image_kinds(&t);
        assert_eq!((k.get("ev_02"), k.get("bg1"), k.get("ca_1"), k.get("ev_1")), (Some(&"cg"), Some(&"bg"), Some(&"sprite-part"), Some(&"image")));
        assert!(!k.contains_key("bg2"));
    }

    #[test]
    fn scene_events() {
        use crate::cst::{Record, Scene as Cst};
        let s = Cst::new(
            vec![
                Record::Command("#300=0".into()),
                Record::Command("pcm A_X_001".into()),
                Record::Name("A＠B".into()),
                Record::Message("hello".into()),
                Record::Message("\\nworld\\@".into()),
                Record::Command("eg 1 x".into()),
                Record::Message("\\n".into()),
                Record::Input,
                Record::Input,
                Record::Message("next".into()),
                Record::Page,
                Record::Command("3 s9 不是选项".into()),
                Record::Command("fselect 18".into()),
                Record::Command("1 s2 yes".into()),
                Record::Command("if (#7==1) 2 s3 no".into()),
                Record::Command("next s4".into()),
            ],
            crate::text::Codepage::Cp932,
        );
        let mut names = Names { split_speaker: true, ..Names::default() };
        names.scenes.insert("s2".into(), "s2".into());
        let o = convert_scene("s1", "scene.int:s1.cst", &s, &names).unwrap();
        let ops: Vec<&str> = o.scene.events.iter().filter_map(|e| e["op"].as_str()).collect();
        // 一组一句（组里命令后面的正文接上）；有台词的 input 不另写 wait，空组才写；page 是 core 的 native。
        assert_eq!(ops, ["set", "native", "line", "native", "wait", "line", "native", "native", "choice", "native", "end"]);
        assert_eq!(o.scene.events[6]["core"].as_bool(), Some(true));
        assert_eq!(o.lines.len(), 2);
        assert_eq!(o.lines[0].0.id, "m:s1/3");
        assert_eq!(o.lines[0].0.speaker, "A＠B");
        assert_eq!(o.speakers.iter().next().unwrap().shown, "B");
        assert_eq!(o.lines[1].0.speaker, "", "说话人只管一句");
        assert!(o.lines[0].0.voices.is_empty(), "语音不猜");
        assert!(o.scene.events.iter().all(|e| !e.contains_key("resources")), "引用不猜");
        assert_eq!(o.lines[0].1, "hello\\nworld\\@\\n");
        assert_eq!(crate::markup::convert(&o.lines[0].1).unwrap(), "hello\nworld\n");
        assert_eq!(o.choices, [("c:s1/12/13".to_owned(), "yes".to_owned()), ("c:s1/12/14".to_owned(), "no".to_owned())]);
        for e in &o.scene.events {
            vnab_core::port::check_event(e).unwrap();
        }
        assert_eq!(o.unresolved.len(), 1);
        assert_eq!(o.vars.into_iter().collect::<Vec<_>>(), [7, 300]);
    }
}

#[cfg(test)]
mod sample_tests {
    use super::*;

    /// 源里的数：场景（CST）数、台词数（连续正文一句）、IR 数（CST + KCS）。
    fn counts(root: &Path) -> (usize, usize, usize) {
        let table = crate::game::load_vpaths(root).unwrap();
        let files = Merged::build(root, &table, &Task::silent()).unwrap().files;
        let (mut scenes, mut lines, mut ir) = (0, 0, 0);
        for f in &files {
            match f.ext().as_str() {
                "cst" => {
                    let s = crate::cst::Scene::parse(&f.read().unwrap()).unwrap();
                    scenes += 1;
                    ir += 1;
                    // 一个输入组（到 input / page 为止）里有正文就是一句。
                    let mut open = false;
                    for r in &s.records {
                        match r {
                            Record::Message(_) => {
                                lines += usize::from(!open);
                                open = true;
                            }
                            Record::Input | Record::Page => open = false,
                            _ => {}
                        }
                    }
                }
                e if MEDIA.contains(&e) => {}
                _ => {
                    let b = f.read().unwrap();
                    if crate::kcs::is_kcs(&b) || crate::cst::is_cst(&b) {
                        ir += 1;
                        if f.ext() != "kcs" {
                            eprintln!("脚本 {}（{}）", f.source(), f.ext());
                        }
                    }
                }
            }
        }
        (scenes, lines, ir)
    }

    fn check(out: &Path, root: &Path, resources: bool) {
        let (scenes, lines, ir) = counts(root);
        let read = |p: &Path| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let manifest: vnab_core::port::Manifest = toml::from_str(&read(&out.join("manifest.toml"))).unwrap();
        assert_eq!(manifest.source.engine, "cs");
        assert!(manifest.screen.width > 0 && manifest.screen.height > 0, "{:?}", manifest.screen);
        eprintln!("{:?} {:?} {:?}", manifest.source, manifest.screen, manifest.text);
        let scene_files: Vec<std::path::PathBuf> = crate::game::walk(&out.join("scenes")).unwrap();
        assert_eq!(scene_files.len(), scenes);
        for p in &scene_files {
            let s: Scene = toml::from_str(&read(p)).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            assert!(s.events.iter().all(|e| e.contains_key("op")));
        }
        let dialogue: toml::Table = toml::from_str(&read(&out.join("dialogue.toml"))).unwrap();
        let n = dialogue.get("line").and_then(toml::Value::as_array).map_or(0, Vec::len);
        let all = dialogue.get("line").and_then(toml::Value::as_array).cloned().unwrap_or_default();
        let choices = scene_files.iter().map(|p| read(p).matches("op = \"choice\"").count()).sum::<usize>();
        let spoken = all.iter().filter(|l| l.get("speaker").is_some()).count();
        eprintln!("台词 {n}：有说话人 {spoken}，选择 {choices} 处");
        if let Some(p) = scene_files.first() {
            eprintln!("{}", read(p).lines().take(40).collect::<Vec<_>>().join("\n"));
        }
        assert_eq!(n, lines);
        let text: vnab_core::port::Strings = toml::from_str(&read(&out.join(format!("text/{}.toml", manifest.text.source_lang)))).unwrap();
        assert_eq!(text.lines.len(), lines);
        assert_eq!(crate::game::walk(&out.join("ir")).unwrap().len(), ir);
        for f in [
            "resources/index.toml",
            "characters.toml",
            "variables.toml",
            "gallery.toml",
            "ext/cs/startup.toml",
            "ext/cs/scene_commands.toml",
            "ext/cs/speakers.toml",
        ] {
            let _: toml::Table = toml::from_str(&read(&out.join(f))).unwrap_or_else(|e| panic!("{f}: {e}"));
        }
        let index: toml::Table = toml::from_str(&read(&out.join("resources/index.toml"))).unwrap();
        let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for r in index.get("resource").and_then(toml::Value::as_array).into_iter().flatten() {
            *kinds.entry(r["kind"].as_str().unwrap().to_owned()).or_default() += 1;
            assert!(ids.insert(r["id"].as_str().unwrap().to_lowercase()), "{r}");
        }
        let lost: Vec<&toml::Value> = index.get("unresolved").and_then(toml::Value::as_array).into_iter().flatten().collect();
        eprintln!("种类 {kinds:?}，unresolved {}：{:?}", lost.len(), lost.iter().take(12).collect::<Vec<_>>());
        let res = index.get("resource").and_then(toml::Value::as_array).map_or(0, Vec::len);
        assert!(res > 0);
        // 有资源文件时，索引里每一项的文件都在。
        if resources {
            for r in index.get("resource").and_then(toml::Value::as_array).into_iter().flatten() {
                let p = r.get("path").and_then(toml::Value::as_str).unwrap();
                assert!(out.join("resources").join(p).is_file(), "{p}");
            }
        } else {
            assert!(!out.join("resources").join("image").exists());
        }
        // IR 文件读回是 TOML。
        if let Some(p) = crate::game::walk(&out.join("ir")).unwrap().first() {
            let _: toml::Table = toml::from_str(&read(p)).unwrap();
        }
        eprintln!("{}: {scenes} 个场景、{lines} 句台词、{ir} 个 IR、{res} 个资源", root.display());
        // 统计：native 事件、带 core 的、{native:…} 文字、unresolved。
        let (mut native, mut core) = (0usize, 0usize);
        for p in &scene_files {
            let s: Scene = toml::from_str(&read(p)).unwrap();
            for e in &s.events {
                vnab_core::port::check_event(e).unwrap_or_else(|x| panic!("{}: {x:#}", p.display()));
                if e["op"].as_str() == Some("native") {
                    native += 1;
                    core += usize::from(e.get("core").and_then(toml::Value::as_bool) == Some(true));
                }
            }
        }
        let all_text = text.names.values().chain(text.lines.values()).chain(text.choices.values()).chain(text.titles.values());
        let mut natives = 0usize;
        for t in all_text {
            vnab_core::port::check_text(t).unwrap();
            natives += usize::from(t.contains("{native:"));
        }
        eprintln!("native {native}（core {core}），{{native:…}} 文字 {natives} 条，unresolved {}，entry {}", lost.len(), manifest.source.entry);
        assert!(!manifest.source.title.is_empty() && !manifest.source.entry.is_empty());
    }

    /// 只导出索引与文本（不写资源文件）。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_port_no_resources() {
        for root in crate::samples::games() {
            let tmp = crate::samples::temp_dir("port");
            let task = Task::silent();
            let s = export(&root, &tmp.0, &PortOptions { resources: false, ..PortOptions::default() }, None, &task)
                .unwrap_or_else(|e| panic!("{e:#} {:?}", task.errors()));
            eprintln!("{s}");
            check(&tmp.0, &root, false);
        }
    }

    /// 全量导出（PNG、声音、影片都写出）：慢，设 VNAB_CS_PORT_FULL 才跑。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES），并设 VNAB_CS_PORT_FULL"]
    fn sample_port_full() {
        if std::env::var_os("VNAB_CS_PORT_FULL").is_none() {
            return;
        }
        for root in crate::samples::games() {
            let tmp = crate::samples::temp_dir("port-full");
            let task = Task::silent();
            let s = export(&root, &tmp.0, &PortOptions::default(), None, &task).unwrap_or_else(|e| panic!("{e:#} {:?}", task.errors()));
            eprintln!("{s}");
            check(&tmp.0, &root, true);
        }
    }
}
