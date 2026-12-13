use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use vnab_core::{Task, log::Cat};

use crate::archive::Archive;
use crate::format::Kind;
use crate::names::Names;

pub struct Asset {
    pub pack: usize,
    pub index: usize,
    pub kind: Kind,
    pub name: Option<String>,
    pub dimensions: (u32, u32),
}

pub struct Catalog {
    pub root: PathBuf,
    pub packs: Vec<Arc<Archive>>,
    pub assets: Vec<Asset>,
    pub names: Names,
    pub scripts: HashMap<usize, crate::script::Script>,
    pub stamp: String,
}

impl Asset {
    pub fn label(&self, catalog: &Catalog) -> String {
        self.name.clone().unwrap_or_else(|| format!("{:08X}.{}", catalog.packs[self.pack].entries[self.index].hash, self.kind.ext()))
    }
}

pub fn pack_language(path: &Path) -> Option<&'static str> {
    match path.file_name()?.to_str()?.to_ascii_lowercase().as_str() {
        "data_schinese.bkarc" => Some("schinese"),
        "data_tchinese.bkarc" => Some("tchinese"),
        "data_english.bkarc" => Some("english"),
        _ => None,
    }
}

impl Catalog {
    pub fn open(root: &Path, task: &Task) -> Result<Self> {
        let mut paths = Vec::new();
        let mut executables = Vec::new();
        for ent in std::fs::read_dir(root)? {
            let path = ent?.path();
            if crate::archive::probe(&path) {
                paths.push(path);
            } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe")) && std::fs::metadata(&path)?.len() <= 16 << 20 {
                executables.push(path);
            }
        }
        paths.sort();
        executables.sort();
        let mut packs = Vec::new();
        task.stage(tr!("读取封包索引", "Reading archive indexes"), paths.len() as u64);
        for path in paths {
            task.check()?;
            task.detail(path.file_name().unwrap_or_default().to_string_lossy());
            packs.push(Arc::new(Archive::open(&path, task)?));
            task.advance(1);
        }
        task.end_quiet();
        ensure!(!packs.is_empty(), "no supported BKARC hash archives");
        let mut assets = Vec::new();
        let mut texts = Vec::new();
        let mut ids = HashSet::new();
        let mut scripts = HashMap::new();
        let count: usize = packs.iter().map(|p| p.entries.len()).sum();
        task.stage(tr!("识别资源类型", "Identifying resources"), count as u64);
        for (pack, arc) in packs.iter().enumerate() {
            for (index, entry) in arc.entries.iter().enumerate() {
                task.check()?;
                let prefix = arc.prefix(index, 4096, task).with_context(|| format!("{}:{:08X}", arc.path.display(), entry.hash))?;
                let kind = Kind::sniff(&prefix);
                let mut dimensions = kind.dimensions(&prefix);
                if kind == Kind::Jpeg {
                    if let Ok(reader) = image::ImageReader::new(std::io::Cursor::new(&prefix)).with_guessed_format() {
                        dimensions = reader.into_dimensions().unwrap_or_default();
                    }
                }
                if kind == Kind::Text && entry.size <= 4 << 20 {
                    texts.push(crate::format::text(&arc.read(index, task)?)?);
                }
                if kind == Kind::Script {
                    match crate::script::Script::parse(&arc.read(index, task)?) {
                        Ok(script) => {
                            texts.extend(script.strings.values().cloned());
                            if let Some(warning) = &script.warning {
                                task.warn(Cat::Read, format!("BKC {:08X}: {warning}", entry.hash));
                            }
                            scripts.insert(assets.len(), script);
                        }
                        Err(error) => task.warn(Cat::Read, format!("BKC {:08X}: {error:#}", entry.hash)),
                    }
                }
                ids.insert(entry.hash);
                assets.push(Asset { pack, index, kind, name: None, dimensions });
                task.advance(1);
            }
        }
        task.end_quiet();
        for path in executables {
            task.check()?;
            texts.extend(crate::names::executable_strings(&std::fs::read(path)?));
        }
        let mut names = Names::recover(&texts, &ids, task)?;
        for asset in &assets {
            let id = packs[asset.pack].entries[asset.index].hash;
            if let Some(paths) = names.matches.get_mut(&id) {
                paths.retain(|p| asset.kind.accepts_name(p));
            }
        }
        names.matches.retain(|_, paths| !paths.is_empty());
        let mut matched = HashSet::new();
        for asset in &mut assets {
            let id = packs[asset.pack].entries[asset.index].hash;
            asset.name = names.unique(id).map(str::to_owned);
            if asset.name.is_some() {
                matched.insert(id);
            }
        }
        let conflicts = names.matches.values().filter(|v| v.len() > 1).count();
        let percent = if ids.is_empty() { 0.0 } else { matched.len() as f64 * 100.0 / ids.len() as f64 };
        task.info(
            Cat::Read,
            trf!(
                "BKEngine：{} 个封包，{} 项；名称恢复 {:.2}%（{}/{}），冲突 {}",
                "BKEngine: {} archives, {} entries; names recovered {:.2}% ({}/{}), conflicts {}",
                packs.len(),
                assets.len(),
                percent,
                matched.len(),
                ids.len(),
                conflicts
            ),
        );
        let stamp = format!("bke-v6:{}", packs.iter().map(|p| p.stamp.as_str()).collect::<Vec<_>>().join("|"));
        Ok(Self { root: root.into(), packs, assets, names, scripts, stamp })
    }

    pub fn read(&self, asset: usize, task: &Task) -> Result<Vec<u8>> {
        let a = self.assets.get(asset).context("invalid BKEngine asset")?;
        self.packs[a.pack].read(a.index, task)
    }

    /// Use one explicit language layer. Duplicate hashes within a layer are
    /// rejected until that engine's mount priority has been verified.
    pub fn selection(&self, requested: &str) -> Result<(String, HashMap<u32, usize>)> {
        let available: HashSet<&str> = self.packs.iter().filter_map(|p| pack_language(&p.path)).collect();
        let language = if requested == "auto" {
            let preferred = if vnab_core::i18n::zh() { "schinese" } else { "english" };
            [preferred, "schinese", "english", "tchinese"].into_iter().find(|v| available.contains(v)).unwrap_or("")
        } else {
            requested
        };
        ensure!(language.is_empty() || available.contains(language), "BKEngine language archive not found: {language}");
        let mut selected = HashMap::new();
        for (id, a) in self.assets.iter().enumerate() {
            if pack_language(&self.packs[a.pack].path).is_some_and(|l| l != language) {
                continue;
            }
            let hash = self.packs[a.pack].entries[a.index].hash;
            ensure!(selected.insert(hash, id).is_none(), "ambiguous BKEngine mount priority for hash {hash:08X}");
        }
        Ok((language.to_owned(), selected))
    }
}
