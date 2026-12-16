//! Bounded interpreter for the shipped DDLC Plus ATL block descriptors.
//!
//! `StartCoroutine` advances a newly forked enumerator synchronously to its first
//! yield (UnityPlayer.dll 0x1808b6def). Unity's later same-frame resume order was
//! not recovered. We therefore reject blocks whose parallel lanes can write the
//! same property, instead of inventing an order for those visible races.
use super::super::{
    blocks::{array, int, text},
    placement::{NAMES, Placement, bindings, eval, scalar},
};
use super::ease::Ease;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use vnab_unity::Value;

#[derive(Debug, Clone)]
pub(super) enum Event {
    Load(String),
    Show(Value),
    Hide(String),
    Expression(Value),
    Function(Value),
    Size([Option<f64>; 2]),
    AwaitFlag(String),
}

#[derive(Debug, Clone)]
struct Frame {
    key: String,
    pc: usize,
    vars: BTreeMap<String, f64>,
    started: f64,
}

#[derive(Debug, Clone)]
struct Lane {
    stack: Vec<Frame>,
    until: Option<f64>,
    ease: Option<Ease>,
    waiting_flag: Option<String>,
}

/// Runtime state is owned by one shown image. Lanes share its Placement.
pub(super) struct Atl {
    blocks: Arc<BTreeMap<String, Value>>,
    lanes: Vec<Lane>,
    placement: Placement,
    now: f64,
    event: String,
    random: u64,
    randrangevalue: Option<f64>,
    forks_started: usize,
    image_sizes: Arc<HashMap<String, [u32; 2]>>,
    image_size: [u32; 2],
    size_known: bool,
}

impl Atl {
    pub fn new(blocks: Arc<BTreeMap<String, Value>>, key: &str, args: &[Value], event: &str, initial: Placement, seed: u64) -> Result<Self> {
        let block = blocks.get(key).with_context(|| format!("ATL block {key} missing"))?;
        ensure_parallel_disjoint(&blocks, block, key)?;
        let vars = bindings(block, args, &BTreeMap::new());
        let event = match event {
            "show" => "onshow",
            "replace" => "onreplace",
            "hide" => "onhide",
            "" => "main",
            other => other,
        }
        .to_owned();
        Ok(Self {
            blocks,
            lanes: vec![Lane { stack: vec![Frame { key: key.to_owned(), pc: 0, vars, started: 0. }], until: None, ease: None, waiting_flag: None }],
            placement: initial,
            now: 0.,
            event,
            random: seed,
            randrangevalue: None,
            forks_started: 0,
            image_sizes: Arc::new(HashMap::new()),
            image_size: [1280, 720],
            size_known: true,
        })
    }

    pub fn placement(&self) -> &Placement {
        &self.placement
    }

    /// Synchronize image and transform ATL runners that act on one image.
    /// A currently running ease retains the start value captured on entry.
    pub fn set_placement(&mut self, placement: Placement) {
        self.placement = placement;
    }

    pub fn set_image_sizes(&mut self, sizes: Arc<HashMap<String, [u32; 2]>>) {
        self.image_sizes = sizes;
    }

    /// Intrinsic sprite size before an ATL Load changes the image.
    pub fn set_geometry(&mut self, size: [u32; 2]) -> Result<()> {
        ensure!(size[0] > 0 && size[1] > 0, "ATL sprite geometry must be nonzero");
        self.image_size = size;
        self.size_known = true;
        Ok(())
    }

    /// One caller tick. `advance(0)` performs initial instructions through the
    /// first yield without dropping show/load events.
    pub fn advance(&mut self, dt: f64) -> Result<Vec<Event>> {
        ensure!(dt.is_finite() && dt >= 0., "invalid ATL delta time");
        self.now += dt;
        self.forks_started = 0;
        let mut events = Vec::new();
        let mut budget = 20_000usize;
        let current = std::mem::take(&mut self.lanes);
        for mut lane in current {
            if self.run_lane(&mut lane, dt, &mut events, &mut budget)? {
                self.lanes.push(lane);
            }
        }
        ensure!(self.lanes.len() <= 128, "ATL live fork limit exceeded");
        Ok(events)
    }

