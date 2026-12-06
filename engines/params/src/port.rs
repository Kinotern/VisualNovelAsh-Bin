//! 移植数据包导出（`vnab-port` v2）。
//!
//! * 资源：游戏目录里每个 LINK 封包的成员（scr.arc 除外）。图片无损转 PNG（偏移写进索引），多帧图片导出帧序列，
//!   声音、影片原样。资源 id = `<封包名小写>/<成员名去扩展名>`（同一封包里去掉扩展名重名的带扩展名）；脚本、params.dat、
//!   message.dat 里的引用照引擎的找法解析（[`crate::res`]），解析不到的写进 `[[unresolved]]`。
//! * 组合 = params.dat 的图层组（引擎里没有人物：写在顶层 `[[layout]]`）；台词 = message.dat；场景 = 每个脚本一个；IR = `Script::to_ir`。
//! * 种类只写有依据的：脚本指令用作音乐 / 音效的、message.dat 的语音、鉴赏表分组里的 CG、文件头认得出的；
//!   别的图片 `image`，其余 `other`。
//! * 引擎专有数据写在 `ext/params/`。
//!
//! 行为的依据（静态分析 Start.exe 得到的运行时地址）：
//! * text / menu 指令里的图层组、BGM、两组音效只在从存档 / 回想重新载入时才用（ScrVmTextHandler 4D1E50、
//!   ScrVmMenuHandler 4CEDA0：`flags & 2` 或重载标志时才 Apply），平常由前面的 update / music / sound 指令做。
//! * 套用图层组时先把所有图层清空再放组里的记录（复刻 Stage::apply_layers；ScrResultLayerApply）。
//! * Pattern 的位置项（`position`）把坐标写成精灵的原点，**取代**图片文件头里的原点（PatternResourceExecutor 的
//!   NamedCommit → SetReceiverOrigin，4CC704 一带）；别的项用文件自己的原点（SpriteResourceNativeLoad 480650）；
//!   动画的每帧画在原点 + 帧偏移，图层位置再加上去（PatternLayerNativeDrawing 444230）。
//! * 音乐总是循环（ScrVmMusicHandler 4D5B71 固定 loop=1）；音效端口在前两组（text 的两组音效个数之内）循环，
//!   其余放一次（SoundManagerNativeEffects 42C1B0 / 42C070 以 loop=1、4D1AA8 以 loop=0 打开）。
//! * 选单：选中第 i 个候选（从 0 起）写进 `menu_result`（ScriptMenuCommandNative、ScrVmMenuHandler 4CF657 之后）。
//!
//! 单个资源 / 脚本失败（含编号越界）记进 Task 继续，最后汇总，命令返回失败。游戏目录只读。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use serde::Serialize;
use toml::Value;
use vnab_core::Task;
use vnab_core::log;
use vnab_core::port::{AnimFrame, Layout, Line, Part, PortOptions, PortWriter, Resource, Scene, Unresolved, Variable};

use crate::browse::ParamsGame;
use crate::browse::vfs::OpenArchive;
use crate::cmd::game::read_if_exists;
use crate::compose;
use crate::msg::MessageFile;
use crate::params::Params;
use crate::pic::{self, png::Level};
use crate::scr::{LayerData, Op, Script, Text, UpdateTail};
use crate::text::Codepage;

/// 引擎时钟：每秒 30 拍（动画命令、wait 的帧数）。
pub const TICKS_PER_SECOND: f64 = 30.0;
/// 一次并行解码的成员数（控制内存）。
const CHUNK: usize = 32;

fn int(v: impl Into<i64>) -> Value {
    Value::Integer(v.into())
}

fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}

fn ms_of_ticks(ticks: f64) -> i64 {
    (ticks * 1000.0 / TICKS_PER_SECOND).round() as i64
}

fn strip_ext(s: &str) -> &str {
    match s.rfind('.') {
        Some(i) if !s[i..].contains(['\\', '/', ':']) => &s[..i],
        _ => s,
    }
}

fn ext_of(name: &str) -> String {
    name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_ascii_lowercase())
}

/// 源语言：编码能定下来的（cp932 等只用于日文……）为准；编码定不了（UTF-8、西文）时用指定的
/// （`--lang`、引擎设置 `source_lang`）。指定的和编码定的不一样、两处指定的不一样、都没有：报错。
fn source_lang(given: &[&str], cp: Codepage) -> Result<String> {
    let given: Vec<&str> = given.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
    if let [a, rest @ ..] = given.as_slice()
        && let Some(b) = rest.iter().find(|b| *b != a)
    {
        bail!("{}", trf!("指定的源语言不一致：{a}、{b}", "the source languages given differ: {a}, {b}"));
    }
    let data = match cp {
        Codepage::Cp932 | Codepage::EucJp | Codepage::Iso2022Jp => Some("ja"),
        Codepage::Gbk | Codepage::Gb18030 => Some("zh-Hans"),
        Codepage::Big5 => Some("zh-Hant"),
        Codepage::Cp949 => Some("ko"),
        _ => None,
    };
    match (data, given.first()) {
        (Some(d), Some(g)) if d != *g => bail!(
            "{}",
            trf!("文本的编码 {} 定出源语言是 {d}，和指定的 {g} 不一致", "the text encoding {} makes the source language {d}, not {g} as given", cp.name())
        ),
        (Some(d), _) => Ok(d.to_owned()),
        (None, Some(g)) => Ok((*g).to_owned()),
        (None, None) => bail!(
            "{}",
            trf!(
                "编码 {} 定不了文本是什么语言，用 --lang（或引擎设置“移植包的源语言”）指定",
                "the encoding {} does not tell the language of the text; give --lang (or the engine setting \"Source language of the port package\")",
                cp.name()
            )
        ),
    }
}

/// 开始游戏时载入的脚本：Start.exe 里写死的名字（`0x49E4A8`：`push -1; push "スタート.scr"; call`；
/// 各代 Start.exe 与本地化版本均只在此处引用），照资源引用的找法在 scr.arc 里找。
pub const START_SCRIPT: &str = "スタート.scr";

/// 起始场景：游戏数据里找到的为准；找不到时用指定的（`--entry`）；给了又和找到的不一样、都没有：报错。
fn entry_scene(found: Option<&str>, given: Option<&str>) -> Result<String> {
    let given = given.map(str::trim).filter(|s| !s.is_empty());
    match (found, given) {
        (Some(f), Some(g)) if !f.eq_ignore_ascii_case(g) => bail!(
            "{}",
            trf!(
                "起始场景是 {f}（引擎开始游戏时载入 {START_SCRIPT}），和指定的 {g} 不一致",
                "the starting scene is {f} (the engine starts the game with {START_SCRIPT}), not {g} as given"
            )
        ),
        (Some(f), _) => Ok(f.to_owned()),
        (None, Some(g)) => Ok(g.to_owned()),
        (None, None) => bail!(
            "{}",
            trf!(
                "scr.arc 里没有引擎开始游戏时载入的 {START_SCRIPT}，用 --entry 指定起始场景",
                "scr.arc has no {START_SCRIPT}, the script the engine starts the game with; give the starting scene with --entry"
            )
        ),
    }
}

/// 按文件头认影片（MPEG 节目流 / 视频流、AVI、ASF、MP4）。
fn is_movie(b: &[u8]) -> bool {
    b.starts_with(&[0, 0, 1, 0xBA])
        || b.starts_with(&[0, 0, 1, 0xB3])
        || (b.starts_with(b"RIFF") && b.get(8..12) == Some(b"AVI "))
        || b.starts_with(&[0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11])
        || b.get(4..8) == Some(b"ftyp")
}

/// 按文件头认字体（TrueType、OpenType、TrueType 合集）。
fn is_font(b: &[u8]) -> bool {
    b.starts_with(&[0, 1, 0, 0]) || b.starts_with(b"OTTO") || b.starts_with(b"ttcf")
}

// ---------------------------------------------------------------- 资源 id

/// 封包成员 ↔ 资源 id。
#[derive(Default)]
struct ResMap {
    index: crate::res::Index,
    /// 封包下标 → 各成员的 id。
    ids: Vec<Vec<String>>,
}

impl ResMap {
    fn build(arcs: &[(String, Arc<OpenArchive>)]) -> Result<Self> {
        Self::of(&arcs.iter().map(|(s, a)| (s.as_str(), a.archive.entries.iter().map(|e| e.name.as_str()).collect())).collect::<Vec<_>>())
    }

