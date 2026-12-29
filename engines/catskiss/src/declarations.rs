//! Character groups declared by Utage. A pattern selects one complete image, not a stack.
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};
use vnab_core::{
    Task,
    engine::{Game, Shelf},
};
use vnab_unity as unity;
use vnab_unity_browser::{game::UnityGame, tables::Grid};

#[derive(Default)]
pub struct Characters {
    images: BTreeMap<String, BTreeSet<String>>,
    custom: BTreeSet<String>,
    roles: BTreeMap<String, BTreeSet<String>>,
}
fn key(path: &str) -> String {
    let leaf = path.rsplit(['/', '\\']).next().unwrap_or(path);
    Path::new(leaf).file_stem().unwrap_or_default().to_string_lossy().to_lowercase()
}
fn family(name: &str) -> String {
    let prefix = name.chars().take_while(|c| c.is_ascii_alphabetic()).count();
    let digits = name[prefix..].chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 {
        return name.to_owned();
    }
    // Cat’sKiss's numbered CG/AC series uses two-digit scene IDs; later digits are variants.
    name[..prefix + digits.min(2)].to_uppercase()
}
impl Characters {
    pub fn read(game: &UnityGame, task: &Task) -> Result<Self> {
        let (_, dir) = (game.adapter.resource_dir)(game.root()).context("Cat’sKiss resources missing")?;
        let path = dir.join("StreamingAssets/CatKissDialogue/Windows/catkissdialogue.scenarios.asset");
        let mut out = Self::default();
        if !path.is_file() {
            return Ok(out);
        }
        let bundle = vnab_unity_browser::bundle::Bundle::open(&path, &[])?;
        for (node, info) in bundle.nodes.iter().enumerate() {
            task.check()?;
            if info.name.ends_with(".resS") || info.name.ends_with(".resource") {
                continue;
            }
            let parsed = game.parsed(&path, node)?;
            for object in &parsed.ser.objects {
                let Some(ty) = parsed.ser.type_of(object).filter(|t| t.class_id == 114) else { continue };
                let Some(tree) = &ty.node else { continue };
                let value = unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, object)?)?;
                if let Some(grids) = vnab_unity_browser::tables::grids(&value) {
                    for grid in grids.iter().filter(|g| g.name.ends_with(":Character") || g.name.ends_with(":Texture")) {
                        out.absorb(grid);
                    }
                }
            }
        }
        Ok(out)
    }
    fn absorb(&mut self, grid: &Grid) {
        let Some(header) = grid.rows.first() else { return };
        let col = |name: &str| header.iter().position(|v| v == name);
        if grid.name.ends_with(":Texture") {
            if let (Some(file), Some(kind)) = (col("FileName"), col("Type")) {
                for row in grid.rows.iter().skip(1) {
                    if let (Some(file), Some(kind)) = (row.get(file), row.get(kind))
                        && !file.is_empty()
                    {
                        self.roles.entry(file.rsplit(['/', '\\']).next().unwrap_or(file).to_lowercase()).or_default().insert(kind.clone());
                    }
                }
            }
            return;
        }
        let identity = col("NameText");
        let (Some(character), Some(file)) = (col("CharacterName"), col("FileName")) else { return };
        let file_type = col("FileType");
        for row in grid.rows.iter().skip(1) {
            let (Some(character), Some(file)) = (row.get(character), row.get(file)) else { continue };
            if file_type.and_then(|i| row.get(i)).is_some_and(|v| v.eq_ignore_ascii_case("Custom")) {
                if !file.is_empty() {
                    self.custom.insert(key(file));
                }
                continue;
            }
            if character.is_empty() || file.is_empty() {
                continue;
            }
            let ext = Path::new(file).extension().unwrap_or_default().to_string_lossy();
            if !["png", "jpg", "jpeg"].iter().any(|v| ext.eq_ignore_ascii_case(v)) {
                continue;
            }
            let speaker = identity
                .and_then(|i| row.get(i))
                .and_then(|v| v.strip_prefix("Character"))
                .is_some_and(|v| !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()));
            if speaker {
                self.images.entry(key(file)).or_default().insert(character.clone());
            } else {
                let kind = match character.as_str() {
                    "Mobile" => "UI",
                    "CG02S" | "AC10" => "Event",
                    "catplay" => "Minigame",
                    "black" => "Effect",
                    _ => "Overlay",
                };
                self.roles.entry(file.rsplit(['/', '\\']).next().unwrap_or(file).to_lowercase()).or_default().insert(kind.into());
            }
        }
    }
    pub fn custom_source(&self, path: &Path) -> bool {
        path.extension().is_some_and(|v| v.eq_ignore_ascii_case("asset")) && self.custom.contains(&key(&path.to_string_lossy()))
    }
    pub fn classify(&self, path: &str) -> Option<(Shelf, String)> {
        let stem = key(path);
        if [1, 2, 4, 5].iter().any(|n| ["cat", "hum"].iter().any(|kind| [1, 2].iter().any(|i| stem == format!("game{n:02}{kind}{i}")))) {
            return Some((Shelf::Other, "minigame_illustrations".into()));
        }

        if let Some(group) = self.group(path) {
            return Some((Shelf::Sprite, group));
        }
        let leaf = path.rsplit(['/', '\\']).next()?.to_lowercase();
        let roles = if let Some(roles) = self.roles.get(&leaf) {
            roles.clone()
        } else {
            let normalized = path.replace('\\', "/").to_lowercase();
            self.roles
                .iter()
                .filter(|(file, _)| key(file) == key(path))
                .flat_map(|(_, roles)| roles.iter())
                .filter(|role| match role.as_str() {
                    "Event" => normalized.contains("/cg/") || normalized.contains("/event/"),
                    "Bg" => normalized.contains("/bg/"),
                    _ => normalized.contains("/character/"),
                })
                .cloned()
                .collect::<BTreeSet<_>>()
        };
        if roles.len() != 1 {
            return None;
        }
        let role = roles.first()?.as_str();
        Some(match role {
            "Bg" => (Shelf::Other, "backgrounds".into()),
            "Event" => {
                let name = key(path);
                if ["crdit_1", "crdit_2", "crdit_3"].contains(&name.as_str()) {
                    (Shelf::Other, "credits".into())
                } else if ["gameover", "guide1", "guide2", "guide3", "guide4", "guide5"].contains(&name.as_str()) {
                    (Shelf::Other, "ui".into())
                } else {
                    (Shelf::Cg, format!("cg/{}", family(&name)))
                }
            }
            "Minigame" => (Shelf::Other, "minigame_illustrations".into()),
            "UI" => (Shelf::Other, "ui".into()),
            "Effect" => (Shelf::Other, "effects".into()),
            "Overlay" => (Shelf::Other, "scene_overlays".into()),
            _ => return None,
        })
    }
    pub fn group(&self, path: &str) -> Option<String> {
        let names = self.images.get(&key(path))?;
        (names.len() == 1).then(|| format!("characters/{}", names.first().map_or("", String::as_str)))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn groups_only_unique_declared_images_and_excludes_custom_prefabs() {
        let row = |v: &[&str]| v.iter().map(|v| (*v).to_owned()).collect();
        let mut chars = Characters::default();
        chars.absorb(&Grid {
            name: "Game:Character".into(),
            rows: vec![
                row(&["CharacterName", "FileName", "FileType", "NameText"]),
                row(&["Suzu", "face1.png", "", "Character1"]),
                row(&["Other", "face2.png", "", "Character2"]),
                row(&["Suzu", "face2.png", "", "Character1"]),
                row(&["Spine", "model.prefab", "Custom"]),
                row(&["Debug", "ignored.png", "Custom"]),
            ],
        });
        assert_eq!(chars.group("sprites/character/FACE1"), Some("characters/Suzu".into()));
        assert_eq!(chars.group("face2.png"), None);
        assert_eq!(chars.group("model.prefab"), None);
        assert_eq!(chars.group("ignored.png"), None);
        assert!(chars.custom_source(Path::new("model.asset")));
        assert!(!chars.custom_source(Path::new("different.asset")));
    }
}