    fn run_lane(&mut self, lane: &mut Lane, dt: f64, events: &mut Vec<Event>, budget: &mut usize) -> Result<bool> {
        // The gallery does not play the original MusicSource. Keep a clrflag
        // lane suspended instead of fabricating an audio synchronization pulse.
        if lane.waiting_flag.is_some() {
            return Ok(true);
        }
        if let Some(deadline) = lane.until {
            if self.now < deadline {
                return Ok(true);
            }
            lane.until = None;
        }
        if let Some(mut ease) = lane.ease.take() {
            if !ease.tick(dt, &mut self.placement)? {
                lane.ease = Some(ease);
                return Ok(true);
            }
        }
        loop {
            ensure!(*budget > 0, "ATL loop made no yielding progress");
            *budget -= 1;
            let Some(frame) = lane.stack.last() else {
                return Ok(false);
            };
            let key = frame.key.clone();
            let pc = frame.pc;
            let block = self.blocks.get(&key).with_context(|| format!("ATL block {key} missing"))?;
            let Some(descriptor) = array(block, "contents").get(pc) else {
                lane.stack.pop();
                continue;
            };
            let kind = int(descriptor, "type");
            let index = usize::try_from(int(descriptor, "index")).context("negative ATL content index")?;
            lane.stack.last_mut().expect("frame exists").pc += 1;
            let table = match kind {
                1 => "showContents",
                2 => "hideContents",
                4 => "withContents",
                8 => "functionContents",
                12 => "gotoContents",
                14 => "gotoLineContents",
                15 => "gotoLineUnlessContents",
                16 => "gotoLineTimeoutContents",
                17 => "forkGotoLineContents",
                18 => "immediateTransforms",
                19 => "easedTransforms",
                20 => "pauses",
                21 => "images",
                22 => "sizes",
                23 => "times",
                24 => "setRandomRanges",
                26 => "expressions",
                33 => "clrFlags",
                _ => "",
            };
            let instruction = if table.is_empty() {
                Value::Null
            } else {
                array(block, table).get(index).with_context(|| format!("ATL {key}:{pc} missing {table}[{index}]"))?.clone()
            };
            let mut vars = lane.stack.last().expect("frame exists").vars.clone();
            // RenpySetRandomRange calls context.SetVariable. Since no shipped
            // block declares randrangevalue as a local parameter, forked
            // contexts write the shared execution-variable dictionary.
            if let Some(value) = self.randrangevalue {
                vars.insert("randrangevalue".to_owned(), value);
            }
            match kind {
                4 => {
                    let expression = instruction.get("With").context("ATL With payload missing")?;
                    let code = array(expression, "instructions");
                    ensure!(code.len() == 1 && int(&code[0], "type") == 28, "ATL {key}:{pc} transition requires a transition renderer");
                    // `with None` commits the queued show/hide commands. The
                    // object tree already receives those events in order.
                }
                1 => events.push(Event::Show(instruction)),
                2 => events.push(Event::Hide(instruction.get("hide").map(|v| text(v, "Name")).unwrap_or_default().to_owned())),
                8 => events.push(Event::Function(instruction)),
                11 | 30 => {} // Label entry point / NOP.
                12 => {
                    let target = text(&instruction, "targetLabel");
                    let target = if target.is_empty() {
                        let expr = instruction.get("targetExpression").context("ATL dynamic target expression absent")?;
                        string_constant(expr).context("unsupported ATL dynamic target")?
                    } else {
                        target.to_owned()
                    };
                    let args = array(&instruction, "callParameters");
                    let block = self.blocks.get(&target).with_context(|| format!("ATL target block {target} missing"))?;
                    ensure_parallel_disjoint(&self.blocks, block, &target)?;
                    let next_vars = bindings(block, args, &vars);
                    // blockstarttime is installed by BlockRunner.StartBlock,
                    // not by an ordinary call/jump within that ATL context.
                    let started = lane.stack.last().unwrap().started;
                    if int(&instruction, "isCall") == 0 {
                        lane.stack.pop();
                    }
                    ensure!(lane.stack.len() < 32, "ATL call depth exceeded");
                    lane.stack.push(Frame { key: target, pc: 0, vars: next_vars, started });
                }
                13 => {
                    lane.stack.pop();
                }
                14 => {
                    lane.stack.last_mut().unwrap().pc = target_pc(&instruction)?;
                }
                15 => {
                    let condition = condition(&instruction, &vars, &self.event)?;
                    if !condition {
                        lane.stack.last_mut().unwrap().pc = target_pc(&instruction)?;
                    }
                }
                16 => {
                    let timeout = scalar(instruction.get("timeout").context("ATL timeout absent")?).context("invalid ATL timeout")?;
                    if self.now - lane.stack.last().unwrap().started > timeout {
                        lane.stack.last_mut().unwrap().pc = target_pc(&instruction)?;
                    }
                }
                17 => {
                    ensure!(self.forks_started < 128, "ATL per-tick fork limit exceeded");
                    self.forks_started += 1;
                    let mut child = Lane { stack: vec![lane.stack.last().unwrap().clone()], until: None, ease: None, waiting_flag: None };
                    if int(&instruction, "parentJump") != 0 {
                        lane.stack.last_mut().unwrap().pc = target_pc(&instruction)?;
                    } else {
                        child.stack[0].pc = target_pc(&instruction)?;
                    }
                    // The native StartCoroutineManaged2 entry advances this child
                    // before returning to the parent branch.
                    if self.run_lane(&mut child, dt, events, budget)? {
                        self.lanes.push(child);
                    }
                }
                18 => {
                    let data = instruction.get("TransformData").context("ATL immediate transform data absent")?;
                    let patch = transform_patch(data, &vars)?;
                    self.placement.apply(&patch);
                }
                19 => {
                    let data = instruction.get("TransformData").context("ATL ease transform data absent")?;
                    let destination = transform_patch(data, &vars)?;
                    // C# eases only these ten fields; reject unsupported animated
                    // fields instead of pretending they interpolate.
                    let unsupported = destination.mask & !EASE_MASK;
                    ensure!(unsupported == 0, "ATL easing unsupported transform mask 0x{unsupported:x}");
                    let duration = scalar(instruction.get("Duration").context("ATL ease duration absent")?).context("invalid ATL ease duration")?;
                    let mut ease = Ease::new(self.placement.clone(), destination, duration, int(&instruction, "Type"))?;
                    // The iterator samples Time.deltaTime on its first MoveNext,
                    // before its first `yield return null`.
                    if !ease.tick(dt, &mut self.placement)? {
                        lane.ease = Some(ease);
                        return Ok(true);
                    }
                }
                20 => {
                    let expr = instruction.get("expression").context("ATL pause expression absent")?;
                    let duration = eval(expr, &vars).context("unresolved ATL pause duration")?;
                    ensure!(duration > f64::EPSILON, "ATL input-driven pause requires interaction channel");
                    lane.until = Some(self.now + duration);
                    return Ok(true);
                }
                21 => {
                    let path = text(&instruction, "fullImageDetails");
                    let asset_key = text(&instruction, "key");
                    ensure!(!asset_key.is_empty(), "ATL {key}:{pc} Load has no prefab key");
                    if let Some(&size) = self.image_sizes.get(asset_key).or_else(|| self.image_sizes.get(path)) {
                        ensure!(size[0] > 0 && size[1] > 0, "ATL {key}:{pc} loaded zero-sized image {path}");
                        self.image_size = size;
                        self.size_known = true;
                    } else {
                        self.size_known = false;
                    }
                    events.push(Event::Load(asset_key.to_owned()));
                }
                22 => {
                    let mut size = [None, None];
                    for (i, (flag, expr)) in [("HasSizeX", "SizeXExpr"), ("HasSizeY", "SizeYExpr")].into_iter().enumerate() {
                        if int(&instruction, flag) != 0 {
                            let value =
                                eval(instruction.get(expr).context("ATL size expression absent")?, &vars).with_context(|| format!("unresolved ATL {expr}"))?;
                            ensure!(value.is_finite() && value >= 0., "invalid ATL size");
                            // DataValue.GetInt uses Mathf.RoundToInt, including
                            // ties-to-even, before RenpySize computes zoom.
                            size[i] = Some((value as f32).round_ties_even() as f64);
                        }
                    }
                    ensure!(self.size_known, "ATL {key}:{pc} Size needs intrinsic dimensions of loaded image");
                    if let Some(width) = size[0] {
                        self.placement.set(0, width / self.image_size[0] as f64)?;
                    }
                    if let Some(height) = size[1] {
                        self.placement.set(1, height / self.image_size[1] as f64)?;
                    }
                    events.push(Event::Size(size));
                }
                23 => {
                    let expr = instruction.get("expression").context("ATL time expression absent")?;
                    let time = eval(expr, &vars).context("unresolved ATL time value")?;
                    let deadline = lane.stack.last().unwrap().started + time;
                    if deadline > self.now {
                        lane.until = Some(deadline);
                        return Ok(true);
                    }
                }
                24 => {
                    let range = u64::try_from(int(&instruction, "Range")).context("negative ATL random range")?;
                    ensure!(range > 0, "empty ATL random range");
                    let draw = self.random() % range;
                    self.randrangevalue = Some(draw as f64);
                }
                26 => events.push(Event::Expression(instruction)),
                33 => {
                    let flag = text(&instruction, "flag");
                    ensure!(!flag.is_empty(), "ATL audio flag missing");
                    events.push(Event::AwaitFlag(flag.into()));
                    lane.waiting_flag = Some(flag.into());
                    return Ok(true);
                }
                other => bail!("unsupported ATL instruction type {other} in {key}:{pc}"),
            }
        }
    }