    /// 各封包（名字小写）的成员名 → id。去掉扩展名重名（不分大小写）的带扩展名；连全名都重的报错。
    fn of(arcs: &[(&str, Vec<&str>)]) -> Result<Self> {
        let mut out = Self::default();
        for (a, (arc, members)) in arcs.iter().enumerate() {
            let short = |n: &str| strip_ext(n).replace('\\', "/");
            let mut count: HashMap<String, usize> = HashMap::new();
            members.iter().for_each(|n| *count.entry(short(n).to_lowercase()).or_default() += 1);
            let mut seen = HashSet::new();
            let mut ids = Vec::with_capacity(members.len());
            for n in members {
                let s = short(n);
                let name = if count.get(&s.to_lowercase()).is_some_and(|&c| c > 1) { n.replace('\\', "/") } else { s };
                if !seen.insert(name.to_lowercase()) {
                    bail!(
                        "{}",
                        trf!(
                            "{arc}.arc 里有两个“{n}”（不分大小写），资源 id 会重复",
                            "{arc}.arc has two members \"{n}\" (case-insensitively); resource ids would clash"
                        )
                    );
                }
                ids.push(format!("{arc}/{name}"));
            }
            out.index.add(a, arc, members.iter().copied());
            out.ids.push(ids);
        }
        Ok(out)
    }

    /// 引用 → 资源 id。
    fn resolve(&self, reference: &str) -> Option<&str> {
        let (a, i) = self.index.resolve(reference)?;
        self.ids.get(a)?.get(i).map(String::as_str)
    }
}

// ---------------------------------------------------------------- 上下文

struct Ctx<'a> {
    params: &'a Params,
    res: ResMap,
    /// scr.arc 在 `ResMap` 里的下标和各脚本的场景名。
    scripts: (usize, Vec<String>),
    unresolved: Vec<Unresolved>,
    vars: crate::vars::Variables,
    message: Option<MessageFile>,
    /// 资源 id → 用途（脚本指令、message.dat、鉴赏表里的）。
    kinds: HashMap<String, BTreeSet<&'static str>>,
    /// 全部脚本的图层组用到的图层号：只有这些图层会有东西（图层只经图层组放内容）。
    layers_used: BTreeSet<u8>,
    /// 脚本可能放过声音的端口：sound 指令的，和 text 两组音效的（重载时放）。
    sound_ports: BTreeSet<i8>,
    /// 循环的音效端口个数：前两组（text 的两组音效）。
    looping_ports: usize,
}

impl Ctx<'_> {
    /// Pattern 项 → 它的资源 id（每个文件一个）；解析不到的记进 unresolved，编号越界报错。
    fn item(&mut self, id: i32, at: &str) -> Result<Vec<String>> {
        let item = usize::try_from(id).ok().and_then(|i| self.params.pattern.items.get(i));
        let item = item.with_context(|| {
            tr!(
                format!("资源编号 {id} 越界（Pattern 有 {} 项）", self.params.pattern.items.len()),
                format!(
                    "resource index {id} is out of range ({} {})",
                    self.params.pattern.items.len(),
                    vnab_core::log::noun(self.params.pattern.items.len(), "Pattern items")
                )
            )
        })?;
        let mut out = Vec::new();
        for (r, _) in compose::resources(item) {
            match self.res.resolve(&r) {
                Some(found) => out.push(found.to_owned()),
                None => self.unresolved.push(Unresolved { reference: r, location: at.to_owned() }),
            }
        }
        Ok(out)
    }

    fn var(&self, v: u16) -> String {
        self.vars.display(v).unwrap_or_else(|| format!("v{v}"))
    }

    fn var_i32(&self, v: i32) -> Result<String> {
        let v = u16::try_from(v).map_err(|_| anyhow::anyhow!("{}", trf!("变量编号 {v} 越界", "variable index {v} is out of range")))?;
        Ok(self.var(v))
    }

    /// 脚本编号（`file_jump` 等的 Pattern 项）→ 场景名：引用解析到 scr.arc 的成员。不是脚本、解析不到的为 None。
    fn scene_of(&self, id: i32) -> Result<Option<String>> {
        let item = usize::try_from(id).ok().and_then(|i| self.params.pattern.items.get(i));
        let item = item.with_context(|| {
            tr!(
                format!("脚本编号 {id} 越界（Pattern 有 {} 项）", self.params.pattern.items.len()),
                format!(
                    "script index {id} is out of range ({} {})",
                    self.params.pattern.items.len(),
                    vnab_core::log::noun(self.params.pattern.items.len(), "Pattern items")
                )
            )
        })?;
        Ok(match compose::resources(item).as_slice() {
            [(r, _)] => self.res.index.resolve(r).filter(|(a, _)| *a == self.scripts.0).and_then(|(_, i)| self.scripts.1.get(i).cloned()),
            _ => None,
        })
    }
}

/// 声音的资源：Pattern 项正好一个文件时是它（解析不到的写成原引用，已记进 unresolved）；没有文件为 None；
/// 几个文件（`files = [...]`）时引擎放哪个没有核实过，报错。
fn audio_resource(ctx: &mut Ctx<'_>, id: i32, at: &str) -> Result<Option<String>> {
    let item = usize::try_from(id).ok().and_then(|i| ctx.params.pattern.items.get(i));
    let item = item.with_context(|| {
        tr!(
            format!("资源编号 {id} 越界（Pattern 有 {} 项）", ctx.params.pattern.items.len()),
            format!(
                "resource index {id} is out of range ({} {})",
                ctx.params.pattern.items.len(),
                vnab_core::log::noun(ctx.params.pattern.items.len(), "Pattern items")
            )
        )
    })?;
    match compose::resources(item).as_slice() {
        [] => Ok(None),
        [(r, _)] => Ok(Some(match ctx.res.resolve(r) {
            Some(found) => found.to_owned(),
            None => {
                ctx.unresolved.push(Unresolved { reference: r.clone(), location: at.to_owned() });
                r.clone()
            }
        })),
        many => bail!(
            "{}",
            tr!(
                format!("声音的资源编号 {id} 有 {} 个文件，引擎放哪一个没有核实过", many.len()),
                format!("the sound resource {id} has {} {}; which one the engine plays is not verified", many.len(), vnab_core::log::noun(many.len(), "files"))
            )
        ),
    }
}

// ---------------------------------------------------------------- 资源导出

/// 一个导出好的资源（主文件 + 动画的其余帧）。
type AnimResult = Result<Option<(bool, pic::program::Timeline)>>;

struct Exported {
    resource: Resource,
    data: Vec<u8>,
    extra: Vec<(String, Vec<u8>)>,
    /// `.anm` 的已解析播放程序与时间轴（供 ext/params/anim.toml 复用，避免重读重解压）。
    anim: Option<AnimResult>,
}

