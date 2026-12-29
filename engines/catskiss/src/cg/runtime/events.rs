//! Action feedback is filtered by the native categories, not inferred filenames.
use super::*;
pub(super) const SUCCESS_BASE: i32 = 100_000;
pub(super) const ITEM_BASE: i32 = 10_000;
struct ItemBinding<'a> {
    widget: i64,
    id: i64,
    name: &'a str,
    actions: &'a [rules::Action],
}
pub(super) const CHANGES: [&str; 5] = ["", "大增加", "增加", "大減少", "減少"];
type MatchedRows<'a> = Vec<(usize, &'a crate::cg::game_tables::Row)>;
pub(super) struct Feedback {
    pub event: i32,
    pub label: String,
    pub origin: String,
}
impl Runtime {
    fn item_bindings(model: &Model) -> Vec<ItemBinding<'_>> {
        let mut out = Vec::new();
        for (widget_id, widget) in &model.graph.item_widgets {
            let Some(controller) = model.graph.item_controllers.get(&widget.controller) else {
                continue;
            };
            let Some(rules) = model.graph.datasets.get(&controller.dataset).filter(|r| r.roots.contains(&model.definition.component)) else {
                continue;
            };
            if !controller.widgets.contains(widget_id) {
                continue;
            }
            for (id, actions) in &widget.events {
                if rules.items.get(&widget.name).is_some_and(|ids| ids.contains(id)) {
                    out.push(ItemBinding { widget: *widget_id, id: *id, name: &widget.name, actions });
                }
            }
        }
        out
    }
    pub(super) fn item_controls<'a>(&self, model: &'a Model, ctx: &rules::Context) -> Result<Vec<ControlChoice<'a>>> {
        let mut out = Vec::new();
        for (n, binding) in Self::item_bindings(model).into_iter().enumerate() {
            let event = -ITEM_BASE - i32::try_from(n)?;
            ensure!(event > -SUCCESS_BASE, "too many CG item controls");
            if ctx.equipped.contains(&binding.id) {
                out.push((event, format!("{} · {}", binding.name, binding.id), binding.actions, binding.widget));
            }
        }
        Ok(out)
    }
    pub(super) fn action_parts(model: &Model) -> BTreeSet<String> {
        let mut parts = model
            .definition
            .controls
            .iter()
            .filter_map(|id| model.graph.controls.get(id))
            .flat_map(|c| c.left.iter().chain(&c.right))
            .filter(|a| a.kind == 10)
            .map(|a| a.arg.replace(' ', ""))
            .collect::<BTreeSet<_>>();
        for binding in Self::item_bindings(model) {
            parts.extend(binding.actions.iter().filter(|a| a.kind == 10).map(|a| a.arg.replace(' ', "")));
        }
        parts
    }
    fn feedback_rows(&self, model: &Model, ctx: &rules::Context) -> Result<MatchedRows<'_>> {
        if !Self::action_parts(model).contains(&ctx.action_part) {
            return Ok(Vec::new());
        }
        let mut wake = None;
        for (name, key) in [("熟睡", "清醒度：熟睡　範圍"), ("睡眠", "清醒度：睡眠　範圍"), ("清醒", "清醒度：清醒")] {
            if Range::parse(self.catalog.tables.base(key)?)?.matches(ctx.wake as f32) {
                wake = Some(name);
                break;
            }
        }
        let wake = wake.context("wakefulness category missing")?;
        let friend = self.catalog.friendliness(ctx.friendliness)?;
        let change = CHANGES.get(usize::from(ctx.gf_change)).context("unknown F change category")?;
        let table = self.catalog.tables.get("ActionSuccess")?;
        let part = &ctx.action_part;
        let rows = table
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                wildcard(row.get("互動部位"), part)
                    && wildcard(row.get("清醒度"), wake)
                    && wildcard(row.get("好感度"), friend)
                    && (row.get("女f變化") == "all" || row.get("女f變化").split(',').any(|n| n == *change))
            })
            .collect::<Vec<_>>();
        Ok(rows)
    }
    pub(super) fn histories(&self, model: &Model, ctx: &rules::Context) -> Result<Vec<(String, String)>> {
        let mut ids = Vec::new();
        let mut seen = BTreeSet::new();
        for (_, row) in self.feedback_rows(model, ctx)? {
            let id = row.get("首次觸發編號");
            if !id.is_empty() && seen.insert(id.to_owned()) {
                ids.push(id.to_owned());
            }
        }
        ensure!(ids.len() <= 8, "too many overlapping first scene histories");
        let mut out = Vec::new();
        for mask in 0..1usize << ids.len() {
            let chosen = ids.iter().enumerate().filter(|(i, _)| mask & (1 << i) != 0).collect::<Vec<_>>();
            let key = chosen.iter().map(|(_, s)| (*s).clone()).collect::<Vec<_>>().join(",");
            let label = if mask == 0 {
                tr!("均未发生", "None occurred").into()
            } else if chosen.len() == ids.len() {
                tr!("均已发生", "All occurred").into()
            } else {
                let numbers = chosen.iter().map(|(i, _)| (i + 1).to_string()).collect::<Vec<_>>().join("、");
                trf!("已发生第 {numbers} 段", "Occurred: {numbers}")
            };
            out.push((key, label));
        }
        Ok(out)
    }
    pub(super) fn feedback(&self, model: &Model, ctx: &rules::Context) -> Result<Vec<Feedback>> {
        let rows = self.feedback_rows(model, ctx)?.into_iter().filter(|(_, r)| !ctx.action_history.contains(r.get("首次觸發編號"))).collect::<Vec<_>>();
        let first = rows.iter().find(|(_, row)| !row.get("首次觸發編號").is_empty()).map(|(i, _)| *i);
        let table = self.catalog.tables.get("ActionSuccess")?;
        let mut out = Vec::new();
        for (i, row) in rows {
            let first_label = row.get("首次觸發編號");
            if first.is_some_and(|selected| selected != i) {
                continue;
            }
            let label = if first.is_some() { first_label } else { row.get("對話編號") };
            self.catalog.book.resolve("", label)?;
            out.push(Feedback { event: -SUCCESS_BASE - i32::try_from(i)?, label: label.into(), origin: format!("{} / row {}", table.origin, i + 1) });
        }
        Ok(out)
    }
}
