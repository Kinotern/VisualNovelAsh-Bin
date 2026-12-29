//! Cat’sKiss classification follows ResourceManager/AssetBundle object pointers.
use anyhow::{Context, Result};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::Arc,
};
use vnab_core::{
    Task,
    engine::{Gallery, Game, Shelf},
};
use vnab_unity as unity;
use vnab_unity_browser::{
    containers,
    gallery::UnityGallery,
    game::{Parsed, UnityGame},
};

type Key = (String, usize, i64);
fn source_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

fn role(path: &str) -> Option<(Shelf, String)> {
    let path = format!("/{}", path.replace('\\', "/").to_lowercase().trim_matches('/'));
    for prefix in ["/sprites/", "/texture/"] {
        if let Some((_, tail)) = path.split_once(prefix) {
            let kind = tail.split('/').next()?;
            return match kind {
                "character" | "stand" => Some((Shelf::Sprite, "characters".into())),
                "cg" | "event" => Some((Shelf::Cg, "CG".into())),
                "bg" => Some((Shelf::Other, "backgrounds".into())),
                "thumbnail" => Some((Shelf::Other, "thumbnails".into())),
                "ui" => Some((Shelf::Other, "ui".into())),
                _ => None,
            };
        }
    }
    None
}

fn semantic_role(declarations: &crate::declarations::Characters, path: &str) -> Option<(Shelf, String)> {
    let hint = role(path)?;
    if hint.1 == "thumbnails" {
        return Some(hint);
    }
    if let Some(exact) = declarations.classify(path) {
        return Some(exact);
    }
    Some(match hint.0 {
        Shelf::Cg => (Shelf::Other, "cg_unverified".into()),
        Shelf::Sprite => (Shelf::Other, "character_unverified".into()),
        _ => hint,
    })
}

#[derive(Default)]
struct Names {
    paths: BTreeMap<Key, BTreeSet<String>>,
}
impl Names {
    fn absorb(&mut self, parsed: &Arc<Parsed>, node: usize, task: &Task) -> Result<()> {
        for entry in containers::entries(parsed)? {
            task.check()?;
            if entry.path_id == 0 || role(&entry.path).is_none() {
                continue;
            }
            let pointer = unity::Value::Obj(vec![("m_FileID".into(), unity::Value::Int(entry.file_id)), ("m_PathID".into(), unity::Value::Int(entry.path_id))]);
            let external = parsed.external(&pointer)?;
            let (target, target_node) = external.as_ref().map_or((parsed, node), |(p, n)| (p, *n));
            let object =
                target.ser.objects.iter().find(|o| o.path_id == entry.path_id).with_context(|| format!("logical resource target missing: {}", entry.path))?;
            if !target.ser.type_of(object).is_some_and(|t| matches!(t.class_id, unity::class_id::TEXTURE2D | unity::class_id::SPRITE)) {
                continue;
            }
            self.paths.entry((source_key(&target.path), target_node, entry.path_id)).or_default().insert(entry.path);
        }
        Ok(())
    }
    fn classify(&self, parsed: &Parsed, node: usize, index: usize, characters: &crate::declarations::Characters) -> Option<(Shelf, String)> {
        let id = parsed.ser.objects.get(index)?.path_id;
        let paths = self.paths.get(&(source_key(&parsed.path), node, id))?;
        let mut found = None;
        for path in paths {
            let next = semantic_role(characters, path)?;

            if found.as_ref().is_some_and(|v| v != &next) {
                return None;
            }
            found = Some(next);
        }
        found
    }
}

pub(crate) fn create(game: &UnityGame, task: &Task) -> Result<Arc<dyn Gallery>> {
    Ok(Arc::new(crate::cg::CatsGallery::build(game, build(game, task)?, task)?))
}

pub(crate) fn build(game: &UnityGame, task: &Task) -> Result<UnityGallery> {
    let (title, dir) = (game.adapter.resource_dir)(game.root()).context("Cat’sKiss resources missing")?;
    let paths = (game.adapter.gallery_paths)(game.root(), task)?;
    let mut names = Names::default();
    let characters = crate::declarations::Characters::read(game, task)?;
    // ResourceManager lives in globalgamemanagers and may point to resources.assets.
    for path in paths.iter().filter(|p| vnab_unity_browser::game::is_serialized(p)) {
        task.check()?;
        names.absorb(&game.parsed(path, 0)?, 0, task)?;
    }
    let mut visited = BTreeSet::new();
    let gallery = UnityGallery::build_classified(game, task, |parsed, node, index, name, class_id| {
        if visited.insert((source_key(&parsed.path), node)) {
            names.absorb(parsed, node, task)?;
        }
        if characters.custom_source(&parsed.path) {
            return Ok((Shelf::Other, "skeleton_atlases".into()));
        }
        Ok(names.classify(parsed, node, index, &characters).unwrap_or_else(|| {
            semantic_role(&characters, &parsed.path.to_string_lossy()).unwrap_or_else(|| super::engine::classify(title, &dir, &parsed.path, name, class_id))
        }))
    })?;
    Ok(gallery)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roles_follow_declared_directories_not_similar_filenames() {
        assert_eq!(role("sprites/cg/cg01"), Some((Shelf::Cg, "CG".into())));
        assert_eq!(role("Assets/CatKissDialogue/Resources/CatKissDialogue/Texture/Character/CG02S.png"), Some((Shelf::Sprite, "characters".into())));
        assert_eq!(role("sprites/bg/cat/a_cat"), Some((Shelf::Other, "backgrounds".into())));
        assert_eq!(role("texture/thumbnail/cg01"), Some((Shelf::Other, "thumbnails".into())));
        assert_eq!(role("ui/cg01_button"), None);
    }
}
