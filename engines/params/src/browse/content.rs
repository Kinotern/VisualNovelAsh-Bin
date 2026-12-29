//! 预览：读出选中的文件、按引擎自己的规则认出种类、解码好。
//!
//! 路由只看文件头（OggS / RIFF WAVE / PNG / 图片种类 / `[SCR-…]`）、引擎固定的存档文件名，和影片、文本的扩展名；
//! 认定一种就只用它解码，失败就报错，不回退去试别的格式。都不是的显示十六进制。

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::Task;
use vnab_core::browse::{AnimStep, Animation, Body, Content, Edit, Loc, Merged, MovieSource, Row, Table, TableKind, prop};
use vnab_core::inspect::InspectReport;
use vnab_core::log::{noun, verb};
use vnab_core::workplace::Text;

use super::vfs::ArcLoc;
use super::{Opts, ParamsGame};
use vnab_kit::cli::Back;
use vnab_kit::preview::{kv_rows, split_comment, video_body_inspect};

use crate::compose::{Library, Plan, Rendered, render};
use crate::gallery::to_frame;
use crate::pic::{self, program::Timeline};
use crate::text::Codepage;

// ---------------------------------------------------------------- 动画

/// 时间轴 → 预览的动画程序：每步显示槽位 0 的那张图（−1 或越界 = 这一步什么都不显示），停多少拍按引擎时钟（每秒 30 拍）。
/// 循环的从 `loop_from` 那步重新开始（前面的只播一次）；不循环的播完停在最后一步。
fn animation_of(t: &Timeline, frames: usize) -> Animation {
    let steps = t
        .steps
        .iter()
        .enumerate()
        .map(|(i, s)| AnimStep { frame: usize::try_from(t.image(i)).ok().filter(|&k| k < frames), ticks: s.ticks })
        .collect::<Vec<_>>();
    let looping = t.loop_from < steps.len();
    Animation { audio: None, steps, ticks_per_second: f64::from(pic::program::TICKS_PER_SECOND), looping, loop_from: if looping { t.loop_from } else { 0 } }
}

/// 帧 → 浏览帧：有播放程序时成 [`Body::Animation`]（各帧不带时长，按程序播）；
/// 没有程序的多帧图只列出各帧，不编一个帧率去放。
fn body_of(frames: &[pic::Frame], timeline: Option<&Timeline>) -> Result<Body> {
    match timeline {
        Some(t) if !frames.is_empty() => {
            let anim = animation_of(t, frames.len());
            let frames = frames.iter().map(|f| to_frame(f, 0)).collect::<Result<_>>()?;
            Ok(Body::Animation { frames, anim })
        }
        _ => Ok(Body::Image(frames.iter().map(|f| to_frame(f, 0)).collect::<Result<_>>()?)),
    }
}

/// 合成结果 → 预览。
fn rendered_body(r: &Rendered) -> Result<Body> {
    let frames = r.frames.iter().map(|f| to_frame(f, 0)).collect::<Result<Vec<_>>>()?;
    if r.steps.len() < 2 {
        return Ok(Body::Image(frames));
    }
    let looping = r.steps.last().is_some_and(|s| s.1 > 0);
    let steps = r.steps.iter().map(|&(i, ticks)| AnimStep { frame: Some(i), ticks }).collect();
    let anim = Animation { audio: None, steps, ticks_per_second: f64::from(pic::program::TICKS_PER_SECOND), looping, loop_from: 0 };
    Ok(Body::Animation { frames, anim })
}

/// 拼合差分用：一个游戏的素材表（直接读封包）和合成方案，第一次需要时建立。
pub struct DiffIndex {
    lib: Library,
    plans: Vec<Plan>,
    /// 素材键 → 用到它的方案下标。
    by_res: HashMap<String, Vec<usize>>,
}

impl DiffIndex {
    pub fn build(game: &ParamsGame) -> Result<Self> {
        let params = game.params()?;
        let lib = Library::open_shared(game, &params, true)?;
        // 拼合差分只是预览：解码好的图层最多留 48 MB（默认 512 MB 是给整套合成用的）。
        lib.set_cache_limit(48 << 20);
        let plans = crate::compose::plans(&params);
        let mut by_res: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, p) in plans.iter().enumerate() {
            for (r, _) in &p.layers {
                if let Some(k) = lib.key_of(r) {
                    by_res.entry(k).or_default().push(i);
                }
            }
        }
        Ok(Self { lib, plans, by_res })
    }
}

/// 差分图层（表情、脸红、CG 的局部差分……）：用 params.dat 里用到它的图层组中图层最少的一个，整组叠好（**只供预览**，
/// 用到它的别的图层组看立绘查看器）。没有图层组用它、最少的就是它自己一层（完整的图）时不拼。
fn fill_diff(game: &ParamsGame, loc: &Loc, decoded: &pic::Decoded, program: Option<pic::program::Program>) -> Result<Option<(Rendered, String)>> {
    let Some([full, _]) = spellings(loc) else { return Ok(None) };
    let d = game.diff()?;
    let Some(list) = d.by_res.get(&full) else { return Ok(None) };
    let Some(plan) = list.iter().filter_map(|&i| d.plans.get(i)).min_by_key(|p| p.layers.len()).filter(|p| p.layers.len() > 1) else { return Ok(None) };
    // 仅当预览的是游戏目录原封包条目时，把当前已解码图层直接写入 DiffIndex 缓存，避免 render 二次读盘/解压/解码。
    if let Some(ArcLoc::Entry { arc, .. }) = loc.engine::<ArcLoc>()
        && arc.path.parent() == Some(game.root.as_path())
    {
        let _ = d.lib.seed_decoded(&full, decoded, program);
    }
    let note = tr!(
        format!("拼合差分：图层组 {} {}，{} 层 — 用到这张图的图层组共 {} 个，列表里还是这一层自己", plan.index, plan.label, plan.layers.len(), list.len()),
        format!(
            "Merged diff: layer set {} {}, {} {} — {} {} {} this image; the list still holds the layer itself",
            plan.index,
            plan.label,
            plan.layers.len(),
            noun(plan.layers.len(), "layers"),
            list.len(),
            noun(list.len(), "layer sets"),
            verb(list.len(), "uses", "use")
        )
    );
    Ok(Some((render(&d.lib, plan)?, note)))
}

