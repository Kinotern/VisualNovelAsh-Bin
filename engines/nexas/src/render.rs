use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, ensure};
use vnab_core::Task;
use vnab_core::browse::{Body, Frame, Layered, Table};
use vnab_kit::{spm, spm_view};

use crate::resources::{Resource, Resources};

pub fn page_label(spm: &spm::Spm, page: usize) -> String {
    let names = spm
        .anims
        .iter()
        .filter(|a| a.pats.iter().any(|(_, pages)| pages.contains(&(page as i32))))
        .map(|a| a.name.trim().replace(['\r', '\n'], " "))
        .collect::<Vec<_>>();
    if names.is_empty() { trf!("第 {} 页", "Page {}", page + 1) } else { format!("{} · {}", page + 1, names.join(" / ")) }
}

type Frames = VecDeque<(String, Arc<Frame>)>;

pub struct Renderer {
    pub resources: Resources,
    spms: Mutex<HashMap<String, Arc<spm::Spm>>>,
    frames: Mutex<Frames>,
}

impl Renderer {
    pub fn new(resources: Resources) -> Self {
        Self { resources, spms: Mutex::new(HashMap::new()), frames: Mutex::new(VecDeque::new()) }
    }
    pub fn spm(&self, resource: &Resource, task: &Task) -> Result<Arc<spm::Spm>> {
        let key = resource.key();
        let mut cache = self.spms.lock().map_err(|_| anyhow::anyhow!("SPM cache lock poisoned"))?;
        if let Some(spm) = cache.get(&key) {
            return Ok(spm.clone());
        }
        let bytes = resource.read(task)?;
        let spm = spm::parse(&bytes).with_context(|| resource.name().to_owned())?;
        let spm = Arc::new(spm);
        cache.insert(key, spm.clone());
        Ok(spm)
    }
    pub fn image(&self, resource: &Resource, task: &Task) -> Result<Arc<Frame>> {
        task.check()?;
        let key = resource.key();
        {
            let mut cache = self.frames.lock().map_err(|_| anyhow::anyhow!("image cache lock poisoned"))?;
            if let Some(i) = cache.iter().position(|(k, _)| k == &key) {
                let (_, frame) = cache.remove(i).context("image cache entry missing")?;
                cache.push_back((key, frame.clone()));
                return Ok(frame);
            }
        }
        let decoded = crate::preview::image_frame(resource.name(), &resource.read(task)?)?;
        task.check()?;
        let frame = Arc::new(decoded);
        let mut cache = self.frames.lock().map_err(|_| anyhow::anyhow!("image cache lock poisoned"))?;
        let mut used: usize = cache.iter().map(|(_, f)| f.pixels.len()).sum();
        while used + frame.pixels.len() > 64 * 1024 * 1024 {
            let Some((_, old)) = cache.pop_front() else {
                break;
            };
            used -= old.pixels.len();
        }
        if frame.pixels.len() <= 64 * 1024 * 1024 {
            cache.push_back((key, frame.clone()));
        }
        Ok(frame)
    }
    pub fn page(&self, resource: &Resource, page: usize, task: &Task) -> Result<Layered> {
        let spm = self.spm(resource, task)?;
        self.page_check(&spm, page)?;
        spm_view::build(&spm, page, |name| {
            let image_index = spm.images.iter().position(|s| s == name).context("SPM image name missing")?;
            let row = spm.pages.get(page).context("SPM page missing")?;
            let right = row.chip_rows.iter().filter(|c| c.image_no == image_index as i32).map(|c| c.src[2]).max().unwrap_or(0);
            let bottom = row.chip_rows.iter().filter(|c| c.image_no == image_index as i32).map(|c| c.src[3]).max().unwrap_or(0);
            self.image(&self.atlas(name, right, bottom)?, task)
        })
    }

    pub fn page_check(&self, spm: &spm::Spm, page: usize) -> Result<()> {
        let p = spm.pages.get(page).context("invalid SPM page")?;
        ensure!(!p.chip_rows.is_empty(), "{}", tr!("这一页没有图像切片", "This page has no image chips"));
        for c in &p.chip_rows {
            let name = spm.images.get(c.image_no as usize).context("invalid SPM image index")?;
            ensure!(
                c.src[0] >= 0 && c.src[1] >= 0 && c.src[0] < c.src[2] && c.src[1] < c.src[3] && c.dst[0] < c.dst[2] && c.dst[1] < c.dst[3],
                "invalid chip rectangle: {name}"
            );
            self.atlas(name, c.src[2], c.src[3])?;
        }
        Ok(())
    }

    pub fn overview(&self, spm: &spm::Spm, selected: Option<usize>) -> Body {
        let mut rows = Vec::new();
        for (i, page) in spm.pages.iter().enumerate() {
            let status = if page.chip_rows.is_empty() {
                tr!("布局占位", "Layout placeholder").into()
            } else {
                self.page_check(spm, i).map_or_else(|e| e.to_string(), |_| tr!("可合成", "Renderable").into())
            };
            let images = page.chip_rows.iter().filter_map(|c| spm.images.get(c.image_no as usize)).cloned().collect::<Vec<_>>().join(" / ");
            let label = page_label(spm, i);
            rows.push((
                i,
                vec![
                    if selected == Some(i) { format!("▶ {label}") } else { label },
                    format!("{}×{}", page.width, page.height),
                    page.chip_rows.len().to_string(),
                    images,
                    status,
                ],
            ));
        }
        let lines = rows.iter().map(|(_, cells)| cells.join("\t")).collect();
        Body::text(
            lines,
            Some(Table::grid(
                vec![
                    tr!("页与状态名", "Page and state").into(),
                    tr!("尺寸", "Size").into(),
                    tr!("切片", "Chips").into(),
                    tr!("图集", "Atlas").into(),
                    tr!("内容", "Content").into(),
                ],
                rows,
            )),
        )
    }
    fn atlas(&self, name: &str, right: i32, bottom: i32) -> Result<Resource> {
        let mut found = Vec::new();
        if let Some(candidates) = self.resources.candidates.get(&name.to_ascii_lowercase()) {
            for resource in candidates {
                let header = resource.archive.prefix(resource.index, 24)?;
                if header.starts_with(b"\x89PNG\r\n\x1a\n") && header.len() >= 24 {
                    let width = u32::from_be_bytes(header[16..20].try_into()?);
                    let height = u32::from_be_bytes(header[20..24].try_into()?);
                    found.push(format!("{} · {width}×{height}", resource.archive.path.file_name().unwrap_or_default().to_string_lossy()));
                    if i64::from(width) >= i64::from(right) && i64::from(height) >= i64::from(bottom) {
                        return Ok(resource.clone());
                    }
                }
            }
        }
        if found.is_empty() {
            anyhow::bail!("{} {name}", tr!("找不到图集", "Atlas not found"));
        }
        anyhow::bail!(
            "{}",
            trf!(
                "图集 {name} 尺寸不足，需要至少 {right}×{bottom}，现有 {}",
                "Atlas {name} is too small; requires at least {right}×{bottom}, found {}",
                found.join(" / ")
            )
        )
    }
}
