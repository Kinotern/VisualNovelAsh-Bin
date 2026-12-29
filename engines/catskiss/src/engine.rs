use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{
    Task,
    engine::{Engine, Game, MenuEntry, Shelf, Support},
};
use vnab_unity_browser::{Adapter, bundle::CryptoProfile, game::UnityGame};
pub struct CatsKissEngine;
register_engine!(CatsKissEngine);
pub(crate) const PROFILES: [CryptoProfile; 0] = [];
pub(crate) fn resource_dir(root: &Path) -> Option<(&'static str, PathBuf)> {
    let data =
        if root.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case("CatKiss_Data")) { root.to_path_buf() } else { root.join("CatKiss_Data") };
    (data.join("globalgamemanagers").is_file() && data.join("StreamingAssets/CatKissDialogue/Windows/Windows").is_file()).then_some(("Cat’sKiss 貓研社", data))
}
pub(crate) static ADAPTER: Adapter = Adapter {
    engine: &CatsKissEngine,
    resource_dir,
    gallery_paths,
    classify,
    crypto: &PROFILES,
    compiled_text: None,
    gallery: crate::gallery::create,
    include_textures: true,
};
fn gallery_paths(root: &Path, task: &Task) -> Result<Vec<PathBuf>> {
    let (_, dir) = resource_dir(root).context("Cat’sKiss 资源目录不存在")?;
    let mut out = vnab_unity_browser::scan_files(&dir, &PROFILES, task)?;
    out.retain(|p| vnab_unity_browser::game::is_serialized(p) || p.to_string_lossy().replace('\\', "/").contains("/texture/"));
    Ok(out)
}
pub(crate) fn classify(_title: &str, dir: &Path, path: &Path, _name: &str, class_id: i32) -> (Shelf, String) {
    let rel = path.strip_prefix(dir).unwrap_or(path).to_string_lossy().replace('\\', "/").to_ascii_lowercase();
    if rel.contains("/texture/bg/") {
        (Shelf::Other, "backgrounds".into())
    } else if rel.contains("/texture/cg/") || rel.contains("/texture/event/") {
        (Shelf::Cg, "CG".into())
    } else if rel.contains("/texture/character/") || rel.contains("/texture/stand/") {
        (Shelf::Sprite, "characters".into())
    } else if rel.contains("/texture/thumbnail/") {
        (Shelf::Other, "thumbnails".into())
    } else {
        (Shelf::Other, format!("{} · {}", vnab_unity::class_id::label(class_id), path.file_name().unwrap_or_default().to_string_lossy()))
    }
}
pub(crate) fn game(root: &Path) -> UnityGame {
    UnityGame::new(root, &ADAPTER)
}
impl Engine for CatsKissEngine {
    fn id(&self) -> &'static str {
        "catskiss"
    }
    fn name(&self) -> &'static str {
        "Cat’sKiss · Unity"
    }
    fn description(&self) -> String {
        "Cat’sKiss · Unity 资源查看器".into()
    }
    fn layout_evidence(&self, root: &Path) -> Result<Option<String>> {
        Ok(resource_dir(root).map(|(title, _)| format!("{title} · Unity")))
    }
    fn local_layout_evidence(&self, root: &Path) -> Result<Option<String>> {
        self.layout_evidence(root)
    }
    fn supersedes(&self) -> Option<&'static str> {
        Some("unity")
    }
    fn subdirs(&self) -> &'static [&'static str] {
        &["catkiss_data"]
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        anyhow::ensure!(resource_dir(root).is_some(), "目录与 {} 适配器不匹配", self.name());
        Ok(Arc::new(game(root)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["UnityFS", "SerializedFile"],
            image: vec!["Texture2D", "Sprite"],
            audio: vec!["AudioClip PCM16/Vorbis"],
            video: vec!["VideoClip", "StreamingAssets"],
            script: vec!["TextAsset"],
        }
    }
    fn run(&self, _args: &[String], _task: &Task) -> Result<()> {
        Ok(())
    }
    fn help(&self) -> String {
        String::new()
    }
    fn menu(&self) -> Vec<MenuEntry> {
        vec![]
    }
}

#[cfg(test)]
mod identity_tests {
    use super::*;
    #[test]
    fn recognizes_only_its_own_game_layouts() -> Result<()> {
        let base = std::env::temp_dir().join(format!("vnab-unity-identity-{}-{}", ADAPTER.engine.id(), std::process::id()));
        let cases = [
            (
                "ddlcplus",
                "Doki Doki Literature Club Plus_Data/globalgamemanagers",
                "Doki Doki Literature Club Plus_Data/StreamingAssets/AssetBundles/Windows/Windows.cy",
            ),
            ("catskiss", "CatKiss_Data/globalgamemanagers", "CatKiss_Data/StreamingAssets/CatKissDialogue/Windows/Windows"),
            (
                "nvlunity",
                "TinySnow_Data/StreamingAssets/StandaloneWindows/TinySnow/textures.nvldata",
                "TinySnow_Data/StreamingAssets/StandaloneWindows/TinySnow/scripts.nvldata",
            ),
            ("renpy", "renpy/script.py", "renpy/loader.py"),
        ];
        for (id, a, b) in cases {
            let root = base.join(id);
            for file in [a, b] {
                let path = root.join(file);
                std::fs::create_dir_all(path.parent().unwrap())?;
                std::fs::write(path, [])?;
            }
            if id == "nvlunity" {
                std::fs::write(root.join("TinySnow_Data/StreamingAssets/StandaloneWindows/TinySnow/audios.nvldata"), [])?;
            }
            let matches = id == ADAPTER.engine.id();
            assert_eq!(ADAPTER.engine.layout_evidence(&root)?.is_some(), matches, "{id}");
            let opened = ADAPTER.engine.open(&root);
            assert_eq!(opened.is_ok(), matches, "{id}");
            if let Ok(game) = opened {
                assert_eq!(game.engine().id(), id);
                assert_eq!(game.engine().name(), ADAPTER.engine.name());
            }
        }
        anyhow::ensure!(base.starts_with(std::env::temp_dir()) && base.file_name().unwrap().to_string_lossy().starts_with("vnab-unity-identity-"));
        std::fs::remove_dir_all(base)?;
        Ok(())
    }
}