    fn random(&mut self) -> u64 {
        // A deterministic local stream for reproducible previews. The original
        // uses UnityEngine.Random's shared global state; its seed is not known.
        self.random = self.random.wrapping_add(0x9e3779b97f4a7c15);
        let mut x = self.random;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
        x ^ (x >> 31)
    }
}

const EASE_MASK: u16 = (1 << 0) | (1 << 1) | (1 << 2) | (1 << 4) | (1 << 5) | (1 << 6) | (1 << 7) | (1 << 10) | (1 << 11) | (1 << 12);

fn transform_patch(data: &Value, vars: &BTreeMap<String, f64>) -> Result<Placement> {
    let mut patch = Placement::default();
    patch.data(data, vars)?;
    // Re-evaluate raw position expressions so this remains correct whether
    // Placement::data normalizes positions itself or leaves them untouched.
    for (index, name, screen) in [(4, "XPos", 1280.), (5, "YPos", 720.)] {
        if patch.mask & (1 << index) != 0 {
            let expression = data.get(&format!("{name}Expr")).context("ATL position expression absent")?;
            let raw = eval(expression, vars).context("unresolved ATL position")?;
            patch.values[index] = normalized_position(raw, screen);
        }
    }
    Ok(patch)
}

fn normalized_position(value: f64, screen: f64) -> f64 {
    // RenpyTransformData.Normalize (C# lines 429-436) treats integral
    // positions outside [-1, 1] as pixels in the fixed 1280x720 screen.
    // It applies to positions only, not offsets or anchors.
    if value.abs() > 1. && value.fract() == 0. { value / screen } else { value }
}