/// 按引用读资源：引擎的找法（见 [`crate::res`]），封包是游戏目录里的 `<封包>.arc`。
fn read_resource(game: &ParamsGame, reference: &str) -> Result<Vec<u8>> {
    let r = crate::res::parse(reference).with_context(|| trf!("“{reference}”不是资源引用", "\"{reference}\" is not a resource reference"))?;
    let arc = game.archive(&game.root.join(format!("{}.arc", r.arc())))?;
    let i = arc.resolve(reference).with_context(|| trf!("{} 里没有 {reference}", "{} has no {reference}", arc.path.display()))?;
    arc.read(i)
}

/// 封包成员 → 它在别处引用时可能的写法（`封包:\成员名`、`标题.封包`），小写。
fn spellings(loc: &Loc) -> Option<[String; 2]> {
    let ArcLoc::Entry { arc, index } = loc.engine::<ArcLoc>()? else { return None };
    let (stem, name) = (arc.stem(), arc.entry_name(*index).to_lowercase());
    let title = crate::res::title(&name).map_or(String::new(), |t| format!("{t}.{stem}"));
    Some([format!("{stem}:\\{name}"), title])
}

/// 预建 Pattern.items 中 `资源小写写法 → 同项里的 .anm 列表` 索引，供 [`paired_program`] O(1) 查找。
pub(crate) fn plt_anm_map(p: &crate::params::Params) -> HashMap<String, Vec<String>> {
    let mut map: HashMap<String, Vec<String>> = HashMap::new();
    for files in p.pattern.items.iter().filter_map(|it| it.files.as_ref()) {
        let item_anms: Vec<&String> = files.iter().filter(|f| f.to_lowercase().ends_with(".anm")).collect();
        if item_anms.is_empty() {
            continue;
        }
        for f in files {
            let entry = map.entry(f.to_lowercase()).or_default();
            for &a in &item_anms {
                if !entry.iter().any(|x| x.eq_ignore_ascii_case(a)) {
                    entry.push(a.clone());
                }
            }
        }
    }
    map
}

/// params.dat 的 Pattern 里 `files = ['xx:\程序.anm', 'xx:\帧.plt']` 这种组合里和这个 plt 写在一起的 anm 的播放程序。
/// 没有时为 None；写在一起的不止一个 anm 时不知道用哪个，报错列出来。
fn paired_program(game: &ParamsGame, loc: &Loc) -> Result<Option<(Timeline, String)>> {
    let Some(me) = spellings(loc) else { return Ok(None) };
    let map = game.plt_anms()?;
    let mut anms: Vec<String> = Vec::new();
    for key in me.iter().filter(|s| !s.is_empty()) {
        if let Some(found) = map.get(key) {
            for f in found {
                if !anms.iter().any(|a| a.eq_ignore_ascii_case(f)) {
                    anms.push(f.clone());
                }
            }
        }
    }
    match anms.as_slice() {
        [] => Ok(None),
        [one] => {
            let t = pic::program::parse(&read_resource(game, one)?)?.map(|p| p.timeline()).transpose()?;
            Ok(t.filter(|t| !t.steps.is_empty()).map(|t| (t, one.clone())))
        }
        many => anyhow::bail!(
            "{}",
            trf!(
                "params.dat 里和它写在一起的 .anm 不止一个，不知道用哪个放：{}",
                "params.dat pairs it with several .anm files; which one plays is unknown: {}",
                many.join(", ")
            )
        ),
    }
}

// ---------------------------------------------------------------- 引用与补齐差分

/// params.dat 引用的资源（小写，原样的写法），以及用到过的封包（`封包:`）。
pub fn referenced_set(params: &crate::params::Params) -> HashSet<String> {
    let mut s = HashSet::new();
    for n in crate::compose::referenced(params) {
        // 记下用到过的封包（`封包:`），只有它们才按引用筛。
        if let Some(r) = crate::res::parse(&n) {
            s.insert(format!("{}:", r.arc().to_lowercase()));
        }
        s.insert(n.to_lowercase());
    }
    s
}

/// 封包里的这张图有没有被 params.dat 引用；判断不了的为 None：不是封包条目、不是图，或整个封包都没被 params.dat
/// 引用（vrm 这类主程序直接用的界面图，脚本、语音这些不经 params.dat 的）。
pub fn referenced(set: &HashSet<String>, loc: &Loc) -> Option<bool> {
    let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>() else { return None };
    if !super::tools::is_image_name(arc.entry_name(*index)) || !set.contains(arc.arc_colon()) {
        return None;
    }
    Some(spellings(loc).is_none_or(|me| me.iter().any(|s| set.contains(s))))
}

// ---------------------------------------------------------------- 文本

fn lines(text: &str) -> Vec<String> {
    text.lines().map(str::to_owned).collect()
}

/// 当文本看的扩展名（没有文件头可认的）。
const TEXT: [&str; 9] = ["txt", "toml", "ini", "cfg", "csv", "log", "md", "htm", "html"];

/// 文本文件解出来：(文本, 编码名, 解不出的字节数)。编码：文件自己的 BOM > 工作目录里本工具写的文件（UTF-8）、TOML（规范就是 UTF-8）>
/// 读取编码设置（没设时试出来）。不是文本扩展名、或里面有 NUL 的为 None。
fn as_text(b: &[u8], name: &str, ours: bool, read: Option<Codepage>) -> Option<(String, &'static str, usize)> {
    let ext = name.rsplit_once('.').map_or(String::new(), |(_, e)| e.to_lowercase());
    if !TEXT.contains(&ext.as_str()) {
        return None;
    }
    let decoded = |b: &[u8], cp: Codepage| (crate::text::decode(b, cp), cp.name(), crate::text::undecodable(b, cp));
    if let Some(rest) = b.strip_prefix(&[0xFF, 0xFE]) {
        return Some(decoded(rest, Codepage::Utf16Le));
    }
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return Some(decoded(rest, Codepage::Utf8));
    }
    if b.contains(&0) {
        return None;
    }
    // 没指定编码：试（只有一种解得开才认）。试不出来时按引擎自己的编码显示（只是预览），解不出的字节照样报出来。
    let cp = if ours || ext == "toml" {
        Codepage::Utf8
    } else {
        match read {
            Some(c) => c,
            None => crate::text::probe(&[b], &Default::default(), |_| false).unwrap_or(crate::text::ENGINE),
        }
    };
    Some(decoded(b, cp))
}