/// 用途 → 资源种类：只有一种说法才算数。
fn kind_of(uses: Option<&BTreeSet<&'static str>>) -> &'static str {
    match uses {
        Some(u) if u.len() == 1 => u.first().copied().unwrap_or("other"),
        _ => "other",
    }
}

/// 各帧的时长（毫秒）：程序从头循环、每一帧正好按顺序各放一次时才有；其余（没有程序、跳着放、只放一次）为 None，
/// 完整的程序在 ext/params/anim.toml。
fn frame_delays(program: Option<&pic::program::Timeline>, frames: usize) -> Option<Vec<u32>> {
    let t = program?;
    // 第一步之前画面是空的，状态要到第二轮才重复：steps = 0..n 再加重复的第一步，loop_from = 1。
    let round = t.steps.get(t.loop_from.checked_sub(1)?..)?;
    let (last, body) = round.split_last()?;
    let in_order =
        t.loop_from == 1 && body.len() == frames && body.iter().enumerate().all(|(i, s)| s.slots.len() == 1 && usize::try_from(s.slots[0]).ok() == Some(i));
    (in_order && last.slots == body.first()?.slots)
        .then(|| body.iter().map(|s| ((f64::from(s.ticks) * 1000.0 / TICKS_PER_SECOND).round() as u32).max(1)).collect())
}

/// 解码一个成员并转成导出格式。
fn export_entry(arc: &OpenArchive, index: usize, id: &str, kind_hint: &'static str, screen: [u32; 2], full: bool) -> Result<Exported> {
    let e = arc.archive.entries.get(index).context("entry")?;
    let data = arc.read(index)?;
    let ext = ext_of(&e.name);
    let source = format!("{}:{}", arc.path.file_name().unwrap_or_default().to_string_lossy(), e.name);
    let base = |kind: &str, format: &str, path: String| Resource {
        id: id.to_owned(),
        path,
        kind: kind.to_owned(),
        format: format.to_owned(),
        source: source.clone(),
        ..Default::default()
    };
    // 原样的文件：id 自己带着扩展名时不再加一次。
    let verbatim = |format: &str| if id.to_lowercase().ends_with(&format!(".{format}")) { id.to_owned() } else { format!("{id}.{format}") };
    let Some(kind) = pic::Kind::detect(&data) else {
        // 声音、影片、其他：原样。
        let k = if is_movie(&data) {
            "video"
        } else if is_font(&data) {
            "font"
        } else {
            kind_hint
        };
        let format = if ext.is_empty() { "bin".to_owned() } else { ext.clone() };
        let anim = (ext == "anm").then_some(Ok(None));
        return Ok(Exported { resource: base(k, &format, verbatim(&format)), data, extra: Vec::new(), anim });
    };
    let d = pic::decode(&data)?;
    // 用途定不了的图片写 image。
    let image_kind = if kind == pic::Kind::Ap0 {
        "mask"
    } else if kind_hint == "other" {
        "image"
    } else {
        kind_hint
    };
    let offset = [d.info.x, d.info.y];
    if d.frames.len() <= 1 && !kind.animated() {
        let f = d.frames.first().context(tr!("没有图片", "no image"))?;
        let png = if full { pic::png::encode(f, Level::Fast)? } else { Vec::new() };
        let r = Resource {
            width: Some(f.width),
            height: Some(f.height),
            offset: Some(offset),
            canvas: Some(screen),
            scale: Some(1),
            ..base(image_kind, "png", format!("{id}.png"))
        };
        let anim = (ext == "anm").then_some(Ok(None));
        return Ok(Exported { resource: r, data: png, extra: Vec::new(), anim });
    }
    if d.frames.is_empty() {
        // 只有命令表的动画：原样保留，命令表另写进 ext/params/anim.toml。
        let anim = (ext == "anm").then(|| pic::program::parse(&data).and_then(|p| p.map(|p| Ok((p.looping, p.timeline()?))).transpose()));
        return Ok(Exported { resource: base("anim", &ext, verbatim(&ext)), data, extra: Vec::new(), anim });
    }
    // 动画：帧序列；帧间隔见 [`frame_delays`]，定不下来的不写（按 ext/params/anim.toml 的程序放）。
    let parsed_anim = pic::program::parse(&data)?.map(|p| Ok::<_, anyhow::Error>((p.looping, p.timeline()?))).transpose()?;
    let delays = frame_delays(parsed_anim.as_ref().map(|(_, t)| t), d.frames.len());
    let mut frames = Vec::with_capacity(d.frames.len());
    let mut files = Vec::with_capacity(d.frames.len());
    for (k, (f, fi)) in d.frames.iter().zip(&d.info.frames).enumerate() {
        let path = format!("{id}/{k:04}.png");
        let delay_ms = delays.as_ref().and_then(|d| d.get(k)).copied();
        frames.push(AnimFrame { path: path.clone(), delay_ms, offset: Some([d.info.x.saturating_add(fi.x), d.info.y.saturating_add(fi.y)]) });
        files.push((path, if full { pic::png::encode(f, Level::Fast)? } else { Vec::new() }));
    }
    let mut files = files.into_iter();
    let (path, first) = files.next().context("frame")?;
    let r = Resource {
        width: Some(d.info.width),
        height: Some(d.info.height),
        offset: Some(offset),
        canvas: Some(screen),
        scale: Some(1),
        frames,
        ..base("anim", "png", path)
    };
    let anim = (ext == "anm").then_some(Ok(parsed_anim));
    Ok(Exported { resource: r, data: first, extra: files.collect(), anim })
}

// ---------------------------------------------------------------- 场景

/// 场景事件：(op, 字段)。
type Events = Vec<(&'static str, Vec<(&'static str, Value)>)>;

/// 一个脚本 → 场景事件。编号越界、解不出的标题报错（带指令位置）。
fn scene_of(
    ctx: &mut Ctx<'_>, name: &str, stem: &str, script: &Script, layers: &crate::scr::LayerData, titles: &mut BTreeMap<String, String>, title_cp: Codepage,
) -> Result<Scene> {
    let mut scene = Scene { scene: stem.to_owned(), source: format!("scr.arc:{name}"), events: Vec::new() };
    // 跳转目标 → 标签名。
    let mut targets: HashSet<u32> = HashSet::new();
    for ins in &script.code {
        let t = match &ins.op {
            Op::Jump(t) | Op::Call(t) | Op::JumpIf { target: t, .. } => *t,
            _ => continue,
        };
        if let Ok(t) = u32::try_from(t) {
            targets.insert(t);
        }
    }
    let label = |o: u32| format!("o{o:X}");
    for &o in &script.saves {
        targets.insert(o);
    }
    for (id, ins) in script.code.iter().enumerate() {
        let src = format!("ir/{stem}.toml#{id}");
        if targets.contains(&ins.offset) {
            scene.push("label", [("name", s(label(ins.offset))), ("source", s(src.clone()))]);
        }
        let at = format!("{name}@0x{:X}", ins.offset);
        let mut ev: Events = Vec::new();
        (|| -> Result<()> {
            match &ins.op {
                Op::Text(t) => text_events(ctx, ins, t, &at, &mut ev)?,
                Op::Menu { mode, choices, text } => {
                    text_events(ctx, ins, text, &at, &mut ev)?;
                    if let Some(m) = &ctx.message {
                        for &c in choices {
                            m.choice_of(c)?;
                        }
                    }
                    ev.push(menu_event(&ctx.var(0), stem, ins.offset, *mode, choices));
                }
                Op::Update { layers: g, effect, flags, tail } => update_events(ctx, ins, layers, *g, *effect, *flags, tail, &at, &mut ev)?,
                // 端口 −1、资源 −1：停掉全部音效（复刻 Stage::apply、SoundDirector）——逐个停掉放过声音的端口。
                Op::Sound { port, resource: -1 } if *port < 0 => {
                    for &p in &ctx.sound_ports {
                        ev.push(("sound", vec![("channel", int(p))]));
                    }
                }
                Op::Sound { port, resource } if *port >= 0 => {
                    let channel = ("channel", int(*port));
                    match *resource {
                        -1 => ev.push(("sound", vec![channel])),
                        r => match audio_resource(ctx, r, &at)? {
                            Some(id) => {
                                let looping = usize::try_from(*port).is_ok_and(|p| p < ctx.looping_ports);
                                ev.push(("sound", vec![channel, ("resource", s(id)), ("loop", Value::Boolean(looping))]));
                            }
                            // 没有文件的项：引擎放不出声音（映射表里有它，但打不开），表达不了。
                            None => ev.push(native(ins, false)),
                        },
                    }
                }
                Op::Music(r) => match *r {
                    -1 => ev.push(("music", Vec::new())),
                    r => match audio_resource(ctx, r, &at)? {
                        Some(id) => ev.push(("music", vec![("resource", s(id)), ("loop", Value::Boolean(true))])),
                        None => ev.push(native(ins, false)),
                    },
                },
                Op::Jump(t) if *t >= 0 => ev.push(("goto", vec![("target", s(format!("{stem}:{}", label(*t as u32))))])),
                Op::JumpIf { when, flags, cond, target } if flags & 0x02 != 0 && *target >= 0 => {
                    let cmp = if *when { "!=" } else { "==" };
                    let c =
                        Value::Table([("var".to_owned(), s(ctx.var(*cond))), ("cmp".to_owned(), s(cmp)), ("value".to_owned(), int(0))].into_iter().collect());
                    ev.push(("if", vec![("cond", c), ("goto", s(format!("{stem}:{}", label(*target as u32))))]));
                }
                // 带入口的（入口编号怎么换成位置没有核实过）写 native。
                Op::FileJump { flags, script, entry: None } if flags & 0x02 == 0 => match ctx.scene_of(*script)? {
                    Some(sc) => ev.push(("goto", vec![("target", s(sc))])),
                    None => ev.push(native(ins, false)),
                },
                Op::FileCall { flags, script } | Op::FollowJump { flags, script } if flags & 0x02 == 0 => match ctx.scene_of(*script)? {
                    Some(sc) => ev.push(("call", vec![("target", s(sc))])),
                    None => ev.push(native(ins, false)),
                },
                Op::Call(t) if *t >= 0 => ev.push(("call", vec![("target", s(format!("{stem}:{}", label(*t as u32))))])),
                Op::Return | Op::FileReturn => ev.push(("return", Vec::new())),
                Op::End => ev.push(("end", Vec::new())),
                Op::Assign { flags, op, dest, lhs, rhs } => match assign(ctx, *flags, *op, *dest, *lhs, *rhs) {
                    Some(f) => ev.push(("set", f)),
                    None => ev.push(native(ins, false)),
                },
                Op::SetFlag(v) | Op::ClearFlag(v) => {
                    let on = matches!(ins.op, Op::SetFlag(_));
                    ev.push(("set", vec![("var", s(ctx.var(*v))), ("operator", s("=")), ("value", int(i64::from(on)))]));
                }
                Op::Wait { flags, value, aux } if *flags == 0 && aux.is_none() => ev.push(("wait", vec![("ms", int(ms_of_ticks(f64::from(*value))))])),
                Op::Wait { flags, value, aux: None } if flags & 0x02 == 0 && *flags == 0x80 => {
                    ev.push(("wait", vec![("ms", int(ms_of_ticks(f64::from(*value)))), ("until", s("sound"))]));
                }
                Op::Title(raw) => {
                    let key = format!("t:{stem}@{:X}", ins.offset);
                    // 标题末尾的 NUL 不是文字。
                    let raw = raw.strip_suffix(&[0]).unwrap_or(raw);
                    titles.insert(key.clone(), port_text(&crate::text::decode(raw, title_cp), title_cp, &[])?);
                    ev.push(("title", vec![("id", s(key))]));
                }
                Op::SavePoint(_) => ev.push(("save_point", Vec::new())),
                // 什么都不做的指令：留着只为保真。
                Op::Nop(_) => ev.push(native(ins, true)),
                _ => ev.push(native(ins, false)),
            }
            Ok(())
        })()
        .with_context(|| format!("{at} {}", ins.op.name()))?;
        for (op, mut fields) in ev {
            fields.push(("source", s(src.clone())));
            let mut t = toml::Table::new();
            t.insert("op".into(), s(op));
            for (k, v) in fields {
                t.insert(k.into(), v);
            }
            scene.events.push(t);
        }
    }
    Ok(scene)
}

