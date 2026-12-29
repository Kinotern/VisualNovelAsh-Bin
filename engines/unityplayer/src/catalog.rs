//! Classification from the game's serialized Utage grids and gallery configurations.
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, HashMap, HashSet};
use vnab_core::{Task, engine::Shelf, log::Cat};
use vnab_unity::Value;
use vnab_unity_browser::{
    game::{quick_name, text_asset_payload},
    metadata::SourceMetadata,
};

pub fn key(s: &str) -> String {
    let normalized = s.replace('\\', "/");
    let leaf = normalized.rsplit('/').next().unwrap_or(&normalized).to_ascii_lowercase();
    for extension in [".asset", ".png", ".jpg", ".jpeg", ".bmp", ".webp", ".tga", ".dds"] {
        if let Some(stem) = leaf.strip_suffix(extension) {
            return stem.to_owned();
        }
    }
    leaf
}
pub fn array(v: &Value) -> &[Value] {
    if let Value::Arr(a) = v { a } else { &[] }
}
pub fn text<'a>(v: &'a Value, name: &str) -> &'a str {
    v.get(name).and_then(Value::as_str).unwrap_or("")
}

/// Json.NET game files allow comments and trailing commas. Repair only the
/// observed adjacent string values in arrays; never edit the original asset.
fn json_text(s: &str) -> Result<(serde_json::Value, usize)> {
    let b = s.trim_start_matches('\u{feff}').as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut stack = Vec::new();
    let mut i = 0;
    let mut repairs = 0;
    let mut array_string = false;
    while i < b.len() {
        if b[i] == b'"' {
            if array_string && stack.last() == Some(&b'[') {
                out.push(b',');
                repairs += 1;
            }
            out.push(b[i]);
            i += 1;
            while i < b.len() {
                let c = b[i];
                out.push(c);
                i += 1;
                if c == b'\\' {
                    if i < b.len() {
                        out.push(b[i]);
                        i += 1;
                    }
                } else if c == b'"' {
                    break;
                }
            }
            array_string = stack.last() == Some(&b'[');
            continue;
        }
        if b[i..].starts_with(b"//") {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            out.push(b' ');
            repairs += 1;
            continue;
        }
        if b[i..].starts_with(b"/*") {
            i += 2;
            while i + 1 < b.len() && &b[i..i + 2] != b"*/" {
                i += 1;
            }
            ensure!(i + 1 < b.len(), "unterminated configuration comment");
            i += 2;
            out.push(b' ');
            repairs += 1;
            continue;
        }
        if b[i] == b',' {
            let mut next = i + 1;
            loop {
                while next < b.len() && b[next].is_ascii_whitespace() {
                    next += 1;
                }
                if b.get(next..).is_some_and(|s| s.starts_with(b"//")) {
                    while next < b.len() && b[next] != b'\n' {
                        next += 1;
                    }
                } else if b.get(next..).is_some_and(|s| s.starts_with(b"/*")) {
                    next += 2;
                    while next + 1 < b.len() && &b[next..next + 2] != b"*/" {
                        next += 1;
                    }
                    next = (next + 2).min(b.len());
                } else {
                    break;
                }
            }
            if next < b.len() && matches!(b[next], b']' | b'}') {
                i += 1;
                repairs += 1;
                array_string = false;
                continue;
            }
        }
        match b[i] {
            b'[' | b'{' => {
                stack.push(b[i]);
                array_string = false;
            }
            b']' | b'}' => {
                stack.pop();
                array_string = false;
            }
            c if !c.is_ascii_whitespace() => array_string = false,
            _ => {}
        }
        out.push(b[i]);
        i += 1;
    }
    Ok((serde_json::from_slice(&out)?, repairs))
}
#[derive(Clone, Debug)]
pub struct Graphic {
    pub file: String,
    pub actor: String,
    pub format: String,
    pub sub: String,
    pub pattern: String,
    pub tags: BTreeMap<String, String>,
}

