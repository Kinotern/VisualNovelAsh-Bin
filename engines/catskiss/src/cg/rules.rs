//! Visual events and the exact range syntax used by the game's RangeChecker.
use super::{Model, odin::Entry};
use anyhow::{Context as _, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Range {
    Between(f32, f32),
    Ge(f32),
    Le(f32),
    Gt(f32),
    Lt(f32),
    Eq(f32),
}
impl Range {
    pub fn parse(s: &str) -> Result<Self> {
        let s = s.trim();
        let number = |s: &str| -> Result<f32> {
            let n = s.trim().parse::<f32>()?;
            ensure!(n.is_finite(), "nonfinite game condition");
            Ok(n)
        };
        if let Some((a, b)) = s.split_once('~') {
            let (a, b) = (number(a)?, number(b)?);
            ensure!(a <= b, "reversed game range");
            return Ok(Self::Between(a, b));
        }
        for prefix in [">=", "<=", ">", "<"] {
            if let Some(t) = s.strip_prefix(prefix) {
                let n = number(t)?;
                return Ok(match prefix {
                    ">=" => Self::Ge(n),
                    "<=" => Self::Le(n),
                    ">" => Self::Gt(n),
                    _ => Self::Lt(n),
                });
            }
        }
        Ok(Self::Eq(number(s)?))
    }
    pub fn matches(&self, n: f32) -> bool {
        match *self {
            Self::Between(a, b) => n >= a && n <= b,
            Self::Ge(x) => n >= x,
            Self::Le(x) => n <= x,
            Self::Gt(x) => n > x,
            Self::Lt(x) => n < x,
            Self::Eq(x) => n == x,
        }
    }
}
#[derive(Clone, Debug)]
pub(super) struct Action {
    pub kind: i64,
    pub arg: String,
}
#[derive(Clone, Debug)]
pub(super) struct ValueRule {
    pub field: i64,
    pub range: Range,
    pub action: Action,
    pub once: bool,
    pub end_loop: bool,
}
#[derive(Clone, Debug, Default)]
pub(super) struct Rules {
    pub roots: Vec<i64>,
    pub values: Vec<ValueRule>,
    pub parts: BTreeMap<i64, String>,
    pub items: BTreeMap<String, Vec<i64>>,
}
impl Rules {
    pub fn parse(nodes: &[Entry]) -> Result<Self> {
        let get = |n: &str| nodes.iter().find(|v| v.name == n).with_context(|| format!("CgDataSet Odin field {n} missing"));
        let mut out = Self::default();
        for row in get("IDtoPart")?.array()? {
            out.parts.insert(row.field("$k")?.int()?, row.field("$v")?.text()?.into());
        }
        for row in get("itemIDs")?.array()? {
            out.items.insert(row.field("$k")?.text()?.into(), row.field("$v")?.array()?.iter().map(Entry::int).collect::<Result<_>>()?);
        }
        for row in get("cgDataSetValueEvents")?.array()? {
            out.values.push(ValueRule {
                field: row.field("valueType")?.int()?,
                range: Range::parse(row.field("valueCondiction")?.text()?)?,
                action: Action { kind: row.field("valueEvent")?.int()?, arg: row.field("valueEventArg")?.text()?.into() },
                once: row.field("isOneTimeTrigger")?.boolean()?,
                end_loop: row.field("isEndLoopTrigger")?.boolean()?,
            });
        }
        Ok(out)
    }
    pub fn apply_values(&self, m: &Model, ctx: &Context, state: &mut State) -> Result<()> {
        for (i, rule) in self.values.iter().enumerate() {
            if rule.once && state.once.contains(&i) {
                continue;
            }
            let value = match rule.field {
                0 => ctx.wake,
                1 => ctx.gf,
                2 => ctx.bf,
                4 => ctx.orgasms,
                3 => continue,
                _ => bail!("unknown CG numeric condition {}", rule.field),
            };
            if !rule.range.matches(value as f32) {
                continue;
            }
            if rule.end_loop {
                state.deferred.push(rule.action.clone());
            } else {
                state.apply(m, &rule.action)?;
            }
            if rule.once {
                state.once.insert(i);
            }
        }
        Ok(())
    }
}
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Context {
    pub wake: i32,
    pub gf: i32,
    pub bf: i32,
    pub orgasms: i32,
    pub friendliness: i32,
    pub trigger: i64,
    pub awake: bool,
    pub equipped: Vec<i64>,
    pub gf_change: u8,
    pub action_history: BTreeSet<String>,
    pub action_part: String,
}
impl Default for Context {
    fn default() -> Self {
        Self {
            wake: 100,
            gf: 10,
            bf: 0,
            orgasms: 0,
            friendliness: 350,
            trigger: 0,
            awake: true,
            equipped: Vec::new(),
            gf_change: 0,
            action_history: BTreeSet::new(),
            action_part: String::new(),
        }
    }
}
#[derive(Clone, Debug, Default)]
pub(super) struct State {
    pub own: BTreeMap<i64, bool>,
    pub once: BTreeSet<usize>,
    pub busy: BTreeSet<i64>,
    pub deferred: Vec<Action>,
}
impl State {
    pub fn apply(&mut self, m: &Model, a: &Action) -> Result<()> {
        if a.kind == 11 {
            let name = a.arg.trim();
            if let Some((selected, _)) = m.faces.iter().find(|(_, n)| n == name) {
                for (id, _) in &m.faces {
                    self.own.insert(*id, id == selected);
                }
            }
            return Ok(());
        }
        let child = match a.kind {
            1 | 2 => 0,
            3 | 4 => 1,
            0 | 5..=10 => return Ok(()),
            _ => bail!("unknown CG action {}", a.kind),
        };
        let root = m.graph.children(m.definition.go)?.get(child).copied().context("CG logic/display subtree missing")?;
        for go in m.graph.descendants(root)? {
            if m.graph.nodes[&go].name == a.arg {
                self.own.insert(go, matches!(a.kind, 1 | 3));
            }
        }
        Ok(())
    }
    pub fn equip(&mut self, m: &Model, rules: &Rules, id: i64) -> Result<()> {
        let part = rules.parts.get(&id).context("unknown CG item/part ID")?;
        for (other, other_part) in &rules.parts {
            if other_part == part {
                self.busy.remove(other);
                self.apply(m, &Action { kind: 4, arg: other.to_string() })?;
            }
        }
        self.busy.insert(id);
        self.apply(m, &Action { kind: 3, arg: id.to_string() })
    }
    pub fn end_loop(&mut self, m: &Model) -> Result<()> {
        for action in std::mem::take(&mut self.deferred) {
            self.apply(m, &action)?;
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn range_boundaries_are_not_default_true() {
        for (s, n, yes) in [("0~100", 100., true), (">49", 49., false), (">49", 50., true), ("<99", 99., false), ("100", 99., false), ("<=2", 2., true)] {
            assert_eq!(Range::parse(s).unwrap().matches(n), yes);
        }
        assert!(Range::parse("unknown").is_err());
        assert!(Range::parse("NaN").is_err());
    }
}