/// 原生命令：助记符 + 反汇编参数；`core`：效果已经由核心事件表达了（或什么都不做），留着只为保真。
fn native(ins: &crate::scr::Instruction, core: bool) -> (&'static str, Vec<(&'static str, Value)>) {
    let mut f = vec![("name", s(ins.op.name())), ("code", int(ins.op.opcode())), ("args", s(format!("{:?}", ins.op)))];
    if core {
        f.push(("core", Value::Boolean(true)));
    }
    ("native", f)
}

/// 模式 1、2、4 先拿别处的答案（全局参数字 2、3——设置画面写的，`prog_result`），答案是有效的序号就不问玩家
/// （ScrVmMenuHandler 4CEDA0、复刻 player.rs 的 Event::Menu）；这个“预设答案”核心层表达不了，写在 choice 的 `preset` 里。
/// 别的模式（样本里有 −1、3）都等玩家选。
fn menu_preset(mode: i8) -> Option<&'static str> {
    match mode {
        1 => Some("game_parameter:2"),
        2 => Some("game_parameter:3"),
        4 => Some("var:prog_result"),
        _ => None,
    }
}

/// menu → choice：选中第 i 个（从 0 起）写进 `menu_result`（0 号变量），没有跳转（后面的脚本比较 `menu_result` 分支）。
fn menu_event(result: &str, stem: &str, offset: u32, mode: i8, choices: &[i32]) -> (&'static str, Vec<(&'static str, Value)>) {
    let options: Vec<Value> = choices
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let set = Value::Table([("var".to_owned(), s(result)), ("operator".to_owned(), s("=")), ("value".to_owned(), int(i as i64))].into_iter().collect());
            Value::Table([("id".to_owned(), s(format!("c:{c}"))), ("set".to_owned(), Value::Array(vec![set]))].into_iter().collect())
        })
        .collect();
    let mut f = vec![("id", s(format!("menu:{stem}@{offset:X}"))), ("options", Value::Array(options)), ("mode", int(mode))];
    if let Some(p) = menu_preset(mode) {
        f.push(("preset", s(p)));
    }
    ("choice", f)
}

/// `calc`：`dest = 立即数`、`dest op= 立即数 / 变量`。其余（左操作数是别的变量、资源、message 编号）写 native。
fn assign(ctx: &Ctx<'_>, flags: u8, op: u8, dest: u16, lhs: i32, rhs: i32) -> Option<Vec<(&'static str, Value)>> {
    let ops = crate::scr::disasm::ASSIGN_OPS;
    let sym = *ops.get(usize::from(op))?;
    let left_none = flags & 0x08 != 0;
    let left_is_dest = flags & 0x02 != 0 && u16::try_from(lhs).ok() == Some(dest);
    let value = match flags >> 4 {
        1 => int(rhs),
        2 => Value::Table([("var".to_owned(), s(ctx.var(u16::try_from(rhs).ok()?)))].into_iter().collect()),
        _ => return None,
    };
    let op = match (left_none, left_is_dest, sym) {
        (true, _, "=") => "=".to_owned(),
        (false, true, o) if o != "=" && o != "~" => format!("{o}="),
        _ => return None,
    };
    Some(vec![("var", s(ctx.var(dest))), ("operator", s(op)), ("value", value)])
}

/// text / menu 的正文 → line、save_point。指令里的图层组、BGM、音效只在重新载入时用（见模块说明），
/// 平常的效果由前面的指令表达：有这些参数或文本窗效果时另写一条 native（只有重载参数时 `core = true`；
/// 文本窗效果 toss / roll 核心层表达不了，不写 core）。
fn text_events(ctx: &mut Ctx<'_>, ins: &crate::scr::Instruction, t: &Text, at: &str, ev: &mut Events) -> Result<()> {
    // 重载参数里引用的资源照样要在包里或列进 unresolved。
    for &r in [t.music].iter().chain(&t.sounds1).chain(&t.sounds2) {
        if r != -1 {
            ctx.item(r, at)?;
        }
    }
    let bodies = match &ctx.message {
        Some(m) => m.bodies_of(t.message)?,
        None if t.message == -1 => Vec::new(),
        None => bail!("{}", trf!("用到消息 {}，但没有 message.dat", "uses message {}, but there is no message.dat", t.message)),
    };
    match bodies.as_slice() {
        [] => {}
        [b] => ev.push(("line", vec![("id", s(format!("m:{b}")))])),
        // 分支（默认人名 / 自定义人名两种写法）：第一条为准，其余列在 variants。
        [b, rest @ ..] => {
            let v = rest.iter().map(|x| s(format!("m:{x}"))).collect();
            ev.push(("line", vec![("id", s(format!("m:{b}"))), ("variants", Value::Array(v)), ("command", int(t.message))]));
        }
    }
    let reload = t.layers != -1 || t.music != -1 || t.sounds1.iter().chain(&t.sounds2).any(|&r| r != -1);
    if reload || t.effect >= 0 {
        // 原参数（Pattern 编号、脚本的图层组号）照写，不换成资源 id：只给原生实现用。
        let sounds = t.sounds1.iter().chain(&t.sounds2).map(|&r| int(r)).collect();
        let mut f = vec![
            ("name", s(ins.op.name())),
            ("code", int(ins.op.opcode())),
            ("reload_layers", int(t.layers)),
            ("reload_music", int(t.music)),
            ("reload_sounds", Value::Array(sounds)),
            ("window_effect", int(t.effect)),
        ];
        if t.effect < 0 {
            f.push(("core", Value::Boolean(true)));
        }
        ev.push(("native", f));
    }
    if t.save >= 0 {
        ev.push(("save_point", vec![("index", int(t.save))]));
    }
    Ok(())
}

/// update → clear + show。图层组先清空全部图层再放组里的记录：清掉用到过、这次没有内容的图层。
/// 画面效果（status 低 16 位，ReadScriptUpdateEffectRuntime 4C4760）：FFFF 没有，8000 crossfade，8002 mosaic，
/// 规则图（资源项）rule，位置表 move（终点写进各层的 pos）；别的（震动、闪光、未知的过渡）核心层表达不了，`status` 原样带上。
/// 没有图层组的 update（只有效果、只移动）写 native。
#[allow(clippy::too_many_arguments)]
fn update_events(
    ctx: &mut Ctx<'_>, ins: &crate::scr::Instruction, layers: &LayerData, g: i32, effect: i32, flags: u8, tail: &UpdateTail, at: &str, ev: &mut Events,
) -> Result<()> {
    if g == -1 {
        if let UpdateTail::Resource(r) = tail
            && flags & 0x04 != 0
        {
            ctx.item(*r, at)?;
        }
        ev.push(native(ins, false));
        return Ok(());
    }
    let moves: &[(u8, i16, i16)] = if let UpdateTail::Positions(list) = tail { list } else { &[] };
    let (shown, cleared) = layer_group(ctx, layers, g, moves)?;
    let mut f = vec![("layers", Value::Array(shown))];
    let transition = |kind: &str| Value::Table([("kind".to_owned(), s(kind))].into_iter().collect());
    match tail {
        UpdateTail::None => {}
        UpdateTail::Status(st) => match st & 0xFFFF {
            0xFFFF => {}
            0x8000 => f.push(("transition", transition("crossfade"))),
            0x8002 => f.push(("transition", transition("mosaic"))),
            _ => f.push(("status", int(*st))),
        },
        UpdateTail::Resource(r) if flags & 0x04 != 0 => match ctx.item(*r, at)?.as_slice() {
            [rule] => {
                let mut t = toml::Table::new();
                t.insert("kind".into(), s("rule"));
                t.insert("rule".into(), s(rule.clone()));
                f.push(("transition", Value::Table(t)));
            }
            _ => f.push(("rule_item", int(*r))),
        },
        UpdateTail::Resource(r) => f.push(("rule_var", s(ctx.var_i32(*r)?))),
        UpdateTail::Positions(_) => f.push(("transition", transition("move"))),
    }
    if effect >= 0 {
        f.push(("effect", int(effect)));
    }
    if !cleared.is_empty() {
        ev.push(("clear", vec![("layers", Value::Array(cleared.into_iter().map(int).collect()))]));
    }
    ev.push(("show", f));
    Ok(())
}

