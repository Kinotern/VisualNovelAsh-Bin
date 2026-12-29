//! Pure replay of visual state, explicit inputs and the game's timed commands.
use super::super::{
    Model, SIZE,
    expr::{self, Scalar},
    graph::mul,
    rules::{self, Action, Rules, State},
};
use super::catalog::{Catalog, Graphic, parameters};
use anyhow::{Context as _, Result, bail, ensure};
use std::collections::BTreeMap;
use vnab_core::{
    Task,
    scene::{self, Blend, Draw, Request, Wait},
};
#[derive(Clone)]
struct Image {
    graphic: Graphic,
    start: f64,
    duration: f64,
    from: f32,
    to: f32,
}
impl Image {
    fn alpha(&self, t: f64) -> f32 {
        let p = if self.duration <= 0. { 1. } else { ((t - self.start) / self.duration).clamp(0., 1.) as f32 };
        self.from + (self.to - self.from) * p
    }
    fn end(&self) -> f64 {
        self.start + self.duration
    }
}
#[derive(Clone)]
enum Effect {
    Fade { start: f64, time: f64, from: f32, to: f32, key: String },
    Zoom { start: f64, time: f64, from: [f32; 3], to: [f32; 3] },
    Shake { start: f64, time: f64, amount: [f32; 2], target: String, id: u64 },
    Move { start: f64, time: f64, amount: [f32; 2], target: String },
}
impl Effect {
    fn end(&self) -> f64 {
        match self {
            Self::Fade { start, time, .. } | Self::Zoom { start, time, .. } | Self::Shake { start, time, .. } | Self::Move { start, time, .. } => start + time,
        }
    }
}
struct Stage {
    state: State,
    bg: Option<Image>,
    characters: BTreeMap<String, Image>,
    leaving: Vec<(String, Image)>,
    effects: Vec<Effect>,
    added_until: f64,
}
fn fraction(time: f64, start: f64, duration: f64) -> f32 {
    if duration <= 0. { 1. } else { ((time - start) / duration).clamp(0., 1.) as f32 }
}
fn solid(color: &str) -> Result<String> {
    let c = match color.trim().to_ascii_lowercase().as_str() {
        "" | "white" => [255, 255, 255],
        "black" => [0, 0, 0],
        "red" => [255, 0, 0],
        other => {
            let s = other.trim_start_matches('#');
            ensure!(s.len() == 6 && s.is_ascii(), "unsupported fade color {color}");
            [u8::from_str_radix(&s[..2], 16)?, u8::from_str_radix(&s[2..4], 16)?, u8::from_str_radix(&s[4..], 16)?]
        }
    };
    Ok(format!("cats:solid:{}:{}:{}", c[0], c[1], c[2]))
}
impl Stage {
    fn end(&self) -> f64 {
        self.effects
            .iter()
            .map(Effect::end)
            .chain(self.leaving.iter().map(|(_, i)| i.end()))
            .chain(self.bg.iter().map(Image::end))
            .chain(self.characters.values().map(Image::end))
            .fold(0., f64::max)
    }
    fn replace(&mut self, name: &str, graphic: Graphic, t: f64, duration: f64) {
        let old = if name == "BG" { self.bg.take() } else { self.characters.remove(name) };
        if let Some(mut old) = old {
            let alpha = old.alpha(t);
            if alpha > 0. && duration > 0. {
                old.from = alpha;
                old.to = 0.;
                old.start = t;
                old.duration = duration;
                self.leaving.push((name.into(), old));
            }
        }
        self.leaving.retain(|(_, i)| i.end() > t);
        let image = Image { graphic, start: t, duration, from: 0., to: 1. };
        if name == "BG" {
            self.bg = Some(image);
        } else {
            self.characters.insert(name.into(), image);
        }
    }
    fn remove_characters(&mut self, name: &str, t: f64, duration: f64) {
        let names = self.characters.keys().filter(|n| name.is_empty() || *n == name).cloned().collect::<Vec<_>>();
        for name in names {
            if let Some(mut image) = self.characters.remove(&name) {
                let a = image.alpha(t);
                if a > 0. && duration > 0. {
                    image.from = a;
                    image.to = 0.;
                    image.start = t;
                    image.duration = duration;
                    self.leaving.push((name, image));
                }
            }
        }
    }
    fn zoom(&self, t: f64) -> [f32; 3] {
        let mut value = [1., 0., 0.];
        for e in &self.effects {
            if let Effect::Zoom { start, time, from, to } = e
                && t >= *start
            {
                let p = fraction(t, *start, *time);
                value = std::array::from_fn(|i| from[i] + (to[i] - from[i]) * p);
            }
        }
        value
    }
    fn fade(&self, t: f64) -> Option<(String, f32)> {
        let mut value = None;
        for e in &self.effects {
            if let Effect::Fade { start, time, from, to, key } = e
                && t >= *start
            {
                let p = fraction(t, *start, *time);
                value = Some((key.clone(), from + (to - from) * p));
            }
        }
        value
    }
    fn output(&self, m: &Model, time: f64, seed: u64, wait: Option<Wait>) -> Result<scene::Sample> {
        let mut root_shift = [0_f32; 2];
        let mut global = [0_f32; 2];
        let mut sprite_shift = [0_f32; 2];
        let mut positions: BTreeMap<String, [f32; 2]> = BTreeMap::new();
        let root_scale =
            m.graph.cameras.iter().find(|c| m.graph.nodes.get(&c.go).is_some_and(|n| n.tag == 5)).map_or(1., |c| SIZE[1] as f32 / (2. * c.half_height) / 100.);
        for e in &self.effects {
            match e {
                Effect::Shake { start, time: duration, amount, target, id } if time >= *start && time < start + duration => {
                    let p = fraction(time, *start, *duration);
                    let frame = ((time - start) * 60.).floor() as u64;
                    let shift = std::array::from_fn::<_, 2, _>(|axis| {
                        let n = expr::random(seed.wrapping_add(*id), frame * 2 + axis as u64);
                        ((n >> 40) as f32 / ((1u64 << 24) - 1) as f32 * 2. - 1.) * amount[axis] * (1. - p)
                    });
                    if target == "Camera" {
                        for i in 0..2 {
                            global[i] += shift[i];
                            root_shift[i] += shift[i] * root_scale;
                        }
                    } else if target == "SpriteCamera" {
                        for i in 0..2 {
                            sprite_shift[i] += shift[i];
                        }
                    } else {
                        let p = positions.entry(target.clone()).or_default();
                        for i in 0..2 {
                            p[i] += shift[i];
                        }
                    }
                }
                Effect::Move { start, time: duration, amount, target } if time >= *start => {
                    let f = fraction(time, *start, *duration);
                    let ease = if f >= 1. { 1. } else { 1. - 2_f32.powf(-10. * f) };
                    let p = positions.entry(target.clone()).or_default();
                    for i in 0..2 {
                        p[i] += amount[i] * ease;
                    }
                }
                _ => {}
            }
        }
        let mut draws = Vec::new();
        for d in m.draws(0, Some(&self.state.own))? {
            let blend = match d.blend {
                super::super::raster::Blend::Over => Blend::Over,
                super::super::raster::Blend::LinearBurn => Blend::GrabBurn,
                super::super::raster::Blend::LinearDodge => Blend::GrabDodge,
            };
            ensure!(blend == Blend::Over || (d.base == [1.; 4] && d.extra == [0.; 4]), "CG GPU material has unimplemented color parameters");
            let mut matrix = d.matrix;
            matrix[4] -= root_shift[0];
            matrix[5] += root_shift[1];
            draws.push(Draw { texture: d.key, matrix, color: d.color, mask: None, blend });
        }
        let zoom = self.zoom(time);
        let zm = [
            zoom[0],
            0.,
            0.,
            zoom[0],
            960. * (1. - zoom[0]) + (1. - zoom[0]) * zoom[1] - global[0] - sprite_shift[0],
            540. * (1. - zoom[0]) - (1. - zoom[0]) * zoom[2] + global[1] + sprite_shift[1],
        ];
        let image_draw = |name: &str, image: &Image| -> Option<Draw> {
            let alpha = image.alpha(time);
            if alpha <= 0. {
                return None;
            }
            let mut matrix = image.graphic.matrix;
            if let Some(shift) = positions.get(name) {
                matrix[4] += shift[0];
                matrix[5] -= shift[1];
            }
            let matrix = mul(zm, matrix);
            Some(Draw { texture: image.graphic.key.clone(), matrix, color: [1., 1., 1., alpha], mask: None, blend: Blend::Over })
        };
        for (name, image) in &self.leaving {
            if name == "BG"
                && time >= image.start
                && let Some(d) = image_draw(name, image)
            {
                draws.push(d);
            }
        }
        if let Some(image) = &self.bg
            && let Some(d) = image_draw("BG", image)
        {
            draws.push(d);
        }
        for (name, image) in &self.leaving {
            if name != "BG"
                && time >= image.start
                && let Some(d) = image_draw(name, image)
            {
                draws.push(d);
            }
        }
        for (name, image) in &self.characters {
            if let Some(d) = image_draw(name, image) {
                draws.push(d);
            }
        }
        if let Some((texture, alpha)) = self.fade(time)
            && alpha > 0.
        {
            draws.push(Draw { texture, matrix: [1920., 0., 0., 1080., 0., 0.], color: [1., 1., 1., alpha], mask: None, blend: Blend::Over });
        }
        let sample = scene::Sample { draws, opaque: true, wait };
        sample.check()?;
        Ok(sample)
    }
}
fn love_effect(current: i32, delta: &str, bounds: &str) -> Result<i32> {
    let rules::Range::Between(low, high) = rules::Range::parse(bounds)? else { bail!("unverified affection bounds") };
    let value = current.checked_add(delta.parse::<i32>()?).context("affection effect overflow")?;
    Ok((value as f32).clamp(low, high) as i32)
}
fn join_effect(mode: &str, end: f64, cursor: &mut f64, added_until: &mut f64) -> Result<()> {
    match mode {
        "" | "ThisAndAdd" => {
            *cursor = end.max(*added_until);
            *added_until = *cursor;
        }
        "Add" => *added_until = added_until.max(end),
        "NoWait" => {}
        other => bail!("unsupported effect wait {other}"),
    };
    Ok(())
}
fn zoom_plan(mut from: [f32; 3], zoom: &str, x: &str, y: &str) -> Result<([f32; 3], [f32; 3])> {
    let z = if zoom.is_empty() { from[0] } else { zoom.parse::<f32>()? };
    ensure!(z.is_finite() && z > 0. && z <= 32., "invalid camera zoom");
    let empty = x.is_empty() && y.is_empty();
    let value = |s: &str| -> Result<f32> {
        let n = if s.is_empty() { 0. } else { s.parse::<f32>()? };
        ensure!(n.is_finite(), "nonfinite camera center");
        Ok(n)
    };
    let center = [value(x)?, value(y)?];
    // Native ZoomCamera establishes the requested anchor before leaving 1x.
    if from[0] == 1. {
        from[1] = center[0];
        from[2] = center[1];
    }
    let to = if empty { [z, from[1], from[2]] } else { [z, center[0], center[1]] };
    Ok((from, to))
}
fn duration(value: &str, default: f64) -> Result<f64> {
    let n = if value.is_empty() { default } else { value.parse::<f64>()? };
    ensure!(n.is_finite() && (0.0..=3600.).contains(&n), "invalid story duration");
    Ok(n)
}
fn pause(stage: &Stage, m: &Model, cursor: f64, index: usize, label: String, choices: Vec<String>, request: &Request) -> Result<scene::Sample> {
    let until = stage.end().max(cursor).min(3600.);
    let at = request.time.min(until).max(cursor);
    stage.output(m, at, request.seed, Some(Wait { at, until: until.max(at), input: index, label, choices }))
}
fn input(request: &Request, index: &mut usize, cursor: &mut f64, count: usize) -> Result<Option<u32>> {
    let Some(value) = request.inputs.get(*index) else { return Ok(None) };
    if value.at > request.time {
        return Ok(None);
    }
    ensure!(value.at + 1e-8 >= *cursor, "story input precedes its wait");
    ensure!((value.choice as usize) < count, "story choice outside current alternatives");
    *cursor = cursor.max(value.at);
    *index += 1;
    Ok(Some(value.choice))
}
#[derive(Clone, Copy)]
struct Branch {
    parent: bool,
    taken: bool,
    active: bool,
}
pub(super) fn initial(m: &Model, rules: &Rules, ctx: &rules::Context) -> Result<State> {
    let mut state = State::default();
    if ctx.awake && m.label != "AC11" {
        state.apply(m, &Action { kind: 11, arg: "AC03F454B".into() })?;
    }
    rules.apply_values(m, ctx, &mut state)?;
    for id in &ctx.equipped {
        state.equip(m, rules, *id)?;
    }
    Ok(state)
}
pub(super) struct Program<'a> {
    pub ctx: rules::Context,
    pub label: Option<&'a str>,
    pub operations: &'a str,
    pub actions: &'a [Action],
}
pub(super) fn sample(catalog: &Catalog, m: &Model, rules: &Rules, program: Program<'_>, request: &Request, task: &Task) -> Result<scene::Sample> {
    let Program { mut ctx, label, operations, actions } = program;
    task.check()?;
    request.check()?;
    let mut state = initial(m, rules, &ctx)?;
    for op in operations.split(',').filter(|s| !s.is_empty()) {
        match op {
            "GF_RESET" => ctx.gf = catalog.tables.base("高潮後的女F重置值")?.parse()?,
            "BF_RESET" => ctx.bf = 0,
            "ORGASM" => ctx.orgasms += 1,
            "SEN_RESET" | "CUM" => {}
            _ => bail!("unrecognized event operation {op}"),
        }
    }
    rules.apply_values(m, &ctx, &mut state)?;
    let mut stage = Stage { state, bg: None, characters: BTreeMap::new(), leaving: Vec::new(), effects: Vec::new(), added_until: 0. };
    let mut cursor = 0.;
    let mut used_inputs = 0;
    let Some(label) = label else {
        if !actions.is_empty() {
            for action in actions {
                stage.state.apply(m, action)?;
            }
            stage.state.end_loop(m)?;
            return pause(&stage, m, cursor, used_inputs, tr!("动作结束", "Action ended").into(), Vec::new(), request);
        }
        if input(request, &mut used_inputs, &mut cursor, 1)?.is_some() {
            stage.state.end_loop(m)?;
            return pause(&stage, m, cursor, used_inputs, tr!("回合结束", "Round ended").into(), Vec::new(), request);
        }
        return pause(&stage, m, cursor, used_inputs, tr!("等待交互", "Waiting for interaction").into(), vec![tr!("结束回合", "End round").into()], request);
    };
    let mut ip = catalog.book.resolve("", label)?;
    let mut vars = catalog.variables(ctx.friendliness);
    let mut branches: Vec<Branch> = Vec::new();
    let mut message = String::new();
    for budget in 0..100_000 {
        if budget % 32 == 0 {
            task.check()?;
            ensure!(stage.effects.len() <= 4096 && stage.leaving.len() <= 4096 && stage.characters.len() <= 256, "story live effects exceed preview limit");
        }
        if request.time + 1e-9 < cursor {
            return stage.output(m, request.time, request.seed, None);
        }
        let line = catalog.book.lines.get(ip).context("story left the declared book")?;
        let command = line.cell(0);
        let origin = line.origin();
        let result = (|| -> Result<Option<scene::Sample>> {
            if command.starts_with('*') {
                ip += 1;
                return Ok(None);
            }
            match command {
                "If" => {
                    let parent = branches.last().is_none_or(|b| b.active);
                    let matched = parent && expr::condition(line.cell(1), &vars)?;
                    branches.push(Branch { parent, taken: matched, active: matched });
                    ip += 1;
                    return Ok(None);
                }
                "ElseIf" => {
                    let branch = branches.last_mut().context("ElseIf without If")?;
                    let matched = branch.parent && !branch.taken && expr::condition(line.cell(1), &vars)?;
                    branch.active = matched;
                    branch.taken |= matched;
                    ip += 1;
                    return Ok(None);
                }
                "Else" => {
                    let branch = branches.last_mut().context("Else without If")?;
                    branch.active = branch.parent && !branch.taken;
                    branch.taken = true;
                    ip += 1;
                    return Ok(None);
                }
                "EndIf" => {
                    branches.pop().context("EndIf without If")?;
                    ip += 1;
                    return Ok(None);
                }
                _ => {}
            }
            if branches.last().is_some_and(|b| !b.active) {
                ip += 1;
                return Ok(None);
            }
            match command {
                "EndScenario" => {
                    for action in actions {
                        stage.state.apply(m, action)?;
                    }
                    stage.state.end_loop(m)?;
                    return Ok(Some(pause(&stage, m, cursor, used_inputs, tr!("剧情结束", "Scene ended").into(), Vec::new(), request)?));
                }
                "Jump" => {
                    ip = catalog.book.resolve(&line.grid, line.cell(1))?;
                }
                "Wait" => {
                    cursor += duration(line.cell(6), 0.)?;
                    ip += 1;
                }
                "Param" => {
                    expr::assign(line.cell(1), &mut vars, request.seed, budget)?;
                    ip += 1;
                }
                "Selection" => {
                    let mut choices = Vec::new();
                    let mut next = ip;
                    while let Some(choice) = catalog.book.lines.get(next).filter(|l| l.cell(0) == "Selection") {
                        if choice.cell(2).is_empty() || expr::condition(choice.cell(2), &vars)? {
                            choices.push(choice);
                        }
                        next += 1;
                    }
                    ensure!(!choices.is_empty() && choices.len() <= 32, "no legal story alternatives");
                    let value = input(request, &mut used_inputs, &mut cursor, choices.len())?;
                    let Some(value) = value else {
                        if request.inputs.get(used_inputs).is_some() {
                            return Ok(Some(stage.output(m, request.time, request.seed, None)?));
                        }
                        return Ok(Some(pause(
                            &stage,
                            m,
                            cursor,
                            used_inputs,
                            tr!("请选择", "Choose").into(),
                            choices.iter().map(|r| r.text()).collect(),
                            request,
                        )?));
                    };
                    let choice = choices[value as usize];
                    if !choice.cell(3).is_empty() {
                        expr::assign(choice.cell(3), &mut vars, request.seed, budget)?;
                    }
                    ip = catalog.book.resolve(&choice.grid, choice.cell(1))?;
                }
                "SendMessage" => {
                    if line.cell(1) == "Effect" {
                        match line.cell(2) {
                            "LOVEPOINT" => ctx.friendliness = love_effect(ctx.friendliness, line.cell(3), catalog.tables.base("好感上下限")?)?,
                            "DIALOGUE" => {
                                ip = catalog.book.resolve(&line.grid, line.cell(3))?;
                                branches.clear();
                                message.clear();
                                return Ok(None);
                            }
                            "STRENGTH" | "STRENGTH_MAX" | "ENERGY_MAX" | "ENERGY" | "SENSITIVITY" | "INTEREST" | "MOODPOINT" | "AP" => {
                                line.cell(3).parse::<i32>()?;
                            }
                            "INTEREST_TEMP" | "DEEP_SLEEP_TEMP" | "DEEP_SLEEP" | "GAMEEND" => {}
                            name => bail!("effect {name} requires game-state handling not available in this visual preview"),
                        }
                        ip += 1;
                        return Ok(None);
                    }
                    let action = match line.cell(1) {
                        "ChangeFace" => Some(Action { kind: 11, arg: line.cell(2).into() }),
                        "Display" => Some(Action { kind: 3, arg: line.cell(2).into() }),
                        "UnDisplay" => Some(Action { kind: 4, arg: line.cell(2).into() }),
                        "GetFriendliness" => {
                            vars.insert(line.cell(2).into(), Scalar::Number(ctx.friendliness.into()));
                            None
                        }
                        "SteamAchievement" | "SteamAchievementEvent" => None,
                        name => bail!("unsupported story message {name}"),
                    };
                    if let Some(a) = action {
                        stage.state.apply(m, &a)?;
                    }
                    ip += 1;
                }
                "Bg" | "BgEvent" => {
                    let graphic = catalog.texture(line.cell(1))?.clone();
                    let time = duration(line.cell(6), 0.2)?;
                    if command == "BgEvent" {
                        stage.remove_characters("", cursor, time);
                    }
                    stage.replace("BG", graphic, cursor, time);
                    ip += 1;
                }
                "CharacterOff" => {
                    stage.remove_characters(line.cell(1), cursor, duration(line.cell(6), 0.2)?);
                    ip += 1;
                }
                "FadeOut" | "FadeIn" => {
                    let old = stage.fade(cursor).map_or(0., |(_, a)| a);
                    let time = duration(line.cell(6), 0.2)?;
                    stage.effects.push(Effect::Fade {
                        start: cursor,
                        time,
                        from: old,
                        to: if command == "FadeIn" { 0. } else { 1. },
                        key: solid(line.cell(1))?,
                    });
                    let end = cursor + time;
                    join_effect(line.cell(7), end, &mut cursor, &mut stage.added_until)?;
                    ip += 1;
                }
                "ZoomCamera" => {
                    let (from, to) = zoom_plan(stage.zoom(cursor), line.cell(2), line.cell(3), line.cell(4))?;
                    let time = duration(line.cell(6), 0.2)?;
                    stage.effects.push(Effect::Zoom { start: cursor, time, from, to });
                    join_effect(line.cell(7), cursor + time, &mut cursor, &mut stage.added_until)?;
                    ip += 1;
                }
                "Shake" | "Tween" => {
                    let p = parameters(line.cell(3))?;
                    let amount =
                        [*p.get("x").unwrap_or(&if command == "Shake" { 30. } else { 0. }), *p.get("y").unwrap_or(&if command == "Shake" { 30. } else { 0. })];
                    let time = if let Some(speed) = p.get("speed") {
                        ensure!(*speed > 0., "invalid tween speed");
                        f64::from((amount[0] * amount[0] + amount[1] * amount[1]).sqrt() / 100. / speed)
                    } else {
                        f64::from(*p.get("time").unwrap_or(&1.))
                    };
                    duration(&time.to_string(), 0.)?;
                    let target = line.cell(1).to_owned();
                    let e = if command == "Shake" {
                        Effect::Shake { start: cursor, time, amount, target, id: ip as u64 }
                    } else {
                        ensure!(line.cell(2) == "MoveBy", "unsupported tween kind");
                        ensure!(line.cell(4).is_empty() || line.cell(4).eq_ignore_ascii_case("easeOutExpo"), "unsupported tween easing");
                        Effect::Move { start: cursor, time, amount, target }
                    };
                    stage.effects.push(e);
                    let mode = if line.cell(7).is_empty() { line.cell(6) } else { line.cell(7) };
                    join_effect(mode, cursor + time, &mut cursor, &mut stage.added_until)?;
                    ip += 1;
                }
                "" => {
                    if !line.cell(1).is_empty() && !line.cell(2).is_empty() {
                        if line.cell(2) == "<Off>" {
                            stage.remove_characters(line.cell(1), cursor, 0.2);
                        } else {
                            let g = catalog.character(line.cell(1), line.cell(2))?.clone();
                            stage.replace(line.cell(1), g, cursor, 0.2);
                        }
                    }
                    let text = line.text();
                    if !text.is_empty() {
                        message.push_str(&text);
                        ensure!(message.len() <= 16384, "story page text exceeds preview limit");
                        if line.cell(9) != "Next" {
                            let value = input(request, &mut used_inputs, &mut cursor, 1)?;
                            if value.is_none() {
                                if request.inputs.get(used_inputs).is_some() {
                                    return Ok(Some(stage.output(m, request.time, request.seed, None)?));
                                }
                                return Ok(Some(pause(
                                    &stage,
                                    m,
                                    cursor,
                                    used_inputs,
                                    message.chars().take(512).collect(),
                                    vec![tr!("继续", "Continue").into()],
                                    request,
                                )?));
                            }
                            message.clear();
                        }
                    }
                    ip += 1;
                }
                "Bgm" | "StopBgm" | "Se" | "StopSe" | "Ambience" | "StopAmbience" | "StopSound" | "ChangeSoundVolume" | "ShowMessageWindow"
                | "CaptureImage" => {
                    ip += 1;
                }
                "RuleFadeOut" => bail!("rule-fade mask requires its declared transition texture"),
                other => bail!("unsupported story command {other}"),
            }
            Ok(None)
        })()
        .with_context(|| origin)?;
        if let Some(sample) = result {
            return Ok(sample);
        }
    }
    bail!("story replay exceeded bounded instruction budget")
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parallel_waits_join_without_serializing_add() {
        let (mut cursor, mut added) = (0., 0.);
        join_effect("Add", 2., &mut cursor, &mut added).unwrap();
        assert_eq!(cursor, 0.);
        join_effect("NoWait", 10., &mut cursor, &mut added).unwrap();
        assert_eq!(added, 2.);
        join_effect("ThisAndAdd", 1., &mut cursor, &mut added).unwrap();
        assert_eq!(cursor, 2.);
        assert!(join_effect("Unknown", 3., &mut cursor, &mut added).is_err());
    }
    #[test]
    fn camera_anchor_is_fixed_before_leaving_one_x() {
        let (from, to) = zoom_plan([1., 0., 0.], "2", "100", "-50").unwrap();
        assert_eq!(from, [1., 100., -50.]);
        assert_eq!(to, [2., 100., -50.]);
        let (from, to) = zoom_plan([2., 100., -50.], "1", "", "").unwrap();
        assert_eq!(from, [2., 100., -50.]);
        assert_eq!(to, [1., 100., -50.]);
        assert!(zoom_plan([1., 0., 0.], "NaN", "", "").is_err());
    }
    #[test]
    fn affection_effect_drives_one_correct_face() -> Result<()> {
        use crate::cg::{
            Part,
            book::Book,
            game_tables::{Row, Table, Tables},
            graph::{Definition, Graph, Node, Transform},
            raster,
        };
        use std::sync::Arc;
        let mut graph = Graph::default();
        for (go, name, active, parent, children) in [(1, "root", true, 0, vec![10, 11]), (10, "happy", false, 1, vec![]), (11, "sad", true, 1, vec![])] {
            graph.nodes.insert(go, Node { name: name.into(), active, layer: 0, tag: 0 });
            graph.by_go.insert(go, go);
            graph.transforms.insert(go, Transform { go, position: [0.; 3], rotation: [0., 0., 0., 1.], scale: [1.; 3], parent, children });
        }
        let parts = [(10, "happy"), (11, "sad")]
            .into_iter()
            .map(|(go, name)| Part {
                go,
                z: 0.,
                order: 0,
                layer: 0,
                draw: raster::Draw {
                    key: name.into(),
                    name: name.into(),
                    matrix: [1., 0., 0., 1., 0., 0.],
                    color: [1.; 4],
                    blend: raster::Blend::Over,
                    base: [1.; 4],
                    extra: [0.; 4],
                },
            })
            .collect();
        let model = Model {
            graph: Arc::new(graph),
            definition: Definition { go: 1, face: 1, component: 1, controls: Vec::new() },
            label: "fixture".into(),
            origin: "fixture".into(),
            parts,
            faces: vec![(10, "happy".into()), (11, "sad".into())],
        };
        let rows = [
            vec!["Command"],
            vec!["*start"],
            vec!["SendMessage", "Effect", "LOVEPOINT", "4"],
            vec!["SendMessage", "GetFriendliness", "friendliness"],
            vec!["If", "friendliness>=350"],
            vec!["SendMessage", "ChangeFace", "happy"],
            vec!["Else"],
            vec!["SendMessage", "ChangeFace", "sad"],
            vec!["EndIf"],
            vec!["EndScenario"],
        ]
        .into_iter()
        .map(|r| r.into_iter().map(str::to_owned).collect())
        .collect();
        let catalog = Catalog {
            book: Book::from_grids(vec![vnab_unity_browser::tables::Grid { name: "fixture".into(), rows }])?,
            tables: Tables(BTreeMap::from([(
                "Base".into(),
                Table {
                    origin: "fixture".into(), rows: vec![Row(BTreeMap::from([("名稱".into(), "好感上下限".into()), ("數值".into(), "0~9999".into())]))]
                },
            )])),
            textures: BTreeMap::new(),
            characters: BTreeMap::new(),
        };
        let sample = sample(
            &catalog,
            &model,
            &Rules::default(),
            Program { ctx: rules::Context { awake: false, friendliness: 349, ..Default::default() }, label: Some("start"), operations: "", actions: &[] },
            &Request { time: 0., seed: 1, inputs: Vec::new() },
            &Task::silent(),
        )?;
        assert_eq!(sample.draws.iter().map(|d| d.texture.as_str()).collect::<Vec<_>>(), ["happy"]);
        assert_eq!(love_effect(9998, "4", "0~9999")?, 9999);
        assert_eq!(love_effect(0, "-4", "0~9999")?, 0);
        Ok(())
    }
}
