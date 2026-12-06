//! `vnab cs info`：游戏概览——目录、去重密钥与宿主表概况、封包汇总表与虚拟路径。

use std::collections::BTreeMap;

use anyhow::Result;
use vnab_core::log::{Cat, Group, Line, Pairs, Table, count, path, size};
use vnab_kit::cli::{InfoArchive, InfoArgs, InfoFact, InfoReport};

use crate::game::{Game, ext_of, file_name};

pub fn info(game: &mut Game, args: &InfoArgs) -> Result<()> {
    let task = game.task.clone();
    let root = game.root()?.to_path_buf();
    let work = game.work.clone();
    let bases = [work.as_path(), root.as_path()];

    let exes = match crate::int::game_exes(&root) {
        Ok(list) => list,
        Err(e) => {
            task.put(Line::warn(Cat::Read, format!("{e:#}")));
            Vec::new()
        }
    };
    let exe_names: Vec<String> = exes.iter().map(|p| file_name(p)).collect();
    let exe_keys = crate::int::game_keys(&root);
    let key_source = crate::int::game_key_source(&root);
    let host_summary = crate::game::host_tables_summary(&root);

    let patches = game.patches()?.clone();
    let patch_names: Vec<String> = patches.list.iter().map(|a| a.name()).collect();
    let opened = game.open_all()?;

    if args.toml {
        let mut report = InfoReport {
            engine: "cs".to_owned(),
            title: game.title(),
            game_dir: root.clone(),
            work_dir: work.clone(),
            extra_columns: vec![
                ("compression".to_owned(), tr!("压缩", "Compression").to_owned(), false),
                ("kinds".to_owned(), tr!("种类", "Kinds").to_owned(), false),
            ],
            ..InfoReport::default()
        };
        if !exe_names.is_empty() {
            report.facts.push(InfoFact::new(tr!("主程序", "Executable"), exe_names.join(" · ")));
        }
        push_key_facts_toml(&mut report.facts, &exe_keys, &key_source);
        report.facts.push(InfoFact::new(tr!("编码", "Encoding"), crate::text::ENGINE.name()));
        if let Some(hs) = &host_summary {
            report.facts.push(InfoFact::new(tr!("宿主表", "Host tables"), hs.clone()));
        }
        if !patch_names.is_empty() {
            report.facts.push(InfoFact::new(tr!("补丁顺序", "Patch order"), patch_names.join(" → ")));
        }
        for int in &opened {
            let a = &int.archive;
            let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
            for e in &a.entries {
                *kinds.entry(ext_of(&e.name)).or_default() += 1;
            }
            let mut summary: Vec<String> = kinds.iter().take(6).map(|(k, n)| format!("{} {}", if k.is_empty() { "-" } else { k }, count(*n))).collect();
            if kinds.len() > 6 {
                summary.push("…".to_owned());
            }
            let up = (0..a.entries.len()).filter(|&i| game.update_of(int, i).is_some()).count();
            let is_patch = crate::merged::patch_number(&int.name()).is_some();
            let crypt = match (is_patch, a.seed) {
                (true, Some(_)) => tr!("补丁 · Blowfish-LE", "Patch · Blowfish-LE").to_owned(),
                (true, None) => tr!("补丁", "Patch").to_owned(),
                (false, Some(_)) => "Blowfish-LE".to_owned(),
                (false, None) => tr!("无", "None").to_owned(),
            };
            let mut extra = BTreeMap::new();
            extra.insert("compression".to_owned(), crate::game::archive_compression_summary(a).to_owned());
            if let Some(seed) = a.seed {
                extra.insert("seed".to_owned(), format!("0x{seed:08X}"));
                extra.insert("data_key".to_owned(), format!("0x{:08X}", crate::int::data_key(seed)));
            }
            extra.insert("kinds".to_owned(), summary.join(" · "));
            report.archives.push(InfoArchive {
                path: int.name(),
                members: a.entries.len(),
                updated: up,
                size: int.bytes().len() as u64,
                encryption: crypt,
                extra,
            });
        }
        report.emit(args, &task)?;
        return task.summary();
    }

    let mut kv = Pairs::new(game.title());
    kv.add(tr!("游戏目录", "Game dir"), root.display().to_string());
    let work_shown = path(&work, &[root.as_path()]);
    let work_val = if work.exists() { work_shown } else { trf!("{work_shown}（未创建）", "{work_shown} (not created)") };
    kv.add(tr!("工作目录", "Work dir"), work_val).full = work.display().to_string();
    kv.add(tr!("引擎", "Engine"), "CatSystem2 · KIF (INT)");
    if !exe_names.is_empty() {
        kv.add(tr!("主程序", "Executable"), exe_names.join(" · "));
    }
    push_key_pairs(&mut kv, &exe_keys, &key_source);
    kv.add(tr!("编码", "Encoding"), crate::text::ENGINE.name());
    if let Some(hs) = host_summary {
        kv.add(tr!("宿主表", "Host tables"), hs);
    }
    if !patch_names.is_empty() {
        kv.add(tr!("补丁顺序", "Patch order"), patch_names.join(" → "));
    }
    task.put(kv);

    let mut arc_rows = Vec::with_capacity(opened.len());
    let mut total_members = 0usize;
    let mut total_updates = 0usize;
    for int in &opened {
        let a = &int.archive;
        let members = a.entries.len();
        let up = (0..members).filter(|&i| game.update_of(int, i).is_some()).count();
        let is_patch = crate::merged::patch_number(&int.name()).is_some();
        let comp = crate::game::archive_compression_summary(a);
        let enc = match (is_patch, a.encrypted()) {
            (true, true) => tr!("补丁 · Blowfish-LE", "Patch · Blowfish-LE"),
            (true, false) => tr!("补丁", "Patch"),
            (false, true) => "Blowfish-LE",
            (false, false) => tr!("无", "None"),
        };
        total_members += members;
        total_updates += up;
        arc_rows.push((int.name(), members, up, int.bytes().len() as u64, comp, enc));
    }

    let members_val = if total_updates > 0 {
        trf!("{}（{}）", "{} ({})", crate::many(total_members, "成员", "members"), crate::many(total_updates, "update", "updates"))
    } else {
        crate::many(total_members, "成员", "members")
    };
    if !arc_rows.is_empty() {
        let any_update = total_updates > 0;
        let mut cols: Vec<&str> = vec![tr!("封包", "Archive"), tr!("成员>", "Members>")];
        if any_update {
            cols.push("update>");
        }
        cols.push(tr!("大小>", "Size>"));
        cols.push(tr!("压缩", "Compression"));
        cols.push(tr!("加密", "Encryption"));
        let mut table = Table::new(&cols);
        for (name, members, up, bytes, comp, enc) in arc_rows {
            let mut r = vec![name, count(members)];
            if any_update {
                r.push(count(up));
            }
            r.push(size(bytes));
            r.push(comp.to_owned());
            r.push(enc.to_owned());
            table.row(r);
        }
        let mut g = Group::new(Line::info(Cat::Read, crate::many(opened.len(), "封包", "archives")).value(members_val.clone())).with(table);
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }

    let loose: Vec<String> = std::fs::read_dir(&root)?
        .map(|e| Ok(file_name(&e?.path())))
        .collect::<Result<Vec<_>>>()?
        .into_iter()
        .filter(|n| matches!(ext_of(n).as_str(), "hg3" | "hg2" | "dfn" | "xml" | "cst" | "kcs"))
        .collect();
    if !loose.is_empty() {
        let mut g = Group::new(Line::info(Cat::Read, crate::many(loose.len(), "散文件", "loose files"))).list(&loose);
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }

    let vp = game.vpaths()?.clone();
    let used: Vec<&crate::vpath::Category> = vp.used(|p| !p.is_empty() && root.join(p).exists()).collect();
    if !used.is_empty() {
        let mut t = Table::new(&[tr!("类别", "Category"), tr!("封包", "Archive"), tr!("扩展名", "Ext"), tr!("散文件目录", "Loose dir"), tr!("声音", "Voice")]);
        for c in &used {
            let loose_dir = if root.join(&c.dir).is_dir() { format!("{}\\", c.dir) } else { String::new() };
            t.row([c.name.clone(), c.int.clone(), format!(".{}", c.ext), loose_dir, c.voice.clone().unwrap_or_default()]);
        }
        let xml = root.join("config").join("startup.xml");
        let head = Line::info(Cat::Config, trf!("虚拟路径（{}）", "Virtual paths ({})", path(&xml, &bases))).full_path(&xml).value(crate::many(
            used.len(),
            "类别",
            "categories",
        ));
        let mut g = Group::new(head).with(t);
        if args.all {
            g = g.all().open();
        }
        task.put(g);
    }

    task.total(Line::ok(Cat::Overview, format!("{} · {members_val}", crate::many(opened.len(), "封包", "archives"))));
    task.summary()
}