fn target_pc(instruction: &Value) -> Result<usize> {
    usize::try_from(int(instruction, "targetLine")).context("negative ATL target line")
}

fn string_constant(expr: &Value) -> Option<String> {
    let code = array(expr, "instructions");
    if code.len() != 1 || int(&code[0], "type") != 18 {
        return None;
    }
    let i = usize::try_from(int(&code[0], "argumentIndex")).ok()?;
    array(expr, "constantStrings").get(i)?.as_str().map(str::to_owned)
}

fn condition(instruction: &Value, vars: &BTreeMap<String, f64>, event: &str) -> Result<bool> {
    let raw = text(instruction, "conditionText").trim();
    if let Some(value) = raw.strip_prefix("showop == \"").and_then(|x| x.strip_suffix('"')) {
        return Ok(event == value);
    }
    if let Some(value) = raw.strip_prefix("showop != \"").and_then(|x| x.strip_suffix('"')) {
        return Ok(event != value);
    }
    let expr = instruction.get("compiledExpression").context("ATL condition expression absent")?;
    Ok(eval(expr, vars).with_context(|| format!("unresolved ATL condition: {raw}"))? != 0.)
}

fn write_mask(blocks: &BTreeMap<String, Value>, block: &Value, start: usize, end: usize, depth: usize) -> u16 {
    if depth >= 32 {
        return u16::MAX;
    }
    let mut mask = 0;
    for line in &array(block, "contents")[start..end] {
        if int(line, "type") == 12 {
            let called =
                usize::try_from(int(line, "index")).ok().and_then(|i| array(block, "gotoContents").get(i)).and_then(|c| blocks.get(text(c, "targetLabel")));
            mask |= called.map_or(u16::MAX, |b| write_mask(blocks, b, 0, array(b, "contents").len(), depth + 1));
            continue;
        }
        if int(line, "type") == 8 {
            let function = usize::try_from(int(line, "index")).ok().and_then(|i| array(block, "functionContents").get(i)).and_then(|f| f.get("m_Function"));
            mask |= if function
                .is_some_and(|f| text(f, "FunctionName") == "_UnhandledExpression_1608185468" && text(f, "FunctionData") == "function monika_alpha")
            {
                1 << 2
            } else {
                u16::MAX
            };
            continue;
        }
        if int(line, "type") == 22 {
            let Ok(index) = usize::try_from(int(line, "index")) else {
                continue;
            };
            if let Some(size) = array(block, "sizes").get(index) {
                if int(size, "HasSizeX") != 0 {
                    mask |= 1 << 0;
                }
                if int(size, "HasSizeY") != 0 {
                    mask |= 1 << 1;
                }
            }
            continue;
        }
        let (table, kind) = match int(line, "type") {
            18 => ("immediateTransforms", 18),
            19 => ("easedTransforms", 19),
            _ => continue,
        };
        let Ok(index) = usize::try_from(int(line, "index")) else {
            continue;
        };
        let Some(instruction) = array(block, table).get(index) else {
            continue;
        };
        let Some(data) = instruction.get("TransformData") else {
            continue;
        };
        for (i, name) in NAMES.iter().enumerate() {
            if int(data, &format!("Has{name}")) != 0 && (kind == 18 || EASE_MASK & (1 << i) != 0) {
                mask |= 1 << i;
            }
        }
    }
    mask
}

