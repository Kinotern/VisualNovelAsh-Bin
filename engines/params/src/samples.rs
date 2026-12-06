//! 测试用：样本游戏目录（只读，从不往里写）。环境变量 `VNAB_PARAMS_SAMPLES` 指向放样本的文件夹（可用 `;` 分隔多个），
//! 里面每个含 `params.dat` 的子目录（或再下一层的子目录）是一个游戏；也可以直接指向一个游戏目录。
//! 样本测试都标了 `#[ignore]`：设好 `VNAB_PARAMS_SAMPLES` 后 `cargo test --release -- --ignored` 运行。
//! 输出只写到临时目录下的唯一子目录（[`Temp`]），用完删除。

use std::path::{Path, PathBuf};

/// 放样本的文件夹（没设 `VNAB_PARAMS_SAMPLES` 时测试直接报错）。
pub fn roots() -> Vec<PathBuf> {
    let v = std::env::var_os("VNAB_PARAMS_SAMPLES").expect("样本测试需要环境变量 VNAB_PARAMS_SAMPLES 指向样本游戏目录");
    std::env::split_paths(&v).collect()
}

fn is_game(p: &Path) -> bool {
    p.join("params.dat").is_file()
}

/// 全部样本游戏目录（按名字排序）。没有样本时测试直接报错。
pub fn games() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for root in roots() {
        if is_game(&root) {
            out.push(root);
            continue;
        }
        let rd = std::fs::read_dir(&root).unwrap_or_else(|e| panic!("无法打开样本目录 {}（设 VNAB_PARAMS_SAMPLES）：{e}", root.display()));
        for p in rd.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
            if is_game(&p) {
                out.push(p);
            } else {
                out.extend(std::fs::read_dir(&p).into_iter().flatten().flatten().map(|e| e.path()).filter(|q| q.is_dir() && is_game(q)));
            }
        }
    }
    out.sort();
    assert!(!out.is_empty(), "样本目录里没有游戏");
    out
}

/// 有某个文件的样本游戏（只有 params.dat 的 params 样本没有脚本、文本）。
pub fn games_with(file: &str) -> Vec<PathBuf> {
    games().into_iter().filter(|g| g.join(file).is_file()).collect()
}