fn format_exe_key_val(k: &crate::int::ExeKeys) -> String {
    let bf = String::from_utf8_lossy(&k.blowfish);
    let pass = crate::text::decode(&k.passphrase, crate::text::ENGINE);
    trf!("0x{:08X} · Blowfish-LE(\"{bf}\") · 口令 \"{pass}\"", "0x{:08X} · Blowfish-LE(\"{bf}\") · pass \"{pass}\"", k.name_key.0)
}

fn collect_key_facts(
    exe_keys: &Result<Vec<(std::path::PathBuf, crate::int::ExeKeys)>>, key_source: &Result<Option<(crate::int::NameKey, crate::int::KeySource)>>,
) -> Vec<InfoFact> {
    let mut facts = Vec::new();
    if let Ok(list) = exe_keys
        && !list.is_empty()
    {
        let first = &list[0].1;
        let same = list.iter().all(|(_, k)| k.name_key == first.name_key && k.blowfish == first.blowfish && k.passphrase == first.passphrase);
        if same {
            let note = if list.len() == 1 {
                trf!("{} 的 V_CODE2", "V_CODE2 of {}", file_name(&list[0].0))
            } else {
                trf!("{} 个 exe 的 V_CODE2 一致", "V_CODE2 matches across {} exes", list.len())
            };
            facts.push(InfoFact::new(tr!("密钥", "Key"), format_exe_key_val(first)).note(note));
        } else {
            for (p, k) in list {
                facts.push(InfoFact::new(tr!("密钥", "Key"), format_exe_key_val(k)).note(trf!("{} 的 V_CODE2", "V_CODE2 of {}", file_name(p))));
            }
        }
        return facts;
    }
    match key_source {
        Ok(Some((k, src))) => {
            let note = match src {
                crate::int::KeySource::Given => tr!("--name-key 指定", "given by --name-key").to_owned(),
                crate::int::KeySource::Exe(p) => trf!("{} 的 V_CODE2", "V_CODE2 of {}", file_name(p)),
                crate::int::KeySource::Found => tr!("内容签名反推", "recovered from signatures").to_owned(),
            };
            facts.push(InfoFact::new(tr!("密钥", "Key"), format!("0x{:08X}", k.0)).note(note));
        }
        Ok(None) => facts.push(InfoFact::new(tr!("密钥", "Key"), tr!("无（明文）", "None (plain)"))),
        Err(e) => facts.push(InfoFact::new(tr!("密钥", "Key"), format!("{e:#}")).warn(true)),
    }
    facts
}

fn push_key_pairs(
    kv: &mut Pairs, exe_keys: &Result<Vec<(std::path::PathBuf, crate::int::ExeKeys)>>,
    key_source: &Result<Option<(crate::int::NameKey, crate::int::KeySource)>>,
) {
    for fact in collect_key_facts(exe_keys, key_source) {
        let row = if fact.note.is_empty() { kv.add(fact.key, fact.value) } else { kv.note(fact.key, fact.value, fact.note) };
        row.warn = fact.warn;
    }
}

fn push_key_facts_toml(
    facts: &mut Vec<InfoFact>, exe_keys: &Result<Vec<(std::path::PathBuf, crate::int::ExeKeys)>>,
    key_source: &Result<Option<(crate::int::NameKey, crate::int::KeySource)>>,
) {
    facts.extend(collect_key_facts(exe_keys, key_source));
}
