//! 移植数据包导出（`vnab-port` v2）。
//!
//! 顺序：读全部脚本（脚本封包的成员，脚本目录里同名的散文件是成员的 update）→ 全部转成 IR → 场景（[`crate::port_scene`]：IR 映射成核心事件，
//! 文字按 [`crate::port_text`] 换成规范的写法）→ 资源（图片无损 PNG，声音、影片原样）→ 角色（说话人）、台词、变量 → `ir/` → `ext/eagls/`。
//! 单个资源、脚本失败记进 `task` 继续，最后汇总（命令返回失败）。图库、影片配音是只供浏览的推算，不进移植包。

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::ir;
use vnab_core::port::{self as port, Character, PortOptions, PortWriter, Resource, Variable};

use crate::browse::content::{Kind as FileKind, detect_head};
use crate::classes::Class;
use crate::game::{Game, ext_of, file_name};
use crate::images;
use crate::ini::Category;
use crate::movies::stem_of;
use crate::png;
use crate::port_scene::{Collected, Ctx, Globals, Target, table_labels};
use crate::port_text::{Form, Markup};
use crate::script::Script;
use crate::text::Codepage;

/// 一个脚本（场景）。
pub(crate) struct Source {
    /// 场景名：成员名去扩展名。
    pub(crate) scene: String,
    /// 原始出处：`封包相对路径/成员名`，或散文件的相对路径。
    pub(crate) origin: String,
    /// 成员名（引擎按它找脚本，不分大小写）。
    pub(crate) member: String,
    pub(crate) script: Script,
}

/// 资源表的一项（还没写出）。
struct Asset {
    namespace: String,
    file: String,
    origin: String,
    data: Data,
}

enum Data {
    /// 原样的文件：声音封包的成员或散文件。
    Member(usize),
    File(PathBuf),
}