fn ensure_parallel_disjoint(blocks: &BTreeMap<String, Value>, block: &Value, key: &str) -> Result<()> {
    let contents = array(block, "contents");
    let forks: Vec<_> = contents
        .iter()
        .enumerate()
        .filter_map(|(pc, line)| {
            (int(line, "type") == 17)
                .then(|| {
                    let i = usize::try_from(int(line, "index")).ok()?;
                    let target = usize::try_from(int(array(block, "forkGotoLineContents").get(i)?, "targetLine")).ok()?;
                    (target <= contents.len() && target > pc).then_some((pc, target))
                })
                .flatten()
        })
        .collect();
    if forks.is_empty() {
        return Ok(());
    }
    let children: Vec<u16> = forks.iter().map(|&(pc, target)| write_mask(blocks, block, pc + 1, target, 0)).collect();
    for (i, left) in children.iter().enumerate() {
        for right in children.iter().skip(i + 1) {
            ensure!(left & right == 0, "ATL {key} has parallel child writes to the same transform field; Unity resume order is unverified");
        }
    }
    // The parent jumps over each child body. Only instructions after a fork
    // may race with that child; writes before its launch cannot.
    for (i, &(pc, _)) in forks.iter().enumerate() {
        let mut parent = 0u16;
        for line_pc in pc + 1..contents.len() {
            if forks.iter().any(|&(start, end)| (start + 1..end).contains(&line_pc)) {
                continue;
            }
            parent |= write_mask(blocks, block, line_pc, line_pc + 1, 0);
        }
        ensure!(children[i] & parent == 0, "ATL {key} has parallel parent/child writes to the same transform field; Unity resume order is unverified");
    }
    Ok(())
}
