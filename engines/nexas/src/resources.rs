use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use crate::archive::{self, Archive};
use crate::data::Data;
use anyhow::{Context, Result};
use vnab_core::Task;

#[derive(Clone)]
pub struct Resource {
    pub archive: Arc<Archive>,
    pub index: usize,
}
impl Resource {
    pub fn name(&self) -> &str {
        &self.archive.entries[self.index].name
    }
    pub fn key(&self) -> String {
        format!("{}:{}", self.archive.path.display(), self.index)
    }
    pub fn read(&self, task: &Task) -> Result<Vec<u8>> {
        self.archive.read_task(self.index, task)
    }
}

pub struct Resources {
    pub archives: Vec<Arc<Archive>>,
    pub names: HashMap<String, Resource>,
    pub candidates: HashMap<String, Vec<Resource>>,
}
impl Resources {
    pub fn open(root: &Path, task: &Task, mut open: impl FnMut(&Path) -> Result<Arc<Archive>>) -> Result<Self> {
        let mut paths = Vec::new();
        for e in std::fs::read_dir(root)? {
            let p = e?.path();
            if archive::probe(&p).is_some() {
                paths.push(p);
            }
        }
        paths.sort();
        let mut order = HashMap::new();
        if let Some(p) = paths.iter().find(|p| p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("config.pac"))) {
            let config = open(p)?;
            if let Some(i) = config.entries.iter().position(|e| e.name.eq_ignore_ascii_case("packlist.dat")) {
                let table = Data::parse(&config.read_task(i, task)?)?;
                for (i, row) in table.rows.iter().enumerate() {
                    order.insert(format!("{}.pac", row[0].text()?.to_ascii_lowercase()), i);
                }
            }
        }
        paths.sort_by_key(|p| (order.get(&p.file_name().unwrap_or_default().to_string_lossy().to_ascii_lowercase()).copied().unwrap_or(usize::MAX), p.clone()));
        let mut archives = Vec::new();
        let mut names = HashMap::new();
        let mut candidates: HashMap<String, Vec<Resource>> = HashMap::new();
        task.stage(tr!("读取资源索引", "Reading resource index"), paths.len() as u64);
        for p in paths {
            task.check()?;
            task.detail(p.file_name().unwrap_or_default().to_string_lossy().into_owned());
            let a = open(&p)?;
            // Packs named in PackList have priority over additional localized packs.
            for (index, e) in a.entries.iter().enumerate() {
                let resource = Resource { archive: a.clone(), index };
                names.entry(e.name.to_ascii_lowercase()).or_insert_with(|| resource.clone());
                candidates.entry(e.name.to_ascii_lowercase()).or_default().push(resource);
            }
            archives.push(a);
            task.advance(1);
        }
        task.end_quiet();
        Ok(Self { archives, names, candidates })
    }
    pub fn get(&self, name: &str) -> Result<Resource> {
        self.names.get(&name.to_ascii_lowercase()).cloned().with_context(|| format!("{} {name}", tr!("缺少资源", "Missing resource")))
    }
    pub fn table(&self, name: &str, task: &Task) -> Result<Data> {
        Data::parse(&self.get(name)?.read(task)?).with_context(|| name.to_owned())
    }
}
