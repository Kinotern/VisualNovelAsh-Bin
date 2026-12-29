mod catalog;
mod events;
mod flow;
use super::{
    Cache, Model, load_images,
    rules::{self, Range},
};
use anyhow::{Context as _, Result, bail, ensure};
use catalog::Catalog;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};
use vnab_core::{
    Task,
    browse::Frame,
    engine::Facet,
    scene::{self, Request, Sampling, Source, Texture},
};
use vnab_unity_browser::{gallery::UnityGallery, game::UnityGame};
type ControlChoice<'a> = (i32, String, &'a [rules::Action], i64);
pub(super) struct Runtime {
    catalog: Arc<Catalog>,
    raw: Arc<UnityGallery>,
    cache: Arc<Mutex<Cache>>,
}
fn wildcard(value: &str, actual: &str) -> bool {
    value.is_empty() || value == "all" || value.split(',').any(|x| x == actual)
}
impl Runtime {
    pub fn read(game: &UnityGame, raw: Arc<UnityGallery>, cache: Arc<Mutex<Cache>>, task: &Task) -> Result<Self> {
        Ok(Self { catalog: Arc::new(Catalog::read(game, &raw, task)?), raw, cache })
    }
    fn context(&self, model: &Model, selected: &BTreeMap<String, String>) -> Result<rules::Context> {
        let mut ctx = rules::Context::default();
        let n = |key: &str, default: i32, min: i32, max: i32| -> Result<i32> {
            let n = selected.get(key).map(|s| s.parse::<i32>()).transpose()?.unwrap_or(default);
            ensure!((min..=max).contains(&n), "{key} outside game range");
            Ok(n)
        };
        ctx.wake = n("cats.wake", 100, 0, 100)?;
        ctx.gf = n("cats.gf", 10, 0, 100)?;
        ctx.bf = n("cats.bf", 0, 0, 100)?;
        ctx.orgasms = n("cats.orgasms", 0, 0, 100)?;
        ctx.friendliness = n("cats.friend", 350, 0, 9999)?;
        ctx.trigger = n("cats.trigger", 0, 0, 100)? as i64;
        ctx.awake = n("cats.awake", 1, 0, 1)? != 0;
        ctx.gf_change = n("cats.change", 0, 0, 4)? as u8;
        if let Some(history) = selected.get("cats.action_history") {
            ensure!(history.len() <= 4096, "action history exceeds preview limit");
            for label in history.split(',').filter(|s| !s.is_empty()) {
                ensure!(self.catalog.tables.get("ActionSuccess")?.rows.iter().any(|r| r.get("首次觸發編號") == label), "unknown first action scene in history");
                ctx.action_history.insert(label.into());
            }
        }
        ctx.action_part = selected.get("cats.action_part").cloned().unwrap_or_default();
        ensure!(ctx.action_part.len() <= 128 && !ctx.action_part.contains('|'), "invalid action part name");
        n("cats.seen", 0, 0, 1)?;
        if let Some(rules) = model.graph.datasets.values().find(|r| r.roots.contains(&model.definition.component)) {
            for (key, value) in selected {
                if let Some(part) = key.strip_prefix("cats.equip.") {
                    if !rules.parts.values().any(|p| p == part) {
                        continue;
                    }
                    let id = value.parse::<i64>()?;
                    if id != 0 {
                        ensure!(rules.parts.get(&id).is_some_and(|p| p == part), "equipment does not belong to the selected part");
                        ctx.equipped.push(id);
                    }
                }
            }
        }
        Ok(ctx)
    }
    fn encode(item: &str, event: i32, ctx: &rules::Context, seen: bool) -> String {
        format!(
            "{item}|{event}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}|{}",
            ctx.wake,
            ctx.gf,
            ctx.bf,
            ctx.orgasms,
            ctx.friendliness,
            ctx.trigger,
            u8::from(ctx.awake),
            u8::from(seen),
            ctx.equipped.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
            ctx.gf_change,
            ctx.action_history.iter().cloned().collect::<Vec<_>>().join(","),
            ctx.action_part
        )
    }
    fn decode(&self, model: &Model, item: &str, key: &str) -> Result<(i32, rules::Context, bool)> {
        let fields = key.strip_prefix(&format!("{item}|")).context("runtime variant belongs to another item")?.split('|').collect::<Vec<_>>();
        ensure!(fields.len() == 13, "runtime variant layout mismatch");
        let event = fields[0].parse::<i32>()?;
        let mut selected = BTreeMap::new();
        for (k, v) in
            ["cats.wake", "cats.gf", "cats.bf", "cats.orgasms", "cats.friend", "cats.trigger", "cats.awake", "cats.seen"].into_iter().zip(&fields[1..9])
        {
            selected.insert(k.into(), (*v).into());
        }
        selected.insert("cats.change".into(), fields[10].into());
        selected.insert("cats.action_history".into(), fields[11].into());
        selected.insert("cats.action_part".into(), fields[12].into());
        let mut ctx = self.context(model, &selected)?;
        ctx.equipped = if fields[9].is_empty() { Vec::new() } else { fields[9].split(',').map(str::parse).collect::<std::result::Result<_, _>>()? };
        ensure!(ctx.equipped.len() <= 32, "too many CG equipment selections");
        Ok((event, ctx, fields[8] == "1"))
    }
    fn legal(&self, model: &Model, row: &super::game_tables::Row, ctx: &rules::Context, seen: bool) -> Result<bool> {
        if !wildcard(row.get("cg編號"), &model.label) || !wildcard(row.get("好感值"), self.catalog.friendliness(ctx.friendliness)?) {
            return Ok(false);
        }
        for (key, n) in [("清醒度", ctx.wake), ("女f", ctx.gf), ("男f", ctx.bf)] {
            let range = row.get(key);
            if !range.is_empty() && range != "all" && !Range::parse(range)?.matches(n as f32) {
                return Ok(false);
            }
        }
        let trigger = row.get("部位道具編號");
        if !trigger.is_empty() && !trigger.split(',').any(|s| s == ctx.trigger.to_string()) {
            return Ok(false);
        }
        if row.get("觸發時間") == "睡眠" && ctx.awake || row.get("觸發時間") == "清醒" && !ctx.awake {
            return Ok(false);
        }
        Ok(match row.get("重複方式") {
            "" | "NONE" => true,
            "ONE_DURING_NIGHT" | "ONE_DURING_GAME" | "ONE_BEFORE_ORGASM" => !seen,
            "ONE_AFTER_ORGASM" => ctx.orgasms > 0 && !seen,
            other => bail!("unverified repeat condition {other}"),
        })
    }
    fn controls<'a>(&self, model: &'a Model, ctx: &rules::Context) -> Result<Vec<ControlChoice<'a>>> {
        let rules = model.graph.datasets.values().find(|r| r.roots.contains(&model.definition.component)).context("CG rules missing")?;
        let initial = flow::initial(model, rules, ctx)?;
        ensure!(model.definition.controls.len() < 4096, "too many CG control components");
        let mut out = Vec::new();
        for (i, id) in model.definition.controls.iter().enumerate() {
            let control = model.graph.controls.get(id).context("declared CG control missing")?;
            if !control.enabled || !model.graph.active(control.go, model.definition.go, &initial.own)? {
                continue;
            }
            for (side, actions) in [&control.left, &control.right].into_iter().enumerate() {
                if actions.is_empty() {
                    continue;
                }
                let name = &model.graph.nodes.get(&control.go).context("control GameObject missing")?.name;
                let button = if side == 0 { tr!("左键", "Left") } else { tr!("右键", "Right") };
                out.push((-2 - i32::try_from(i * 2 + side)?, format!("{name} · {button}"), actions.as_slice(), *id));
            }
        }
        Ok(out)
    }
    fn control_label(&self, actions: &[rules::Action]) -> Result<Option<String>> {
        let Some(action) = actions.iter().find(|a| a.kind == 10) else { return Ok(None) };
        let table = self.catalog.tables.get("ActionTrigger")?;
        let row = table.rows.iter().find(|row| row.get("互動部位").replace(' ', "") == action.arg.replace(' ', "")).context("action trigger ID missing")?;
        let label = row.get("對話編號").to_owned();
        self.catalog.book.resolve("", &label)?;
        Ok(Some(label))
    }
    pub fn variants(&self, model: &Model, item: &str, selected: &BTreeMap<String, String>) -> Vec<(String, String)> {
        let Ok(ctx) = self.context(model, selected) else {
            return vec![(format!("{item}|invalid"), tr!("条件参数无效", "Invalid condition settings").into())];
        };
        let seen = selected.get("cats.seen").is_some_and(|s| s == "1");
        let mut out = vec![(Self::encode(item, -1, &ctx, seen), tr!("待机与数值条件", "Idle and numeric conditions").into())];
        if let Ok(controls) = self.controls(model, &ctx) {
            for (event, name, _, _) in controls {
                out.push((Self::encode(item, event, &ctx, seen), format!("{} · {name}", tr!("部件动作", "Part action"))));
            }
        }
        if let Ok(items) = self.item_controls(model, &ctx) {
            for (event, name, _, _) in items {
                out.push((Self::encode(item, event, &ctx, seen), format!("{} · {name}", tr!("道具动作", "Item action"))));
            }
        }
        match self.feedback(model, &ctx) {
            Ok(entries) => {
                for entry in entries {
                    out.push((Self::encode(item, entry.event, &ctx, seen), format!("{} · {}", tr!("动作反馈", "Action feedback"), entry.label)));
                }
            }
            Err(_) => out.push((format!("{item}|invalid-feedback"), tr!("动作反馈条件待核对", "Unverified action feedback conditions").into())),
        }
        if let Ok(table) = self.catalog.tables.get("NightEvent") {
            for (i, row) in table.rows.iter().enumerate() {
                match self.legal(model, row, &ctx, seen) {
                    Ok(true) => out.push((Self::encode(item, i as i32, &ctx, seen), format!("{} · {}", row.get("劇情編號"), i + 1))),
                    Ok(false) => {}
                    Err(_) => out.push((Self::encode(item, i as i32, &ctx, seen), trf!("{} · 条件待核对", "{} · Unverified condition", row.get("劇情編號")))),
                }
            }
        }
        out
    }
    fn numeric_choices(&self, model: &Model, field: i64, default: i32, column: &str) -> Vec<(String, String)> {
        let mut values = BTreeSet::from([0, 100, default]);
        let mut add = |range: &Range| {
            let points = match *range {
                Range::Between(a, b) => vec![a, b],
                Range::Ge(n) | Range::Le(n) | Range::Gt(n) | Range::Lt(n) | Range::Eq(n) => vec![n],
            };
            for n in points {
                for value in [(n.floor() as i32).saturating_sub(1), n.floor() as i32, n.ceil() as i32, (n.ceil() as i32).saturating_add(1)] {
                    if (0..=100).contains(&value) {
                        values.insert(value);
                    }
                }
            }
        };
        for rules in model.graph.datasets.values().filter(|r| r.roots.contains(&model.definition.component)) {
            for rule in rules.values.iter().filter(|r| r.field == field) {
                add(&rule.range);
            }
        }
        if let Ok(table) = self.catalog.tables.get("NightEvent") {
            for row in &table.rows {
                if wildcard(row.get("cg編號"), &model.label)
                    && let Ok(range) = Range::parse(row.get(column))
                {
                    add(&range);
                }
            }
        }
        values.remove(&default);
        std::iter::once(default).chain(values).map(|n| (n.to_string(), n.to_string())).collect()
    }
    pub fn facets(&self, model: &Model, selected: &BTreeMap<String, String>) -> Vec<Facet> {
        let numbers = |max: i32| (0..=max).map(|n| (n.to_string(), n.to_string())).collect::<Vec<_>>();
        let bools = || vec![("1".into(), tr!("是", "Yes").into()), ("0".into(), tr!("否", "No").into())];
        let mut out = vec![
            ("cats.wake".into(), tr!("清醒度", "Wakefulness").into(), self.numeric_choices(model, 0, 100, "清醒度")),
            ("cats.gf".into(), tr!("女 F", "Female F").into(), self.numeric_choices(model, 1, 10, "女f")),
            ("cats.bf".into(), tr!("男 F", "Male F").into(), self.numeric_choices(model, 2, 0, "男f")),
            ("cats.orgasms".into(), tr!("高潮次数", "Climax count").into(), numbers(10)),
            (
                "cats.friend".into(),
                tr!("好感度", "Affection").into(),
                [350, 0, 149, 150, 249, 250, 349, 9999].into_iter().map(|n| (n.to_string(), n.to_string())).collect(),
            ),
            (
                "cats.change".into(),
                tr!("本次女 F 变化", "Current F change").into(),
                events::CHANGES
                    .iter()
                    .enumerate()
                    .map(|(i, n)| (i.to_string(), if n.is_empty() { tr!("无变化", "No change").into() } else { (*n).into() }))
                    .collect(),
            ),
            ("cats.awake".into(), tr!("已经醒来", "Already awake").into(), bools()),
            (
                "cats.seen".into(),
                tr!("该事件已有触发记录", "Event repeat history present").into(),
                vec![("0".into(), tr!("否", "No").into()), ("1".into(), tr!("是", "Yes").into())],
            ),
        ];
        if let Some(rules) = model.graph.datasets.values().find(|r| r.roots.contains(&model.definition.component)) {
            let mut triggers = BTreeSet::from([0]);
            triggers.extend(rules.parts.keys().copied());
            triggers.extend(Self::action_parts(model).iter().filter_map(|s| s.parse::<i64>().ok()));
            let mut action_parts = vec![(String::new(), tr!("无", "None").into())];
            action_parts.extend(Self::action_parts(model).into_iter().map(|p| (p.clone(), p)));
            out.push(("cats.action_part".into(), tr!("反馈动作部位", "Feedback action part").into(), action_parts));
            out.push((
                "cats.trigger".into(),
                tr!("触发部位编号", "Trigger part ID").into(),
                triggers.into_iter().map(|n| (n.to_string(), format!("{n} {}", rules.parts.get(&n).map_or("", String::as_str)))).collect(),
            ));
            let parts = rules.parts.values().cloned().collect::<BTreeSet<_>>();
            for part in parts {
                let mut options = vec![("0".into(), tr!("无", "None").into())];
                options.extend(rules.parts.iter().filter(|(_, p)| **p == part).map(|(id, _)| (id.to_string(), id.to_string())));
                out.push((format!("cats.equip.{part}"), part, options));
            }
        }
        let effective = out
            .iter()
            .filter_map(|(key, _, choices)| {
                let first = choices.first()?;
                let value = selected.get(key).filter(|v| choices.iter().any(|(k, _)| k == *v)).unwrap_or(&first.0);
                Some((key.clone(), value.clone()))
            })
            .collect();
        if let Ok(ctx) = self.context(model, &effective) {
            let choices = self
                .histories(model, &ctx)
                .unwrap_or_else(|_| vec![("invalid-history".into(), tr!("首次剧情条件待核对", "Unverified first scene conditions").into())]);
            out.push(("cats.action_history".into(), tr!("首次剧情记录", "First scene history").into(), choices));
        }
        out
    }
    pub fn open(&self, model: Arc<Model>, item: &str, key: &str) -> Result<scene::Scene> {
        let (event, ctx, seen) = self.decode(&model, item, key)?;
        let rules = model.graph.datasets.values().find(|r| r.roots.contains(&model.definition.component)).context("CG dataset rules missing")?.clone();
        let mut used = BTreeSet::new();
        for id in &ctx.equipped {
            let part = rules.parts.get(id).context("equipment ID is not declared for this model")?;
            ensure!(used.insert(part), "two CG items occupy the same part");
        }
        let mut actions = Vec::new();
        let (label, operations, origin) = if event <= -events::SUCCESS_BASE {
            let entry = self.feedback(&model, &ctx)?.into_iter().find(|e| e.event == event).context("action feedback no longer matches the game conditions")?;
            (Some(entry.label), String::new(), entry.origin)
        } else if event <= -events::ITEM_BASE {
            let (_, _, declared, id) =
                self.item_controls(&model, &ctx)?.into_iter().find(|(e, _, _, _)| *e == event).context("item action selection missing")?;
            actions = declared.to_vec();
            (self.control_label(&actions)?, String::new(), format!("{} / ItemWidget#{id}", model.origin))
        } else if event < -1 {
            let (_, _, declared, id) = self.controls(&model, &ctx)?.into_iter().find(|(e, _, _, _)| *e == event).context("control selection missing")?;
            actions = declared.to_vec();
            (self.control_label(&actions)?, String::new(), format!("{} / CgControlpart#{id}", model.origin))
        } else if event == -1 {
            (None, String::new(), model.origin.clone())
        } else {
            let table = self.catalog.tables.get("NightEvent")?;
            let row = table.rows.get(usize::try_from(event)?).context("night event index missing")?;
            ensure!(self.legal(&model, row, &ctx, seen)?, "night event does not match selected game conditions");
            let label = row.get("劇情編號").to_owned();
            self.catalog.book.resolve("", &label)?;
            (Some(label), row.get("操作").into(), format!("{} / row {}", table.origin, event + 1))
        };
        Ok(scene::Scene {
            size: super::SIZE,
            fps: 60,
            source: Arc::new(Player {
                model,
                rules,
                ctx,
                label,
                operations,
                actions,
                origin,
                catalog: self.catalog.clone(),
                raw: self.raw.clone(),
                cache: self.cache.clone(),
            }),
        })
    }
    pub fn configured(&self, key: &str) -> bool {
        self.catalog.textures.values().chain(self.catalog.characters.values()).any(|g| g.error.is_none() && g.key == key)
    }
    pub fn info(&self, model: &Model, item: &str, key: &str) -> Result<String> {
        let (event, ctx, seen) = self.decode(model, item, key)?;
        let label = if event <= -events::SUCCESS_BASE {
            let entry = self.feedback(model, &ctx)?.into_iter().find(|e| e.event == event).context("action feedback condition mismatch")?;
            format!("{} / {}", entry.label, entry.origin)
        } else if event <= -events::ITEM_BASE {
            let (_, name, _, id) = self.item_controls(model, &ctx)?.into_iter().find(|(e, _, _, _)| *e == event).context("item action selection missing")?;
            format!("{name} / ItemWidget#{id}")
        } else if event < -1 {
            let (_, name, _, id) = self.controls(model, &ctx)?.into_iter().find(|(e, _, _, _)| *e == event).context("control selection missing")?;
            format!("{name} / CgControlpart#{id}")
        } else if event == -1 {
            tr!("待机与数值条件", "Idle and numeric conditions").into()
        } else {
            let table = self.catalog.tables.get("NightEvent")?;
            let row = table.rows.get(event as usize).context("event index missing")?;
            ensure!(self.legal(model, row, &ctx, seen)?, "event condition mismatch");
            format!("{} / {} / row {}", row.get("劇情編號"), table.origin, event + 1)
        };
        Ok(format!("{label} · {}", model.origin))
    }
}
struct Player {
    model: Arc<Model>,
    rules: rules::Rules,
    ctx: rules::Context,
    label: Option<String>,
    operations: String,
    actions: Vec<rules::Action>,
    origin: String,
    catalog: Arc<Catalog>,
    raw: Arc<UnityGallery>,
    cache: Arc<Mutex<Cache>>,
}
impl Source for Player {
    fn sample(&self, request: Request, task: &Task) -> Result<scene::Sample> {
        flow::sample(
            &self.catalog,
            &self.model,
            &self.rules,
            flow::Program { ctx: self.ctx.clone(), label: self.label.as_deref(), operations: &self.operations, actions: &self.actions },
            &request,
            task,
        )
        .with_context(|| self.origin.clone())
    }
    fn texture(&self, key: &str, task: &Task) -> Result<Texture> {
        task.check()?;
        if let Some(color) = key.strip_prefix("cats:solid:") {
            let c = color.split(':').map(str::parse::<u8>).collect::<std::result::Result<Vec<_>, _>>()?;
            ensure!(c.len() == 3, "invalid solid scene color");
            return Ok(Texture {
                frame: Frame { width: 1, height: 1, channels: 4, pixels: vec![c[0], c[1], c[2], 255], delay_ms: 0 },
                sampling: Sampling::default(),
            });
        }
        let draw = super::raster::Draw {
            key: key.into(),
            name: String::new(),
            matrix: [1., 0., 0., 1., 0., 0.],
            color: [1.; 4],
            blend: super::raster::Blend::Over,
            base: [1.; 4],
            extra: [0.; 4],
        };
        let images = load_images(&self.raw, &self.cache, &[draw], task)?;
        let frame = images.get(key).context("runtime texture unavailable")?;
        Ok(Texture { frame: (**frame).clone(), sampling: Sampling::default() })
    }
}

#[cfg(test)]
mod tests;
