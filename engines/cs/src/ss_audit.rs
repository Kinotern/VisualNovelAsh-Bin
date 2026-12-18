//! Read-only SS provenance audit. Never launches or modifies the installation.
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};
fn walk(root: &Path, files: &mut Vec<PathBuf>, depth: usize) -> Result<()> {
    anyhow::ensure!(depth <= 32, "audit recursion depth exceeded");
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_type()?.is_symlink() {
            continue;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if entry.metadata()?.file_attributes() & 0x400 != 0 {
                continue;
            }
        }
        if entry.file_type()?.is_dir() {
            walk(&entry.path(), files, depth + 1)?;
        } else if entry.file_type()?.is_file() {
            files.push(entry.path());
        }
    }
    Ok(())
}
#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME; reads all indexes and 16-byte member prefixes"]
fn ss_all_sources() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
    let out = PathBuf::from(std::env::var_os("VNAB_SS_REPORT").context("report")?);
    let key = crate::int::game_key_source(&root)?.context("key")?.0;
    let mut files = Vec::new();
    walk(&root, &mut files, 0)?;
    files.sort();
    let mut report = String::new();
    let mut index = String::from("source\tmember\tsize\tprefix16\n");
    let mut allnames = BTreeMap::<String, Vec<String>>::new();
    let mut totals = BTreeMap::<(String, String), usize>::new();
    let mut kifcount = 0;
    let mut members = 0;
    for p in files {
        let relative = p.strip_prefix(&root)?.to_string_lossy().replace('\\', "/");
        if p.extension().is_some_and(|s| s.eq_ignore_ascii_case("int")) {
            let a = crate::game::OpenInt::open(&p, Some(key)).with_context(|| relative.clone())?;
            let mut types = BTreeMap::<String, usize>::new();
            let mut unknown = BTreeSet::new();
            for (i, e) in a.archive.entries.iter().enumerate() {
                let mut prefix = [0u8; 16];
                let n = a.archive.read_at(a.bytes(), i, 0, &mut prefix)?;
                let sig = prefix[..n.min(4)].iter().map(|b| format!("{b:02x}")).collect::<String>();
                let ext = crate::game::ext_of(&e.name);
                *types.entry(ext.clone()).or_default() += 1;
                *totals.entry((ext.clone(), sig.clone())).or_default() += 1;
                if !matches!(
                    ext.as_str(),
                    "hg3"
                        | "cst"
                        | "ogg"
                        | "wav"
                        | "psz"
                        | "kcs"
                        | "kx2"
                        | "xml"
                        | "fes"
                        | "mpg"
                        | "dat"
                        | "csv"
                        | "tbl"
                        | "cl"
                        | "mot"
                        | "ptcl"
                        | "psb"
                        | "sz"
                        | "anm"
                        | "cnf"
                        | "dif"
                        | "inc"
                        | "lpb"
                        | "pfl"
                        | "txt"
                ) {
                    unknown.insert(format!("{} {} {}", e.name, e.size, sig));
                }
                if ext == "kcs" {
                    if let Ok(script) = crate::kcs::Script::parse(&a.read(i)?) {
                        for string in script.strings {
                            let text = String::from_utf8_lossy(&string.bytes);
                            if text.to_ascii_lowercase().contains("bgtone") || text.to_ascii_lowercase().contains("tonetbl") {
                                report.push_str(&format!("TONE_KCS {relative}:{} {text}\n", e.name));
                            }
                        }
                    }
                }
                if ext == "fes" {
                    let bytes = a.read(i)?;
                    let text = crate::fes::Fes::parse(&bytes).map(|f| f.text).unwrap_or_else(|_| String::from_utf8_lossy(&bytes).into_owned());
                    for line in text.lines().filter(|l| l.to_ascii_lowercase().contains("bgtone") || l.to_ascii_lowercase().contains("tonetbl")) {
                        report.push_str(&format!("TONE_FES {relative}:{} {line}\n", e.name));
                    }
                }
                if ext == "cst" {
                    if let Ok(scene) = crate::cst::Scene::parse(&a.read(i)?) {
                        for record in &scene.records {
                            if let crate::cst::Record::Command(cmd) = record {
                                if cmd.to_ascii_lowercase().contains("tonetbl") {
                                    report.push_str(&format!("TONE_REFERENCE {relative}:{} {cmd}\n", e.name));
                                }
                            }
                        }
                    }
                }
                index.push_str(&format!("{relative}\t{}\t{}\t{}\n", e.name, e.size, prefix[..n].iter().map(|b| format!("{b:02x}")).collect::<String>()));
                let stem = Path::new(&e.name).file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
                allnames.entry(stem).or_default().push(format!("{relative}:{} [{} bytes,{sig}]", e.name, e.size));
            }
            report.push_str(&format!("ARCHIVE {relative} members={} extensions={types:?}\n", a.archive.entries.len()));
            for u in unknown {
                report.push_str(&format!("OTHER {relative} {u}\n"));
            }
            kifcount += 1;
            members += a.archive.entries.len();
        } else {
            use std::io::Read;
            let mut prefix = [0; 16];
            let n = std::fs::File::open(&p)?.read(&mut prefix)?;
            index.push_str(&format!("{relative}\t<loose>\t{}\t{}\n", p.metadata()?.len(), prefix[..n].iter().map(|b| format!("{b:02x}")).collect::<String>()));
            let stem = p.file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
            allnames.entry(stem).or_default().push(format!("{relative} [loose,{} bytes]", p.metadata()?.len()));
        }
    }
    report.push_str(&format!("TOTAL recursive_archives={kifcount} members={members}\nMAGIC EXTENSION SUMMARY {totals:?}\n"));
    for (name, sources) in allnames.iter().filter(|(n, _)| ["e_hon02a", "e_kan08a", "e_kan02a", "e_rui02a"].iter().any(|q| n.starts_with(q))) {
        report.push_str(&format!("RELATED {name}: {}\n", sources.join(" | ")));
    }
    let mut missing_names = BTreeSet::new();
    for list in ["cglist.dat", "cglist_n.dat", "cglist_i.dat"] {
        let p = root.join("config").join(list);
        if !p.is_file() {
            continue;
        }
        let cg = crate::cglist::CgList::parse(&std::fs::read(&p)?)?;
        for group in cg.groups(crate::text::Codepage::Cp932) {
            for variant in group.variants {
                for name in variant.files_with(&variant.base) {
                    let sources = allnames.get(&name.to_ascii_lowercase());
                    let image_found =
                        sources.is_some_and(|ss| ss.iter().any(|s| s.to_ascii_lowercase().contains(".hg3") || s.to_ascii_lowercase().contains(".hg2")));
                    if !image_found {
                        missing_names.insert(name.clone());
                        report.push_str(&format!("CG_TABLE_NO_HG {list} group={} variant={} name={name} all_sources={sources:?}\n", group.name, variant.text));
                    }
                }
            }
        }
    }
    report.push_str(&format!("CG_TABLE_NO_HG_UNIQUE {} {missing_names:?}\n", missing_names.len()));
    std::fs::write(out.with_extension("sources.tsv"), index)?;
    std::fs::write(&out, report)?;
    println!("audit saved {}", out.display());
    Ok(())
}

