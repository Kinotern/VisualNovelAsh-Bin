//! Per-preview ATL object tree. Each tag owns exactly one image and its child
//! runners; replacement drops the old subtree rather than accumulating faces.
mod atl;
mod ease;
mod expression;
pub(super) mod layer;
mod noise;
#[cfg(test)]
mod tests;
mod texture;
use super::{
    blocks::{array, int, text},
    definitions::Definitions,
    placement::Placement,
    render::{self, Plan},
};
use anyhow::{Context, Result, ensure};
use atl::{Atl, Event};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::Frame,
    scene::{self, Blend, Draw, Mask, Sample, Texture},
};
use vnab_unity::Value;
use vnab_unity_browser::gallery::UnityGallery;

#[derive(Clone)]
pub(super) struct Root {
    pub key: String,
    pub placement: Placement,
    pub transform: String,
    pub args: Vec<Value>,
    pub event: String,
    pub layer: Placement,
    pub layer_runtime: Option<layer::Spec>,
}
impl Root {
    pub fn image(key: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            placement: Placement::default(),
            transform: String::new(),
            args: vec![],
            event: "onshow".into(),
            layer: Placement::default(),
            layer_runtime: None,
        }
    }
}
pub(super) struct Program {
    blocks: Arc<BTreeMap<String, Value>>,
    prefabs: HashMap<String, Result<Plan, String>>,
    paths: HashMap<String, String>,
    sizes: Arc<HashMap<String, [u32; 2]>>,
}
impl Program {
    pub fn new(defs: &Definitions) -> Self {
        let mut paths = HashMap::new();
        for image in defs.blocks.values().flat_map(|b| array(b, "images")) {
            if let Some(Ok(plan)) = defs.prefabs.get(text(image, "key")) {
                if plan.parts.len() == 1 {
                    paths.insert(super::normalize(text(image, "fullImageDetails")), plan.parts[0].asset.key.clone());
                }
            }
        }
        let sizes = Arc::new(defs.prefabs.iter().filter_map(|(k, p)| p.as_ref().ok().map(|p| (k.clone(), p.size))).collect());
        Self { blocks: Arc::new(defs.blocks.clone()), prefabs: defs.prefabs.clone(), paths, sizes }
    }
    pub fn dynamic(&self, key: &str) -> bool {
        fn visit(p: &Program, key: &str, seen: &mut HashSet<String>) -> bool {
            if !seen.insert(key.into()) {
                return false;
            }
            let Some(b) = p.blocks.get(key) else { return false };
            if array(b, "contents").iter().any(|c| [8, 17, 19, 20, 23, 24, 26, 33].contains(&int(c, "type"))) {
                return true;
            }
            array(b, "gotoContents").iter().any(|v| visit(p, text(v, "targetLabel"), seen))
                || array(b, "showContents")
                    .iter()
                    .any(|v| v.get("show").is_some_and(|v| visit(p, &image_key(v), seen) || visit(p, text(v, "TransformName"), seen)))
        }
        visit(self, key, &mut HashSet::new())
    }
    pub fn keys(&self) -> Vec<String> {
        self.blocks
            .iter()
            .filter(|(_, b)| {
                int(b, "isMainLabel") == 0
                    && array(b, "expressions").iter().any(|v| {
                        v.get("Expr").is_some_and(|e| {
                            array(e, "constantStrings")
                                .iter()
                                .filter_map(Value::as_str)
                                .any(|name| ["AnimatedMask", "RectStatic", "RectCluster"].contains(&name))
                        })
                    })
            })
            .map(|(k, _)| k.clone())
            .collect()
    }
    pub fn audio_flags(&self, roots: &[Root]) -> Vec<String> {
        fn visit(p: &Program, key: &str, seen: &mut HashSet<String>, flags: &mut std::collections::BTreeSet<String>) {
            if !seen.insert(key.into()) {
                return;
            }
            let Some(block) = p.blocks.get(key) else { return };
            flags.extend(array(block, "clrFlags").iter().map(|v| text(v, "flag")).filter(|s| !s.is_empty()).map(str::to_owned));
            for call in array(block, "gotoContents") {
                visit(p, text(call, "targetLabel"), seen, flags);
            }
            for show in array(block, "showContents").iter().filter_map(|v| v.get("show")) {
                visit(p, &image_key(show), seen, flags);
                visit(p, text(show, "TransformName"), seen, flags);
            }
        }
        let mut seen = HashSet::new();
        let mut flags = std::collections::BTreeSet::new();
        for root in roots {
            visit(self, &root.key, &mut seen, &mut flags);
            visit(self, &root.transform, &mut seen, &mut flags);
            if let Some(layer) = &root.layer_runtime {
                visit(self, &layer.transform, &mut seen, &mut flags);
            }
        }
        flags.into_iter().collect()
    }
    pub fn open(self: &Arc<Self>, raw: Arc<UnityGallery>, roots: Vec<Root>, size: [u32; 2]) -> Result<scene::Scene> {
        ensure!(!roots.is_empty(), "empty procedural scene");
        // Validate the initial execution before handing a live handle to the UI.
        let run = Run::new(self, &roots, 1)?;
        for node in &run.nodes {
            node.local(0.)?;
        }
        Ok(scene::Scene { size, fps: 60, source: Arc::new(Source { program: self.clone(), raw, roots, size, run: Mutex::new(run) }) })
    }
    fn asset(&self, path: &str) -> Result<String> {
        let sanitized = path.rsplit('/').next().unwrap_or(path).split('.').next().unwrap_or(path);
        if let Some(Ok(plan)) = self.prefabs.get(path).or_else(|| self.prefabs.get(sanitized)) {
            ensure!(plan.parts.len() == 1, "mask resource has multiple Sprite renderers");
            return Ok(plan.parts[0].asset.key.clone());
        }
        self.paths.get(&super::normalize(path)).cloned().with_context(|| format!("visual texture path {path} missing"))
    }
    fn sprite_size(&self, key: &str) -> Result<[u32; 2]> {
        self.prefabs
            .values()
            .filter_map(|p| p.as_ref().ok())
            .flat_map(|p| &p.parts)
            .find(|p| p.asset.key == key)
            .map(|p| p.asset.size)
            .context("visual Sprite size missing")
    }
}
fn image_key(show: &Value) -> String {
    let name = text(show, "ImageName");
    let variant = text(show, "Variant");
    if variant.is_empty() { name.into() } else { format!("{name} {variant}") }
}
enum Visual {
    Native(Plan),
    Solid([f32; 4]),
    Mask {
        main: String,
        alpha: String,
        color: [f32; 4],
        oc: f64,
        invert: f32,
        moving: bool,
        speed: f64,
        frequency: f64,
        amount: f64,
        size: [u32; 2],
        main_size: [u32; 2],
    },
    Noise(noise::Noise),
}
struct Child {
    tag: String,
    node: Node,
    z: i64,
    order: u64,
    bind: [f64; 4],
    born: f64,
}
struct Node {
    image: Atl,
    transform: Option<Atl>,
    placement: Placement,
    visual: Option<Visual>,
    children: Vec<Child>,
    pulse: bool,
    time: f64,
    seed: u64,
    order: u64,
}
impl Node {
    fn new(p: &Program, root: &Root, seed: u64, depth: usize) -> Result<Self> {
        ensure!(depth < 24, "procedural image nesting limit");
        let mut transform =
            if root.transform.is_empty() { None } else { Some(Atl::new(p.blocks.clone(), &root.transform, &root.args, "main", root.placement.clone(), seed)?) };
        let mut image = Atl::new(p.blocks.clone(), &root.key, &[], "main", root.placement.clone(), seed ^ 0xa0761d6478bd642f)?;
        image.set_image_sizes(p.sizes.clone());
        if let Some(t) = &mut transform {
            t.set_image_sizes(p.sizes.clone());
            if let Some(Ok(plan)) = p.prefabs.get(&root.key) {
                t.set_geometry(plan.size)?
            }
        }
        let mut node = Self { image, transform, placement: root.placement.clone(), visual: None, children: vec![], pulse: false, time: 0., seed, order: 0 };
        node.step(p, 0., 0., depth)?;
        if root.event != "main" {
            // RunShowInstruction runs both main blocks, then restarts the
            // transform for onshow/onreplace; image restart is attribute-gated.
            if !root.transform.is_empty() {
                let mut t = Atl::new(p.blocks.clone(), &root.transform, &root.args, &root.event, node.placement.clone(), seed)?;
                t.set_image_sizes(p.sizes.clone());
                t.set_geometry(node.size())?;
                let events = t.advance(0.)?;
                node.placement = t.placement().clone();
                node.events(p, events, 0., depth)?;
                node.transform = Some(t);
            }
            let attributes = p.blocks.get(&root.key).map_or(0, |b| int(b, "attributes"));
            let bit = if root.event == "onshow" {
                1
            } else if root.event == "onreplace" {
                4
            } else {
                0
            };
            if attributes & bit != 0 {
                let mut image = Atl::new(p.blocks.clone(), &root.key, &[], &root.event, node.placement.clone(), seed ^ 0xa0761d6478bd642f)?;
                image.set_image_sizes(p.sizes.clone());
                image.set_geometry(node.size())?;
                let events = image.advance(0.)?;
                node.placement = image.placement().clone();
                node.events(p, events, 0., depth)?;
                node.image = image;
            }
        }
        Ok(node)
    }
    fn events(&mut self, p: &Program, events: Vec<Event>, global: f64, depth: usize) -> Result<()> {
        for event in events {
            match event {
                Event::Load(key) => {
                    let plan = p.prefabs.get(&key).with_context(|| format!("runtime prefab {key} missing"))?.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
                    self.visual = Some(Visual::Native(plan.clone()));
                    self.children.clear();
                    self.pulse = false;
                }
                Event::Hide(tag) => self.children.retain(|c| c.tag != tag),
                Event::Show(value) => {
                    let show = value.get("show").context("runtime Show data missing")?.clone();
                    ensure!(int(&show, "HasParent") != 0 && int(&show, "IsStringCall") == 0, "runtime container child requires verified explicit parent");
                    let tag = if int(&show, "HasSynonym") != 0 {
                        text(&show, "As")
                    } else if !text(&show, "Variant").is_empty() {
                        text(&show, "Variant")
                    } else {
                        text(&show, "ImageName")
                    }
                    .to_owned();
                    let old = self.children.iter().find(|c| c.tag == tag);
                    let mut root = Root::image(image_key(&show));
                    root.transform = text(&show, "TransformName").into();
                    root.args = array(&show, "TransformCallParameters").to_vec();
                    root.event = if old.is_some() { "onreplace" } else { "onshow" }.into();
                    root.placement = old.map(|c| c.node.placement.clone()).unwrap_or_default();
                    let mut z = old.map_or(1, |c| c.z);
                    if int(&show, "HasZOrder") != 0 {
                        z = int(&show, "ZOrder")
                    }
                    if int(&show, "HasBehind") != 0 {
                        let other = self.children.iter().find(|c| c.tag == text(&show, "Behind")).context("container behind target missing")?;
                        z = other.z;
                        for c in &mut self.children {
                            if c.z >= z {
                                c.z += 1
                            }
                        }
                    }
                    self.children.retain(|c| c.tag != tag);
                    ensure!(self.children.len() < 128, "runtime child count limit");
                    self.order += 1;
                    let node = Node::new(p, &root, self.seed.wrapping_add(self.order), depth + 1)?;
                    let (sin, cos) = self.placement.values[12].to_radians().sin_cos();
                    let bind =
                        [cos * self.placement.values[0], sin * self.placement.values[0], -sin * self.placement.values[1], cos * self.placement.values[1]];
                    self.children.push(Child { tag, node, z, order: self.order, bind, born: global });
                }
                Event::Expression(v) => {
                    let call = expression::parse(v.get("Expr").context("runtime expression payload missing")?)?;
                    self.children.clear();
                    self.pulse = false;
                    self.visual = Some(match call.name.as_str() {
                        "Solid" => Visual::Solid(expression::color(call.string(0, "color")?)?),
                        "AnimatedMask" => {
                            let a = call.string(0, "maskA")?;
                            let b = call.string(1, "maskB")?;
                            let c = call.string(2, "maskC")?;
                            let color = if a.starts_with('#') { expression::color(a)? } else { [0., 0., 0., 1.] };
                            let main = p.asset(if a.starts_with('#') { b } else { a })?;
                            let alpha = p.asset(c)?;
                            let main_size = p.sprite_size(&main)?;
                            let alpha_size = p.sprite_size(&alpha)?;
                            let size = [
                                (1280. * main_size[0] as f64 / alpha_size[0] as f64).round() as u32,
                                (720. * main_size[1] as f64 / alpha_size[1] as f64).round() as u32,
                            ];
                            Visual::Mask {
                                main,
                                alpha,
                                color,
                                size,
                                main_size,
                                oc: call.number(3, "oc", 0.)?,
                                invert: if call.number(5, "invert", 0.)? != 0. { 1. } else { 0. },
                                moving: call.number(6, "moving", 1.)? != 0.,
                                speed: call.number(7, "speed", 1.)?,
                                frequency: call.number(8, "frequency", 1.)?,
                                amount: call.number(9, "amount", 0.5)?,
                            }
                        }
                        "RectStatic" | "RectCluster" => {
                            let arg = call.get(0, "solid").or_else(|| call.get(0, "texture")).context("noise input missing")?;
                            Visual::Noise(if matches!(arg,expression::Arg::Call(c) if c.name=="Solid") {
                                noise::Noise::new(&call, self.seed)?
                            } else {
                                let (key, size) = texture::recipe(p, arg)?;
                                noise::Noise::with_texture(&call, self.seed, key, size)?
                            })
                        }
                        other => anyhow::bail!("visual constructor {other} not supported"),
                    });
                }
                Event::Function(v) => {
                    let v = v.get("m_Function").context("runtime function payload missing")?;
                    ensure!(
                        text(&v, "FunctionName") == "_UnhandledExpression_1608185468" && text(&v, "FunctionData") == "function monika_alpha",
                        "unverified runtime visual function"
                    );
                    self.pulse = true;
                }
                Event::Size(size) => {
                    ensure!(size.iter().flatten().all(|n| n.is_finite()), "nonfinite visual size");
                } // already applied by ATL
                Event::AwaitFlag(flag) => {
                    ensure!(!flag.is_empty(), "empty runtime audio flag");
                }
            }
        }
        Ok(())
    }
    fn step(&mut self, p: &Program, dt: f64, global: f64, depth: usize) -> Result<()> {
        self.time += dt;
        if let Some(t) = &mut self.transform {
            t.set_placement(self.placement.clone());
            let events = t.advance(dt)?;
            self.placement = t.placement().clone();
            self.events(p, events, global, depth)?;
        }
        self.image.set_placement(self.placement.clone());
        let events = self.image.advance(dt)?;
        self.placement = self.image.placement().clone();
        self.events(p, events, global, depth)?;
        if self.pulse {
            self.placement.set(2, (self.time / 8.).sin().powi(64) * 1.4)?
        }
        if let Some(Visual::Noise(n)) = &mut self.visual {
            if dt > 0. {
                n.advance(dt)
            }
        }
        for child in &mut self.children {
            if child.born != global {
                child.node.step(p, dt, global, depth + 1)?
            }
        }
        Ok(())
    }
    fn size(&self) -> [u32; 2] {
        let own = match &self.visual {
            Some(Visual::Native(p)) => p.size,
            Some(Visual::Mask { size, .. }) => *size,
            Some(Visual::Solid(_) | Visual::Noise(_)) => [1280, 720],
            None => [0, 0],
        };
        self.children.iter().fold(own, |a, c| {
            let b = c.node.size();
            [a[0].max(b[0]), a[1].max(b[1])]
        })
    }
    fn local(&self, global: f64) -> Result<([u32; 2], Vec<Draw>)> {
        let size = self.size();
        ensure!(size.iter().all(|&n| n > 0 && n <= 8192), "runtime image has no verified Sprite geometry");
        let mut draws = vec![];
        match &self.visual {
            Some(Visual::Native(plan)) => {
                for part in &plan.parts {
                    ensure!(part.parent_offset.is_none(), "nested baked parent binding requires separate runtime tree");
                    draws.push(Draw {
                        texture: part.asset.key.clone(),
                        matrix: part.matrix.map(|n| n as f32),
                        color: part.color.map(|n| n as f32),
                        mask: None,
                        blend: Blend::Over,
                    })
                }
            }
            Some(Visual::Solid(color)) => draws.push(Draw {
                texture: "runtime:white".into(),
                matrix: [size[0] as f32, 0., 0., size[1] as f32, 0., 0.],
                color: *color,
                mask: None,
                blend: Blend::Over,
            }),
            Some(Visual::Mask { main, alpha, color, oc, invert, moving, speed, frequency, amount, main_size, .. }) => {
                let t = oc + (global * speed / 8.).sin().powf(64. * frequency) * amount;
                ensure!(t.is_finite(), "nonfinite animated mask phase");
                // Shader texture dimensions are checked at upload; the usual
                // full-rect Sprite is mapped to its recovered logical size.
                draws.push(Draw {
                    texture: format!("shader:{main}"),
                    matrix: [size[0] as f32 / main_size[0] as f32, 0., 0., size[1] as f32 / main_size[1] as f32, 0., 0.],
                    color: *color,
                    mask: Some(Mask {
                        texture: format!("shader:{alpha}"),
                        t: t as f32,
                        uv: [if *moving { (global % 50. / 50.) as f32 } else { 0. }, 0.],
                        invert: *invert,
                    }),
                    blend: Blend::Add,
                });
            }
            Some(Visual::Noise(_)) => {}
            None => {}
        }
        let mut children: Vec<_> = self.children.iter().collect();
        children.sort_by_key(|c| (c.z, c.order));
        for child in children {
            let (child_size, mut layer) = child.node.local(global)?;
            let matrix = child_matrix(child, child_size, size)?;
            transform_draws(&mut layer, matrix, child.node.placement.alpha());
            draws.extend(layer);
        }
        Ok((size, draws))
    }
    fn post_render(&self, matrix: render::Matrix, out: &mut Vec<Draw>) -> Result<()> {
        let size = self.size();
        if let Some(Visual::Noise(noise)) = &self.visual {
            let center = render::point(matrix, size[0] as f64 / 2., size[1] as f64 / 2.);
            // The game passes world x/y straight to Graphics.DrawTexture's
            // top-left screenRect; do not add another camera-centre offset.
            out.extend(noise.draws([center[0] - 640., 360. - center[1]], [self.placement.values[0], self.placement.values[1]]));
        }
        for c in &self.children {
            let child_size = c.node.size();
            c.node.post_render(render::mul(matrix, child_matrix(c, child_size, size)?), out)?;
        }
        Ok(())
    }
}
fn child_matrix(child: &Child, child_size: [u32; 2], size: [u32; 2]) -> Result<render::Matrix> {
    let mut matrix = child.node.placement.matrix(child_size, [1280, 720])?;
    let center = render::point(matrix, child_size[0] as f64 / 2., child_size[1] as f64 / 2.);
    let offset = [center[0] - 640., center[1] - 360.];
    let [a, b, c, d] = child.bind;
    let det = a * d - b * c;
    ensure!(det.abs() > 1e-12, "singular parent binding");
    matrix[4] += (d * offset[0] - c * offset[1]) / det - offset[0];
    matrix[5] += (-b * offset[0] + a * offset[1]) / det - offset[1];
    Ok(render::mul([1., 0., 0., 1., size[0] as f64 / 2. - 640., size[1] as f64 / 2. - 360.], matrix))
}
fn transform_draws(draws: &mut [Draw], matrix: render::Matrix, alpha: f64) {
    for d in draws {
        d.matrix = render::mul(matrix, d.matrix.map(f64::from)).map(|n| n as f32);
        if d.mask.is_none() {
            d.color[3] *= alpha as f32
        }
    }
}
struct Run {
    nodes: Vec<Node>,
    tick: u64,
    seed: u64,
    layers: layer::Layers,
    fault: Option<String>,
}
impl Run {
    fn new(p: &Program, roots: &[Root], seed: u64) -> Result<Self> {
        let specs = roots.iter().filter_map(|r| r.layer_runtime.clone()).collect::<Vec<_>>();
        Ok(Self {
            nodes: roots.iter().enumerate().map(|(i, r)| Node::new(p, r, seed.wrapping_add(i as u64), 0)).collect::<Result<_>>()?,
            tick: 0,
            seed,
            layers: layer::Layers::new(p.blocks.clone(), &specs)?,
            fault: None,
        })
    }
    fn advance_to(&mut self, p: &Program, target: u64, task: &Task) -> Result<()> {
        if let Some(fault) = &self.fault {
            anyhow::bail!("{fault}");
        }
        while self.tick < target {
            // Cancellation happens only between complete logical frames.
            task.check()?;
            let next = self.tick + 1;
            let result = (|| -> Result<()> {
                self.layers.advance(1. / 60.)?;
                for node in &mut self.nodes {
                    node.step(p, 1. / 60., next as f64 / 60., 0)?;
                }
                Ok(())
            })();
            if let Err(error) = result {
                // A failed instruction may already have changed the object
                // tree. Never resume its partially advanced state.
                self.fault = Some(format!("runtime failed at tick {next}: {error:#}"));
                anyhow::bail!("{}", self.fault.as_ref().unwrap());
            }
            self.tick = next;
        }
        Ok(())
    }
}
struct Source {
    program: Arc<Program>,
    raw: Arc<UnityGallery>,
    roots: Vec<Root>,
    size: [u32; 2],
    run: Mutex<Run>,
}
impl scene::Source for Source {
    fn sample(&self, request: scene::Request, task: &Task) -> Result<Sample> {
        request.check()?;
        task.check()?;
        let target = (request.time * 60.).floor() as u64;
        let mut run = self.run.lock().unwrap_or_else(|e| e.into_inner());
        if run.seed != request.seed || target < run.tick || (target == 0 && run.fault.is_some()) {
            *run = Run::new(&self.program, &self.roots, request.seed)?
        }
        run.advance_to(&self.program, target, task)?;
        let mut draws = vec![];
        let mut post = vec![];
        for (node, root) in run.nodes.iter().zip(&self.roots) {
            let (size, mut part) = node.local(run.tick as f64 / 60.)?;
            let layer = root.layer_runtime.as_ref().and_then(|s| run.layers.placement(&s.name)).unwrap_or(&root.layer);
            let matrix = render::mul(layer.matrix(self.size, self.size)?, node.placement.matrix(size, self.size)?);
            transform_draws(&mut part, matrix, node.placement.alpha() * layer.alpha());
            draws.extend(part);
            node.post_render(matrix, &mut post)?
        }
        draws.extend(post);
        let result = Sample { opaque: false, wait: None, draws };
        result.check()?;
        Ok(result)
    }
    fn texture(&self, key: &str, task: &Task) -> Result<Texture> {
        task.check()?;
        if key == "runtime:white" {
            return Ok(Texture { frame: Frame { width: 1, height: 1, channels: 4, pixels: vec![255; 4], delay_ms: 0 }, sampling: Default::default() });
        }
        if key.starts_with("runtime:crop:") {
            return texture::load(&self.raw, key, task);
        }
        if let Some(key) = key.strip_prefix("shader:") {
            return self.raw.composition_texture(key, task);
        }
        Ok(Texture { frame: self.raw.composition_frame(key, task)?, sampling: Default::default() })
    }
}
pub(super) fn reference(scene: &scene::Scene, time: f64, max: Option<u32>, task: &Task) -> Result<Frame> {
    let list = scene.source.sample(scene::Request { inputs: Vec::new(), time, seed: 1 }, task)?;
    let mut textures = HashMap::new();
    let mut bytes = 0usize;
    for d in &list.draws {
        for key in std::iter::once(&d.texture).chain(d.mask.iter().map(|m| &m.texture)) {
            if !textures.contains_key(key) {
                let texture = scene.source.texture(key, task)?;
                bytes = bytes.checked_add(texture.frame.pixels.len()).context("scene texture memory overflow")?;
                ensure!(bytes <= 256 * 1024 * 1024, "scene working textures exceed 256 MiB");
                textures.insert(key.clone(), texture);
            }
        }
    }
    let scale = max.map_or(1., |m| (m as f32 / scene.size[0].max(scene.size[1]) as f32).min(1.));
    let mut list = list;
    for d in &mut list.draws {
        for n in &mut d.matrix {
            *n *= scale
        }
    }
    vnab_scene::reference::render(scene.size.map(|n| (n as f32 * scale).round().max(1.) as u32), &list, &textures, task)
}