/// 读全部脚本：脚本封包（`EAGLS.INI` 的 `ScriptClassName`）的成员，再加上脚本目录（`HD_ScriptFolderName`）里的散文件——
/// 引擎装载脚本时先找散文件（逆向笔记 A8），所以同名的散文件是成员的 update，用散文件。解析不了的记进 `task`。
pub(crate) fn scripts(g: &Game, task: &Task) -> Result<Vec<Source>> {
    let mut out: Vec<Source> = Vec::new();
    if let Some(idx) = g.archive_of(Category::Script) {
        let arc = g.open_archive(&idx)?;
        let rel = idx.strip_prefix(&g.root).unwrap_or(&idx).to_string_lossy().replace('\\', "/");
        let parsed: Vec<Result<Option<Source>>> = arc
            .index
            .entries
            .par_iter()
            .enumerate()
            .map(|(i, e)| {
                task.check()?;
                let origin = format!("{rel}/{}", e.name);
                let parsed = task.each(&origin, || Script::parse(arc.read(i)?, &g.keys.data))?;
                Ok(parsed.map(|s| {
                    let scene = e.name.rsplit_once('.').map_or(e.name.as_str(), |(s, _)| s).to_owned();
                    Source { scene, origin, member: e.name.clone(), script: s }
                }))
            })
            .collect();
        for item in parsed {
            if let Some(s) = item? {
                out.push(s);
            }
        }
    }
    if let Some(dir) = g.loose_dir(Category::Script).filter(|d| d.is_dir()) {
        let mut loose = Vec::new();
        for e in std::fs::read_dir(&dir).with_context(|| dir.display().to_string())? {
            let p = e.with_context(|| dir.display().to_string())?.path();
            // 脚本目录里的 `.idx` / `.pak` 是脚本封包本身，引擎不会把它们当脚本装载。
            if p.is_file() && !matches!(ext_of(&file_name(&p)).as_str(), "idx" | "pak") {
                loose.push(p);
            }
        }
        loose.sort();
        let parsed_loose: Vec<Result<Option<(String, String, Script)>>> = loose
            .par_iter()
            .map(|p| {
                task.check()?;
                let name = file_name(p);
                let rel = p.strip_prefix(&g.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
                let parsed = task.each(&rel, || Script::parse(&crate::fsx::read(p)?, &g.keys.data))?;
                Ok(parsed.map(|s| (name, rel, s)))
            })
            .collect();
        for item in parsed_loose {
            let Some((name, rel, s)) = item? else { continue };
            match out.iter_mut().find(|o| o.member.eq_ignore_ascii_case(&name)) {
                Some(o) => {
                    o.origin = rel;
                    o.script = s;
                }
                None => {
                    let scene = name.rsplit_once('.').map_or(name.as_str(), |(s, _)| s).to_owned();
                    out.push(Source { scene, origin: rel, member: name, script: s });
                }
            }
        }
    }
    Ok(out)
}

/// 散文件：游戏目录和下面两层（不进工作目录、以点开头的、存档目录）。目录读不了报错。
pub(crate) fn loose_files(root: &Path, work: &Path) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, work: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<()> {
        let mut items = Vec::new();
        for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
            items.push(e.with_context(|| dir.display().to_string())?.path());
        }
        items.sort();
        for p in items {
            let name = file_name(&p);
            if p.starts_with(work) || name.starts_with('.') || name.eq_ignore_ascii_case("Save") {
                continue;
            }
            if p.is_dir() {
                if depth < 2 {
                    walk(&p, work, depth + 1, out)?;
                }
            } else if !matches!(ext_of(&name).as_str(), "idx" | "pak") {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(root, work, 0, &mut out)?;
    Ok(out)
}

/// 开头最多 64 KB。读不了报错。
pub(crate) fn head_of(path: &Path) -> Result<Vec<u8>> {
    use std::io::Read;
    let mut buf = vec![0; 64 << 10];
    let n = std::fs::File::open(path).and_then(|mut f| f.read(&mut buf)).with_context(|| path.display().to_string())?;
    buf.truncate(n);
    Ok(buf)
}

/// 声音和影片：名字（小写，去扩展名）→ 资源。声音按引擎的顺序（逆向笔记 F6）：声音目录里的散 wav、声音封包的 wav、
/// 散 ogg、封包的 ogg；影片只从影片目录（`Movie\`，F7）读，按文件头认是影片的才算。
#[derive(Default)]
struct Media {
    sounds: BTreeMap<String, (u8, Asset)>,
    movies: BTreeMap<String, Asset>,
}

fn media(g: &Game, arc: Option<&crate::pak::Archive>) -> Result<Media> {
    let mut m = Media::default();
    let put = |m: &mut Media, key: String, rank: u8, a: Asset| match m.sounds.get(&key) {
        Some((old, _)) if *old <= rank => {}
        _ => {
            m.sounds.insert(key, (rank, a));
        }
    };
    let list = |dir: &Path| -> Result<Vec<PathBuf>> {
        let mut out = Vec::new();
        if dir.is_dir() {
            for e in std::fs::read_dir(dir).with_context(|| dir.display().to_string())? {
                let p = e.with_context(|| dir.display().to_string())?.path();
                if p.is_file() {
                    out.push(p);
                }
            }
        }
        out.sort();
        Ok(out)
    };
    let rel = |p: &Path| p.strip_prefix(&g.root).unwrap_or(p).to_string_lossy().replace('\\', "/");
    if let Some(dir) = g.loose_dir(Category::Wave) {
        for p in list(&dir)? {
            let name = file_name(&p);
            let rank = match ext_of(&name).as_str() {
                "wav" => 0,
                "ogg" => 2,
                _ => continue,
            };
            let a = Asset { namespace: file_name(&dir).to_lowercase(), file: name.clone(), origin: rel(&p), data: Data::File(p) };
            put(&mut m, stem_of(&name), rank, a);
        }
    }
    if let Some(arc) = arc {
        let ns = crate::game::stem(&arc.idx_path).to_lowercase();
        let r = rel(&arc.idx_path);
        for (i, e) in arc.index.entries.iter().enumerate() {
            let rank = match Class::of(Some(Category::Wave), &e.name) {
                Class::Wav => 1,
                Class::Ogg => 3,
                _ => continue,
            };
            let a = Asset { namespace: ns.clone(), file: e.name.clone(), origin: format!("{r}:{}", e.name), data: Data::Member(i) };
            put(&mut m, stem_of(&e.name), rank, a);
        }
    }
    for p in list(&g.root.join("Movie"))? {
        if detect_head(&head_of(&p)?) == FileKind::Video {
            let name = file_name(&p);
            // 引擎按脚本写的文件名原样打开（逆向笔记 F7），同名不同扩展名是两个影片。
            m.movies.insert(name.to_lowercase(), Asset { namespace: "movie".to_owned(), file: name, origin: rel(&p), data: Data::File(p) });
        }
    }
    Ok(m)
}

/// 声音、影片资源的 id：声音是 `目录或封包/名字`（同名的按引擎顺序只留一个）；影片按完整文件名（带扩展名，引擎按原名打开）。
fn asset_id(a: &Asset) -> String {
    if a.namespace == "movie" { port::logical(&format!("movie/{}", a.file.to_lowercase())) } else { res_id(&a.namespace, &a.file) }
}

fn res_id(namespace: &str, file: &str) -> String {
    let base = file.rsplit_once('.').map_or(file, |(s, _)| s);
    port::logical(&format!("{}/{base}", namespace.to_lowercase()))
}

/// 正文的读法：exe 的首字节表和正文写法（几个引擎 exe 不一样时取和编码相配的那个：0xA0 配 cp932、0xFE 配 gbk）。
fn reading(g: &Game, cp: Codepage) -> Result<(u8, Option<Form>)> {
    let exes = &g.profile.exes;
    let mut his: Vec<u8> = exes.iter().map(|e| e.lead_hi).collect();
    his.sort_unstable();
    his.dedup();
    let hi = match his.as_slice() {
        [one] => *one,
        _ => {
            let want = match cp {
                Codepage::Cp932 => 0xA0,
                Codepage::Gbk => 0xFE,
                _ => 0,
            };
            if !his.contains(&want) {
                let ranges = his.iter().map(|b| format!("0x{b:02X}")).collect::<Vec<_>>().join(", ");
                bail!(
                    "{}",
                    trf!(
                        "多个引擎 exe 的双字节首字节范围不一致（{ranges}），读取编码 {} 均不匹配：无法确定正文读取方式",
                        "the engine executables disagree on the lead-byte range ({ranges}) and the read encoding {} matches none: cannot tell how the text is read",
                        cp.name()
                    )
                );
            }
            want
        }
    };
    let forms: BTreeSet<Option<Form>> = exes.iter().filter(|e| e.lead_hi == hi).map(|e| e.text_form).collect();
    let form = match forms.into_iter().collect::<Vec<_>>().as_slice() {
        [one] => *one,
        _ => None,
    };
    Ok((hi, form))
}

/// 起始场景：引擎 exe 里写死的启动脚本（[`crate::exe::START_SCRIPT`]）。每个引擎 exe 都有这个名字、脚本里有这个成员才定得了；
/// 定不了用 `--entry`；给了又和游戏数据不一样报错。
fn entry(g: &Game, sources: &[Source], given: Option<&str>) -> Result<String> {
    let found = if g.profile.exes.iter().all(|e| e.has_start) {
        sources.iter().find(|s| s.member.eq_ignore_ascii_case(crate::exe::START_SCRIPT)).map(|s| s.scene.clone())
    } else {
        None
    };
    match (found, given) {
        (Some(f), Some(e)) if !f.eq_ignore_ascii_case(e) => bail!(
            "{}",
            trf!(
                "--entry {e} 和游戏数据不一致：引擎启动时装载 {}（场景 {f}）",
                "--entry {e} disagrees with the game data: the engine starts with {} (scene {f})",
                crate::exe::START_SCRIPT
            )
        ),
        (Some(f), _) => Ok(f),
        (None, Some(e)) => Ok(e.to_owned()),
        (None, None) => bail!(
            "{}",
            trf!(
                "定不了起始场景：引擎 exe 里没有启动脚本名 {0}，或脚本里没有 {0}；用 --entry 指定",
                "cannot tell the starting scene: the engine executable lacks the start script name {0} or there is no script {0}; pass --entry",
                crate::exe::START_SCRIPT
            )
        ),
    }
}

/// 源语言：读取编码是 cp932（原版引擎的编码，字体的字符集是 SHIFTJIS）时 `ja`，gbk（汉化补丁）时 `zh-Hans`；别的编码定不了，用 `--lang`。
/// 给了又和编码定的不一样报错。
fn language(cp: Codepage, given: Option<&str>) -> Result<String> {
    let found = match cp {
        Codepage::Cp932 => Some("ja"),
        Codepage::Gbk => Some("zh-Hans"),
        _ => None,
    };
    match (found, given) {
        (Some(f), Some(l)) if !f.eq_ignore_ascii_case(l) => {
            bail!(
                "{}",
                trf!("--lang {l} 和读取编码 {} 定的源语言 {f} 不一致", "--lang {l} disagrees with the source language {f} of the read encoding {}", cp.name())
            )
        }
        (Some(f), _) => Ok(f.to_owned()),
        (None, Some(l)) => Ok(l.to_owned()),
        (None, None) => {
            bail!("{}", trf!("读取编码 {} 定不了源语言：用 --lang 指定", "the read encoding {} does not tell the source language: pass --lang", cp.name()))
        }
    }
}

/// 导出移植数据包。`cp` 是脚本、文本的编码（命令行 / 设置的读取编码，没设是引擎的 cp932）。
pub fn export(g: &Game, out: &Path, options: &PortOptions, cp: Codepage, task: &Task) -> Result<String> {
    let mut w = PortWriter::new(out, "eagls", &file_name(&g.root), options.clone());
    task.stage(tr!("读脚本", "Reading scripts"), 0);
    let sources = scripts(g, task)?;
    let lang = language(cp, options.language.as_deref())?;
    let lang = lang.as_str();
    let (lead_hi, form) = reading(g, cp)?;
    let lead = move |b: u8| (0x81..=lead_hi).contains(&b) || (0xE0..=0xFC).contains(&b);
    let markup = Markup { cp, lead: &lead, form };

    // manifest：画面大小、标题来自 EAGLS.INI（引擎的读法和默认值，见 [`crate::ini`]）；引擎版本是索引的行格式和行数。
    let (sw, sh) = g.ini.screen()?;
    w.manifest.screen = port::Screen { width: sw, height: sh };
    w.manifest.source.title = g.ini.window_title(cp);
    w.manifest.source.engine_version = format!("{:?}-{}", g.shape.0, g.shape.1).to_lowercase();
    w.manifest.source.entry = entry(g, &sources, options.entry.as_deref())?;

    task.stage(tr!("声音与影片", "Sounds and movies"), 0);
    let wave = match g.archive_of(Category::Wave) {
        Some(p) => Some(g.open_archive(&p)?),
        None => None,
    };
    let mut media = media(g, wave.as_ref())?;
    let images = images::images(g, false)?;
    let sounds: HashMap<String, String> = media.sounds.iter().map(|(k, (_, a))| (k.clone(), res_id(&a.namespace, &a.file))).collect();
    let movies: HashMap<String, String> = media.movies.iter().map(|(k, a)| (k.clone(), asset_id(a))).collect();

    // 场景：先把全部脚本转成 IR（跳转目标、全游戏的字符串常数要看全部脚本），再逐个转换。
    task.stage(tr!("场景", "Scenes"), sources.len() as u64);
    let mut irs: Vec<(usize, ir::Script)> = Vec::new();
    for (k, src) in sources.iter().enumerate() {
        task.check()?;
        if let Some(s) = task.each(&src.origin, || src.script.to_ir_with(cp))? {
            irs.push((k, s));
        }
    }
    let mut targets: HashMap<String, Target> = HashMap::new();
    let mut globals = Globals::default();
    for (k, s) in &irs {
        let src = &sources[*k];
        let table = s.sections.first().map(|x| x.raw.as_slice()).unwrap_or_default();
        targets.insert(src.member.to_lowercase(), Target { scene: src.scene.clone(), labels: table_labels(table) });
        globals.add(s, &src.script.body, &lead);
    }
    globals.finish();
    let mut c = Collected::default();
    for (k, ir_script) in &irs {
        task.check()?;
        let src = &sources[*k];
        let ctx = Ctx {
            scene: &src.scene,
            member: &src.member,
            origin: &src.origin,
            body: &src.script.body,
            ir: ir_script,
            cp,
            markup: &markup,
            comma: g.profile.comma_speaker,
            targets: &targets,
            globals: &globals,
            sounds: &sounds,
            movies: &movies,
        };
        let Some(scene) = task.each(&src.origin, || ctx.convert(&mut c))? else { continue };
        task.each(&src.scene, || w.scene(&scene))?;
        task.advance(1);
    }
    for (id, e) in std::mem::take(&mut c.text_errors) {
        task.item_failed(id, &anyhow::anyhow!("{e}"))?;
    }

    // 资源 id 不能重复（不同目录、封包里同名的文件）。
    let mut ids: HashMap<String, String> = HashMap::new();
    let mut claim = |id: &str, origin: &str| -> Result<()> {
        if let Some(old) = ids.insert(id.to_owned(), origin.to_owned()) {
            bail!("{}", trf!("资源 id {id} 重复：{old} 和 {origin}", "duplicate resource id {id}: {old} and {origin}"));
        }
        Ok(())
    };

    // 图片：引擎找图的顺序里每个名字胜出的那一份，无损 PNG。不导出资源时只读文件头取宽高。
    let names = images.names();
    task.stage(tr!("图片", "Images"), names.len() as u64);
    for key in names {
        task.check()?;
        let Some((ns, file, loose)) = images.origin(&key) else { continue };
        let origin = images.location(&key).unwrap_or_default();
        let origin = if loose {
            Path::new(&origin).strip_prefix(&g.root).map_or(origin.clone(), |p| p.to_string_lossy().replace('\\', "/"))
        } else {
            origin.replacen('/', ":", 1)
        };
        let id = res_id(&ns, &file);
        task.each(&origin, || -> Result<()> {
            claim(&id, &origin)?;
            let (data, width, height) = if options.resources {
                let px = images.pixels(&key)?;
                (png::encode(&px.rgba, px.width, px.height)?, px.width, px.height)
            } else {
                let (w, h) = images.size_of(&key)?;
                (Vec::new(), w, h)
            };
            let res = Resource {
                id: id.clone(),
                path: format!("{id}.png"),
                kind: "image".into(),
                format: "png".into(),
                width: Some(width),
                height: Some(height),
                offset: Some([0, 0]),
                canvas: Some([width, height]),
                scale: Some(1),
                source: origin.clone(),
                ..Default::default()
            };
            w.resource(res, &data)
        })?;
        task.advance(1);
    }
    let raw_assets: Vec<(Asset, &str)> = std::mem::take(&mut media.sounds)
        .into_iter()
        .map(|(k, (_, a))| {
            let kind = c.sound_kinds.get(&k).copied().unwrap_or("unknown");
            (a, kind)
        })
        .chain(std::mem::take(&mut media.movies).into_values().map(|a| (a, "video")))
        .collect();
    task.stage(tr!("声音与影片", "Sounds and movies"), raw_assets.len() as u64);
    for (a, kind) in raw_assets {
        task.check()?;
        task.each(&a.origin, || -> Result<()> {
            let id = asset_id(&a);
            claim(&id, &a.origin)?;
            let data = match (&a.data, options.resources) {
                (_, false) => Vec::new(),
                (Data::File(p), true) => crate::fsx::read(p)?,
                (Data::Member(i), true) => wave.as_ref().context("wave")?.read(*i)?.to_vec(),
            };
            let ext = ext_of(&a.file);
            // 声音的种类：按脚本里的用法，没用到或几种用法的写 other（§4 没有 unknown）。
            let kind = if kind == "unknown" { "other" } else { kind };
            let res = Resource {
                id: id.clone(),
                path: if a.namespace == "movie" { id.clone() } else { format!("{id}.{ext}") },
                kind: kind.into(),
                format: ext,
                source: a.origin.clone(),
                ..Default::default()
            };
            w.resource(res, &data)
        })?;
        task.advance(1);
    }
    w.unresolved = std::mem::take(&mut c.unresolved);

    // 角色：脚本里出现过的说话人（id 是原名；名字按文字的写法，`:NameSuffix` 是 {player:1}）。立绘、部位没有引擎数据，不写。
    w.characters = c
        .speakers
        .iter()
        .map(|(id, name)| Character { id: id.clone(), names: BTreeMap::from([(lang.to_owned(), name.clone())]), ..Default::default() })
        .collect();
    w.lines = std::mem::take(&mut c.lines);
    *w.strings(lang) = std::mem::take(&mut c.strings);
    for (id, name) in &c.speakers {
        w.strings(lang).names.insert(id.clone(), name.clone());
    }
    // 玩家的姓、名（{player:0}、{player:1}）：脚本里只被赋成一个字面值的那个（游戏的默认名），不然是空的。
    let players: Vec<String> = (0..2).map(|k| globals.player(k).map(|b| crate::text::decode(b, cp)).unwrap_or_default()).collect();
    w.manifest.text = port::TextInfo { source_lang: lang.to_owned(), languages: vec![lang.to_owned()], player_names: players };

    // 变量：脚本里赋值、比较、声明、展开过的（id 是小写的名字，引擎的变量名不分大小写）。存档是玩家的数据（玩过才有、各人不同），不读。
    // `@`、`:` 是全局表（跨周目），`_` 是本周目（逆向笔记 §2.3）。
    w.variables = std::mem::take(&mut c.vars)
        .into_iter()
        .map(|(id, name)| Variable { scope: if id.starts_with(['@', ':']) { "system" } else { "game" }.into(), id, name, values: BTreeMap::new() })
        .collect();

    // 保真层。
    if options.ir {
        task.stage("IR", irs.len() as u64);
        for (k, ir_script) in &irs {
            task.check()?;
            let s = &sources[*k];
            task.each(&s.scene, || w.ir(&s.scene, ir_script))?;
            task.advance(1);
        }
    }

    // 阶段结束不另写结果行：宿主把返回的摘要写成合计行。
    task.end_quiet();
    ext(&w, g, &sources, cp, &c)?;
    let summary = w.finish(task)?;
    task.summary()?;
    Ok(summary)
}

/// `ext/eagls/`：引擎专有的数据。
fn ext(w: &PortWriter, g: &Game, sources: &[Source], cp: Codepage, c: &Collected) -> Result<()> {
    let mut engine = toml::Table::new();
    engine.insert("index_key".into(), String::from_utf8_lossy(&g.keys.index).into_owned().into());
    engine.insert("data_key".into(), String::from_utf8_lossy(&g.keys.data).into_owned().into());
    engine.insert("key_source".into(), g.profile.key_source.describe().into());
    engine.insert("comma_speaker".into(), g.profile.comma_speaker.into());
    let mut arcs = Vec::new();
    for idx in g.archives()? {
        let a = g.open_archive(&idx)?;
        let mut t = toml::Table::new();
        t.insert("path".into(), idx.strip_prefix(&g.root).unwrap_or(&idx).to_string_lossy().replace('\\', "/").into());
        t.insert("layout".into(), format!("{:?}", a.index.layout).to_lowercase().into());
        t.insert("rows".into(), i64::try_from(a.index.capacity())?.into());
        t.insert("members".into(), i64::try_from(a.index.entries.len())?.into());
        t.insert("seed".into(), i64::from(a.index.seed).into());
        arcs.push(toml::Value::Table(t));
    }
    engine.insert("archive".into(), toml::Value::Array(arcs));
    w.ext_toml("engine.toml", &engine)?;
    w.ext_toml("ini.toml", &g.ini.with_codepage(cp).tree())?;
    let commands: Vec<toml::Value> = c
        .commands
        .iter()
        .map(|(num, n)| {
            let mut t = toml::Table::new();
            t.insert("number".into(), i64::from(*num).into());
            t.insert("name".into(), crate::vm::command_name(*num).unwrap_or_default().into());
            t.insert("description".into(), crate::vm::command_description(*num).unwrap_or_default().into());
            t.insert("operation".into(), crate::ir::command_op(*num).0.name().into());
            t.insert("uses".into(), i64::try_from(*n).unwrap_or(i64::MAX).into());
            toml::Value::Table(t)
        })
        .collect();
    let mut t = toml::Table::new();
    t.insert("command".into(), toml::Value::Array(commands));
    w.ext_toml("commands.toml", &t)?;
    let scripts: Vec<toml::Value> = sources
        .iter()
        .map(|s| {
            let mut t = toml::Table::new();
            t.insert("scene".into(), s.scene.clone().into());
            t.insert("source".into(), s.origin.clone().into());
            t.insert("encoding".into(), cp.name().into());
            t.insert("seed".into(), i64::from(s.script.tail[1]).into());
            t.insert("terminator".into(), i64::from(s.script.tail[0]).into());
            toml::Value::Table(t)
        })
        .collect();
    let mut t = toml::Table::new();
    t.insert("script".into(), toml::Value::Array(scripts));
    w.ext_toml("scripts.toml", &t)?;
    Ok(())
}

#[cfg(test)]
#[path = "../test/port.rs"]
mod tests;
