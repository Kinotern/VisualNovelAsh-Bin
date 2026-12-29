use super::super::{book::Book, expr, game_tables::Tables};
use anyhow::{Context, Result, ensure};
use std::{collections::BTreeMap, path::Path};
use vnab_core::Task;
use vnab_unity_browser::{gallery::UnityGallery, game::UnityGame};
#[derive(Clone, Debug)]
pub(super) struct Graphic {
    pub key: String,
    pub matrix: [f32; 6],
    pub origin: String,
    pub error: Option<String>,
}
impl Graphic {
    pub fn check(&self) -> Result<()> {
        if let Some(e) = &self.error {
            anyhow::bail!("{e}");
        }
        ensure!(!self.key.is_empty(), "{} has no texture", self.origin);
        Ok(())
    }
}
pub(super) struct Catalog {
    pub book: Book,
    pub tables: Tables,
    pub textures: BTreeMap<String, Graphic>,
    pub characters: BTreeMap<(String, String), Graphic>,
}
fn stem(s: &str) -> String {
    Path::new(s.rsplit(['/', '\\']).next().unwrap_or(s)).file_stem().unwrap_or_default().to_string_lossy().to_lowercase()
}
fn args(s: &str) -> Result<BTreeMap<String, f32>> {
    let mut out = BTreeMap::new();
    for p in s.split_whitespace() {
        let (k, v) = p.split_once('=').context("graphic vector needs key=value")?;
        let n = v.parse::<f32>()?;
        ensure!(n.is_finite(), "invalid graphic coordinate");
        out.insert(k.to_owned(), n);
    }
    Ok(out)
}
pub(super) fn parameters(s: &str) -> Result<BTreeMap<String, f32>> {
    args(s)
}
impl Catalog {
    pub fn read(game: &UnityGame, raw: &UnityGallery, task: &Task) -> Result<Self> {
        let book = Book::read(game, task)?;
        let tables = Tables::read(raw, task)?;
        let mut out = Self { book, tables, textures: BTreeMap::new(), characters: BTreeMap::new() };
        let mut assets: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        for (k, r) in &raw.records {
            if r.class_id != 28 {
                continue;
            }
            let src = &raw.sources[r.source];
            let path = src.parsed.path.to_string_lossy().replace('\\', "/").to_lowercase();
            let Some((_, tail)) = path.split_once("/texture/") else { continue };
            let kind = tail.split('/').next().unwrap_or("");
            assets.entry((kind.into(), stem(&path))).or_default().push(k.clone());
        }
        for grid in &out.book.settings {
            if !grid.name.ends_with(":Texture") && !grid.name.ends_with(":Character") {
                continue;
            }
            let Some(header) = grid.rows.first() else { continue };
            let col = |name: &str| header.iter().position(|s| s == name);
            let is_character = grid.name.ends_with(":Character");
            for (row_index, row) in grid.rows.iter().enumerate().skip(1) {
                task.check()?;
                let cell = |name: &str| col(name).and_then(|i| row.get(i)).map_or("", String::as_str);
                let file = cell("FileName");
                if file.is_empty() {
                    continue;
                }
                let label = cell(if is_character { "Pattern" } else { "Label" });
                if label.is_empty() {
                    continue;
                }
                let category = if is_character {
                    "character"
                } else {
                    match cell("Type") {
                        "Bg" => "bg",
                        "Event" => "event",
                        other => other,
                    }
                };
                let origin = format!("{} / row {} / {file}", grid.name, row_index + 1);
                let result = (|| -> Result<Graphic> {
                    ensure!(cell("FileType") != "Custom", "custom prefab has a separate runtime");
                    ensure!(cell("Conditional").is_empty(), "conditional graphic needs an explicit evaluation context");
                    let found = assets.get(&(category.into(), stem(file))).with_context(|| format!("graphic {file} has no matching bundle"))?;
                    ensure!(found.len() == 1, "graphic {file} has ambiguous texture objects");
                    let key = found[0].clone();
                    let value = raw.value(&raw.records[&key])?;
                    let width = value.get("m_Width").and_then(vnab_unity::Value::as_i64).context("graphic width missing")? as f32;
                    let height = value.get("m_Height").and_then(vnab_unity::Value::as_i64).context("graphic height missing")? as f32;
                    ensure!(width > 0. && height > 0., "invalid graphic size");
                    let parse = |name: &str, default: f32| -> Result<f32> {
                        if cell(name).is_empty() {
                            Ok(default)
                        } else {
                            let v = cell(name).parse::<f32>()?;
                            ensure!(v.is_finite(), "nonfinite graphic setting");
                            Ok(v)
                        }
                    };
                    let scale = if cell("Scale").contains('=') {
                        let p = args(cell("Scale"))?;
                        [*p.get("x").unwrap_or(&1.), *p.get("y").unwrap_or(&1.)]
                    } else {
                        let s = parse("Scale", 1.)?;
                        [s, s]
                    };
                    let pivot = if cell("Pivot").is_empty() {
                        [0.5, 0.5]
                    } else {
                        let p = args(cell("Pivot"))?;
                        [*p.get("x").unwrap_or(&0.5), *p.get("y").unwrap_or(&0.5)]
                    };
                    Ok(Graphic {
                        key,
                        matrix: [
                            scale[0],
                            0.,
                            0.,
                            scale[1],
                            960. + parse("X", 0.)? - pivot[0] * width * scale[0],
                            540. - parse("Y", 0.)? - (1. - pivot[1]) * height * scale[1],
                        ],
                        origin: origin.clone(),
                        error: None,
                    })
                })();
                let graphic =
                    result.unwrap_or_else(|e| Graphic { key: String::new(), matrix: [0.; 6], origin: origin.clone(), error: Some(format!("{origin}: {e:#}")) });
                if is_character {
                    let k = (cell("CharacterName").into(), label.into());
                    ensure!(out.characters.insert(k, graphic).is_none(), "duplicate character pattern {label}");
                } else {
                    ensure!(out.textures.insert(label.into(), graphic).is_none(), "duplicate texture label {label}");
                }
            }
        }
        Ok(out)
    }
    pub fn texture(&self, label: &str) -> Result<&Graphic> {
        let g = self.textures.get(label).with_context(|| format!("texture label {label} is not declared"))?;
        g.check()?;
        Ok(g)
    }
    pub fn character(&self, name: &str, pattern: &str) -> Result<&Graphic> {
        let g = self.characters.get(&(name.into(), pattern.into())).with_context(|| format!("character {name}/{pattern} is not declared"))?;
        g.check()?;
        Ok(g)
    }
    pub fn friendliness(&self, n: i32) -> Result<&'static str> {
        for (name, key) in [("低", "低好感範圍"), ("中", "中好感範圍"), ("高", "高好感範圍")] {
            if super::super::rules::Range::parse(self.tables.base(key)?)?.matches(n as f32) {
                return Ok(name);
            }
        }
        anyhow::bail!("friendliness value outside game ranges")
    }
    pub fn variables(&self, friendliness: i32) -> expr::Vars {
        let mut vars = self.book.defaults.clone();
        vars.insert("friendliness".into(), expr::Scalar::Number(friendliness.into()));
        vars.insert("language".into(), expr::Scalar::Text(if vnab_core::i18n::zh() { "ChineseSimplified" } else { "English" }.into()));
        vars
    }
}