use vnab_kit::preview::hex_dump;

/// TOML / ini：按行拆成 节、键、值、注释；TOML 再解析成可折叠的树（解析失败附带说明），ini 按节分组。
fn kv_body(t: &str, comment: char) -> (Body, Option<String>) {
    let lines = lines(t);
    let rows = kv_rows(&lines, comment);
    let table = Table::new(TableKind::Kv, rows);
    let (tree, err) = if comment == '#' {
        match vnab_core::tree::from_toml(t) {
            Ok(tr) => (Some(tr), None),
            Err(e) => (None, Some(format!("{e:#}"))),
        }
    } else {
        (vnab_core::tree::from_table(&table), None)
    };
    (Body::text_with_tree(lines, Some(table), tree), err)
}

/// message 的 ◇◆ 文本：一对 ◇ / ◆ 行合成一行（双击跳到 ◆ 译文行）。
fn message_rows(lines: &[String]) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    for (i, l) in lines.iter().enumerate() {
        let (mark, rest) = match l.chars().next() {
            Some(c @ ('◇' | '◆')) => (c, &l[c.len_utf8()..]),
            _ => continue,
        };
        // ◇编号◇[种类◇[分支◇]]文本
        let mut parts: Vec<&str> = rest.splitn(4, mark).collect();
        let id = parts.first().copied().unwrap_or_default().to_owned();
        let text = parts.pop().unwrap_or_default().to_owned();
        let kind = parts.get(1..).map(|p| p.join(" ")).unwrap_or_default();
        if mark == '◇' {
            rows.push(Row { pos: id, label: kind, op: String::new(), args: text, comment: String::new(), line: i, cells: Vec::new() });
        } else if let Some(r) = rows.last_mut().filter(|r| r.pos == id) {
            r.comment = text;
            r.line = i;
        } else {
            rows.push(Row { pos: id, label: kind, op: String::new(), args: String::new(), comment: text, line: i, cells: Vec::new() });
        }
    }
    rows
}

/// 反汇编文本 → 表格：标签和指令上方的注释并进下一条指令那一行；指令按顺序匹配偏移。
fn script_rows(text: &str, offsets: &[u32]) -> Vec<Row> {
    let mut rows = Vec::new();
    let mut label = String::new();
    let mut comments: Vec<String> = Vec::new();
    let mut k = 0usize;
    let mut code_done = false;
    for (i, line) in text.lines().enumerate() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        if let Some(c) = t.strip_prefix(';') {
            let c = c.strip_prefix('!').unwrap_or(c);
            if k > 0 || !comments.is_empty() || line.starts_with("    ") {
                comments.push(c.trim().to_owned());
            }
            continue;
        }
        if !line.starts_with(' ') && t.ends_with(':') {
            label = t.trim_end_matches(':').to_owned();
            continue;
        }
        if t.starts_with('.') {
            if k > 0 {
                code_done = true;
            }
            let (op, args) = t.split_once(' ').unwrap_or((t, ""));
            let (args, inline) = split_comment(args, &[';']);
            rows.push(Row {
                pos: String::new(),
                label: std::mem::take(&mut label),
                op: op.to_owned(),
                args: args.to_owned(),
                comment: take_comment(&mut comments, inline),
                line: i,
                cells: Vec::new(),
            });
            continue;
        }
        let (op, args) = t.split_once(' ').unwrap_or((t, ""));
        let (args, inline) = split_comment(args, &[';']);
        let pos = match offsets.get(k).filter(|_| !code_done) {
            Some(o) => {
                k += 1;
                format!("{o:08X}")
            }
            None => String::new(),
        };
        rows.push(Row {
            pos,
            label: std::mem::take(&mut label),
            op: op.to_owned(),
            args: args.to_owned(),
            comment: take_comment(&mut comments, inline),
            line: i,
            cells: Vec::new(),
        });
    }
    rows
}

/// 指令上方的原文注释行 + 行尾 `;` 注释，合成注释列（取走上方的）。
fn take_comment(above: &mut Vec<String>, inline: &str) -> String {
    let mut parts = std::mem::take(above);
    if !inline.is_empty() {
        parts.push(inline.to_owned());
    }
    parts.join("　")
}

// ---------------------------------------------------------------- 修改的去向

/// 修改模式的去向（[`Edit::kind`]）：保存到工作目录里的工作稿（各类的 `wk`，CLI 回编也读这里），回编结果也放工作目录，
/// 不动游戏目录。
pub mod edit {
    /// 反汇编文本 → `scr\wk\scr\<名>.txt`，回编 → `scr\out\scr\<名>.scr`。`script:<条目名>`。
    pub const SCRIPT: &str = "script:";
    /// 译文 `msg\wk\message.txt`，回编 = `msg import` → `archive\out\message.dat`。
    pub const MESSAGE: &str = "message";
    /// 参数表 `data\wk\params.toml` → `archive\out\params.dat`。
    pub const PARAMS: &str = "params";
    /// `save\wk\<文件夹>\<名>.toml` → `save\out\<文件夹>\<名>`。`save:<文件夹>|<名>`。
    pub const SAVE: &str = "save:";
    /// 磁盘上的普通文本（不在游戏目录里）：原地保存。
    pub const FILE: &str = "file";
}

fn edit_for(game: &ParamsGame, kind: String, saved: PathBuf) -> Option<Edit> {
    Some(Edit { saved, kind, game: Some(game.root.clone()) })
}

// ---------------------------------------------------------------- 读出并识别

/// 封包成员在 `pic\new` 里转回的汉化图（没有、只看原图时 None）。
fn localized(game: &ParamsGame, loc: &Loc) -> Result<Option<Vec<u8>>> {
    let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>() else { return Ok(None) };
    let Some(e) = arc.archive.entries.get(*index) else { return Ok(None) };
    vnab_core::workplace::localized(&game.work, arc.stem(), &e.path())
}