#[test]
#[ignore = "requires VNAB_CS_AUDIT_GAME; native update-before-base scene subset"]
fn ss_patch_backgrounds() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
    let out = PathBuf::from(std::env::var_os("VNAB_SS_REPORT").context("report")?).with_extension("patch-bg.tsv");
    let vp = crate::game::load_vpaths(&root)?;
    anyhow::ensure!(vp.categories.iter().any(|c| c.name.eq_ignore_ascii_case("scene") && c.ext.eq_ignore_ascii_case("cst")), "no declared scene/cst category");
    let key = crate::int::game_key_source(&root)?.context("key")?.0;
    let mut images = BTreeMap::<String, Vec<String>>::new();
    for p in crate::game::archives(&root)? {
        let a = crate::game::OpenInt::open(&p, Some(key))?;
        for e in &a.archive.entries {
            if crate::game::ext_of(&e.name) == "hg3" {
                let stem = e.name.rsplit(['\\', '/']).next().unwrap_or(&e.name).rsplit_once('.').map_or(e.name.as_str(), |(s, _)| s).to_ascii_lowercase();
                images.entry(stem).or_default().push(format!("{}:{}", a.name(), e.name));
            }
        }
    }
    let mut cg = BTreeSet::new();
    for name in ["cglist.dat", "cglist_i.dat", "cglist_n.dat"] {
        let p = root.join("config").join(name);
        if p.is_file() {
            for group in crate::cglist::CgList::parse(&std::fs::read(p)?)?.groups(crate::text::Codepage::Cp932) {
                for variant in group.variants {
                    for file in variant.files_with(&variant.base) {
                        cg.insert(file.to_ascii_lowercase());
                    }
                }
            }
        }
    }
    let patches = crate::merged::Patches::open(&root)?;
    let mut winners = patches.winners().filter(|(a, i)| crate::game::ext_of(&a.archive.entries[*i].name) == "cst").collect::<Vec<_>>();
    winners.sort_by_key(|(a, i)| a.archive.entries[*i].name.to_ascii_lowercase());
    let mut rows = String::from("patch\tscene\trecord\tplane\timage\tcg_table\tsources\tcommand\n");
    let mut names = BTreeMap::<String, BTreeSet<String>>::new();
    let mut scenes = 0;
    for (a, i) in winners {
        let scene = crate::cst::Scene::parse(&a.read(i)?)?;
        scenes += 1;
        for (ri, record) in scene.records.iter().enumerate() {
            let crate::cst::Record::Command(raw) = record else { continue };
            let command = crate::gallery::strip_condition(raw);
            let words = command.split_whitespace().collect::<Vec<_>>();
            if words.len() < 3 || !words[0].eq_ignore_ascii_case("bg") {
                continue;
            }
            let name = words[2].split(',').next().unwrap_or_default().to_ascii_lowercase();
            let Some(sources) = images.get(&name) else { continue };
            names.entry(words[1].to_owned()).or_default().insert(name.clone());
            rows.push_str(&format!(
                "{}\t{}\t{ri}\t{}\t{name}\t{}\t{}\t{raw}\n",
                a.name(),
                a.archive.entries[i].name,
                words[1],
                cg.contains(&name),
                sources.join(" | ")
            ));
        }
    }
    std::fs::write(&out, rows)?;
    println!("PATCH_CST_WINNERS={scenes} IMAGE_NAMES_BY_PLANE={names:?} REPORT={}", out.display());
    Ok(())
}
