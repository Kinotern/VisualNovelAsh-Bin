//! 命令行：`vnab gx4 <info|list|extract|spm|verify|view>`。

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use vnab_core::Task;
use vnab_core::browse::{Body, EngineSettings, Loc};
use vnab_core::engine::Game;
use vnab_core::log::Cat;
use vnab_core::workplace;
use vnab_kit::cli::{Common, Tool, viewer};

use crate::game::{Gx4Game, Gx4Loc};
use crate::pac::PacArchive;
use crate::qlz;
use crate::{spm, unity};

/// 命令行定义（kit 的 `Tool`）。
pub const TOOL: Tool = Tool {
    id: "gx4",
    parser: <Cli as clap::CommandFactory>::command,
    english: &[
        ("vnab gx4 —— GX4 / NeXAS 引擎资源工具", "vnab gx4 — GX4 / NeXAS resource tools"),
        ("游戏概览：封包、条目、覆盖情况", "Game overview: archives, entries, overlays"),
        ("列封包或某个封包的成员", "List archives or members of one archive"),
        ("封包名（省略则列游戏目录里的封包）", "Archive name (omit to list game archives)"),
        ("只列前 N 条", "Show only the first N entries"),
        ("导出成员", "Export members"),
        ("封包名（省略 = 全部）", "Archive name (omit for all)"),
        ("只导出这一条成员（大小写不敏感）", "Export only this member (case-insensitive)"),
        ("导出原件（不解码；QLZ 已解容器）", "Export original member (QLZ container decompressed)"),
        ("导出贴图为 PNG", "Export textures as PNG"),
        ("导出 AudioClip 为 WAV", "Export AudioClip as WAV"),
        ("输出目录（默认 workplace\\gx4）", "Output directory (default: workplace\\gx4)"),
        ("打印 SPM 结构", "Show SPM structure"),
        ("SPM 成员名（省略 = 全部概要）", "SPM member name (omit for all summaries)"),
        ("导出 Movie\\ 与 Update\\ 里的 VideoClip（MP4）", "Export VideoClip from Movie\\ and Update\\ (MP4)"),
        ("只导出这个 Movie/ 或 Update/ 文件（文件名或相对路径）", "Export only this Movie/ or Update/ file (name or relative path)"),
        ("输出目录（默认 workplace\\gx4\\movie）", "Output directory (default: workplace\\gx4\\movie)"),
        ("自检：条目链、块表、对象表", "Verify entry chains, blocks, and objects"),
        ("将一个成员替换为完整 UnityFS / SPM 原件，输出到新 PAC 文件", "Replace one member with a complete UnityFS / SPM file and write a new PAC"),
        ("源封包名", "Source archive name"),
        ("要替换的成员名", "Member name to replace"),
        ("替换负载文件（必须是完整 UnityFS / SPM，不是 PNG）", "Replacement payload (complete UnityFS / SPM file, not PNG)"),
        ("新封包路径（默认 workplace/gx4/repacked/<源名>）", "New archive path (default: workplace/gx4/repacked/<source name>)"),
        ("内置浏览器", "Open built-in browser"),
    ],
    game: (
        "游戏目录（含 PAC VER-1.00 封包；有 Update/ 时按覆盖语义索引），只读不写；默认当前目录",
        "Game directory (containing PAC VER-1.00 archives; Update/ is indexed as an overlay), read-only; default: current directory",
    ),
    encodings: (
        "编码：PAC 条目名为 UTF-8；SPM 字符串兼容 Shift-JIS 与 UTF-8；UnityFS 内部文本为 Unity 原生 UTF-8",
        "Encodings: PAC entry names are UTF-8; SPM strings support Shift-JIS and UTF-8; UnityFS text is native UTF-8",
    ),
};