/// 按文件头签名识别常见视频容器，避免仅凭扩展名误判流式播放。
pub(super) fn is_video_magic(head: &[u8]) -> bool {
    if head.len() < 4 {
        return false;
    }
    if matches!(head[..4], [0x00, 0x00, 0x01, 0xBA] | [0x00, 0x00, 0x01, 0xB3] | [0x1A, 0x45, 0xDF, 0xA3]) {
        return true;
    }
    if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"AVI ") {
        return true;
    }
    if head.len() >= 8 && (head[..8] == [0x30, 0x26, 0xB2, 0x75, 0x8E, 0x66, 0xCF, 0x11] || &head[4..8] == b"ftyp") {
        return true;
    }
    if head.starts_with(b"YMV") {
        return true;
    }
    vnab_core::media::is_ogg_video(head)
}

/// 读取磁盘文件的前 `max` 字节用于魔数识别。
pub(super) fn read_disk_head(path: &Path, max: usize) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut f = std::fs::File::open(path).with_context(|| trf!("无法读取 {}", "Cannot read {}", path.display()))?;
    let mut buf = vec![0u8; max];
    let n = f.read(&mut buf).with_context(|| trf!("无法读取 {}", "Cannot read {}", path.display()))?;
    buf.truncate(n);
    Ok(buf)
}

/// 磁盘文件是不是正好在游戏根目录里（只有它们的 message.dat / params.dat 能“改了回编”）。
fn in_root(game: &ParamsGame, loc: &Loc) -> bool {
    matches!(loc, Loc::Path(p) if p.parent() == Some(game.root.as_path()))
}

/// 封包成员在封包里的存法（LINK 条目 flags，见 [`crate::link`]）：(像素加密, 压缩)。不是封包成员的都是空。
/// 像素加密只对图生效（flag 4，引擎 446590 只对 BMP / AP / AN / PL 的像素区异或，别的原样），`image` 说是不是图。
fn storage(loc: &Loc, image: bool) -> (String, String) {
    let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>() else { return (String::new(), String::new()) };
    let Some(e) = arc.archive.entries.get(*index) else { return (String::new(), String::new()) };
    let v = arc.archive.version;
    let crypt = if image && e.is_keyed(v) { tr!("像素异或（params.dat 的封包密钥）", "pixel XOR (archive key in params.dat)") } else { "" };
    let compress = if e.is_lzss(v) {
        tr!("LZSS（4 KB 环形窗口）", "LZSS (4 KB ring window)")
    } else if e.is_bmr(v) {
        tr!("BMR（Huffman → 逆 MTF → 逆 BWT）", "BMR (Huffman → inverse MTF → inverse BWT)")
    } else {
        ""
    };
    (crypt.to_owned(), compress.to_owned())
}

/// 声音的附加项：采样率、声道、时长。
fn audio_extra(a: &vnab_core::browse::Audio) -> Vec<String> {
    let secs = a.seconds();
    vec![format!("{} Hz", a.rate), vnab_core::log::items(a.channels.len(), "声道", "channels"), format!("{}:{:04.1}", (secs / 60.0) as u32, secs % 60.0)]
}

/// 读工作稿文本（不存在时为 None，其它 IO 或编码错误照常报出；自动去掉 UTF-8 BOM）。
fn wk_text(path: &Path) -> Result<Option<String>> {
    let Some(raw) = crate::cmd::game::read_if_exists(path)? else { return Ok(None) };
    let mut s = String::from_utf8(raw).with_context(|| trf!("{} 不是 UTF-8 文本", "{} is not UTF-8 text", path.display()))?;
    if s.starts_with('\u{FEFF}') {
        s.drain(..'\u{FEFF}'.len_utf8());
    }
    Ok(Some(s))
}

/// 预览属性：显示的是工作稿而非由原二进制重生成的文本。
fn wk_note(work: &Path, saved: &Path) -> String {
    vnab_core::browse::prop(tr!("显示", "Shown"), trf!("工作稿（{}）", "working copy ({})", vnab_core::log::path(saved, &[work])))
}

/// 是否位于工作目录内（工作目录下的生成产物不映射到可编辑工作稿，避免反向覆盖）。
fn under_work(game: &ParamsGame, loc: &Loc) -> bool {
    match loc {
        Loc::Path(p) => p.starts_with(&game.work),
        Loc::Engine(_) => loc.engine::<ArcLoc>().is_some_and(|a| a.arc().path.starts_with(&game.work)),
    }
}