/// 样本的名字（目录名），给输出用。
pub fn short(game: &Path) -> String {
    game.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

/// 临时目录下的唯一子目录，离开作用域时删除。
pub struct Temp(pub PathBuf);

impl Temp {
    pub fn new(tag: &str) -> Self {
        static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("vnab-params-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::Arc;

    use vnab_core::Task;
    use vnab_core::browse::{Body, ItemKind, Loc};
    use vnab_core::engine::{Engine, Gallery};

    use super::Temp;
    use crate::link::Archive;
    use crate::msg::MessageFile;
    use crate::msg::textfmt::{self, Texts};
    use crate::params::Params;
    use crate::scr::{Script, SoundLayout, asm, disasm};
    use crate::text::{Codepage, Placeholders};

    fn sounds(params: &Params) -> SoundLayout {
        params.text_sounds().unwrap()
    }

    /// scr.arc：封包逐字节写回；每个脚本解析后写回逐字节相同，反汇编再回编也逐字节相同。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_scr_round_trip() {
        for g in super::games_with("scr.arc") {
            let params = Params::load(&g).unwrap();
            let key = params.link_key().ok();
            let sounds = sounds(&params);
            let resources = disasm::Resources::new(&params);
            let vars = crate::vars::Variables::from_game(&g).unwrap();
            let msg = std::fs::read(g.join("message.dat")).ok().map(|b| MessageFile::parse(&b).unwrap());
            let ph = Placeholders::default();
            let ctx = disasm::Context {
                params: &params,
                resources: &resources,
                vars: &vars,
                message: msg.as_ref().map(|m| (m, crate::text::ENGINE, &ph)),
                encoding: Codepage::Cp932,
            };
            let actx = asm::Context { resources: &resources, vars: &vars, encoding: None };
            let bytes = std::fs::read(g.join("scr.arc")).unwrap();
            let arc = Archive::parse(&bytes).unwrap();
            let payloads: Vec<&[u8]> = arc.entries.iter().map(|e| arc.payload(&bytes, e)).collect();
            assert_eq!(arc.build(&payloads).unwrap(), bytes, "{} scr.arc 写回", g.display());
            for e in &arc.entries {
                let data = e.decode(arc.payload(&bytes, e), arc.version, key.as_deref()).unwrap();
                let s = Script::parse(&data, sounds).unwrap_or_else(|err| panic!("{} {}: {err:#}", g.display(), e.name));
                assert_eq!(s.build(sounds).unwrap(), data, "{} {} 写回", g.display(), e.name);
                let text = disasm::disassemble(&s, &e.name, &ctx).unwrap();
                let (back, layout) = asm::assemble(&text, &actx).unwrap_or_else(|err| panic!("{} {}: {err:#}", g.display(), e.name));
                assert_eq!(back.build(layout).unwrap(), data, "{} {} 反汇编再回编", g.display(), e.name);
            }
            eprintln!("{:<4} {} 个脚本逐字节还原", super::short(&g), arc.entries.len());
        }
    }

    /// 每个脚本都能转成 IR：指令数与解析一致，指令区间与解析出的偏移一致、首尾相接盖满代码区，节区拼起来就是原文件。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_scr_ir() {
        for g in super::games_with("scr.arc") {
            let params = Params::load(&g).unwrap();
            let key = params.link_key().ok();
            let sounds = sounds(&params);
            let bytes = std::fs::read(g.join("scr.arc")).unwrap();
            let arc = Archive::parse(&bytes).unwrap();
            let mut total = 0;
            let mut unknown = 0;
            for e in &arc.entries {
                let data = e.decode(arc.payload(&bytes, e), arc.version, key.as_deref()).unwrap();
                let s = Script::parse(&data, sounds).unwrap();
                let ir = s.to_ir(sounds).unwrap_or_else(|err| panic!("{} {}: {err:#}", g.display(), e.name));
                assert_eq!(ir.instructions.len(), s.code.len(), "{} {}", g.display(), e.name);
                let code = ir.sections.iter().find(|x| x.name == "code").unwrap();
                let mut at = code.span.offset;
                for (ins, src) in ir.instructions.iter().zip(&s.code) {
                    assert_eq!(ins.span.offset, u64::from(src.offset), "{} {}", g.display(), e.name);
                    assert_eq!(ins.span.offset, at);
                    for a in &ins.args {
                        assert!(a.span.offset + a.span.size <= ins.span.offset + ins.span.size, "{} {} {a:?}", g.display(), e.name);
                    }
                    at += ins.span.size;
                }
                assert_eq!(at, code.span.offset + code.span.size, "{} {} 代码区", g.display(), e.name);
                let joined: Vec<u8> = ir.sections.iter().flat_map(|x| x.raw.iter().copied()).collect();
                assert_eq!(joined, data, "{} {} 节区", g.display(), e.name);
                total += ir.instructions.len();
                unknown += ir.instructions.iter().filter(|i| i.opcode.operation == vnab_core::ir::Operation::Unknown).count();
            }
            eprintln!("{:<4} {} 个脚本 {total} 条指令转 IR（unknown {unknown}）", super::short(&g), arc.entries.len());
        }
    }

    /// 样本里都有哪些种类的文件（游戏目录里的散文件、封包里的成员，按扩展名数）。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_member_kinds() {
        let mut kinds: std::collections::BTreeMap<String, usize> = Default::default();
        let ext = |n: &str| n.rsplit_once('.').map_or_else(|| "(无)".to_owned(), |(_, e)| e.to_lowercase());
        for g in super::games() {
            for p in std::fs::read_dir(&g).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()) {
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                *kinds.entry(format!("目录 .{}", ext(&name))).or_default() += 1;
                if name.to_lowercase().ends_with(".arc") {
                    let f = std::fs::File::open(&p).unwrap();
                    // SAFETY: read-only mapping of a sample archive.
                    let map = unsafe { memmap2::Mmap::map(&f) }.unwrap();
                    if let Ok(a) = Archive::parse_partial(&map) {
                        for e in &a.entries {
                            *kinds.entry(format!("封包 .{}", ext(&e.name))).or_default() += 1;
                        }
                    }
                }
            }
        }
        for (k, n) in kinds {
            eprintln!("{k:<20} {n}");
        }
    }

    /// 编码靠试：每个样本的 message.dat、各脚本的 title 都试得出唯一的编码（解得开 + 用 params.dat / message.dat 核对）。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_probe_encodings() {
        for g in super::games_with("message.dat") {
            let params = Params::load(&g).unwrap();
            let m = MessageFile::parse(&std::fs::read(g.join("message.dat")).unwrap()).unwrap();
            let ph = crate::msg::config::Config::of_work(&g.join("__none__")).unwrap().placeholders;
            let cp = m.probe(Some(&params), &ph).unwrap_or_else(|e| panic!("{}: {e:#}", g.display()));
            // 同一份文本换成 GBK / UTF-8（汉化版、Steam 版的样子）：也要试得出来。
            let mut converted = Vec::new();
            for to in [Codepage::Gbk, Codepage::Utf8] {
                let texts = Texts::decode(&m, cp, &ph);
                let mut other = m.clone();
                if texts.encode_into(&mut other, to, &ph).is_ok() {
                    let got = other.probe(Some(&params), &ph).unwrap_or_else(|e| panic!("{} → {}: {e:#}", g.display(), to.name()));
                    assert_eq!(got, to, "{}", g.display());
                    converted.push(to.name());
                }
            }
            let mut titles = std::collections::BTreeMap::<&str, usize>::new();
            if let Ok(bytes) = std::fs::read(g.join("scr.arc")) {
                let arc = Archive::parse(&bytes).unwrap();
                let key = params.link_key().ok();
                for e in &arc.entries {
                    let data = e.decode(arc.payload(&bytes, e), arc.version, key.as_deref()).unwrap();
                    let s = Script::parse(&data, sounds(&params)).unwrap();
                    let t = s.title_codepage(Some(cp)).unwrap_or_else(|err| panic!("{} {}: {err:#}", g.display(), e.name));
                    *titles.entry(t.name()).or_default() += 1;
                }
            }
            // 正文里有 GBK 没有的字时整份换不过去：只换名字表（核对就靠名字）。
            if !converted.contains(&"gbk") {
                let mut names = m.clone();
                names.bodies.clear();
                names.choices.clear();
                names.commands.clear();
                let re: Result<Vec<Vec<u8>>, _> = m.names.iter().map(|n| crate::text::encode(&crate::text::decode(n, cp), Codepage::Gbk)).collect();
                if let Ok(re) = re {
                    names.names = re;
                    assert_eq!(names.probe(Some(&params), &ph).unwrap_or_else(|e| panic!("{} 名字 gbk: {e:#}", g.display())), Codepage::Gbk);
                    converted.push("gbk（名字）");
                }
            }
            eprintln!("{:<4} message.dat {}，title {titles:?}；换成 {converted:?} 也试得出", super::short(&g), cp.name());
        }
    }

    /// message.dat：解析后写回逐字节相同；导出的 ◇◆ 文本原样导入，文本不变。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_message_round_trip() {
        for g in super::games_with("message.dat") {
            let bytes = std::fs::read(g.join("message.dat")).unwrap();
            let m = MessageFile::parse(&bytes).unwrap();
            assert_eq!(m.build().unwrap(), bytes, "{} message.dat 写回", g.display());
            let cp = crate::text::ENGINE;
            let ph = Placeholders::default();
            let texts = Texts::decode(&m, cp, &ph);
            let mut back = texts.clone();
            let applied = textfmt::apply(&mut back, &m, &textfmt::export(&m, &texts)).unwrap();
            assert_eq!(back, texts, "{} 文本往返", g.display());
            let mut again = m.clone();
            texts.encode_into(&mut again, cp, &ph).unwrap();
            assert_eq!(again.build().unwrap(), bytes, "{} 解码再编码", g.display());
            eprintln!("{:<4} 名字 {}，选项 {}，正文 {} 往返一致", super::short(&g), applied.names, applied.choices, applied.bodies);
        }
    }

    /// params.dat：解析后写回逐字节相同；导出 TOML 再读回写出也逐字节相同（含 v02、v05.2 样本）。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_params_round_trip() {
        for g in super::games() {
            let bytes = std::fs::read(g.join("params.dat")).unwrap();
            let cp = crate::text::ENGINE;
            let p = crate::params::read(&bytes, cp).unwrap_or_else(|e| panic!("{}: {e:#}", g.display()));
            assert_eq!(crate::params::write(&p, cp).unwrap(), bytes, "{} params.dat 写回", g.display());
            let text = crate::params::toml_io::to_toml_cp(&p, "params.key.bin", Some(cp.into())).unwrap();
            let rec = crate::params::toml_io::recorded_encoding(&text).unwrap();
            // v05 起字符串是 UTF-16，不记编码；v02～v04 记下导出时的编码。
            let want = crate::params::Version::from_header(&p.header).unwrap().legacy().then_some(cp);
            assert_eq!((rec.text, rec.names), (want, want), "{}", g.display());
            let back = crate::params::toml_io::from_toml_with_key(&text, p.system.key.clone()).unwrap();
            assert_eq!(crate::params::write(&back, cp).unwrap(), bytes, "{} TOML 往返", g.display());
            eprintln!("{:<4} {} 往返一致", super::short(&g), p.header);
        }
    }

    fn run(args: &[&str]) {
        let task = Task::silent();
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        crate::cmd::run(&args, &task).unwrap_or_else(|e| panic!("{}: {e:#} {:?}", args.join(" "), task.errors()));
    }

    /// 命令行：params 导出再回封、scr.arc 解包再回封、脚本全部反汇编再回编打包，结果都和原文件逐字节相同。工作目录在临时目录。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_cli_round_trip() {
        for (i, g) in super::games().into_iter().enumerate() {
            let work = Temp::new("cli");
            let w = work.0.display().to_string();
            let gs = g.display().to_string();
            // info 要顺着每个封包的条目头走一遍（大封包慢），只跑第一个游戏。
            if i == 0 {
                run(&["-g", &gs, "-w", &w, "info"]);
            }
            run(&["-g", &gs, "-w", &w, "params", "export"]);
            run(&["-g", &gs, "-w", &w, "params", "import"]);
            // 主程序里写死的数据：含静态配置表代际的主程序才读得出（动态配置代际报错）。
            if crate::exe::ExeData::for_port(&g).unwrap().is_some() {
                run(&["-g", &gs, "-w", &w, "exe", "export"]);
                assert!(vnab_core::workplace::ANALYSIS_EXE.under(&work.0).is_file());
            }
            assert_eq!(
                std::fs::read(vnab_core::workplace::ARCHIVE_OUT.under(&work.0).join("params.dat")).unwrap(),
                std::fs::read(g.join("params.dat")).unwrap(),
                "{}",
                g.display()
            );
            if g.join("scr.arc").is_file() {
                let scr = g.join("scr.arc").display().to_string();
                run(&["-g", &gs, "-w", &w, "-j", "4", "pak", "extract", &scr]);
                run(&["-g", &gs, "-w", &w, "pak", "pack"]);
                let orig = std::fs::read(g.join("scr.arc")).unwrap();
                assert_eq!(std::fs::read(vnab_core::workplace::ARCHIVE_OUT.under(&work.0).join("scr.arc")).unwrap(), orig, "{} link 往返", g.display());
                run(&["-g", &gs, "-w", &w, "scr", "export", "--encoding", "auto"]);
                run(&["-g", &gs, "-w", &w, "scr", "import", "--pack"]);
                assert_eq!(std::fs::read(vnab_core::workplace::ARCHIVE_OUT.under(&work.0).join("scr.arc")).unwrap(), orig, "{} scr 往返", g.display());
            }
            if g.join("message.dat").is_file() {
                run(&["-g", &gs, "-w", &w, "msg", "export", "--no-workflow"]);
                // 按引擎自己的编码读写；加密方式按配置，所以只看能不能生成。
                let cp = crate::text::ENGINE.name();
                run(&["-g", &gs, "-w", &w, "msg", "import", "--no-workflow", "--read-encoding", "auto", "--encoding", cp]);
                assert!(vnab_core::workplace::ARCHIVE_OUT.under(&work.0).join("message.dat").is_file());
            }
            eprintln!("{:<4} 命令行往返一致", super::short(&g));
        }
    }

    /// 存档：每个有 Save / Save_chs 的样本导出（编码每个文件试出来）再写回，写回的和原文件逐字节相同。工作目录在临时目录。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_save_round_trip() {
        for g in super::games().into_iter().filter(|g| g.join("Save").is_dir() || g.join("Save_chs").is_dir()) {
            let work = Temp::new("save");
            let (w, gs) = (work.0.display().to_string(), g.display().to_string());
            let mut forced = Vec::new();
            for dir in ["Save", "Save_chs"].into_iter().filter(|d| g.join(d).is_dir()) {
                let src = g.join(dir).display().to_string();
                let task = Task::silent();
                let args: Vec<String> = ["-g", &gs, "-w", &w, "save", "export", &src].iter().map(|s| (*s).to_owned()).collect();
                if crate::cmd::run(&args, &task).is_err() {
                    // 解得开的不止一种、游戏数据里又核对不了（汉化程序写的存档，message.dat 还是原版）：要报错让用户指定。
                    assert!(task.errors().iter().all(|e| e.error.contains("--encoding")), "{dir}: {:?}", task.errors());
                    run(&["-g", &gs, "-w", &w, "save", "export", &src, "--encoding", "gbk"]);
                    forced.push(dir);
                }
            }
            run(&["-g", &gs, "-w", &w, "save", "import"]);
            let mut n = 0;
            for dir in ["Save", "Save_chs"] {
                for e in std::fs::read_dir(vnab_core::workplace::SAVE_OUT.under(&work.0).join(dir)).into_iter().flatten().flatten() {
                    let orig = std::fs::read(g.join(dir).join(e.file_name())).unwrap();
                    assert!(std::fs::read(e.path()).unwrap() == orig, "{} {dir}/{}", g.display(), e.file_name().to_string_lossy());
                    n += 1;
                }
            }
            eprintln!("{:<4} 存档 {n} 个文件往返一致（要指定 gbk 的：{forced:?}）", super::short(&g));
        }
    }

    /// 资源浏览：根目录、每个封包的第一层能列出（分组时每个成员只出现一次）；每个封包挑几个成员预览不出错；
    /// 补齐差分打开时列表不变（只改预览）。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_browse() {
        let engine: &'static dyn Engine = &crate::ENGINE;
        for g in super::games_with("scr.arc") {
            let game = engine.open(&g).unwrap();
            let settings = vnab_core::browse::EngineSettings::new();
            let task = Task::silent();
            let root = game.children(&Loc::Path(g.clone()), &settings).unwrap();
            assert!(root.iter().any(|it| it.kind == ItemKind::Archive));
            let mut shown = 0;
            for arc in root.iter().filter(|it| it.kind == ItemKind::Archive) {
                // 每个封包：一路往下找到成员，预览前 3 个。
                let mut level = game.children(&arc.loc, &settings).unwrap();
                while let Some(first) = level.first().filter(|it| it.kind != ItemKind::File).cloned() {
                    level = game.children(&first.loc, &settings).unwrap();
                }
                for it in level.iter().filter(|it| it.kind == ItemKind::File).take(3) {
                    let c = game.load(&it.loc, &settings, &task).unwrap_or_else(|e| panic!("{} {}: {e:#}", g.display(), it.loc.name()));
                    if let Body::Image(frames) | Body::Animation { frames, .. } = &c.body {
                        assert!(frames.iter().all(|f| f.pixels.len() == (f.width * f.height * 4) as usize));
                    }
                    shown += 1;
                }
            }
            let mut kept = 0;
            for arc in root.iter().filter(|it| it.kind == ItemKind::Archive && it.name.to_lowercase().starts_with("cg")).take(1) {
                let items = game.children(&arc.loc, &settings).unwrap();
                kept += items.len();
                if let Some(it) = items.iter().find(|it| it.kind == ItemKind::File) {
                    let c = game.load(&it.loc, &settings, &task).unwrap();
                    assert!(matches!(c.body, Body::Image(_) | Body::Animation { .. }), "{}", it.loc.name());
                }
            }
            eprintln!("{:<4} 预览 {shown} 个成员，cg 封包第一层列出 {kept} 个", super::short(&g));
        }
    }

    /// 立绘查看器的数据：建图库、渲染每页第一组的第一个方案、导出到临时目录。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_gallery() {
        for g in super::games_with("scr.arc") {
            let task = Task::silent();
            let params = Params::load(&g).unwrap();
            let work = Temp::new("gallery");
            let gal: Arc<dyn Gallery> = Arc::new(crate::gallery::ParamsGallery::open(&g, &work.0, &params, false, &task).unwrap());
            let index = gal.index();
            let mut picked = Vec::new();
            for items in index.iter().take(4).map(|c| &c.items) {
                if let Some(item) = items.first().map(|i| &i.key)
                    && let Some((v, _)) = gal.variants(item).first()
                {
                    let frames = gal.render(item, v, &task).unwrap();
                    assert!(!frames.is_empty());
                    picked.push((item.clone(), v.clone()));
                }
            }
            if let Some((k, _)) = gal.backgrounds().first() {
                assert!(gal.background(k).unwrap().is_some());
            }
            let out = vnab_core::workplace::GALLERY.under(&work.0);
            let n = gal.export(&picked, &out, &task).unwrap();
            assert!(task.errors().is_empty() && (picked.is_empty() || n > 0));
            assert!(Path::new(&out).is_dir() || picked.is_empty());
            eprintln!("{:<4} 图库 {} 类，导出 {n} 张", super::short(&g), index.len());
        }
    }

    /// 往下找文件（虚拟文件夹关掉后封包一层就是全部成员，封包里的目录再往下一层）。
    fn files_under(game: &dyn vnab_core::engine::Game, loc: &Loc, settings: &vnab_core::browse::EngineSettings, depth: usize) -> Vec<vnab_core::browse::Item> {
        let mut out = Vec::new();
        for it in game.children(loc, settings).unwrap_or_default() {
            match it.kind {
                ItemKind::File => out.push(it),
                _ if depth > 0 => out.extend(files_under(game, &it.loc, settings, depth - 1)),
                _ => {}
            }
        }
        out
    }

    /// `.anm` 预览是带播放程序的 Body::Animation：每秒 30 拍，图号都在帧数以内（隐藏步为 None），至少有一步停留。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_anm_animation() {
        let engine: &'static dyn Engine = &crate::ENGINE;
        let mut total = 0;
        for g in super::games_with("scr.arc") {
            let game = engine.open(&g).unwrap();
            let settings = vnab_core::browse::EngineSettings::new();
            let task = Task::silent();
            let root = game.children(&Loc::Path(g.clone()), &settings).unwrap();
            let mut seen = 0;
            for arc in root.iter().filter(|it| it.kind == ItemKind::Archive) {
                for it in files_under(game.as_ref(), &arc.loc, &settings, 1).into_iter().filter(|it| it.name.to_lowercase().ends_with(".anm")) {
                    if seen >= 4 {
                        break;
                    }
                    let c = game.load(&it.loc, &settings, &task).unwrap_or_else(|e| panic!("{} {}: {e:#}", g.display(), it.loc.name()));
                    match &c.body {
                        Body::Animation { frames, anim } => {
                            assert!(!anim.steps.is_empty() && (anim.ticks_per_second - 30.0).abs() < f64::EPSILON, "{}", it.name);
                            assert!(anim.steps.iter().all(|s| s.frame.is_none_or(|k| k < frames.len())), "{}", it.name);
                            assert!(frames.iter().all(|f| f.delay_ms == 0 && f.pixels.len() == (f.width * f.height * 4) as usize));
                            let hidden = anim.steps.iter().filter(|s| s.frame.is_none()).count();
                            eprintln!(
                                "{:<4} {}：{} 帧，{} 步（隐藏 {hidden}），{}",
                                super::short(&g),
                                it.loc.name(),
                                frames.len(),
                                anim.steps.len(),
                                if anim.looping { "循环" } else { "播完停住" }
                            );
                            seen += 1;
                        }
                        // 只有命令表、没有图片的 .anm（图片在别的 .plt 里）。
                        Body::Image(frames) => assert!(frames.is_empty(), "{}", it.name),
                        _ => panic!("{}: 不是图片", it.name),
                    }
                }
            }
            total += seen;
        }
        assert!(total > 0, "样本里没有带图片的 .anm");
    }

    /// 立绘查看器的信息面板与两种导出：裁边（各帧共用一个框，不大于画布）、带背景（贴满画布，不裁边）。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_gallery_info_export() {
        use vnab_core::engine::GalleryExport;
        for g in super::games_with("scr.arc") {
            let task = Task::silent();
            let params = Params::load(&g).unwrap();
            let work = Temp::new("gallery-export");
            let gal = crate::gallery::ParamsGallery::open(&g, &work.0, &params, false, &task).unwrap();
            let hidden = gal.index().iter().map(|c| c.items.len()).sum::<usize>();
            let gal = gal.with_show_other(true);
            assert!(gal.index().iter().map(|c| c.items.len()).sum::<usize>() >= hidden);
            let mut picked = Vec::new();
            for items in gal.index().iter().take(3).map(|c| c.items.clone()) {
                if let Some(item) = items.first().map(|i| &i.key)
                    && let Some((v, _)) = gal.variants(item).first()
                {
                    let info = gal.info(item, v).unwrap();
                    assert!(!info.layers.is_empty() && info.canvas.0 > 0 && info.canvas.1 > 0 && info.frames >= 1, "{item}/{v}");
                    assert!(info.layers.iter().all(|l| !l.source.is_empty()));
                    eprintln!(
                        "{:<4} {} [{}] {}×{}，{} 帧：{}",
                        super::short(&g),
                        info.group,
                        info.kind,
                        info.canvas.0,
                        info.canvas.1,
                        info.frames,
                        info.layers
                            .iter()
                            .map(|l| format!("{}@{},{} {}×{} ({})", l.name, l.offset.0, l.offset.1, l.size.0, l.size.1, l.source))
                            .collect::<Vec<_>>()
                            .join(" + ")
                    );
                    picked.push((item.clone(), v.clone(), info.canvas));
                }
            }
            let items: Vec<(String, String)> = picked.iter().map(|(i, v, _)| (i.clone(), v.clone())).collect();
            let bg = vnab_core::browse::Frame { width: 4, height: 4, channels: 3, pixels: vec![40; 48], delay_ms: 0 };
            for (tag, options) in [("trim", GalleryExport { trim: true, background: None }), ("bg", GalleryExport { trim: true, background: Some(bg.clone()) })]
            {
                let out = work.0.join(tag);
                let n = gal.export_with(&items, &out, &options, &task).unwrap();
                assert!(task.errors().is_empty() && (items.is_empty() || n > 0));
                for (item, v, canvas) in &picked {
                    let name = gal.plan_name(item, v).unwrap();
                    let file = if out.join(format!("{name}.png")).is_file() { out.join(format!("{name}.png")) } else { out.join(&name).join("0000.png") };
                    let f = crate::pic::png::decode(&std::fs::read(&file).unwrap()).unwrap();
                    if options.background.is_some() {
                        assert_eq!((f.width, f.height), *canvas, "{}", file.display());
                    } else {
                        assert!(f.width <= canvas.0 && f.height <= canvas.1, "{}", file.display());
                    }
                }
            }
        }
    }

    /// 读一个 TOML 文件（解析不了就失败）。
    fn read_toml(p: &Path) -> toml::Table {
        let text = std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        toml::from_str(&text).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
    }

    fn count_files(dir: &Path, ext: &str) -> usize {
        std::fs::read_dir(dir).map_or(0, |rd| rd.flatten().filter(|e| e.path().extension().is_some_and(|x| x == ext)).count())
    }

    /// 包里的统计：native 事件、带 core 的 native、`{native:…}` 文字、unresolved。
    #[derive(Default, Debug, Clone, Copy)]
    struct Stats {
        native: usize,
        core: usize,
        native_text: usize,
        unresolved: usize,
    }

    impl std::ops::AddAssign for Stats {
        fn add_assign(&mut self, o: Self) {
            self.native += o.native;
            self.core += o.core;
            self.native_text += o.native_text;
            self.unresolved += o.unresolved;
        }
    }

    /// 核对一个导出的包：清单（标题、起始场景）、台词数、场景数、IR 文件数和源一致，全部 TOML 能解析，事件合规范，
    /// 组合在顶层、部件位置是绝对的（位置项的坐标）。
    fn check_package(g: &Path, out: &Path, ir: bool) -> Stats {
        let params = Params::load(g).unwrap();
        let m = read_toml(&out.join("manifest.toml"));
        assert_eq!(m["package"]["version"].as_integer(), Some(2));
        assert_eq!(m["source"]["engine"].as_str(), Some("params"));
        assert_eq!(m["source"]["engine_version"].as_str(), params.header.strip_prefix("[SCR-PARAMS]"));
        assert_eq!(m["source"]["title"].as_str(), Some(params.system.title.as_str()));
        let entry = m["source"]["entry"].as_str().unwrap();
        assert!(out.join("scenes").join(format!("{entry}.toml")).is_file(), "{entry}");
        assert_eq!(m["screen"]["width"].as_integer(), Some(i64::from(params.system.width)));
        assert_eq!(m["screen"]["height"].as_integer(), Some(i64::from(params.system.height)));
        assert!((m["time"]["native_tick"].as_float().unwrap() - 1000.0 / 30.0).abs() < 1e-6);
        let lang = m["text"]["source_lang"].as_str().unwrap().to_owned();
        let dialogue = read_toml(&out.join("dialogue.toml"));
        let lines = dialogue.get("line").and_then(|v| v.as_array()).map_or(0, Vec::len);
        let scripts = std::fs::read(g.join("scr.arc")).ok().map_or(0, |b| Archive::parse(&b).unwrap().entries.len());
        let mut stats = Stats::default();
        if let Ok(b) = std::fs::read(g.join("message.dat")) {
            let msg = MessageFile::parse(&b).unwrap();
            assert_eq!(lines, msg.bodies.len(), "{} 台词数", g.display());
            let voices: usize = dialogue["line"].as_array().unwrap().iter().filter_map(|l| l.get("voices")?.as_array().map(Vec::len)).sum();
            assert_eq!(voices, msg.bodies.iter().map(|b| b.voices.iter().filter(|v| !v.is_empty()).count()).sum::<usize>());
            let text = read_toml(&out.join("text").join(format!("{lang}.toml")));
            assert_eq!(text["lines"].as_table().unwrap().len(), msg.bodies.len());
            assert_eq!(text["choices"].as_table().unwrap().len(), msg.choices.len());
            for table in text.values().filter_map(|t| t.as_table()) {
                for v in table.values() {
                    let v = v.as_str().unwrap();
                    vnab_core::port::check_text(v).unwrap();
                    stats.native_text += v.matches("{native:").count();
                }
            }
        }
        assert_eq!(count_files(&out.join("scenes"), "toml"), scripts, "{} 场景数", g.display());
        assert_eq!(count_files(&out.join("ir"), "toml"), if ir { scripts } else { 0 }, "{} IR 数", g.display());
        for f in [
            "characters.toml",
            "variables.toml",
            "gallery.toml",
            "resources/index.toml",
            "ext/params/engine.toml",
            "ext/params/anim.toml",
            "ext/params/params.toml",
        ] {
            read_toml(&out.join(f));
        }
        assert!(!out.join("ext/params/message_voices.toml").exists());
        // 资源 id 唯一（不分大小写）；没有猜出来的部位、人物；动画帧时长不写 0。
        let index = read_toml(&out.join("resources/index.toml"));
        let mut ids = std::collections::HashSet::new();
        for r in index.get("resource").and_then(|v| v.as_array()).into_iter().flatten() {
            assert!(ids.insert(r["id"].as_str().unwrap().to_lowercase()), "{r:?}");
            assert!(!["bg", "sprite-part", "ui"].contains(&r["kind"].as_str().unwrap()), "{r:?}");
            assert!(vnab_core::port::KINDS.contains(&r["kind"].as_str().unwrap()), "{r:?}");
            for f in r.get("frames").and_then(|f| f.as_array()).into_iter().flatten() {
                assert_ne!(f.get("delay_ms").and_then(|d| d.as_integer()), Some(0), "{r:?}");
            }
        }
        stats.unresolved = index.get("unresolved").and_then(|v| v.as_array()).map_or(0, Vec::len);
        // 组合：顶层，没有人物；位置项的部件在它的坐标上。
        let chars = read_toml(&out.join("characters.toml"));
        assert!(chars.get("character").and_then(|c| c.as_array()).is_none_or(Vec::is_empty));
        let layouts = chars.get("layout").and_then(|c| c.as_array()).cloned().unwrap_or_default();
        assert_eq!(layouts.len(), params.pattern.layer_sets.iter().filter(|s| !s.is_empty()).count());
        for l in &layouts {
            let set: usize = l["id"].as_str().unwrap().strip_prefix("set/").unwrap().parse().unwrap();
            let items: Vec<_> = params.pattern.layer_sets[set].iter().map(|&i| &params.pattern.items[i as usize]).collect();
            if let ([item], [part]) = (items.as_slice(), l["parts"].as_array().unwrap().as_slice())
                && let Some(p) = &item.position
            {
                let at = part.get("offset").map_or([0, 0], |o| [o[0].as_integer().unwrap(), o[1].as_integer().unwrap()]);
                assert_eq!(at, [i64::from(p.x as i32), i64::from(p.y as i32)], "{l:?}");
            }
        }
        for e in std::fs::read_dir(out.join("scenes")).into_iter().flatten().flatten() {
            let t = read_toml(&e.path());
            for ev in t.get("event").and_then(|v| v.as_array()).into_iter().flatten() {
                let ev = ev.as_table().unwrap();
                vnab_core::port::check_event(ev).unwrap_or_else(|x| panic!("{} {ev:?}: {x:#}", e.path().display()));
                assert!(ev.get("source").is_some());
                if ev["op"].as_str() == Some("native") {
                    stats.native += 1;
                    stats.core += usize::from(ev.get("core").and_then(|c| c.as_bool()) == Some(true));
                }
            }
        }
        stats
    }

    /// 移植数据包（不导出资源）：每个样本游戏导出到临时目录，核对后删除。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_port_no_resources() {
        let engine: &'static dyn Engine = &crate::ENGINE;
        let mut total = Stats::default();
        for g in super::games() {
            let tmp = Temp::new("port");
            let task = Task::silent();
            let game = engine.open(&g).unwrap();
            let opts = vnab_core::port::PortOptions { resources: false, ir: true, ..Default::default() };
            let summary = game.export_port(&tmp.0, &opts, &Default::default(), &task).unwrap_or_else(|e| panic!("{}: {e:#} {:?}", g.display(), task.errors()));
            let st = check_package(&g, &tmp.0, true);
            assert_eq!(tmp.0.join("ext/params/exe.toml").is_file(), crate::exe::ExeData::for_port(&g).unwrap().is_some(), "{}", g.display());
            total += st;
            eprintln!("{:<4} {summary}；{st:?}", super::short(&g));
        }
        eprintln!("合计 {total:?}");
    }

    /// 移植数据包（含资源）：封包最小的一个样本游戏；索引里的资源数 = 封包成员数（scr.arc 除外），文件都在。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_port_with_resources() {
        let size = |g: &Path| crate::cmd::archives(g).unwrap().iter().map(|p| std::fs::metadata(p).map_or(0, |m| m.len())).sum::<u64>();
        let g = super::games_with("scr.arc").into_iter().min_by_key(|g| size(g)).unwrap();
        let tmp = Temp::new("port-res");
        let task = Task::silent();
        let game = crate::ENGINE.open(&g).unwrap();
        let summary =
            game.export_port(&tmp.0, &vnab_core::port::PortOptions { resources: true, ir: false, ..Default::default() }, &Default::default(), &task).unwrap();
        let st = check_package(&g, &tmp.0, false);
        let index = read_toml(&tmp.0.join("resources/index.toml"));
        let res = index["resource"].as_array().unwrap();
        let members: usize = crate::cmd::archives(&g)
            .unwrap()
            .iter()
            .filter(|p| !p.file_stem().unwrap().to_string_lossy().eq_ignore_ascii_case("scr"))
            .map(|p| Archive::parse_partial(&std::fs::read(p).unwrap()).unwrap().entries.len())
            .sum();
        assert_eq!(res.len(), members);
        for r in res {
            let path = tmp.0.join("resources").join(r["path"].as_str().unwrap());
            assert!(path.is_file(), "{}", path.display());
            if let Some(frames) = r.get("frames").and_then(|f| f.as_array()) {
                for f in frames {
                    assert!(tmp.0.join("resources").join(f["path"].as_str().unwrap()).is_file());
                }
            }
        }
        let chars = read_toml(&tmp.0.join("characters.toml"));
        eprintln!("{} {summary}；组合 {}；{st:?}", super::short(&g), chars.get("layout").and_then(|c| c.as_array()).map_or(0, Vec::len));
    }

    /// 游戏分析：每个样本输出结构化概览（徽章、标题、摘要、悬停卡片、含 params.dat 文件头的键值与含全部封包的表）。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_analyze() {
        use vnab_core::log::{Record, overview};

        let engine: &'static dyn Engine = &crate::ENGINE;
        for g in super::games() {
            let facts = engine.open(&g).unwrap().analyze();
            let header = Params::load(&g).unwrap().header;
            let (meta, grp) = overview::parse("Atelier Kaguya params", facts);
            assert!(meta.badge.as_deref().is_some_and(|b| b.starts_with("params")), "{}: {meta:?}", g.display());
            assert!(meta.title.is_some() && meta.summary.is_some() && meta.tip.is_some(), "{}: {meta:?}", g.display());
            let ver = header.strip_prefix("[SCR-PARAMS]").unwrap_or(&header);
            assert!(meta.title.as_deref().is_some_and(|t| t.contains(ver)), "{}: 缺 {ver} ({meta:?})", g.display());
            let table_rows: Vec<&str> = grp
                .body
                .iter()
                .filter_map(|r| if let Record::Table(t) = r { Some(t) } else { None })
                .flat_map(|t| t.rows.iter().filter_map(|row| row.first().map(String::as_str)))
                .collect();
            for arc in crate::cmd::archives(&g).unwrap() {
                let name = arc.file_name().unwrap().to_string_lossy().into_owned();
                assert!(table_rows.contains(&name.as_str()), "{} 缺 {name}: {table_rows:?}", g.display());
            }
            eprintln!("{:<4} 概览 {:?} / {:?}", super::short(&g), meta.badge, meta.summary);
        }
    }

    /// 递归复制目录。
    fn copy_dir(from: &Path, to: &Path) {
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let (src, dst) = (e.path(), to.join(e.file_name()));
            if src.is_dir() {
                copy_dir(&src, &dst);
            } else {
                std::fs::create_dir_all(to).unwrap();
                std::fs::copy(&src, &dst).unwrap();
            }
        }
    }

    fn count_tree(dir: &Path) -> usize {
        std::fs::read_dir(dir).map_or(0, |rd| rd.flatten().map(|e| if e.path().is_dir() { count_tree(&e.path()) } else { 1 }).sum())
    }

    /// 成员级工具：封包最小的样本游戏，工作目录换成临时目录，真的跑一遍。
    /// 单个脚本反汇编（只出这一个 txt）→ 回编并打包（新 scr.arc 里这个脚本与原版逐字节相同）；
    /// 单张图导出（只出这一张）→ 原样放进 fix_finish 转回（pic\new 里只有这一张）→ 回封。每个封包都有列出 / 解包。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_item_tools() {
        use vnab_core::browse::{EngineSettings, Item};
        let size = |g: &Path| crate::cmd::archives(g).unwrap().iter().map(|p| std::fs::metadata(p).map_or(0, |m| m.len())).sum::<u64>();
        let g = super::games_with("scr.arc").into_iter().min_by_key(|g| size(g)).unwrap();
        let engine: &'static dyn Engine = &crate::ENGINE;
        let game = engine.open(&g).unwrap();
        let settings = EngineSettings::new();
        let opts = crate::browse::Opts::from(&settings);
        let tmp = Temp::new("item-tools");
        let work = tmp.0.clone();
        // 工具的存在判断看工作目录：这里换成临时目录。
        let pg = crate::browse::ParamsGame::open_with(&crate::ENGINE, &g, work.clone()).unwrap();
        let run = |args: &[String]| {
            let mut full = vec!["-g".to_owned(), g.display().to_string(), "-w".to_owned(), work.display().to_string()];
            full.extend(args.iter().cloned());
            let task = Task::silent();
            engine.run(&full, &task).unwrap_or_else(|e| panic!("{full:?}: {e:#} {:?}", task.errors()));
            assert!(task.errors().is_empty(), "{full:?}: {:?}", task.errors());
        };
        let tools_of = |it: &Item| crate::browse::tools::item_tools(&opts, &pg, it);
        let files_under = |it: &Item| -> Vec<Item> {
            let mut level = game.children(&it.loc, &settings).unwrap();
            while !level.iter().any(|x| x.kind == ItemKind::File)
                && let Some(first) = level.first().cloned()
            {
                level = game.children(&first.loc, &settings).unwrap();
            }
            level.into_iter().filter(|x| x.kind == ItemKind::File).collect()
        };
        let root = game.children(&Loc::Path(g.clone()), &settings).unwrap();
        let arcs: Vec<&Item> = root.iter().filter(|it| it.kind == ItemKind::Archive).collect();
        for arc in &arcs {
            let t = game.item_tools(arc, &settings);
            assert!(t.iter().any(|x| x.args[..2] == ["pak", "list"]) && t.iter().any(|x| x.args[..2] == ["pak", "extract"]), "{}", arc.name);
            assert!(t.iter().all(|x| !x.args.contains(&"-g".to_owned())));
        }

        // 脚本
        let scr = arcs.iter().find(|a| a.name.eq_ignore_ascii_case("scr.arc")).unwrap();
        let script = files_under(scr).into_iter().find(|x| x.name.to_lowercase().ends_with(".scr")).unwrap();
        let disasm = tools_of(&script).into_iter().find(|x| x.args[..2] == ["scr", "export"]).unwrap();
        run(&disasm.args);
        assert_eq!(count_files(&crate::cmd::scr::txt_dir(&work), "txt"), 1, "只反汇编这一个");
        let pack = tools_of(&script).into_iter().find(|x| x.args[..2] == ["scr", "import"] && x.args.contains(&"--pack".to_owned())).unwrap();
        run(&pack.args);
        let orig = std::fs::read(g.join("scr.arc")).unwrap();
        let new = std::fs::read(vnab_core::workplace::ARCHIVE_OUT.under(&work).join("scr.arc")).unwrap();
        let (oa, na) = (Archive::parse(&orig).unwrap(), Archive::parse(&new).unwrap());
        assert_eq!(oa.entries.len(), na.entries.len());
        let member = |a: &Archive, b: &[u8]| {
            let e = a.entries.iter().find(|e| e.name.eq_ignore_ascii_case(&script.name)).unwrap();
            e.decode(a.payload(b, e), a.version, None).unwrap()
        };
        assert!(member(&oa, &orig) == member(&na, &new), "{} 回编后不同", script.name);

        // 图片：第一个有图片成员的封包。
        let (pic_arc, image) =
            arcs.iter().find_map(|a| files_under(a).into_iter().find(|x| crate::browse::tools::is_image_name(&x.name)).map(|x| (*a, x))).unwrap();
        let stem = pic_arc.name.rsplit_once('.').unwrap().0.to_lowercase();
        let export = tools_of(&image).into_iter().find(|x| x.args[..2] == ["pic", "export"]).unwrap();
        run(&export.args);
        let png = vnab_core::workplace::PIC_PNG.under(&work).join(&stem);
        assert_eq!(count_tree(&png), 1, "只导出这一张");
        copy_dir(&png, &vnab_core::workplace::PIC_FIX_FINISH.under(&work).join(&stem));
        let t = tools_of(&image);
        run(&t.iter().find(|x| x.args[..2] == ["pic", "convert"]).unwrap().args);
        assert_eq!(count_tree(&vnab_core::workplace::PIC_NEW.under(&work).join(&stem)), 1);
        run(&tools_of(pic_arc).iter().find(|x| x.args[..2] == ["pic", "import"]).unwrap().args);
        assert!(vnab_core::workplace::ARCHIVE_OUT.under(&work).join(format!("{stem}.arc")).is_file());
        eprintln!("{} 脚本 {}、图片 {stem}:{} 的成员工具都跑通", super::short(&g), script.name, image.name);
    }
}
