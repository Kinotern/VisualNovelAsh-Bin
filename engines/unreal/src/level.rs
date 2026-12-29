//! Static scene reconstruction. Resolve placements, never the union of dependencies.
use crate::{
    game::Store,
    material::{Palette, Slot, sections},
    mesh,
    placement::{Component, Transform, fields},
    read::Reader,
    scene_mode::Mode,
    zen::Package,
};
use anyhow::{Context, Result, ensure};
use std::collections::{HashMap, HashSet};
use vnab_core::{
    Task,
    browse::{Body, Content, mesh::Mesh},
};

struct Model {
    geometry: Mesh,
    slots: Vec<Slot>,
}
fn model(store: &Store, path: &str, task: &Task) -> Result<Model> {
    let raw = if let Some(key) = path.strip_prefix("/Engine/") {
        let entry = format!("Engine/Content/{key}.uasset");
        let (a, e) = store.archives.iter().find_map(|a| a.entries.get(&entry).map(|e| (a, *e))).context("engine mesh")?;
        a.get(e, 64 << 20)?
    } else {
        store.get(path, 64 << 20)?
    };
    let p = Package::parse(&raw, &store.classes)?;
    let d = p.export("StaticMesh")?.data(&raw)?;
    let geometry = mesh::parse(d, task)?;
    let slots = sections(&p, d, mesh::lod_start(d)?, geometry.faces.len())?;
    Ok(Model { geometry, slots })
}

struct Builder<'a> {
    store: &'a Store,
    task: &'a Task,
    palette: Palette,
    geometry: HashMap<String, Model>,
    templates: HashMap<(String, usize), Component>,
    visited: HashSet<String>,
    result: Mesh,
    lines: Vec<String>,
    placed: usize,
    empty: usize,
    failed: usize,
    mode: Mode,
    candles: Vec<Candle>,
}
impl Builder<'_> {
    fn place(&mut self, key: &str, c: &Component, world: Transform) -> Result<()> {
        let m = match self.geometry.entry(key.to_owned()) {
            std::collections::hash_map::Entry::Occupied(v) => v.into_mut(),
            std::collections::hash_map::Entry::Vacant(v) => v.insert(model(self.store, key, self.task)?),
        };
        let dst = &mut self.result;
        ensure!(
            dst.vertices.len() + m.geometry.vertices.len() <= 3 * Mesh::MAX_VERTICES
                && dst.faces.len() + m.geometry.faces.len() <= 3 * Mesh::MAX_FACES
                && dst.sections.len() + m.slots.len() <= 65536,
            "scene capacity"
        );
        let base = dst.vertices.len() as u32;
        let offset = dst.faces.len() as u32;
        self.palette.assign(self.store, dst, &m.slots, &c.overrides, offset, self.task)?;
        dst.vertices.extend(m.geometry.vertices.iter().map(|&v| world.vertex(v)));
        dst.faces.extend(m.geometry.faces.iter().map(|f| f.map(|i| i + base)));
        self.placed += 1;
        Ok(())
    }
    fn level(&mut self, p: &Package, x: &[u8], depth: usize) -> Result<()> {
        ensure!(depth <= 8 && self.visited.len() <= 64, "level recursion");
        let mut local = HashMap::new();
        for (i, e) in p.exports.iter().enumerate() {
            self.task.check()?;
            if e.class != "StaticMeshComponent" {
                continue;
            }
            match Component::placed(p, e, x, self.store, &mut self.templates) {
                Ok(c) => {
                    local.insert(i + 1, c);
                }
                Err(err) => {
                    self.failed += 1;
                    self.lines.push(format!("#{} {}: {err:#}", i + 1, p.export_name(e)));
                }
            }
        }
        for (i, e) in p.exports.iter().enumerate() {
            self.task.check()?;
            if let Some(c) = local.get(&(i + 1)) {
                let Some(key) = c.asset.as_deref() else {
                    self.empty += 1;
                    self.lines.push(format!("#{} {} · StaticMesh = None", i + 1, p.export_name(e)));
                    continue;
                };
                let result = Transform::world(p, x, c, &local).and_then(|world| self.place(key, c, world));
                match result {
                    Ok(()) => self.lines.push(format!("#{} {} → {key}", i + 1, p.export_name(e))),
                    Err(err) => {
                        self.task.check()?;
                        self.failed += 1;
                        self.lines.push(format!("#{} {key}: {err:#}", i + 1));
                    }
                }
            }
            let before = self.result.environment.lights.len();
            let flame = match crate::environment::collect(&mut self.result.environment, p, e, x, self.store, &local) {
                Ok(value) => value,
                Err(err) => {
                    self.lines.push(format!("Environment #{} {}: {err:#}", i + 1, p.export_name(e)));
                    None
                }
            };
            if self.mode == Mode::Cinematic
                && let Some(transform) = flame
                && let Some(actor) = p.exports.get(e.outer)
            {
                let d = actor.data(x)?;
                if d.starts_with(&[1, 8, 30, 2, 29, 2, 21, 3]) && crate::read::u(d, 8)? == i + 1 {
                    let line = crate::read::u(d, 16)?;
                    ensure!((1..=3).contains(&line));
                    self.candles.push(Candle { light: before, line: line as u32, transform });
                }
            }
            if e.class == "CameraComponent" && self.result.viewpoints.len() < 128 {
                match crate::placement::viewpoint(p, x, e, self.store, &local) {
                    Ok(view) => {
                        self.lines.push(format!("Camera #{} {} · {:.1}° · {:?}", i + 1, view.name, view.fov, view.position));
                        self.result.viewpoints.push(view);
                    }
                    Err(e) => self.lines.push(format!("Camera #{}: {e:#}", i + 1)),
                }
            }
            if !matches!(e.class.as_str(), "LevelStreamingAlwaysLoaded" | "LevelStreamingDynamic") {
                continue;
            }
            let mut r = Reader(e.data(x)?);
            let mask = fields(&mut r)?;
            let always = e.class == "LevelStreamingAlwaysLoaded";
            ensure!(mask[if always { 0 } else { 2 }], "streaming package field");
            let name = p.names.get(r.next()?).context("level package")?;
            ensure!(r.next()? == 0 && name.starts_with("/Game/"), "unexpected streaming name");
            let path = format!("{}.umap", &name[6..]);
            let active = if depth == 0 { self.mode.load(&path, always) } else { always };
            self.lines.push(format!("{} {} → Game/{path}", if active { "[+]" } else { "[-]" }, e.class));
            if !active || !self.visited.insert(path.clone()) {
                continue;
            }
            let loaded = self.store.get(&path, 64 << 20).and_then(|bytes| {
                let pkg = Package::parse(&bytes, &self.store.classes)?;
                self.level(&pkg, &bytes, depth + 1)
            });
            if let Err(e) = loaded {
                self.task.check()?;
                self.failed += 1;
                self.lines.push(format!("{path}: {e:#}"));
            }
        }
        Ok(())
    }
}