/// 部件在组合画布（画面）上的绝对位置：位置项的坐标取代文件的原点，别的项就是文件的原点（资源的 `offset`；
/// 没有的——只有命令表的动画——是 0）。`[0, 0]` 不写。
fn part_offset(position: Option<[i32; 2]>, origin: Option<[i32; 2]>) -> Option<[i32; 2]> {
    position.or(origin).filter(|&o| o != [0, 0])
}

/// 图层组的组合 id。
fn layout_id(set: usize) -> String {
    format!("set/{set:04}")
}

/// 脚本 `[LAYER]` 的第 `g` 组 → (show 的 layers, 要清掉的图层号)。`moves`：同一条 update 的位置表（终点取代记录的位置）。
/// 越界报错。没有组合（−1、空的图层组）的记录和用到过、组里没写的图层都清掉。
fn layer_group(ctx: &Ctx<'_>, layers: &LayerData, g: i32, moves: &[(u8, i16, i16)]) -> Result<(Vec<Value>, Vec<u8>)> {
    let group = usize::try_from(g).ok().and_then(|g| layers.groups.get(g));
    let group = group.with_context(|| trf!("图层组 {g} 越界（脚本里有 {} 组）", "layer group {g} is out of range ({} in this script)", layers.groups.len()))?;
    let mut shown = Vec::new();
    let mut filled = BTreeSet::new();
    for r in &group.records {
        if r.item == -1 {
            continue;
        }
        let sets = &ctx.params.pattern.layer_sets;
        let set = usize::try_from(r.item).ok().filter(|&i| i < sets.len());
        let set =
            set.with_context(|| trf!("图层组编号 {} 越界（params.dat 有 {} 个）", "layer set {} is out of range ({} in params.dat)", r.item, sets.len()))?;
        if sets[set].is_empty() {
            continue;
        }
        let mut t = toml::Table::new();
        t.insert("layer".into(), int(r.layer));
        t.insert("layout".into(), s(layout_id(set)));
        let (x, y) = moves.iter().rev().find(|m| m.0 == r.layer).map_or((r.x, r.y), |m| (m.1, m.2));
        if (x, y) != (0, 0) {
            t.insert("pos".into(), Value::Array(vec![int(x), int(y)]));
        }
        if r.filter >= 0 {
            let args = r.args.iter().map(|&a| int(a)).collect();
            t.insert("filter".into(), Value::Table([("id".to_owned(), int(r.filter)), ("args".to_owned(), Value::Array(args))].into_iter().collect()));
        }
        filled.insert(r.layer);
        shown.push(Value::Table(t));
    }
    let cleared = ctx.layers_used.iter().copied().filter(|l| !filled.contains(l)).collect();
    Ok((shown, cleared))
}

/// 占位符 → `{player:N}` 的 N：引擎写死的人名控制码才知道是名还是姓（[`crate::msg::config::PLAYER_CODES`]）。
fn player_codes(ph: &crate::text::Placeholders) -> Result<Vec<(String, usize)>> {
    ph.items
        .iter()
        .map(|(name, bytes)| {
            let n = crate::msg::config::PLAYER_CODES.iter().position(|c| *c == bytes.as_slice());
            let n = n.with_context(|| {
                trf!(
                    "message_config.ini 的占位符 {name}（{}）不是引擎写死的人名控制码，不知道对应名还是姓",
                    "placeholder {name} ({}) in message_config.ini is not one of the engine's name codes; whether it is the given or family name is unknown",
                    crate::io::hex(bytes)
                )
            })?;
            Ok((name.clone(), n))
        })
        .collect()
}

/// 解出来的文本 → 移植包的文本：占位符换成 `{player:N}`，重码的转义换成字符，花括号转义成 `{{` `}}`。有解不出的字节报错。
fn port_text(text: &str, cp: Codepage, holders: &[(String, usize)]) -> Result<String> {
    let plain = |t: &str| -> Result<String> {
        let t = crate::text::recode(t, cp, if cp == Codepage::Utf8 { Codepage::Utf16Le } else { Codepage::Utf8 })
            .with_context(|| trf!("有无法解码的字节，在设置里指定读取编码", "undecodable bytes; set the input encoding"))?;
        if t.contains("{\\x") {
            bail!("{}", trf!("有无法解码的字节，在设置里指定读取编码：{t}", "undecodable bytes; set the input encoding: {t}"));
        }
        Ok(t.replace('{', "{{").replace('}', "}}"))
    };
    let mut out = String::with_capacity(text.len());
    let (mut start, mut at) = (0, 0);
    while let Some(c) = text[at..].chars().next() {
        match holders.iter().find(|(n, _)| text[at..].starts_with(n.as_str())) {
            Some((n, i)) => {
                out.push_str(&plain(&text[start..at])?);
                out.push_str(&format!("{{player:{i}}}"));
                at += n.len();
                start = at;
            }
            None => at += c.len_utf8(),
        }
    }
    out.push_str(&plain(&text[start..])?);
    Ok(out)
}

// ---------------------------------------------------------------- ext/params

#[derive(Serialize)]
struct Program {
    command: usize,
    zh: &'static str,
    en: &'static str,
}

#[derive(Serialize)]
struct Programs {
    #[serde(rename = "program")]
    list: Vec<Program>,
}

#[derive(Serialize)]
struct Engine {
    /// 文本 / 选单指令两组音效的个数（params.dat 的 slots[3]、slots[1]）。
    text_sounds: [usize; 2],
    /// params.dat 的资源槽计数（原样）。
    slots: Vec<u32>,
    /// 脚本图层记录里用到的图层号（升序）。
    layers_used: Vec<u8>,
    /// 引擎时钟（拍 / 秒）。
    ticks_per_second: f64,
    /// 选单结果写进的变量（0 号变量）。
    menu_result_var: String,
    name_mode: u8,
    name_selection: u8,
}

#[derive(Serialize)]
struct MsgCommand {
    index: usize,
    name: i32,
    bodies: Vec<i32>,
}

#[derive(Serialize)]
struct MsgCommands {
    #[serde(rename = "command")]
    list: Vec<MsgCommand>,
}

#[derive(Serialize)]
struct AnimProgram {
    resource: String,
    looping: bool,
    loop_from: usize,
    /// (每个槽位显示的图号, 拍数)。
    steps: Vec<(Vec<i32>, u32)>,
    /// params.dat 里和它写在同一 Pattern 项的 .plt。
    pairs: Vec<String>,
}

#[derive(Serialize)]
struct AnimPrograms {
    #[serde(rename = "anim")]
    list: Vec<AnimProgram>,
}

// ---------------------------------------------------------------- 主流程