#[cfg(test)]
mod classification_regressions {
    use super::*;
    #[test]
    fn display_slots_do_not_define_the_gallery_shelf() {
        let row = |v: &[&str]| v.iter().map(|v| (*v).to_owned()).collect();
        let mut c = Characters::default();
        c.absorb(&Grid {
            name: "Game:Character".into(),
            rows: vec![
                row(&["CharacterName", "NameText", "FileName"]),
                row(&["Suzu", "Character1", "S11111.png"]),
                row(&["Mobile", "Mobile", "Mobile00.png"]),
                row(&["black", "black", "black.png"]),
                row(&["AC10", "AC10A", "AC10A.png"]),
            ],
        });
        c.absorb(&Grid {
            name: "Game:Texture".into(),
            rows: vec![row(&["Type", "FileName"]), row(&["Event", "AC10A.jpg"]), row(&["Event", "crdit_1.jpg"]), row(&["Bg", "BG01A.jpg"])],
        });
        assert_eq!(c.classify("sprites/character/S11111").map(|v| v.0), Some(Shelf::Sprite));
        assert_eq!(c.classify("texture/character/Mobile00.png"), Some((Shelf::Other, "ui".into())));
        assert_eq!(c.classify("texture/character/black.png"), Some((Shelf::Other, "effects".into())));
        assert_eq!(c.classify("texture/character/AC10A.png"), Some((Shelf::Cg, "cg/AC10".into())));
        assert_eq!(c.classify("texture/event/AC10A.jpg"), Some((Shelf::Cg, "cg/AC10".into())));
        assert_eq!(c.classify("sprites/cg/AC10A").map(|v| v.0), Some(Shelf::Cg));
        assert_eq!(c.classify("texture/event/crdit_1.jpg").map(|v| v.0), Some(Shelf::Other));
        assert_eq!(c.classify("texture/bg/BG01A.jpg"), Some((Shelf::Other, "backgrounds".into())));
        assert_eq!(c.classify("sprites/cg/unverified_piece"), None);
        assert_eq!(c.classify("sprites/character/Game01cat1"), Some((Shelf::Other, "minigame_illustrations".into())));
    }
}