pub fn load(game: &ParamsGame, loc: &Loc, opts: &Opts, task: &Task) -> Result<Content> {
    use vnab_core::browse::info_line;
    task.check()?;
    let name = loc.file_name();
    let lower = name.to_lowercase();
    // 磁盘上的影片直接按文件流式播放（按文件头魔数识别，不把整部视频读进内存）。
    if let Loc::Path(p) = loc
        && is_video_magic(&read_disk_head(p, 4096)?)
    {
        let sz = std::fs::metadata(p).with_context(|| trf!("无法读取 {}", "Cannot read {}", p.display()))?.len();
        let (info, body, inspect) = video_body_inspect(MovieSource::File(p.clone()), sz);
        return Ok(Content {
            key: loc.cache_key(),
            name,
            bytes: Arc::new(Vec::new()),
            info,
            notes: Vec::new(),
            body,
            edit: None,
            merged: None,
            diff: None,
            inspect: inspect.map(Box::new),
        });
    }
    // 封包内未压缩未加密的影片（flags == 0）直接按字节区间流式播放，避免整部视频拷贝进内存。
    if let Some(ArcLoc::Entry { arc, index }) = loc.engine::<ArcLoc>()
        && let Some(e) = arc.archive.entries.get(*index)
        && arc.payload_head(*index, 4096).is_some_and(is_video_magic)
    {
        let len = e.len as u64;
        let (info, body, inspect) = video_body_inspect(MovieSource::Range { path: arc.path.clone(), offset: e.offset as u64, len }, len);
        return Ok(Content {
            key: loc.cache_key(),
            name,
            bytes: Arc::new(Vec::new()),
            info,
            notes: Vec::new(),
            body,
            edit: None,
            merged: None,
            diff: None,
            inspect: inspect.map(Box::new),
        });
    }
    // pic\new 里已有转回的汉化图时直接解码展示，避免先对封包里的原图执行 BMR / LZSS 解压与解密。
    if let Some(new) = localized(game, loc)? {
        let (info, mut notes, body, merged, inspect) = image(game, loc, &new, task)?;
        notes.insert(0, vnab_core::workplace::localized_note());
        return Ok(Content { key: loc.cache_key(), name, bytes: Arc::new(new), info, notes, body, edit: None, merged, diff: None, inspect });
    }
    let bytes = Arc::new(loc.read()?);
    let b = bytes.as_slice();
    let mk = |info: String, body: Body| Content {
        key: loc.cache_key(),
        name: name.clone(),
        bytes: bytes.clone(),
        info,
        notes: Vec::new(),
        body,
        edit: None,
        merged: None,
        diff: None,
        inspect: None,
    };
    let sz = Some(b.len() as u64);
    let (_, compress) = storage(loc, false);

    if b.starts_with(b"OggS") && vnab_core::media::is_ogg_video(b) {
        let (info, body, inspect) = video_body_inspect(MovieSource::Bytes(bytes.clone()), b.len() as u64);
        let mut notes = Vec::new();
        if !compress.is_empty() {
            notes.push(prop(tr!("封包压缩", "Archive compression"), &compress));
        }
        return Ok(Content { notes, inspect: inspect.map(Box::new), ..mk(info, body) });
    }
    if b.starts_with(b"OggS") {
        let (a, format, inspect) = vnab_core::media::decode_audio_inspect(b)?;
        let info = info_line(&format, "", "", &compress, sz, &audio_extra(&a));
        return Ok(Content { inspect: inspect.filter(|r| !r.is_empty()).map(Box::new), ..mk(info, Body::Audio(Arc::new(a))) });
    }
    if b.starts_with(b"RIFF") && b.get(8..12) == Some(b"WAVE") {
        let (a, format, inspect) = vnab_core::media::decode_audio_inspect(b)?;
        let info = info_line(&format!("WAV {format}"), "", "", &compress, sz, &audio_extra(&a));
        return Ok(Content { inspect: inspect.filter(|r| !r.is_empty()).map(Box::new), ..mk(info, Body::Audio(Arc::new(a))) });
    }
    if pic::Kind::detect(b).is_some() {
        return image(game, loc, b, task).map(|(info, notes, body, merged, inspect)| Content { notes, merged, inspect, ..mk(info, body) });
    }
    if is_video_magic(b) {
        let (info, body, inspect) = video_body_inspect(MovieSource::Bytes(bytes.clone()), b.len() as u64);
        let mut notes = Vec::new();
        if !compress.is_empty() {
            notes.push(prop(tr!("封包压缩", "Archive compression"), &compress));
        }
        return Ok(Content { notes, inspect: inspect.map(Box::new), ..mk(info, body) });
    }
    if b.starts_with(b"[SCR-Ver5") {
        let edit = if under_work(game, loc) {
            None
        } else {
            let saved = crate::cmd::scr::wk_dir(&game.work).join(crate::cmd::scr::txt_name(&name));
            edit_for(game, format!("{}{name}", edit::SCRIPT), saved)
        };
        let header = crate::scr::HEADERS.iter().find(|h| b.starts_with(h.as_bytes())).copied().unwrap_or("[SCR-Ver5]");
        let format = trf!("脚本 {header}", "Script {header}");
        if let Some(e) = &edit
            && let Some(wk) = wk_text(&e.saved)?
        {
            let rows = script_rows(&wk, &[]);
            let enc = wk.lines().find_map(|l| l.trim().strip_prefix(".encoding ").map(|s| s.split(';').next().unwrap_or("").trim())).unwrap_or_default();
            let info = info_line(&format, enc, "", &compress, sz, &[]);
            let table = Table::new(TableKind::Script, rows);
            let note = wk_note(&game.work, &e.saved);
            return Ok(Content { edit, notes: vec![note], ..mk(info, Body::text(lines(&wk), Some(table))) });
        }
        let (text, offsets, bad, cp) = {
            let mut g = game.ctx();
            crate::cmd::scr::preview(&mut g, &name, b, opts.read, None)?
        };
        let table = Table::new(TableKind::Script, script_rows(&text, &offsets));
        let info = info_line(&format, cp.name(), "", &compress, sz, &[vnab_core::log::items(offsets.len(), "条指令", "instructions")]);
        return Ok(Content { edit, notes: bad_note(bad, cp, Back::SameEncoding), ..mk(info, Body::text(lines(&text), Some(table))) });
    }
    if b.starts_with(b"[SCR-MESSAGE]") {
        let root_msg = in_root(game, loc);
        let (msg, cfg, cp) = if root_msg {
            let mut g = game.ctx();
            let cfg = g.config()?;
            let msg = match g.message()? {
                Some(m) => m,
                None => Arc::new(crate::msg::MessageFile::parse(b)?),
            };
            let cp = match opts.read {
                Some(c) => c,
                None => match g.text_cp(None)? {
                    Some(c) => c,
                    None => msg.probe(Some(game.params()?.as_ref()), &cfg.placeholders)?,
                },
            };
            (msg, cfg, cp)
        } else {
            let msg = Arc::new(crate::msg::MessageFile::parse(b)?);
            let cfg = game.ctx().config()?;
            let cp = match opts.read {
                Some(c) => c,
                None => msg.probe(Some(game.params()?.as_ref()), &cfg.placeholders)?,
            };
            (msg, cfg, cp)
        };
        let format = format!("[SCR-MESSAGE]ver{}", String::from_utf8_lossy(&msg.version));
        // ver4：文件头的加密标志 + 一个字节的密钥，名字、选项、正文逐字节异或（见 `msg` 模块）。
        let crypt = msg.xor().map_or(String::new(), |k| trf!("逐字节异或 0x{k:02X}（密钥在文件头）", "byte XOR 0x{k:02X} (key in the header)"));
        let extra = [
            vnab_core::log::items(msg.names.len(), "个名字", "names"),
            vnab_core::log::items(msg.choices.len(), "个选项", "choices"),
            vnab_core::log::items(msg.bodies.len(), "条正文", "lines"),
        ];
        let info = info_line(&format, cp.name(), &crypt, &compress, sz, &extra);
        let edit = if root_msg { edit_for(game, edit::MESSAGE.to_owned(), Text::Msg.wk().under(&game.work).join(crate::cmd::msg::MESSAGE_TXT)) } else { None };
        let mut notes = bad_note(msg.undecodable(cp), cp, Back::Refused);
        let text = if let Some(e) = &edit
            && let Some(wk) = wk_text(&e.saved)?
        {
            notes.insert(0, wk_note(&game.work, &e.saved));
            wk
        } else {
            let mut texts = crate::msg::textfmt::Texts::decode(&msg, cp, &cfg.placeholders);
            let mut report = crate::msg::workflow::Report::default();
            // 与 msg export / msg import 保持同一套分支交换逻辑，避免预览与“保存并回编”槽位错位。
            crate::msg::workflow::adjust_branches(&mut texts, &msg, &cfg, &mut report)?;
            crate::msg::textfmt::export(&msg, &texts)
        };
        let lines = lines(&text);
        let table = Table::new(TableKind::Message, message_rows(&lines));
        return Ok(Content { edit, notes, ..mk(info, Body::text(lines, Some(table))) });
    }
    if b.starts_with(b"[SCR-PARAMS]") {
        let root_params = in_root(game, loc);
        let edit =
            if root_params { edit_for(game, edit::PARAMS.to_owned(), Text::Data.wk().under(&game.work).join(crate::cmd::params::PARAMS_TOML)) } else { None };
        let (header, version) = crate::params::header_version(b)?;
        if let Some(e) = &edit
            && let Some(wk) = wk_text(&e.saved)?
        {
            let enc = if version.legacy() {
                match opts.read {
                    Some(c) => c.name(),
                    None => crate::params::probe_text(b)?.unwrap_or(crate::text::ENGINE).name(),
                }
            } else {
                "UTF-16LE"
            };
            let info = info_line(&header, enc, "", &compress, sz, &[]);
            let note = wk_note(&game.work, &e.saved);
            let (body, err) = kv_body(&wk, '#');
            let mut notes = vec![note];
            if let Some(e) = err {
                notes.push(e);
            }
            return Ok(Content { edit, notes, ..mk(info, body) });
        }
        let text_cp = if !version.legacy() {
            opts.read.unwrap_or(crate::text::ENGINE)
        } else {
            match opts.read {
                Some(c) => c,
                None => crate::params::probe_text(b)?.unwrap_or(crate::text::ENGINE),
            }
        };
        let cp = crate::params::LegacyCp { text: text_cp, names: text_cp };
        let (p, bad) = if root_params && !version.legacy() {
            (game.params()?, 0)
        } else {
            let (p, bad) = crate::params::read_with_bad(b, cp)?;
            (Arc::new(p), bad)
        };
        let enc = if version.legacy() { text_cp.name() } else { "UTF-16LE" };
        let info = info_line(&p.header, enc, "", &compress, sz, &[]);
        let text = crate::params::toml_io::to_toml_cp(&p, "params.key.bin", Some(cp))?;
        let notes = bad_note(bad, text_cp, Back::SameEncoding);
        let (body, err) = kv_body(&text, '#');
        let mut notes = notes;
        if let Some(e) = err {
            notes.push(e);
        }
        return Ok(Content { edit, notes, ..mk(info, body) });
    }
    let save_kind = crate::cmd::save::save_kind(&lower);
    if let Some(kind) = save_kind {
        let edit = match loc {
            Loc::Path(p) if !p.starts_with(&game.work) => {
                let folder = p.parent().and_then(|d| d.file_name()).map_or_else(|| "save".to_owned(), |n| n.to_string_lossy().into_owned());
                let stem = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s);
                edit_for(game, format!("{}{folder}|{name}", edit::SAVE), Text::Save.wk().under(&game.work).join(&folder).join(format!("{stem}.toml")))
            }
            _ => None,
        };
        let format = trf!("存档数据（{kind}）", "Save data ({kind})");
        if let Some(e) = &edit
            && let Some(wk) = wk_text(&e.saved)?
        {
            let mut notes = vec![wk_note(&game.work, &e.saved)];
            let enc = match crate::save::Doc::parse(&wk).and_then(|d| d.opt_string("encoding").map(|s| s.map(str::to_owned))) {
                Ok(Some(v)) => v,
                Ok(None) => String::new(),
                Err(err) => {
                    notes.push(prop(tr!("工作稿解析错误", "Working copy parse error"), format!("{err:#}")));
                    String::new()
                }
            };
            let (body, err) = kv_body(&wk, '#');
            if let Some(e) = err {
                notes.push(e);
            }
            return Ok(Content { edit, notes, ..mk(info_line(&format, &enc, "", "", sz, &[]), body) });
        }
        let save = {
            let mut g = game.ctx();
            crate::cmd::save::preview(&mut g, &name, b, opts.read)
        };
        if let Some(r) = save {
            let (text, bad, cp) = r?;
            let notes = bad_note(bad, cp, Back::SameEncoding);
            let (body, err) = kv_body(&text, '#');
            let mut notes = notes;
            if let Some(e) = err {
                notes.push(e);
            }
            return Ok(Content { edit, notes, ..mk(info_line(&format, cp.name(), "", "", sz, &[]), body) });
        }
    }
    let ours = matches!(loc, Loc::Path(p) if p.starts_with(&game.work));
    if let Some((text, e, bad)) = as_text(b, &name, ours, opts.read) {
        // 游戏目录（及封包）里的文件只读；工作目录或别处的 UTF-8 文本可以原地保存。
        let edit = match loc {
            Loc::Path(p) if (!p.starts_with(&game.root) || p.starts_with(&game.work)) && e == Codepage::Utf8.name() && bad == 0 => {
                edit_for(game, edit::FILE.to_owned(), p.clone())
            }
            _ => None,
        };
        let mut notes = if bad == 0 {
            Vec::new()
        } else {
            let n = vnab_core::log::count(bad);
            vec![tr!(
                format!("{n} 处字节不是 {e}，写成了 {{\\xHH}} — 在设置里指定读取编码"),
                format!(
                    "{n} {} {} not {e} and {} written as {{\\xHH}} — set the input encoding",
                    noun(bad, "bytes"),
                    verb(bad, "is", "are"),
                    verb(bad, "was", "were")
                )
            )]
        };
        let body = if lower.ends_with(".toml") {
            let (body, err) = kv_body(&text, '#');
            if let Some(err) = err {
                notes.push(err);
            }
            body
        } else if lower.ends_with(".ini") || lower.ends_with(".cfg") {
            kv_body(&text, ';').0
        } else {
            Body::text(lines(&text), None)
        };
        return Ok(Content { edit, notes, ..mk(info_line(tr!("文本", "Text"), e, "", &compress, sz, &[]), body) });
    }
    let info = info_line(tr!("二进制", "Binary"), "", "", &compress, sz, &[tr!("显示前 64 KB 的十六进制", "hex of the first 64 KB").to_owned()]);
    Ok(mk(info, Body::text(hex_dump(&b[..b.len().min(64 << 10)]), None)))
}

