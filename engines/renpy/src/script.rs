use crate::pickle::{self, Graph, Id, Value};
use anyhow::{Context, Result, ensure};
use std::collections::HashSet;
use vnab_core::Task;

pub fn graph(bytes: &[u8], task: &Task) -> Result<Graph> {
    let payload = if bytes.starts_with(b"RENPY RPC2") {
        let mut found = None;
        for pos in (10..10 + 12 * 64).step_by(12) {
            let row = bytes.get(pos..pos + 12).context("truncated RPYC slot table")?;
            let u = |n| u32::from_le_bytes([row[n], row[n + 1], row[n + 2], row[n + 3]]) as usize;
            let (slot, offset, len) = (u(0), u(4), u(8));
            if slot == 0 {
                break;
            }
            if slot == 1 {
                ensure!(offset >= pos + 24, "RPYC slot overlaps header");
                found = Some(bytes.get(offset..offset.checked_add(len).context("RPYC overflow")?).context("RPYC slot outside file")?);
            }
        }
        found.context("RPYC AST slot 1 missing")?
    } else {
        bytes
    };
    pickle::parse(&crate::archive::inflate(payload)?, task)
}
fn quoted(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_default()
}
pub fn decompile(bytes: &[u8], task: &Task) -> Result<Vec<String>> {
    let g = graph(bytes, task)?;
    let root = g.seq(g.root).get(1).copied().context("RPYC root is not (metadata, statements)")?;
    let mut w = Writer { g: &g, lines: vec!["# Ren’Py 静态脚本视图 / static script view".into()], seen: HashSet::new(), task };
    w.block(root, 0)?;
    Ok(w.lines)
}
struct Writer<'a> {
    g: &'a Graph,
    lines: Vec<String>,
    seen: HashSet<Id>,
    task: &'a Task,
}
impl Writer<'_> {
    fn emit(&mut self, depth: usize, s: impl AsRef<str>) {
        self.lines.push(format!("{}{}", "    ".repeat(depth), s.as_ref()));
    }
    fn brief(&self, id: Id, depth: usize) -> String {
        if depth > 5 {
            return "…".into();
        }
        match &self.g.values[id] {
            Value::None => "None".into(),
            Value::Bool(v) => if *v { "True" } else { "False" }.into(),
            Value::Int(v) => v.to_string(),
            Value::Float(v) => v.to_string(),
            Value::Str(s) => quoted(s),
            Value::Bytes(b) => format!("<{} bytes>", b.len()),
            Value::Global(s) => s.clone(),
            Value::Seq(v) => format!("({})", v.iter().take(20).map(|v| self.brief(*v, depth + 1)).collect::<Vec<_>>().join(", ")),
            Value::Dict(v) => format!(
                "{{{}}}",
                v.iter().take(20).map(|(k, v)| format!("{}: {}", self.brief(*k, depth + 1), self.brief(*v, depth + 1))).collect::<Vec<_>>().join(", ")
            ),
            Value::Object { .. } => self.g.source(id).map(str::to_owned).unwrap_or_else(|| self.g.class(id).into()),
        }
    }
    fn imspec(&self, id: Id) -> String {
        let p = self.g.seq(id);
        let mut words = p.first().map(|v| self.g.seq(*v).iter().filter_map(|v| self.g.string(*v)).collect::<Vec<_>>().join(" ")).unwrap_or_default();
        let (at, layer) = if p.len() >= 6 {
            if let Some(expr) = self.g.source(p[1]) {
                words = format!("expression {expr}");
            }
            if let Some(tag) = self.g.string(p[2]) {
                words.push_str(&format!(" as {tag}"));
            }
            (3, 4)
        } else {
            (1, 2)
        };
        if let Some(list) = p.get(at) {
            let list = self.g.seq(*list).iter().filter_map(|v| self.g.source(*v)).collect::<Vec<_>>().join(", ");
            if !list.is_empty() {
                words.push_str(&format!(" at {list}"));
            }
        }
        if let Some(layer) = p.get(layer).and_then(|v| self.g.string(*v)) {
            words.push_str(&format!(" onlayer {layer}"));
        }
        if let Some(order) = p.get(5).and_then(|v| self.g.source(*v)) {
            words.push_str(&format!(" zorder {order}"));
        }
        if let Some(behind) = p.get(6) {
            let behind = self.g.seq(*behind).iter().filter_map(|v| self.g.string(*v)).collect::<Vec<_>>().join(", ");
            if !behind.is_empty() {
                words.push_str(&format!(" behind {behind}"));
            }
        }
        words
    }
    fn block(&mut self, id: Id, depth: usize) -> Result<()> {
        ensure!(depth < 128, "RenPy AST nesting limit");
        for &node in self.g.seq(id) {
            self.node(node, depth)?;
        }
        Ok(())
    }
    fn node(&mut self, id: Id, d: usize) -> Result<()> {
        self.task.check()?;
        if !self.seen.insert(id) {
            return Ok(());
        }
        let class = self.g.class(id).rsplit('.').next().unwrap_or_default();
        let f = |key| self.g.field(id, key);
        let g = self.g;
        let t = |key| g.field(id, key).and_then(|v| g.source(v)).unwrap_or_default().to_owned();
        match class {
            "Say" => self.emit(d, format!("{} {}", t("who"), quoted(&t("what"))).trim()),
            "Label" => {
                self.emit(d, format!("label {}:", t("name")));
                if let Some(v) = f("block") {
                    self.block(v, d + 1)?;
                }
            }
            "Init" => {
                self.emit(d, format!("init {}:", f("priority").and_then(|v| self.g.integer(v)).unwrap_or(0)));
                if let Some(v) = f("block") {
                    self.block(v, d + 1)?;
                }
            }
            "Define" | "Default" => {
                let store = t("store");
                let prefix = if store.is_empty() || store == "store" { String::new() } else { format!("{}.", store.trim_start_matches("store.")) };
                self.emit(d, format!("{} {prefix}{} = {}", class.to_lowercase(), t("varname"), t("code")));
            }
            "Python" | "EarlyPython" => {
                self.emit(d, if class == "EarlyPython" { "python early:" } else { "python:" });
                for l in t("code").lines() {
                    self.emit(d + 1, l);
                }
            }
            "Image" => {
                let name = f("imgname").map(|v| self.g.seq(v).iter().filter_map(|n| self.g.string(*n)).collect::<Vec<_>>().join(" ")).unwrap_or_default();
                if let Some(expr) = crate::displayable::image_expression(self.g, id) {
                    self.emit(d, format!("image {name} = {expr}"));
                } else if f("atl").is_some_and(|v| !matches!(self.g.values[v], Value::None)) {
                    self.emit(d, format!("image {name}:"));
                    self.structure(f("atl").unwrap_or(id), d + 1, 0)?;
                } else {
                    self.emit(d, format!("image {name} = {}", t("code")));
                }
            }
            "Scene" | "Show" | "Hide" => {
                let im = f("imspec").map(|v| self.imspec(v)).unwrap_or_default();
                self.emit(d, format!("{} {im}", class.to_lowercase()));
            }
            "Jump" | "Call" => self.emit(
                d,
                format!(
                    "{} {}{}",
                    class.to_lowercase(),
                    if f("expression").is_some_and(|v| matches!(self.g.values[v], Value::Bool(true))) { "expression " } else { "" },
                    t("target")
                ),
            ),
            "Return" => self.emit(d, format!("return {}", t("expression"))),
            "With" => self.emit(d, format!("with {}", t("expr"))),
            "Pass" => self.emit(d, "pass"),
            "If" => {
                if let Some(v) = f("entries") {
                    for (i, &entry) in self.g.seq(v).iter().enumerate() {
                        let p = self.g.seq(entry);
                        if let [cond, block] = p {
                            self.emit(d, format!("{} {}:", if i == 0 { "if" } else { "elif" }, self.g.source(*cond).unwrap_or("True")));
                            self.block(*block, d + 1)?;
                        }
                    }
                }
            }
            "While" => {
                self.emit(d, format!("while {}:", t("condition")));
                if let Some(v) = f("block") {
                    self.block(v, d + 1)?;
                }
            }
            "Menu" => {
                self.emit(d, "menu:");
                if let Some(v) = f("items") {
                    for &entry in self.g.seq(v) {
                        let p = self.g.seq(entry);
                        if let [label, cond, block] = p {
                            self.emit(d + 1, format!("{} if {}:", quoted(self.g.string(*label).unwrap_or_default()), self.g.source(*cond).unwrap_or("True")));
                            self.block(*block, d + 2)?;
                        }
                    }
                }
            }
            "Translate" | "TranslateBlock" | "TranslateEarlyBlock" => {
                self.emit(d, format!("translate {} {}:", t("language"), t("identifier")));
                if let Some(v) = f("block") {
                    self.block(v, d + 1)?;
                }
            }
            "TranslateString" => {
                self.emit(d, format!("old {}", quoted(&t("old"))));
                self.emit(d, format!("new {}", quoted(&t("new"))));
            }
            "UserStatement" => self.emit(d, t("line")),
            "Screen" | "Transform" => {
                self.emit(d, format!("# {class} (结构视图 / structure)"));
                self.structure(id, d + 1, 0)?;
            }
            _ => {
                self.emit(d, format!("# {class} (结构视图 / structure)"));
                self.structure(id, d + 1, 0)?;
            }
        }
        Ok(())
    }
    fn structure(&mut self, id: Id, d: usize, n: usize) -> Result<()> {
        ensure!(d < 128, "RenPy structure depth limit");
        if n > 12 {
            self.emit(d, "# …");
            return Ok(());
        }
        let Some(state) = self.g.state(id) else {
            self.emit(d, format!("# {}", self.brief(id, 0)));
            return Ok(());
        };
        let pairs = self.g.pairs(state).iter().chain(self.g.seq(state).iter().flat_map(|v| self.g.pairs(*v)));
        for &(k, v) in pairs {
            self.task.check()?;
            let key = self.g.string(k).unwrap_or("?");
            if matches!(key, "next" | "filename" | "linenumber" | "col_offset" | "name_serial" | "name_version" | "bytecode" | "compiled") {
                continue;
            }
            self.emit(d, format!("# {key}: {}", self.brief(v, 0)));
            if matches!(key, "block" | "children" | "statements") {
                self.block(v, d + 1)?;
            } else if !self.g.class(v).is_empty() && self.seen.insert(v) {
                self.structure(v, d + 1, n + 1)?;
            }
        }
        Ok(())
    }
}