#[derive(Parser)]
#[command(about = "vnab gx4 —— GX4 / NeXAS 引擎资源工具")]
struct Cli {
    #[command(flatten)]
    common: Common,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// 游戏概览：封包、条目、覆盖情况
    Info,
    /// 列封包或某个封包的成员
    List {
        /// 封包名（省略则列游戏目录里的封包）
        pac: Option<String>,
        /// 只列前 N 条
        #[arg(long)]
        limit: Option<usize>,
    },
    /// 导出成员
    Extract {
        /// 封包名（省略 = 全部）
        pac: Option<String>,
        /// 只导出这一条成员（大小写不敏感）
        #[arg(long)]
        name: Option<String>,
        /// 导出原件（不解码；QLZ 已解容器）
        #[arg(long)]
        raw: bool,
        /// 导出贴图为 PNG
        #[arg(long)]
        png: bool,
        /// 导出 AudioClip 为 WAV
        #[arg(long)]
        wav: bool,
        /// 输出目录（默认 workplace\gx4）
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 打印 SPM 结构
    Spm {
        /// SPM 成员名（省略 = 全部概要）
        name: Option<String>,
    },
    /// 导出 Movie\ 与 Update\ 里的 VideoClip（MP4）
    Movie {
        /// 只导出这个 Movie/ 或 Update/ 文件（文件名或相对路径）
        #[arg(long)]
        name: Option<String>,
        /// 输出目录（默认 workplace\gx4\movie）
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 自检：条目链、块表、对象表
    Verify,
    /// 将一个成员替换为完整 UnityFS / SPM 原件，输出到新 PAC 文件
    Repack {
        /// 源封包名
        pac: String,
        /// 要替换的成员名
        #[arg(long)]
        name: String,
        /// 替换负载文件（必须是完整 UnityFS / SPM，不是 PNG）
        #[arg(long)]
        input: PathBuf,
        /// 新封包路径（默认 workplace/gx4/repacked/<源名>）
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 内置浏览器
    View,
}

/// 命令行主入口。
pub fn run(args: &[String], task: &Task) -> Result<()> {
    let Some(cli) = TOOL.open::<Cli>(args, task)? else {
        return Ok(());
    };
    let root = match cli.common.game.clone() {
        Some(g) => g,
        None => std::env::current_dir().context(tr!("无法获取当前工作目录", "Cannot determine current directory"))?,
    };
    let work = cli.common.work.clone().unwrap_or_else(|| workplace::default_for(&root));
    let common = cli.common.clone();
    common.run(|| match cli.cmd {
        Cmd::Info => cmd_info(&root, task),
        Cmd::List { pac, limit } => cmd_list(&root, pac.as_deref(), limit, task),
        Cmd::Extract { pac, name, raw, png, wav, out } => {
            cmd_extract(&root, pac.as_deref(), name.as_deref(), (raw, png, wav), out.as_deref().unwrap_or(&work), task)
        }
        Cmd::Spm { name } => cmd_spm(&root, name.as_deref(), task),
        Cmd::Movie { name, out } => cmd_movie(&root, name.as_deref(), out.as_deref().unwrap_or(&work), task),
        Cmd::Verify => cmd_verify(&root, task),
        Cmd::Repack { pac, name, input, out } => cmd_repack(&root, &pac, &name, &input, out.as_deref().unwrap_or(&work), task),
        Cmd::View => viewer(&root, Some(&work), false, task),
    })
}

/// 交互式菜单条目。
#[must_use]
pub fn menu() -> Vec<vnab_core::engine::MenuEntry> {
    use vnab_core::engine::{Ask, MenuEntry};
    vec![
        MenuEntry {
            group: tr!("信息", "Info").into(),
            title: tr!("游戏概览", "Game overview").into(),
            note: tr!("封包、条目、Update 覆盖", "Archives, entries, Update overlay").into(),
            args: vec!["info".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("封包", "Archives").into(),
            title: tr!("列成员", "List members").into(),
            note: tr!("按封包列出全部条目", "List all entries of one archive").into(),
            args: vec!["list".into()],
            asks: vec![Ask::Pick {
                prompt: tr!("选择封包（留空 = 全部）", "Pick an archive (empty = all)").into(),
                source: "archives".into(),
                multi: false,
                flag: None,
            }],
        },
        MenuEntry {
            group: tr!("导出", "Export").into(),
            title: tr!("导出原件", "Export raw members").into(),
            note: "→ workplace\\gx4".into(),
            args: vec!["extract".into(), "--raw".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("导出", "Export").into(),
            title: tr!("导出贴图 PNG", "Export textures as PNG").into(),
            note: "→ workplace\\gx4".into(),
            args: vec!["extract".into(), "--png".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("导出", "Export").into(),
            title: tr!("导出语音 WAV", "Export voices as WAV").into(),
            note: "→ workplace\\gx4".into(),
            args: vec!["extract".into(), "--wav".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("导出", "Export").into(),
            title: tr!("导出影片 MP4", "Export movies (MP4)").into(),
            note: "→ workplace\\gx4\\movie".into(),
            args: vec!["movie".into()],
            asks: Vec::new(),
        },
        MenuEntry {
            group: tr!("信息", "Info").into(),
            title: tr!("自检封包", "Verify archives").into(),
            note: tr!("链闭合、块表、对象表", "Chain closure, block & object tables").into(),
            args: vec!["verify".into()],
            asks: Vec::new(),
        },
    ]
}

fn cmd_info(root: &Path, task: &Task) -> Result<()> {
    let g = Gx4Game::open_task(root, task)?;
    task.heading(&format!("GX4 / NeXAS · {}", root.display()));
    for line in g.describe() {
        task.line(&line);
    }
    task.end_quiet();
    Ok(())
}

fn cmd_list(root: &Path, pac_name: Option<&str>, limit: Option<usize>, task: &Task) -> Result<()> {
    let g = Gx4Game::open_task(root, task)?;
    match pac_name {
        None => {
            for a in g.archives() {
                task.line(&trf!(
                    "{:<28} {:>6} 条  {:>10}  {}{}",
                    "{:<28} {:>6} entries  {:>10}  {}{}",
                    a.label,
                    a.entries,
                    vnab_core::log::size(a.size),
                    if a.chain_ok { "" } else { tr!("链异常 ", "invalid chain ") },
                    if a.is_update { tr!("（update）", " (update)") } else { "" }
                ));
            }
        }
        Some(name) => {
            let a = g.archive(name).with_context(|| trf!("没有封包 {name}", "archive not found: {name}"))?;
            let arc = PacArchive::open(&a.path)?;
            let n = limit.unwrap_or(usize::MAX).min(arc.len());
            for e in arc.entries().iter().take(n) {
                task.line(&format!("{:<44} {:>10}  0x{:X}", e.name, vnab_core::log::size(e.length), e.offset));
            }
            task.line(&format!("{}: {}", tr!("共", "total"), arc.len()));
        }
    }
    task.end_quiet();
    Ok(())
}

fn cmd_extract(root: &Path, pac_name: Option<&str>, only: Option<&str>, formats: (bool, bool, bool), out: &Path, task: &Task) -> Result<()> {
    let (raw, png, wav) = formats;
    let raw = raw || (!png && !wav);
    let g = Gx4Game::open_task(root, task)?;
    let targets: Vec<String> = match pac_name {
        Some(n) => vec![g.archive(n).with_context(|| trf!("没有封包 {n}", "archive not found: {n}"))?.label],
        None => g.archives().iter().map(|a| a.label.clone()).collect(),
    };
    let mut ok = 0usize;
    let mut failed = 0usize;
    let mut matched = 0usize;
    let settings = EngineSettings::default();
    for label in &targets {
        let Some(a) = g.archive(label) else { continue };
        if wav && !raw && !png && only.is_none() {
            let stem = a.stem.to_ascii_lowercase();
            if !["voice", "bgm", "se"].iter().any(|kind| stem.contains(kind)) {
                continue;
            }
        }
        if png && !raw && !wav && only.is_none() {
            let stem = a.stem.to_ascii_lowercase();
            if ["voice", "bgm", "se", "spm"].iter().any(|kind| stem.contains(kind)) {
                continue;
            }
        }
        let arc = PacArchive::open(&a.path)?;
        let stem = if a.stem.is_empty() { a.label.clone() } else { a.stem.clone() };
        let dir = out.join(if a.is_update { "update" } else { "base" }).join(&stem);
        for (i, e) in arc.entries().iter().enumerate() {
            task.check()?;
            if let Some(want) = only
                && !e.name.eq_ignore_ascii_case(want)
            {
                continue;
            }
            matched += 1;
            let safe_name = export_stem(&e.name);
            task.detail(format!("{}::{}", a.label, e.name));
            task.advance(1);
            if raw {
                std::fs::create_dir_all(&dir)?;
                match arc.payload(i) {
                    Ok(p) => {
                        let data = if qlz::is_qlz(p) { qlz::decompress(p) } else { Ok(p.to_vec()) };
                        match data {
                            Ok(d) => {
                                let ext = if d.starts_with(unity::BUNDLE_MAGIC) { "unity3d" } else { "bin" };
                                let dst = dir.join(format!("{safe_name}.{ext}"));
                                match std::fs::write(&dst, &d) {
                                    Ok(()) => ok += 1,
                                    Err(err) => {
                                        failed += 1;
                                        task.warn(Cat::Export, format!("{}: {err}", dst.display()));
                                    }
                                }
                            }
                            Err(err) => {
                                failed += 1;
                                task.warn(Cat::Export, format!("{}: {err}", e.name));
                            }
                        }
                    }
                    Err(err) => {
                        failed += 1;
                        task.warn(Cat::Export, format!("{}: {err}", e.name));
                    }
                }
            }
            if png {
                let loc = Loc::Engine(Arc::new(Gx4Loc::member(a.path.clone(), root.to_path_buf(), a.label.clone(), e.name.clone())));
                match Game::load(&g, &loc, &settings, task) {
                    Ok(c) => {
                        if let Body::Image(frames) = &c.body
                            && let Some(f) = frames.first()
                        {
                            std::fs::create_dir_all(&dir)?;
                            let dst = dir.join(format!("{safe_name}.png"));
                            match write_png(&dst, f.width, f.height, &f.pixels) {
                                Ok(()) => ok += 1,
                                Err(err) => {
                                    failed += 1;
                                    task.warn(Cat::Export, format!("{}: {err}", dst.display()));
                                }
                            }
                        } else {
                            failed += 1;
                            task.warn(Cat::Export, trf!("{}：不是可解码图片", "{}: not a decodable image", e.name));
                        }
                    }
                    Err(err) => {
                        failed += 1;
                        task.warn(Cat::Export, format!("{}: {err}", e.name));
                    }
                }
            }
            if wav {
                let loc = Loc::Engine(Arc::new(Gx4Loc::member(a.path.clone(), root.to_path_buf(), a.label.clone(), e.name.clone())));
                match Game::load(&g, &loc, &settings, task) {
                    Ok(c) => {
                        if let Body::Audio(audio) = &c.body {
                            std::fs::create_dir_all(&dir)?;
                            let dst = dir.join(format!("{safe_name}.wav"));
                            match vnab_core::media::encode_wav_pcm16(audio).and_then(|data| std::fs::write(&dst, data).map_err(Into::into)) {
                                Ok(()) => ok += 1,
                                Err(err) => {
                                    failed += 1;
                                    task.warn(Cat::Export, format!("{}: {err}", dst.display()));
                                }
                            }
                        } else {
                            failed += 1;
                            task.warn(Cat::Export, trf!("{}：不是可解码语音", "{}: not decodable audio", e.name));
                        }
                    }
                    Err(err) => {
                        failed += 1;
                        task.warn(Cat::Export, format!("{}: {err}", e.name));
                    }
                }
            }
        }
    }
    if let Some(name) = only {
        anyhow::ensure!(matched > 0, "{}", trf!("没有找到成员 {name}", "member not found: {name}"));
        anyhow::ensure!(failed == 0, "{}", trf!("成员 {name} 导出失败（{failed} 项）", "member {name} export failed ({failed} outputs)"));
    }
    task.line(&trf!("{}: {} 成功，{} 失败", "{}: {} ok, {} failed", tr!("导出完成", "Export done"), ok, failed));
    task.end_quiet();
    Ok(())
}

fn cmd_spm(root: &Path, name: Option<&str>, task: &Task) -> Result<()> {
    let g = Gx4Game::open_task(root, task)?;
    let a =
        g.archive("SPM.pac").or_else(|| g.archives().into_iter().find(|a| a.stem.eq_ignore_ascii_case("spm"))).context(tr!("没有 SPM.pac", "no SPM.pac"))?;
    let arc = PacArchive::open(&a.path)?;
    match name {
        Some(n) => {
            let i = arc.index_of(n).with_context(|| trf!("SPM.pac 里没有 {n}", "SPM.pac has no member {n}"))?;
            let s = spm::parse(arc.payload(i)?)?;
            for line in s.summary() {
                task.line(&line);
            }
        }
        None => {
            let mut ok = 0usize;
            let mut bad = 0usize;
            for (i, e) in arc.entries().iter().enumerate() {
                task.check()?;
                task.advance(1);
                match spm::parse(arc.payload(i)?) {
                    Ok(s) => {
                        ok += 1;
                        task.line(&trf!(
                            "{:<16} {:<12} {:>4} 页 {:>5} 切片 {:>4} 动画{}",
                            "{:<16} {:<12} {:>4} pages {:>5} chips {:>4} anims{}",
                            e.name,
                            s.version,
                            s.pages.len(),
                            s.pages.iter().map(|p| p.chips.max(0)).sum::<i32>(),
                            s.anims.len(),
                            if s.parsed == e.length as usize { "" } else { tr!("（尾部有剩余）", " (trailing bytes)") }
                        ));
                    }
                    Err(err) => {
                        bad += 1;
                        task.warn(Cat::Check, format!("{}: {err}", e.name));
                    }
                }
            }
            task.line(&format!("{}: {ok} / {bad}", tr!("解析成功 / 失败", "parsed / failed")));
        }
    }
    task.end_quiet();
    Ok(())
}

fn cmd_verify(root: &Path, task: &Task) -> Result<()> {
    let g = Gx4Game::open_task(root, task)?;
    let mut problems = 0usize;
    let mut bundles = 0usize;
    for a in g.archives() {
        task.heading(&a.label);
        if !a.chain_ok {
            problems += 1;
            task.warn(Cat::Check, tr!("条目链没有闭合到文件末尾", "entry chain does not close at EOF").to_owned());
        }
        let arc = PacArchive::open(&a.path)?;
        for (i, e) in arc.entries().iter().enumerate().take(3) {
            task.check()?;
            let payload = arc.payload(i)?;
            let data = if qlz::is_qlz(payload) { qlz::decompress(payload)? } else { payload.to_vec() };
            if !data.starts_with(unity::BUNDLE_MAGIC) {
                continue;
            }
            match unity::Bundle::parse(&data).and_then(|b| {
                let ser = unity::Serialized::parse(b.serialized()?)?;
                Ok(ser)
            }) {
                Ok(ser) => {
                    bundles += 1;
                    task.line(&trf!("  {} · {} 对象 · {} 类型", "  {} · {} objects · {} types", e.name, ser.objects.len(), ser.types.len()));
                }
                Err(err) => {
                    problems += 1;
                    task.warn(Cat::Check, format!("{}: {err}", e.name));
                }
            }
        }
    }
    task.line(&format!(
        "{}: {} · {} {}",
        tr!("自检", "verify"),
        if problems == 0 { tr!("通过", "passed").to_owned() } else { trf!("{problems} 个问题", "{problems} problems") },
        tr!("解析资产束", "bundles parsed"),
        bundles
    ));
    task.end_quiet();
    Ok(())
}

fn cmd_repack(root: &Path, pac_name: &str, name: &str, input: &Path, out: &Path, task: &Task) -> Result<()> {
    let game = Gx4Game::open_task(root, task)?;
    let info = game.archive(pac_name).with_context(|| trf!("没有封包 {pac_name}", "archive not found: {pac_name}"))?;
    let pac = PacArchive::open(&info.path)?;
    let index = pac.index_of(name).with_context(|| trf!("{} 里没有 {name}", "{} has no member {name}", info.label))?;
    let original = pac.payload(index)?;
    let replacement = crate::fsread(input)?;
    let raw = if qlz::is_qlz(&replacement) { qlz::decompress(&replacement)? } else { replacement.clone() };
    match crate::pac::sniff(original) {
        crate::pac::Payload::Bundle | crate::pac::Payload::Qlz => {
            let bundle = unity::Bundle::parse(&raw)?;
            let ser_bytes = bundle.serialized()?;
            let ser = unity::Serialized::parse(ser_bytes)?;
            for o in &ser.objects {
                ser.object_bytes(ser_bytes, o)?;
            }
        }
        crate::pac::Payload::Spm => {
            spm::parse(&raw)?;
        }
        crate::pac::Payload::Unknown => anyhow::bail!("{}", tr!("源成员格式未知，拒绝回封", "source member format is unknown; repack refused")),
    }
    let dst = if out.extension().is_some_and(|e| e.eq_ignore_ascii_case("pac")) {
        out.to_path_buf()
    } else {
        out.join("gx4").join("repacked").join(info.path.file_name().context(tr!("源封包没有文件名", "source archive has no file name"))?)
    };
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    pac.repack_one(&dst, Some((name, &replacement)))?;
    let check = PacArchive::open(&dst)?;
    anyhow::ensure!(
        check.variant() == pac.variant() && check.len() == pac.len() && check.chain_ok(),
        "{}",
        tr!("回封自检失败：封包变体、条目数或链闭合不匹配", "repack verification failed: variant, entry count, or chain mismatch")
    );
    let actual = check.payload(index)?;
    let actual_raw = if qlz::is_qlz(actual) { qlz::decompress(actual)? } else { actual.to_vec() };
    anyhow::ensure!(actual_raw == raw, "{}", tr!("回封自检失败：替换成员字节不一致", "repack verification failed: replacement bytes differ"));
    task.line(&trf!(
        "{} → {}（{:?}，{} 条，链自检通过）",
        "{} → {} ({:?}, {} entries, chain verified)",
        info.label,
        dst.display(),
        check.variant(),
        check.len()
    ));
    task.end_quiet();
    Ok(())
}

/// 导出 `Movie\*.dat` 与 `Update\op*_giga.dat` 里的 `VideoClip`。
fn cmd_movie(root: &Path, only: Option<&str>, out: &Path, task: &Task) -> Result<()> {
    let mut dirs = vec![root.join("Movie")];
    let upd = root.join("Update");
    if upd.is_dir() {
        dirs.push(upd);
    }
    let mut ok = 0usize;
    let mut failed = 0usize;
    let mut matched = 0usize;
    for dir in dirs {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        let mut files: Vec<PathBuf> =
            rd.flatten().map(|e| e.path()).filter(|p| p.is_file() && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("dat"))).collect();
        files.sort();
        for p in files {
            task.check()?;
            let label = p.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            if let Some(want) = only {
                let relative = p.strip_prefix(root).unwrap_or(&p).to_string_lossy().replace('/', "\\");
                let stem = p.file_stem().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
                if !label.eq_ignore_ascii_case(want) && !relative.eq_ignore_ascii_case(want) && !stem.eq_ignore_ascii_case(want) {
                    continue;
                }
            }
            matched += 1;
            task.detail(label.clone());
            match extract_movie(&p) {
                Ok((name, data)) => {
                    std::fs::create_dir_all(out)?;
                    let ext = if data.get(4..8) == Some(b"ftyp") { "mp4" } else { "usm" };
                    let dst = out.join(format!("{}.{ext}", export_stem(&name)));
                    match std::fs::write(&dst, &data) {
                        Ok(()) => {
                            ok += 1;
                            task.line(&trf!("{label} → {}（{}）", "{label} → {} ({})", dst.display(), vnab_core::log::size(data.len() as u64)));
                        }
                        Err(e) => {
                            failed += 1;
                            task.warn(Cat::Export, format!("{}: {e}", dst.display()));
                        }
                    }
                }
                Err(e) => {
                    failed += 1;
                    task.warn(Cat::Export, format!("{label}: {e}"));
                }
            }
        }
    }
    if let Some(name) = only {
        anyhow::ensure!(matched > 0, "{}", trf!("没有找到影片文件 {name}", "movie file not found: {name}"));
        anyhow::ensure!(failed == 0, "{}", trf!("影片文件 {name} 导出失败", "movie file {name} export failed"));
    }
    task.line(&trf!("{}: {ok} 成功，{failed} 失败", "{}: {ok} ok, {failed} failed", tr!("导出影片", "Movies")));
    task.end_quiet();
    Ok(())
}

/// 从 UnityFS 里取出 `VideoClip` 的外部码流。
pub(crate) fn extract_movie(path: &Path) -> Result<(String, Vec<u8>)> {
    let bytes = crate::fsread(path)?;
    if !bytes.starts_with(unity::BUNDLE_MAGIC) {
        anyhow::bail!("{}", tr!("不是 UnityFS 资产束", "not a UnityFS bundle"));
    }
    let bundle = unity::Bundle::parse(&bytes)?;
    let ser_bytes = bundle.serialized()?;
    let ser = unity::Serialized::parse(ser_bytes)?;
    let obj = ser
        .objects
        .iter()
        .find(|o| ser.type_of(o).is_some_and(|t| t.class_id == unity::class_id::VIDEO_CLIP))
        .context(tr!("束里没有 VideoClip", "no VideoClip in bundle"))?;
    let node = ser.type_of(obj).and_then(|t| t.node.as_ref()).context(tr!("类型树缺失", "type tree missing"))?;
    let value = unity::read_object(node, ser.object_bytes(ser_bytes, obj)?)?;
    let name = value.get("m_Name").and_then(unity::Value::as_str).unwrap_or("movie").to_owned();
    let res = value.get("m_ExternalResources").context(tr!("缺 m_ExternalResources", "missing m_ExternalResources"))?;
    let off = res.get("m_Offset").and_then(unity::Value::as_i64).unwrap_or(0);
    let size = res.get("m_Size").and_then(unity::Value::as_i64).unwrap_or(0);
    let (_, stream) = bundle.stream().context(tr!("束里没有外部码流", "bundle has no external stream"))?;
    let s = usize::try_from(off).context(tr!("码流偏移过大", "stream offset too large"))?;
    let l = usize::try_from(size).context(tr!("码流长度过大", "stream length too large"))?;
    let data =
        stream.get(s..s.checked_add(l).context(tr!("码流偏移溢出", "stream offset overflow"))?).context(tr!("码流越界", "stream out of bounds"))?.to_vec();
    Ok((name, data))
}

/// 写 PNG（RGBA8）：图库导出与 `extract --png` 共用。
pub fn write_png(path: &Path, w: u32, h: u32, rgba: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path)?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w, h);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header()?;
    writer.write_image_data(rgba)?;
    Ok(())
}

/// Convert an archive-supplied name to one safe Windows path component.
pub(crate) fn export_stem(name: &str) -> String {
    let mut clean: String = name.chars().map(|ch| if ch.is_control() || "<>:\"/\\|?*".contains(ch) { '_' } else { ch }).take(120).collect();
    clean = clean.trim_end_matches([' ', '.']).to_owned();
    let device = clean.split('.').next().unwrap_or_default().to_ascii_uppercase();
    let reserved = matches!(device.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (device.len() == 4 && (device.starts_with("COM") || device.starts_with("LPT")) && matches!(device.as_bytes()[3], b'1'..=b'9'));
    if clean.is_empty() || reserved {
        clean.insert(0, '_');
    }
    if clean != name {
        let hash = name.as_bytes().iter().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(*b)).wrapping_mul(0x100000001b3));
        clean.push_str(&format!("_{hash:016x}"));
    }
    clean
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_help_mentions_subcommands() {
        let zh = vnab_core::i18n::with_zh(true, || TOOL.help());
        let en = vnab_core::i18n::with_zh(false, || TOOL.help());
        assert!(zh.contains("导出成员"));
        assert!(en.contains("Export members"));
        assert!(en.contains("verify"));
        assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "English help leaked Chinese: {en}");
    }

    #[test]
    fn menu_entries_are_runnable() {
        let m = menu();
        assert!(!m.is_empty());
        for e in &m {
            assert!(!e.args.is_empty());
        }
    }

    #[test]
    fn export_names_stay_inside_one_path_component() {
        assert_eq!(export_stem("EV_MIKI_01A"), "EV_MIKI_01A");
        for name in ["../escape", "..\\escape", "CON", "con.txt", "a?b", "trailing.", "", "a/b", "a\u{0000}b"] {
            let safe = export_stem(name);
            assert!(!safe.is_empty());
            assert!(!safe.contains(['/', '\\', ':', '*', '?', '"', '<', '>', '|']));
            assert_ne!(safe, ".");
            assert_ne!(safe, "..");
        }
        assert_ne!(export_stem("a/b"), export_stem("a\\b"));
    }

    #[test]
    fn requested_extract_must_find_and_decode_member() {
        let Some(root) = std::env::var_os("VNAB_GX4_SMOKE").map(PathBuf::from) else { return };
        let out = std::env::temp_dir().join(format!("vnab_gx4_missing_{}", std::process::id()));
        let task = Task::silent();
        assert!(cmd_extract(&root, Some("missing.pac"), None, (true, false, false), &out, &task).is_err());
        assert!(cmd_extract(&root, Some("SPM.pac"), Some("missing_member"), (false, true, false), &out, &task).is_err());
        assert!(cmd_extract(&root, Some("SPM.pac"), Some("BackLog"), (false, true, false), &out, &task).is_err());
        assert!(cmd_movie(&root, Some("missing_movie.dat"), &out, &task).is_err());
    }
}