/// 解不出的字节的说明（没有就不写）。
fn bad_note(count: usize, cp: Codepage, back: Back) -> Vec<String> {
    if count == 0 { Vec::new() } else { vec![crate::text::undecodable_note(count, cp, back, tr!("设置里的读取编码", "the input encoding setting"))] }
}

/// (信息行, 说明, 内容, 拼合差分的整图, 检视报告)。
type ImagePreview = (String, Vec<String>, Body, Option<Box<Merged>>, Option<Box<InspectReport>>);

/// 图片（BMP / AP 系 / AN / PL）的预览：(信息行, 说明, 内容, 拼合差分的整图 `Content::merged`, 检视报告 `Content::inspect`)。
fn image(game: &ParamsGame, loc: &Loc, b: &[u8], task: &Task) -> Result<ImagePreview> {
    let d = pic::decode(b)?;
    task.check()?;
    let mut notes = Vec::new();
    // 展示解码器已解析的原点偏移与引擎说明（如 32 位 BMP 忽略第 4 字节告警）。
    if d.info.x != 0 || d.info.y != 0 {
        notes.push(prop(tr!("原点偏移", "Origin offset"), format!("({}, {})", d.info.x, d.info.y)));
    }
    if !d.info.note.is_empty() {
        notes.push(d.info.note.clone());
    }
    // 程序读不了、跑不通：照样列出各帧，把原因写出来。
    let mut tried = |r: Result<Option<(Timeline, String)>>| {
        r.unwrap_or_else(|e| {
            notes.push(trf!("播放程序执行失败 — {e:#}", "the animation program does not run — {e:#}"));
            None
        })
    };
    let mut parsed_program: Option<pic::program::Program> = None;
    let own = tried(pic::program::parse(b).and_then(|p| {
        let Some(p) = p else { return Ok(None) };
        let tl = p.timeline()?;
        parsed_program = Some(p);
        Ok(Some((tl, String::new())))
    }))
    .filter(|(t, _)| !t.steps.is_empty());
    // PLT 自己没有播放程序：用 params.dat 里和它写在同一个 Pattern 项的 .anm（仅对 PLT 查配对表）。
    let (timeline, borrowed) = match own {
        Some((t, _)) => (Some(t), None),
        None if d.kind == pic::Kind::Plt => match tried(paired_program(game, loc)) {
            Some((t, from)) => (Some(t), Some(from)),
            None => (None, None),
        },
        None => (None, None),
    };
    // 压缩：封包条目的（LZSS / BMR），再加各帧在文件里的存法（差分 RLE、差分 Huffman、块变换、帧内 BMR / LZSS），不重复。
    let (crypt, entry) = storage(loc, true);
    let mut compress: Vec<String> = Vec::new();
    for s in std::iter::once(entry).chain(d.info.frames.iter().map(|f| f.storage.clone())) {
        if !s.is_empty() && !compress.contains(&s) {
            compress.push(s);
        }
    }
    let mut extra = vec![format!("{}×{}", d.info.width, d.info.height)];
    if d.info.channels > 0 {
        extra.push(trf!("{} 通道", "{} ch", d.info.channels));
    }
    if d.info.x != 0 || d.info.y != 0 {
        extra.push(format!("({}, {})", d.info.x, d.info.y));
    }
    if d.frames.len() > 1 {
        extra.push(vnab_core::log::items(d.frames.len(), "帧", "frames"));
    }
    if let Some(t) = &timeline {
        let secs = t.total_ticks() as f32 / pic::program::TICKS_PER_SECOND;
        let mode = if t.loop_from < t.steps.len() { tr!("循环", "loops") } else { tr!("播完停住", "plays once") };
        let from = borrowed.as_deref().map_or(String::new(), |f| trf!(" — 命令借用 {f}", " — program borrowed from {f}"));
        let steps = vnab_core::log::items(t.steps.len(), "步", "steps");
        notes.push(trf!("动画命令 {steps}，{secs:.2} 秒，{mode}{from}", "animation program: {steps}, {secs:.2} s, {mode}{from}"));
    } else if d.info.format.starts_with("PL") && d.frames.len() > 1 {
        notes.push(
            tr!("params.dat 里没有写明它的播放程序 .anm，只列出各帧", "params.dat names no .anm program for it; frames are listed without playing").to_owned(),
        );
    }
    if let Some(n) = timeline.as_ref().map(Timeline::slots).filter(|&n| n > 1) {
        notes.push(tr!(format!("程序用到 {n} 个槽位 — 预览只放槽位 0"), format!("the program uses {n} {} — the preview plays slot 0 only", noun(n, "slots"))));
    }
    if d.frames.is_empty() {
        extra = vec![tr!("没有图片（只有命令表）", "no images (program only)").to_owned()];
    }
    let compress = compress.join(tr!("，", ", "));
    // 拼合差分（`Content::merged`）：差分图层叠上它所在图层组的其余各层的整图。显示哪个由宿主按全局设置定。
    let merged = if d.frames.is_empty() {
        None
    } else {
        match fill_diff(game, loc, &d, parsed_program) {
            Ok(Some((filled, note))) => {
                let (w, h) = filled.frames.first().map_or((0, 0), |f| (f.width, f.height));
                let mut extra = extra.clone();
                extra.push(trf!("拼合后 {w}×{h}", "merged {w}×{h}"));
                let mut notes = notes.clone();
                notes.push(note);
                let info = vnab_core::browse::info_line(&d.info.format, "", &crypt, &compress, Some(b.len() as u64), &extra);
                Some(Box::new(Merged { info, notes, body: rendered_body(&filled)? }))
            }
            Ok(None) => None,
            Err(e) => {
                notes.push(trf!("拼合差分失败 — {e:#}", "Diff merge failed — {e:#}"));
                None
            }
        }
    };
    let mut inspect = pic::inspect(&loc.file_name(), b, &d);
    if let Some(ref from) = borrowed {
        let mut psec = vnab_core::inspect::MetaSection::new("program", tr!("动画播放程序", "Animation Program"));
        psec.push(tr!("借用程序", "Borrowed program"), from);
        inspect.push_section(psec);
    }
    let inspect = (!inspect.is_empty()).then(|| Box::new(inspect));
    let info = vnab_core::browse::info_line(&d.info.format, "", &crypt, &compress, Some(b.len() as u64), &extra);
    let body = body_of(&d.frames, timeline.as_ref())?;
    Ok((info, notes, body, merged, inspect))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_comment_goes_to_comment_column() {
        let text = ".layers\nG2:\n    set=395 layer=0 x=0 y=0 flags=0  ; bgd:\\BG鬼乃崎海岸夕\n    ; 原文\n    music 'a;b' #3 ; 注\n";
        let rows = script_rows(text, &[0x10]);
        assert_eq!(rows[1].args, "layer=0 x=0 y=0 flags=0");
        assert_eq!(rows[1].comment, "bgd:\\BG鬼乃崎海岸夕");
        assert_eq!(rows[1].label, "G2");
        assert_eq!(rows[2].args, "'a;b' #3");
        assert_eq!(rows[2].comment, "原文　注");
    }

    fn tl(steps: &[(i32, u32)], loop_from: usize) -> Timeline {
        Timeline { steps: steps.iter().map(|&(i, ticks)| pic::program::Step { slots: vec![i], ticks }).collect(), loop_from }
    }

    fn pairs(a: &Animation) -> Vec<(Option<usize>, u32)> {
        a.steps.iter().map(|s| (s.frame, s.ticks)).collect()
    }

    /// 每步一项：图号 −1 和越界的步是隐藏步（不跳过，时长照算）；时钟每秒 30 拍；播完停住的不循环（loop_from 为 0）。
    #[test]
    fn animation_keeps_hidden_steps() {
        let a = animation_of(&tl(&[(0, 3), (-1, 6), (5, 3), (1, 30), (1, 0)], 5), 2);
        assert_eq!(pairs(&a), [(Some(0), 3), (None, 6), (None, 3), (Some(1), 30), (Some(1), 0)]);
        assert!(!a.looping && a.loop_from == 0);
        assert!((a.ticks_per_second - 30.0).abs() < f64::EPSILON);
    }

    /// 循环：从头循环的 loop_from = 0；循环点在中间的照搬（前面的步只放一次作为引子）。
    #[test]
    fn animation_looping() {
        let a = animation_of(&tl(&[(0, 10), (1, 5)], 0), 2);
        assert!(a.looping && a.loop_from == 0);
        assert_eq!(pairs(&a), [(Some(0), 10), (Some(1), 5)]);
        let a = animation_of(&tl(&[(2, 2), (1, 5), (0, 10)], 1), 3);
        assert!(a.looping && a.loop_from == 1);
        assert_eq!(pairs(&a), [(Some(2), 2), (Some(1), 5), (Some(0), 10)]);
        // 真实的命令表：AN20 循环程序（显示 0 等 10、显示 1 等 5）。
        let mut b = b"AN20".to_vec();
        b.extend(4u16.to_le_bytes());
        b.extend([1, 0]);
        for (k, args) in [(1u8, &[0i32, 0][..]), (2, &[10]), (1, &[0, 1]), (2, &[5])] {
            b.push(k);
            for a in args {
                b.extend(a.to_le_bytes());
            }
        }
        b.extend(0u16.to_le_bytes());
        let t = pic::program::parse(&b).unwrap().unwrap().timeline().unwrap();
        let a = animation_of(&t, 2);
        assert!(a.looping && a.loop_from == t.loop_from && a.loop_from < a.steps.len());
    }

    /// 有程序的成 Animation（帧不带时长）；没有程序的多帧图只列出各帧，不编时长。
    #[test]
    fn body_by_program() {
        let f = pic::Frame::new(1, 1, 4);
        let body = body_of(&[f.clone(), f.clone()], Some(&tl(&[(0, 3), (1, 3)], 0))).unwrap();
        assert!(matches!(&body, Body::Animation { frames, anim } if frames.len() == 2 && frames.iter().all(|f| f.delay_ms == 0) && anim.looping));
        let body = body_of(&[f.clone(), f], None).unwrap();
        assert!(matches!(&body, Body::Image(frames) if frames.len() == 2 && frames.iter().all(|f| f.delay_ms == 0)));
    }

    /// 文本只看扩展名和文件自己的 BOM，不按“像不像”认；编码不猜，解不出的字节数得出来。
    #[test]
    fn text_by_extension() {
        let sjis = b"\x82\xa0";
        assert_eq!(as_text(sjis, "a.txt", false, None), Some(("あ".to_owned(), "cp932", 0)));
        assert_eq!(as_text(sjis, "a.dat", false, None), None);
        assert_eq!(as_text(b"abc", "readme", false, None), None);
        assert_eq!(as_text(b"a\0b", "a.txt", false, None), None);
        assert_eq!(as_text("你".as_bytes(), "a.txt", true, None).unwrap().1, "utf-8");
        assert_eq!(as_text(b"\xEF\xBB\xBFx", "a.txt", false, None).unwrap().1, "utf-8");
        assert!(as_text(b"\x81\x0a", "a.txt", false, None).unwrap().2 > 0);
        assert_eq!(as_text(b"\xc4\xe3", "a.txt", false, Some(Codepage::Gbk)).unwrap().0, "你");
    }
}