/// 导出。`read`：读取编码（None = 试出来：message.dat 见 [`MessageFile::probe`]，title 见 [`Script::title_codepage`]）；
/// `lang`：引擎设置里的源语言（空 = 没设；和 `options.language` 一样只在编码定不了时用）。
pub fn export(game: &ParamsGame, out: &Path, options: &PortOptions, read: Option<Codepage>, lang: &str, task: &Task) -> Result<String> {
    let root = game.root.clone();
    let params = game.params()?;
    // 读取 message.dat。
    let message = match read_if_exists(&root.join("message.dat"))? {
        Some(b) => Some(MessageFile::parse(&b).context("message.dat")?),
        None => None,
    };
    if let Some(m) = &message {
        m.check_commands().context("message.dat")?;
    }
    let cfg = crate::msg::config::Config::of_work(&game.work)?;
    let holders = player_codes(&cfg.placeholders)?;
    // 没有 message.dat 时没有要解的正文：试的样本是空的，几种候选结果一样，取第一个（cp932）。
    let cp = match (read, &message) {
        (Some(c), _) => c,
        (None, Some(m)) => m.probe(Some(&params), &cfg.placeholders)?,
        (None, None) => crate::text::probe(&[], &cfg.placeholders, |_| false)?,
    };
    let lang = source_lang(&[lang, options.language.as_deref().unwrap_or_default()], cp)?;
    let lang = lang.as_str();
    if params.system.width == 0 || params.system.height == 0 {
        bail!("{}", tr!("params.dat 里没有画面大小", "params.dat has no screen size"));
    }
    let dir_name = root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let mut w = PortWriter::new(out, "params", &dir_name, options.clone());
    let screen = [params.system.width, params.system.height];

    // 封包（scr.arc 另外处理）。
    task.stage(tr!("读取封包索引", "Reading archive indexes"), 0);
    let mut arcs: Vec<(String, Arc<OpenArchive>)> = Vec::new();
    for p in crate::cmd::archives(&root)? {
        task.check()?;
        let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_lowercase();
        match game.archive(&p) {
            Ok(a) => {
                if let Some(at) = a.archive.truncated {
                    let e = anyhow::anyhow!("{}", trf!("封包不完整：条目表在 0x{at:X} 处断掉", "incomplete archive: the entry table breaks off at 0x{at:X}"));
                    task.item_failed(p.display(), &e)?;
                }
                arcs.push((stem, a));
            }
            Err(e) => task.item_failed(p.display(), &e)?,
        }
    }
    let scr_at = arcs
        .iter()
        .position(|(s, _)| s == "scr")
        .with_context(|| trf!("{} 里没有能打开的 scr.arc（脚本封包）", "{} has no readable scr.arc (script archive)", root.display()))?;

    // 填充 manifest。
    let m = &mut w.manifest;
    m.source.engine_version = params.header.trim_start_matches("[SCR-PARAMS]").to_owned();
    m.source.title = params.system.title.clone();
    m.source.brand = params.system.brand.clone();
    m.screen.width = params.system.width;
    m.screen.height = params.system.height;
    m.text.source_lang = lang.to_owned();
    m.text.languages = vec![lang.to_owned()];
    // {player:N} 的 N = PLAYER_CODES 的下标：名、姓。
    m.text.player_names = vec![params.system.given_name.clone(), params.system.family_name.clone()];
    m.time.native_tick = Some(1000.0 / TICKS_PER_SECOND);

    let script_names: Vec<String> = arcs[scr_at].1.archive.entries.iter().map(|e| strip_ext(&e.name).to_owned()).collect();
    let mut seen = HashSet::new();
    if let Some(n) = script_names.iter().find(|n| !seen.insert(n.to_lowercase())) {
        bail!("{}", trf!("两个脚本都会写成场景“{n}”（不分大小写）", "two scripts would become the scene \"{n}\" (case-insensitively)"));
    }
    let exe_programs = crate::vars::programs(&root)?;
    let mut ctx = Ctx {
        params: &params,
        res: ResMap::build(&arcs)?,
        scripts: (scr_at, script_names),
        unresolved: Vec::new(),
        vars: crate::vars::Variables::from_programs(&exe_programs)?,
        message,
        kinds: HashMap::new(),
        layers_used: BTreeSet::new(),
        sound_ports: BTreeSet::new(),
        looping_ports: params.text_sounds().map(|t| t.first + t.second)?,
    };
    let start = ctx.res.index.resolve(START_SCRIPT).filter(|(a, _)| *a == scr_at).and_then(|(_, i)| ctx.scripts.1.get(i).cloned());
    w.manifest.source.entry = entry_scene(start.as_deref(), options.entry.as_deref())?;

    // 组合：params.dat 的图层组，一个一份，部件按叠放顺序（引擎里没有人物、图层组没有名字：顶层 [[layout]]，不写名字、部位）。
    // 部件的位置要等资源量过（文件自己的原点）才定，先记下位置项的坐标（取代原点），见 [`part_offset`]。
    let mut layouts = Vec::new();
    let mut layout_by_set: HashMap<usize, usize> = HashMap::new();
    let mut placed: Vec<Vec<Option<[i32; 2]>>> = Vec::new();
    for (set, ids) in params.pattern.layer_sets.iter().enumerate() {
        if ids.is_empty() {
            continue;
        }
        let (mut parts, mut at) = (Vec::new(), Vec::new());
        for &i in ids {
            let Some(item) = params.pattern.items.get(i as usize) else {
                let e = anyhow::anyhow!(
                    "{}",
                    tr!(
                        format!("资源编号 {i} 越界（Pattern 有 {} 项）", params.pattern.items.len()),
                        format!(
                            "resource index {i} is out of range ({} {})",
                            params.pattern.items.len(),
                            vnab_core::log::noun(params.pattern.items.len(), "Pattern items")
                        )
                    )
                );
                task.item_failed(format!("params.dat layer_set {set}"), &e)?;
                continue;
            };
            let position = item.position.as_ref().map(|p| [p.x as i32, p.y as i32]);
            for (r, _) in compose::resources(item) {
                match ctx.res.resolve(&r) {
                    Some(id) => {
                        parts.push(Part { resource: id.to_owned(), role: String::new(), offset: None });
                        at.push(position);
                    }
                    None => ctx.unresolved.push(Unresolved { reference: r, location: format!("params.dat layer_set {set}") }),
                }
            }
        }
        layout_by_set.insert(set, layouts.len());
        layouts.push(Layout { id: layout_id(set), name: String::new(), canvas: Some(screen), parts });
        placed.push(at);
    }
    // CG 鉴赏：缩略图表指到的分组；分类名来自 regist_cg。
    let mut owner: HashMap<String, String> = HashMap::new();
    for c in &params.system.regist_cg {
        for it in &c.items {
            owner.entry(it.name.to_lowercase()).or_insert_with(|| c.name.clone());
        }
    }
    for (group, items) in compose::cg_groups(&params) {
        let mut members = Vec::new();
        for i in items {
            let set = i as usize;
            let Some(l) = layout_by_set.get(&set).map(|&idx| &layouts[idx]) else {
                bail!("{}", trf!("CG 分组 {group} 的图层组 {set} 不存在", "CG group {group}: layer set {set} does not exist"));
            };
            for p in &l.parts {
                ctx.kinds.entry(p.resource.clone()).or_default().insert("cg");
            }
            members.push(s(l.id.clone()));
        }
        let mut t: toml::Table = [("id".to_owned(), s(group.clone())), ("members".to_owned(), Value::Array(members))].into_iter().collect();
        if let Some(c) = owner.get(&group.to_lowercase()) {
            t.insert("category".into(), s(c.clone()));
        }
        w.gallery.cg_groups.push(t);
    }

    // 脚本
    task.stage(tr!("读取脚本", "Reading scripts"), 0);
    let sounds = params.text_sounds()?;
    let mut scripts: Vec<(String, String, Script, Option<crate::scr::LayerData>)> = Vec::new();
    for (i, e) in arcs[scr_at].1.archive.entries.iter().enumerate() {
        task.check()?;
        let r = arcs[scr_at].1.read(i).and_then(|d| Script::parse(&d, sounds));
        match r {
            Ok(sc) => scripts.push((e.name.clone(), ctx.scripts.1[i].clone(), sc, None)),
            Err(err) => task.item_failed(&e.name, &err)?,
        }
    }
    // 脚本里的用途：音乐、音效；用到的图层号（[LAYER] 只解析一次，供场景阶段复用）。
    let mut layers_used: BTreeSet<u8> = BTreeSet::new();
    let mut sound_ports: BTreeSet<i8> = (0..ctx.looping_ports).filter_map(|p| i8::try_from(p).ok()).collect();
    for (name, _, sc, cached_layers) in &mut scripts {
        let r = (|| -> Result<()> {
            let mut mark = |id: i32, kind: &'static str| -> Result<()> {
                if id == -1 {
                    return Ok(());
                }
                let item = usize::try_from(id).ok().and_then(|i| params.pattern.items.get(i));
                let item = item.with_context(|| trf!("资源编号 {id} 越界", "resource index {id} is out of range"))?;
                for (r, _) in compose::resources(item) {
                    if let Some(rid) = ctx.res.resolve(&r).map(str::to_owned) {
                        ctx.kinds.entry(rid).or_default().insert(kind);
                    }
                }
                Ok(())
            };
            for ins in &sc.code {
                match &ins.op {
                    Op::Music(r) => mark(*r, "bgm")?,
                    Op::Sound { resource, port } => {
                        mark(*resource, "se")?;
                        if *port >= 0 {
                            sound_ports.insert(*port);
                        }
                    }
                    Op::Text(t) | Op::Menu { text: t, .. } => {
                        mark(t.music, "bgm")?;
                        for &x in t.sounds1.iter().chain(&t.sounds2) {
                            mark(x, "se")?;
                        }
                    }
                    _ => {}
                }
            }
            let layers = sc.layers()?;
            layers_used.extend(layers.groups.iter().flat_map(|g| &g.records).map(|r| r.layer));
            *cached_layers = Some(layers);
            Ok(())
        })();
        if let Err(e) = r {
            task.item_failed(name.as_str(), &e)?;
        }
    }

    ctx.layers_used = layers_used;
    ctx.sound_ports = sound_ports;

    // 台词与文本
    if let Some(msg) = &ctx.message {
        let texts = crate::msg::textfmt::Texts::decode(msg, cp, &cfg.placeholders);
        texts.verify(msg, cp, &cfg.placeholders).context("message.dat")?;
        let speakers = crate::msg::textfmt::speakers(msg);
        let mut voices = Vec::new();
        for (i, body) in msg.bodies.iter().enumerate() {
            let speaker = match speakers.get(&i).map(Vec::as_slice) {
                None | Some([]) => String::new(),
                Some([n]) => format!("n:{n}"),
                Some(many) => {
                    let e =
                        anyhow::anyhow!("{}", trf!("被说话人不同的 Commands 用到：名字 {many:?}", "used by Commands with different speakers: names {many:?}"));
                    task.item_failed(format!("message.dat m:{i}"), &e)?;
                    String::new()
                }
            };
            let mut ids: Vec<String> = Vec::new();
            for v in body.voices.iter().filter(|v| !v.is_empty()) {
                match ctx.res.resolve(v) {
                    Some(id) => ids.push(id.to_owned()),
                    None => {
                        ctx.unresolved.push(Unresolved { reference: v.clone(), location: format!("message.dat#{i}") });
                        ids.push(v.clone());
                    }
                }
            }
            voices.extend(ids.iter().cloned());
            // 语音照 message.dat 的次序全写。
            w.lines.push(Line { id: format!("m:{i}"), speaker, voices: ids, source: format!("message.dat#{i}") });
        }
        for v in voices {
            ctx.kinds.entry(v).or_default().insert("voice");
        }
        // 一条解不出就记下来（这一条不写），其余照常。
        let mut tables = [BTreeMap::new(), BTreeMap::new(), BTreeMap::new()];
        for (t, (prefix, list)) in tables.iter_mut().zip([("n", &texts.names), ("m", &texts.bodies), ("c", &texts.choices)]) {
            for (i, text) in list.iter().enumerate() {
                let id = format!("{prefix}:{i}");
                match port_text(text, cp, &holders) {
                    Ok(x) => {
                        t.insert(id, x);
                    }
                    Err(e) => task.item_failed(format!("message.dat {id}"), &e)?,
                }
            }
        }
        let st = w.strings(lang);
        let [names, lines, choices] = tables;
        st.names.extend(names);
        st.lines.extend(lines);
        st.choices.extend(choices);
    }

    // 资源：不写资源时也照样建全索引（图片解出来量尺寸，不编码），场景、组合引用的才对得上。
    let mut exported_anims: HashMap<(usize, usize), AnimResult> = HashMap::new();
    {
        let total: usize = arcs.iter().filter(|(s, _)| s != "scr").map(|(_, a)| a.archive.entries.len()).sum();
        task.stage(tr!("导出资源", "Exporting resources"), total as u64);
        // 输出路径（不分大小写）不能重。
        let mut paths: HashSet<String> = HashSet::new();
        for (a, (stem, arc)) in arcs.iter().enumerate().filter(|(_, (s, _))| s != "scr") {
            let indices: Vec<usize> = (0..arc.archive.entries.len()).collect();
            for chunk in indices.chunks(CHUNK) {
                task.check()?;
                let done: Vec<(usize, Result<Exported>)> = chunk
                    .par_iter()
                    .map(|&i| {
                        let id = &ctx.res.ids[a][i];
                        let hint = kind_of(ctx.kinds.get(id));
                        let r = task.check().map_err(anyhow::Error::from).and_then(|()| export_entry(arc, i, id, hint, screen, options.resources));
                        task.advance(1);
                        (i, r)
                    })
                    .collect();
                task.check()?;
                for (i, r) in done {
                    let r = r.and_then(|x| {
                        if let Some(anim) = x.anim {
                            exported_anims.insert((a, i), anim);
                        }
                        for p in x.extra.iter().map(|(p, _)| p).chain([&x.resource.path]) {
                            if !paths.insert(p.to_lowercase()) {
                                bail!("{}", trf!("输出路径 {p} 已经被别的资源用了", "output path {p} is already used by another resource"));
                            }
                        }
                        for (p, d) in &x.extra {
                            w.resource_file(p, d)?;
                        }
                        w.resource(x.resource, &x.data)
                    });
                    if let Err(e) = r {
                        task.item_failed(format!("{stem}:{}", arc.entry_name(i)), &e)?;
                    }
                }
            }
        }
        task.end(log::Line::ok(log::Cat::Port, tr!("资源", "resources")).value(log::items(w.resources.len(), "资源", "resources")));
    }

    // 场景与 IR
    task.stage(tr!("场景与 IR", "Scenes and IR"), scripts.len() as u64);
    let mut titles = BTreeMap::new();
    for (name, stem, sc, cached_layers) in &scripts {
        task.check()?;
        let r = (|| -> Result<()> {
            let tcp = match read {
                Some(c) => c,
                None => sc.title_codepage(Some(cp))?,
            };
            let owned_layers;
            let layers = match cached_layers {
                Some(l) => l,
                None => {
                    owned_layers = sc.layers()?;
                    &owned_layers
                }
            };
            let scene = scene_of(&mut ctx, name, stem, sc, layers, &mut titles, tcp)?;
            w.scene(&scene)?;
            w.ir(stem, &sc.to_ir(sounds)?)
        })();
        if let Err(e) = r {
            task.item_failed(name, &e)?;
        }
        task.advance(1);
    }
    w.strings(lang).titles.extend(titles);

    // 组合、变量、鉴赏
    // 部件的绝对位置：位置项的坐标，否则资源自己的原点（资源索引的 offset）。
    let origins: HashMap<&str, [i32; 2]> = w.resources.iter().filter_map(|r| Some((r.id.as_str(), r.offset?))).collect();
    for (l, at) in layouts.iter_mut().zip(&placed) {
        for (p, pos) in l.parts.iter_mut().zip(at) {
            p.offset = part_offset(*pos, origins.get(p.resource.as_str()).copied());
        }
    }
    w.layouts = layouts;
    w.variables = ctx
        .vars
        .names
        .iter()
        .enumerate()
        .filter(|(_, n)| !n.is_empty())
        // 作用域引擎数据里看不出来。
        // id 和场景事件里的写法一样（反汇编的变量名，不唯一的写 v<编号>）。
        .map(|(i, n)| Variable { id: ctx.var(i as u16), name: n.clone(), scope: "unknown".to_owned(), values: BTreeMap::new() })
        .collect();
    for (i, l) in params.scene_labels.iter().enumerate() {
        let t: toml::Table = [
            ("id".to_owned(), s(format!("r:{i}"))),
            ("label".to_owned(), s(l.name.clone())),
            ("script".to_owned(), int(l.script)),
            ("entry".to_owned(), int(l.entry)),
        ]
        .into_iter()
        .collect();
        w.gallery.replays.push(t);
    }
    let mut music: Vec<String> = ctx.kinds.iter().filter(|(_, k)| k.contains("bgm")).map(|(id, _)| id.clone()).collect();
    music.sort();
    for id in music {
        w.gallery.music.push([("resource".to_owned(), s(id))].into_iter().collect());
    }
    w.unresolved = std::mem::take(&mut ctx.unresolved);
    w.unresolved.sort_by(|a, b| (&a.reference, &a.location).cmp(&(&b.reference, &b.location)));
    w.unresolved.dedup_by(|a, b| a.reference == b.reference && a.location == b.location);

    // 写入 ext/params 引擎专有数据。
    task.stage(tr!("引擎专有数据", "Engine data"), 0);
    w.ext_file("params.toml", crate::params::toml_io::to_toml_cp(&params, "", None)?.as_bytes())?;
    let used: Vec<u8> = ctx.layers_used.iter().copied().collect();
    w.ext_toml(
        "engine.toml",
        &Engine {
            text_sounds: [sounds.first, sounds.second],
            slots: params.system.slots.clone(),
            layers_used: used,
            ticks_per_second: TICKS_PER_SECOND,
            menu_result_var: ctx.var(0),
            name_mode: params.system.name_mode,
            name_selection: params.system.name_selection,
        },
    )?;
    let programs = crate::scr::disasm::programs(&params);
    if !programs.is_empty() {
        let list = programs.iter().enumerate().map(|(i, (zh, en))| Program { command: i, zh, en }).collect();
        w.ext_toml("programs.toml", &Programs { list })?;
    }
    // 主程序里写死的数据（见 exe::ExeData::for_port；复用上面已读的 exe 列表避免重复读盘）。
    if let Some(d) = crate::exe::ExeData::for_port_programs(&root, exe_programs)? {
        w.ext_file("exe.toml", d.to_toml()?.as_bytes())?;
    }
    if let Some(msg) = &ctx.message {
        let list = msg.commands.iter().enumerate().map(|(i, c)| MsgCommand { index: i, name: c.name, bodies: c.bodies.clone() }).collect();
        w.ext_toml("message_commands.toml", &MsgCommands { list })?;
    }
    // 预建 (封包下标, 成员下标) → 同 Pattern 项配对资源的索引，避免每个 .anm 重扫整张 Pattern 表。
    let mut paired_by_member: HashMap<(usize, usize), Vec<String>> = HashMap::new();
    for files in params.pattern.items.iter().filter_map(|it| it.files.as_ref()) {
        let resolved: Vec<(usize, usize)> = files.iter().filter_map(|x| ctx.res.index.resolve(x)).collect();
        if resolved.len() < 2 {
            continue;
        }
        let mut seen_here: HashSet<(usize, usize)> = HashSet::new();
        for &(a, i) in &resolved {
            if !seen_here.insert((a, i)) {
                continue;
            }
            let me = &ctx.res.ids[a][i];
            let entry = paired_by_member.entry((a, i)).or_default();
            for &(oa, oi) in &resolved {
                let other = &ctx.res.ids[oa][oi];
                if other != me {
                    entry.push(other.clone());
                }
            }
        }
    }
    // 动画命令表（.anm）与它在 params.dat 里写在同一项的 .plt（复用资源阶段已解好的时间轴，避免重读重解压）。
    let mut anims = Vec::new();
    for (a, (stem, arc)) in arcs.iter().enumerate() {
        for (i, e) in arc.archive.entries.iter().enumerate() {
            if ext_of(&e.name) != "anm" {
                continue;
            }
            task.check()?;
            let r = match exported_anims.remove(&(a, i)) {
                Some(cached) => cached,
                None => arc.read(i).and_then(|d| pic::program::parse(&d)?.map(|p| Ok((p.looping, p.timeline()?))).transpose()),
            };
            match r {
                Ok(Some((looping, t))) => {
                    let pairs = paired_by_member.remove(&(a, i)).unwrap_or_default();
                    anims.push(AnimProgram {
                        resource: ctx.res.ids[a][i].clone(),
                        looping,
                        loop_from: t.loop_from,
                        steps: t.steps.iter().map(|s| (s.slots.clone(), s.ticks)).collect(),
                        pairs,
                    });
                }
                Ok(None) => {}
                Err(err) => task.item_failed(format!("{stem}:{}", e.name), &err)?,
            }
        }
    }
    w.ext_toml("anim.toml", &AnimPrograms { list: anims })?;

    let summary = w.finish(task)?;
    // 摘要由宿主写成合计行，这里只结束最后一段进度，不再写一遍。
    task.end_quiet();
    task.summary()?;
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pic::program::{Step, Timeline};

    /// 资源 id：去掉扩展名重名的带扩展名，不会互相覆盖；全名都重的报错；引用照引擎的找法。
    #[test]
    fn resource_ids_are_unique() {
        let m = ResMap::of(&[("sp", vec!["x.bmp", "X.alp", "d\\y.bmp"]), ("cg", vec!["x.bmp"])]).unwrap();
        assert_eq!(m.ids, [vec!["sp/x.bmp", "sp/X.alp", "sp/d/y"], vec!["cg/x"]]);
        assert_eq!(m.resolve("sp:\\x.alp"), Some("sp/X.alp"));
        assert_eq!(m.resolve("x.sp"), Some("sp/x.bmp"));
        assert_eq!(m.resolve("sp:\\x.png"), None);
        assert!(ResMap::of(&[("sp", vec!["x.bmp", "X.BMP"])]).is_err());
    }

    /// 语言：编码定得下来的为准，指定的一样才行；编码定不了时用指定的；都没有、两处指定不一样报错。
    #[test]
    fn language_is_not_guessed() {
        assert_eq!(source_lang(&["", ""], Codepage::Cp932).unwrap(), "ja");
        assert_eq!(source_lang(&["ja", ""], Codepage::Cp932).unwrap(), "ja");
        assert_eq!(source_lang(&[""], Codepage::Gbk).unwrap(), "zh-Hans");
        assert_eq!(source_lang(&[" en ", "en"], Codepage::Utf8).unwrap(), "en");
        assert_eq!(source_lang(&["", "en"], Codepage::Utf8).unwrap(), "en");
        assert!(source_lang(&["en"], Codepage::Cp932).is_err());
        assert!(source_lang(&["en", "de"], Codepage::Utf8).is_err());
        assert!(source_lang(&["", ""], Codepage::Utf8).is_err());
        assert!(source_lang(&[], Codepage::Windows1252).is_err());
    }

    /// 起始场景：找到的为准（指定的不分大小写相同才行），找不到用指定的，都没有报错。
    #[test]
    fn entry_from_the_engine() {
        assert_eq!(entry_scene(Some("スタート"), None).unwrap(), "スタート");
        assert_eq!(entry_scene(Some("Start"), Some("start")).unwrap(), "Start");
        assert!(entry_scene(Some("スタート"), Some("A0000")).is_err());
        assert_eq!(entry_scene(None, Some(" A0000 ")).unwrap(), "A0000");
        assert!(entry_scene(None, Some(" ")).is_err());
        assert!(entry_scene(None, None).is_err());
    }

    /// 部件位置：位置项取代原点，否则是原点；[0, 0] 不写。
    #[test]
    fn part_offsets_are_absolute() {
        assert_eq!(part_offset(Some([300, 20]), Some([5, 6])), Some([300, 20]));
        assert_eq!(part_offset(None, Some([5, 6])), Some([5, 6]));
        assert_eq!(part_offset(Some([0, 0]), Some([5, 6])), None);
        assert_eq!(part_offset(None, None), None);
    }

    /// 选单：只有玩家自己选的模式写 choice，选项把序号写进 menu_result，合规范；别的模式写 native。
    #[test]
    fn menus() {
        let table = |(op, f): (&str, Vec<(&str, Value)>)| {
            let mut t: toml::Table = f.into_iter().map(|(k, v)| (k.to_owned(), v)).collect();
            t.insert("op".into(), s(op));
            t
        };
        let c = table(menu_event("menu_result", "a", 0x10, 0, &[4, 5]));
        vnab_core::port::check_event(&c).unwrap();
        assert_eq!(c["op"].as_str(), Some("choice"));
        let o = c["options"].as_array().unwrap();
        assert_eq!(o[1]["id"].as_str(), Some("c:5"));
        assert_eq!(o[1]["set"][0]["var"].as_str(), Some("menu_result"));
        assert_eq!(o[1]["set"][0]["value"].as_integer(), Some(1));
        assert!(c.get("result_var").is_none());
        assert!(c.get("preset").is_none());
        for (mode, preset) in [(1, Some("game_parameter:2")), (2, Some("game_parameter:3")), (4, Some("var:prog_result")), (-1, None), (3, None), (5, None)] {
            let n = table(menu_event("menu_result", "a", 0x10, mode, &[4]));
            vnab_core::port::check_event(&n).unwrap();
            assert_eq!(n["op"].as_str(), Some("choice"));
            assert_eq!(n.get("preset").and_then(Value::as_str), preset);
        }
    }

    /// 种类：只有一种用途才写；两种用途、没有用途写 other。
    #[test]
    fn kinds_need_evidence() {
        assert_eq!(kind_of(None), "other");
        assert_eq!(kind_of(Some(&["bgm"].into_iter().collect())), "bgm");
        assert_eq!(kind_of(Some(&["bgm", "se"].into_iter().collect())), "other");
    }

    /// 玩家名：按引擎的控制码定名 / 姓，和占位符叫什么、排在第几无关；不认识的控制码报错。字面的名字、花括号、重码照原文。
    #[test]
    fn player_names_and_escapes() {
        let ph = crate::text::Placeholders { items: vec![("[姓]".into(), vec![0xF0, 0x41]), ("[名]".into(), vec![0xF0, 0x40])] };
        let h = player_codes(&ph).unwrap();
        let raw = b"\xf0\x41\xf0\x40{a}\xfa\x40";
        let text = crate::text::decode_with(raw, Codepage::Cp932, &ph);
        assert_eq!(port_text(&text, Codepage::Cp932, &h).unwrap(), "{player:1}{player:0}{{a}}ⅰ");
        assert_eq!(port_text("{\\x5B}名]", Codepage::Cp932, &h).unwrap(), "[名]");
        assert!(port_text("{\\xFF}", Codepage::Cp932, &h).is_err());
        assert!(player_codes(&crate::text::Placeholders { items: vec![("[x]".into(), vec![0xF0, 0x42])] }).is_err());
    }

    /// 帧时长：程序按顺序每帧放一次、从头循环才有，跳着放、没有程序的没有。
    #[test]
    fn delays_only_when_certain() {
        let tl = |list: &[(i32, u32)], loop_from: usize| Timeline { steps: list.iter().map(|&(i, ticks)| Step { slots: vec![i], ticks }).collect(), loop_from };
        assert_eq!(frame_delays(Some(&tl(&[(0, 3), (1, 6), (0, 3)], 1)), 2), Some(vec![100, 200]));
        assert_eq!(frame_delays(Some(&tl(&[(0, 3), (1, 6), (0, 3)], 1)), 3), None);
        assert_eq!(frame_delays(Some(&tl(&[(1, 3), (0, 6), (1, 3)], 1)), 2), None);
        assert_eq!(frame_delays(Some(&tl(&[(0, 3), (1, 0)], 2)), 2), None);
        assert_eq!(frame_delays(None, 2), None);
    }
}