fn build<'a>(store: &'a Store, p: &Package, x: &[u8], mode: Mode, task: &'a Task) -> Result<Builder<'a>> {
    let mut b = Builder {
        store,
        task,
        palette: Palette::default(),
        geometry: HashMap::new(),
        templates: HashMap::new(),
        visited: HashSet::new(),
        result: Mesh { scene: true, ..Default::default() },
        lines: vec![],
        placed: 0,
        empty: 0,
        failed: 0,
        mode,
        candles: vec![],
    };
    b.level(p, x, 0)?;
    b.result.textures = std::mem::take(&mut b.palette.textures);
    Ok(b)
}

pub struct Candle {
    pub light: usize,
    pub line: u32,
    pub transform: Transform,
}

pub struct Stage {
    pub mesh: Mesh,
    pub candles: Vec<Candle>,
}

pub fn stage(store: &Store, task: &Task) -> Result<Stage> {
    let x = store.get("Bacchus/Maps/Sandbox/MainGame/LV_Sandbox_MainGame.umap", 8 << 20)?;
    let p = Package::parse(&x, &store.classes)?;
    let b = build(store, &p, &x, Mode::Cinematic, task)?;
    ensure!(
        b.placed > 0 && b.failed == 0 && b.visited.iter().any(|s| s.ends_with("_Light_Search_Backup.umap")),
        "incomplete cinematic level: {} failures",
        b.failed
    );
    ensure!((1..=3).all(|id| b.candles.iter().filter(|c| c.line == id).count() == 1), "candle LPLine bindings");
    b.result.check()?;
    Ok(Stage { mesh: b.result, candles: b.candles })
}

pub fn attach_mode(c: &mut Content, store: &Store, p: &Package, x: &[u8], mode: Mode, task: &Task) -> Result<()> {
    let main = c.name.rsplit(['/', '\\']).next().is_some_and(|n| n == "LV_Sandbox_MainGame.umap");
    let mode = if main { mode } else { Mode::Base };
    let mut b = build(store, p, x, mode, task)?;
    for l in &b.result.environment.lights {
        b.lines.push(format!("{:?} · {:?} · {} · RGB {:?}", l.source, l.position, l.power, l.color));
    }
    if let Some(f) = &b.result.environment.fog {
        b.lines.push(format!("SRS Fog · Z {} · Half {} · Distance {} · RGB {:?}", f.height, f.half_height, f.distance, f.color));
    }
    if b.result.environment.active() {
        c.notes.push(trf!(
            "环境近似预览 · {} 盏灯 · 高度雾：{}",
            "Approximate environment · {} lights · height fog: {}",
            b.result.environment.lights.len(),
            if b.result.environment.fog.is_some() { tr!("有", "yes") } else { tr!("无", "no") }
        ));
    }
    if let Body::Text { lines, .. } = &mut c.body {
        lines.extend(b.lines);
    }
    c.notes.extend(b.palette.errors);
    if b.failed != 0 || b.empty != 0 {
        c.notes.push(trf!("无静态模型引用：{} · 解析失败：{}", "No static model: {} · Failed: {}", b.empty, b.failed));
    }
    if b.placed == 0 {
        c.info = tr!("关卡 · 无可绘制静态模型", "Level · no drawable static meshes").into();
        return Ok(());
    }
    if main && mode != Mode::Cinematic {
        b.result.layout = Some(mode.selector());
    }
    b.result.check()?;
    let title =
        trf!("关卡 · {} 个实例 · {} 个模型 · {} 个三角形", "Level · {} instances · {} models · {} triangles", b.placed, b.geometry.len(), b.result.faces.len());
    if main {
        c.notes.push(trf!("关卡预设：{} · 已加载 {} 个子关卡", "Level preset: {} · {} sublevels loaded", mode.label(), b.visited.len()));
    }
    mesh::present(c, b.result, title);
    Ok(())
}