fn placeholder_actor(actor: &str) -> bool {
    let value = actor.trim();
    value.is_empty() || matches!(value, "？？？" | "???" | "不明" | "Unknown")
}
struct Texture {
    file: String,
    kind: String,
    label: String,
    thumbnail: String,
}

#[derive(Default)]
pub struct Catalog {
    cg_alias: HashSet<String>,
    stand_alias: HashSet<String>,
    stand_parts: HashSet<String>,
    bg_alias: HashSet<String>,
    pub graphics: HashMap<String, Vec<Graphic>>,
    textures: HashMap<String, Texture>,
    pub cg_files: HashSet<String>,
    pub stand_files: HashSet<String>,
    pub bg_files: HashSet<String>,
    pub config_sources: Vec<String>,
}
impl Catalog {
    pub fn feed(&mut self, meta: &SourceMetadata, task: &Task) -> Result<()> {
        for (index, obj) in meta.ser.objects.iter().enumerate() {
            task.check()?;
            let Some(ty) = meta.ser.type_of(obj) else { continue };
            if ty.class_id == 49 {
                let prefix = meta.object_prefix(index, 512)?;
                let name = quick_name(&prefix).unwrap_or_default();
                if !matches!(name.as_str(), "cglist" | "standmode") {
                    continue;
                }
                let raw = meta.object_bytes(index, 4 * 1024 * 1024)?;
                let bytes = text_asset_payload(&raw)?;
                let content = std::str::from_utf8(&bytes)
                    .map(str::to_owned)
                    .ok()
                    .or_else(|| vnab_core::encoding::Codepage::parse("gbk").ok().and_then(|cp| vnab_core::encoding::strict(&bytes, cp)))
                    .context("configuration encoding is neither UTF-8 nor GBK")?;
                match json_text(&content) {
                    Ok((value, repairs)) => {
                        if repairs > 0 {
                            task.info(Cat::Read, format!("{name}: 按原文容错读取 {repairs} 处注释/分隔符，原文件未修改"));
                        }
                        self.json(&value);
                        self.config_sources.push(format!("{} / PathID {} / {name}", meta.path.display(), obj.path_id));
                    }
                    Err(e) => task.warn(Cat::Read, format!("{} / {name}: {e:#}", meta.path.display())),
                }
            } else if ty.class_id == 114 && ty.node.as_ref().is_some_and(|t| t.children.iter().any(|c| c.name == "settingList")) {
                let raw = meta.object_bytes(index, 8 * 1024 * 1024)?;
                let value = vnab_unity::read_object(ty.node.as_ref().context("setting tree")?, &raw)?;
                let mut used = false;
                for sheet in value.get("settingList").map(array).unwrap_or(&[]) {
                    used |= self.sheet(sheet);
                }
                if used {
                    self.config_sources.push(format!("{} / PathID {} / Utage", meta.path.display(), obj.path_id));
                }
            }
        }
        Ok(())
    }
    fn json(&mut self, value: &serde_json::Value) {
        if let Some(cgs) = value.get("cgs").and_then(|x| x.as_object()) {
            for entries in cgs.values() {
                for row in entries.as_array().into_iter().flatten() {
                    if let Some(pose) = row.get("poseName").and_then(|x| x.as_str()) {
                        self.cg_alias.insert(key(pose));
                    }
                    for label in row.get("labels").and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_str()) {
                        self.cg_alias.insert(key(label));
                    }
                }
            }
        }
        if let Some(roles) = value.get("characters").and_then(|x| x.as_object()) {
            for (name, poses) in roles {
                self.stand_alias.insert(key(name));
                for pose in poses.as_array().into_iter().flatten() {
                    for part in ["body", "eye", "mouth", "brow", "sp"] {
                        for name in pose.get(part).and_then(|x| x.as_array()).into_iter().flatten().filter_map(|x| x.as_str()).filter(|s| !s.is_empty()) {
                            self.stand_parts.insert(key(name));
                        }
                    }
                }
            }
        }
        for group in value.get("bglist").and_then(|x| x.as_array()).into_iter().flatten() {
            for name in group.as_array().into_iter().flatten().filter_map(|x| x.as_str()) {
                self.bg_alias.insert(key(name));
            }
        }
    }
    fn sheet(&mut self, sheet: &Value) -> bool {
        let name = text(sheet, "name").rsplit(':').next().unwrap_or("");
        if !matches!(name, "Character" | "Texture") {
            return false;
        }
        let rows = sheet.get("rows").map(array).unwrap_or(&[]);
        let header_index = sheet.get("headerRow").and_then(Value::as_i64).unwrap_or(0);
        let header = rows.iter().find(|r| r.get("rowIndex").and_then(Value::as_i64) == Some(header_index)).or_else(|| rows.first());
        let Some(header) = header else { return false };
        let columns: Vec<_> = header.get("strings").map(array).unwrap_or(&[]).iter().map(|x| x.as_str().unwrap_or("")).collect();
        let mut character = String::new();
        for row in rows {
            if row.get("rowIndex").and_then(Value::as_i64).unwrap_or(0) <= header_index || row.get("isCommentOut").and_then(Value::as_i64) == Some(1) {
                continue;
            }
            let cells = row.get("strings").map(array).unwrap_or(&[]);
            let cell = |column: &str| columns.iter().position(|&c| c == column).and_then(|i| cells.get(i)).and_then(Value::as_str).unwrap_or("").trim();
            let file = cell("FileName");
            if file.is_empty() {
                continue;
            }
            if name == "Texture" {
                let label = cell("Label");
                if !label.is_empty() {
                    self.textures
                        .insert(key(label), Texture { file: file.into(), kind: cell("Type").into(), label: label.into(), thumbnail: cell("Thumbnail").into() });
                }
            } else {
                let next = cell("CharacterName");
                if !next.is_empty() {
                    character = next.into();
                }
                if character.is_empty() {
                    continue;
                }
                let tags = columns
                    .iter()
                    .enumerate()
                    .filter_map(|(i, &column)| {
                        if ["CharacterName", "Pattern", "FileName", "FileType", "SubFileName", "Pivot", "X", "Y", "Scale", "Conditional", "Thumbnail"]
                            .contains(&column)
                        {
                            return None;
                        }
                        let value = cells.get(i)?.as_str()?.trim();
                        (!value.is_empty()).then(|| (column.into(), value.into()))
                    })
                    .collect();
                self.graphics.entry(key(&character)).or_default().push(Graphic {
                    file: file.into(),
                    actor: character.clone(),
                    format: cell("FileType").into(),
                    sub: cell("SubFileName").into(),
                    pattern: cell("Pattern").into(),
                    tags,
                });
            }
        }
        true
    }
    pub fn merge(&mut self, other: Self) {
        self.cg_alias.extend(other.cg_alias);
        self.stand_alias.extend(other.stand_alias);
        self.stand_parts.extend(other.stand_parts);
        self.bg_alias.extend(other.bg_alias);
        for (name, mut rows) in other.graphics {
            self.graphics.entry(name).or_default().append(&mut rows);
        }
        self.textures.extend(other.textures);
        self.config_sources.extend(other.config_sources);
    }
    pub fn finish(&mut self) {
        for (label, Texture { file, kind, .. }) in &self.textures {
            if kind.eq_ignore_ascii_case("Event") || self.cg_alias.contains(label) {
                self.cg_files.insert(key(file));
            } else if kind.eq_ignore_ascii_case("Bg") || self.bg_alias.contains(label) {
                self.bg_files.insert(key(file));
            }
        }
        for (name, graphics) in &self.graphics {
            for g in graphics {
                if self.cg_alias.contains(name) {
                    self.cg_files.insert(key(&g.file));
                } else if self.stand_alias.contains(name) {
                    self.stand_files.insert(key(&g.file));
                }
            }
        }
    }
    pub fn role(&self, file: &str, names: impl Iterator<Item = String>) -> (Shelf, String) {
        let file = key(file);
        let names: Vec<_> = names.map(|s| key(&s)).collect();
        if self.cg_files.contains(&file) || self.cg_alias.contains(&file) || names.iter().any(|n| self.cg_files.contains(n) || self.cg_alias.contains(n)) {
            return (Shelf::Cg, "事件 CG".into());
        }
        if self.stand_files.contains(&file) || names.iter().any(|n| self.stand_parts.contains(n) || self.stand_files.contains(n)) {
            return (Shelf::Sprite, "角色立绘".into());
        }
        if self.bg_files.contains(&file) || self.bg_alias.contains(&file) || names.iter().any(|n| self.bg_files.contains(n) || self.bg_alias.contains(n)) {
            return (Shelf::Other, "背景".into());
        }
        (Shelf::Other, "其他素材".into())
    }
    pub fn loose_textures(&self) -> impl Iterator<Item = (&str, &str, &str, &str)> {
        self.textures
            .values()
            .filter(|t| matches!(t.kind.as_str(), "Event" | "Bg"))
            .map(|t| (t.file.as_str(), t.kind.as_str(), t.label.as_str(), t.thumbnail.as_str()))
    }

    pub fn dicing_pose(&self, file: &str, image: &str) -> Option<&Graphic> {
        let (file, image) = (key(file), key(image));
        self.graphics
            .values()
            .flatten()
            .filter(|g| g.format == "Dicing" && key(&g.file) == file && key(&g.sub) == image)
            .min_by_key(|g| (placeholder_actor(&g.actor), g.pattern.chars().count(), g.pattern.as_str(), g.actor.as_str()))
    }

    /// Return an actor only when every Dicing declaration for a file agrees.
    /// A few builds omit the CharacterName on a late table row; the unique
    /// file-level owner still proves its classification, while the unmatched
    /// image name is kept as-is for diagnostics instead of inventing a pose.
    pub fn dicing_actor(&self, file: &str) -> Option<&str> {
        let file = key(file);
        let mut owner = None;
        for graphic in self.graphics.values().flatten().filter(|g| g.format == "Dicing" && key(&g.file) == file && !placeholder_actor(&g.actor)) {
            match owner {
                None => owner = Some(graphic.actor.as_str()),
                Some(actor) if actor == graphic.actor => {}
                Some(_) => return None,
            }
        }
        owner
    }

    pub fn patterns(&self, file: &str) -> Vec<Graphic> {
        let mut values: Vec<_> = self.graphics.values().flatten().filter(|g| key(&g.file) == key(file)).cloned().collect();
        values.sort_by(|a, b| a.pattern.cmp(&b.pattern).then(a.sub.cmp(&b.sub)));
        values
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configuration_comments_trailing_and_one_missing_array_comma_are_bounded() -> Result<()> {
        let (v, n) = json_text(r#"{"url":"http://x//y",/*note*/"a":["x" "y",],}"#)?;
        assert_eq!(v["url"], "http://x//y");
        assert_eq!(v["a"], serde_json::json!(["x", "y"]));
        assert_eq!(n, 4);
        assert!(json_text(r#"{"x" "y"}"#).is_err());
        assert_eq!(json_text("[\"x\",// trailing note\n]")?.0, serde_json::json!(["x"]));
        Ok(())
    }
    #[test]
    fn gallery_declarations_override_background_names_and_do_not_promote_ui() -> Result<()> {
        let mut c = Catalog::default();
        c.json(&serde_json::json!({"cgs":{"event":[{"poseName":"SPBG019"}]},"bglist":[["SPBG019","BG01"]]}));
        c.finish();
        assert_eq!(c.role("SPBG019", std::iter::empty()).0, Shelf::Cg);
        assert_eq!(c.role("BG01", std::iter::empty()).1, "背景");
        assert_eq!(c.role("phone", std::iter::empty()).0, Shelf::Other);
        assert_eq!(key("Folder\\BG01.JPG"), "bg01");
        assert_eq!(c.role("resources", ["BG01.JPG".to_owned()].into_iter()).1, "背景");
        Ok(())
    }
}
