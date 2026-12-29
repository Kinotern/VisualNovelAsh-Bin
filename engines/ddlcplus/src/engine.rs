use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{
    Task,
    engine::{Engine, Gallery, Game, MenuEntry, Shelf, Support},
};
use vnab_unity_browser::{Adapter, bundle::CryptoProfile, game::UnityGame};
pub struct DdlcPlusEngine;
register_engine!(DdlcPlusEngine);
pub(crate) const PROFILES: [CryptoProfile; 1] = [CryptoProfile { name: "DDLC Plus", header: None, key: [0x28; 12] }];
pub(crate) fn resource_dir(root: &Path) -> Option<(&'static str, PathBuf)> {
    let folder = "Doki Doki Literature Club Plus_Data";
    let data = if root.file_name().is_some_and(|n| n == folder) { root.to_path_buf() } else { root.join(folder) };
    (data.join("globalgamemanagers").is_file() && data.join("StreamingAssets/AssetBundles/Windows/Windows.cy").is_file()).then_some(("DDLC Plus", data))
}
pub(crate) static ADAPTER: Adapter = Adapter {
    engine: &DdlcPlusEngine,
    resource_dir,
    gallery_paths,
    classify,
    crypto: &PROFILES,
    compiled_text: None,
    gallery: create_gallery,
    include_textures: true,
};
fn gallery_paths(root: &Path, task: &Task) -> Result<Vec<PathBuf>> {
    let (_, dir) = resource_dir(root).context("DDLC Plus 资源目录不存在")?;
    let mut out = vnab_unity_browser::scan_files(&dir, &PROFILES, task)?;
    out.retain(|p| vnab_unity_browser::game::is_serialized(p) || p.extension().is_some_and(|e| e == "cy"));
    Ok(out)
}
#[allow(unused_variables)]
fn classify(title: &str, dir: &Path, path: &Path, name: &str, class_id: i32) -> (Shelf, String) {
    let bundle = path.file_stem().unwrap_or_default().to_string_lossy().to_ascii_lowercase();
    if bundle == "bg" {
        (Shelf::Other, "backgrounds".into())
    } else if ["cg", "plus_cg", "n_cg2", "oneeye2_base", "y_kill"].contains(&bundle.as_str()) {
        (Shelf::Cg, bundle)
    } else if ["monika", "sayori", "natsuki", "yuri"].iter().any(|n| bundle.starts_with(n)) {
        (Shelf::Sprite, bundle)
    } else {
        (Shelf::Other, format!("{} · {bundle}", vnab_unity::class_id::label(class_id)))
    }
}
pub(crate) fn game(root: &Path) -> UnityGame {
    UnityGame::new(root, &ADAPTER)
}
impl Engine for DdlcPlusEngine {
    fn id(&self) -> &'static str {
        "ddlcplus"
    }
    fn name(&self) -> &'static str {
        "DDLC Plus · Unity"
    }
    fn description(&self) -> String {
        "DDLC Plus · Unity 资源查看器".into()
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
        &["doki doki literature club plus_data"]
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
fn create_gallery(game: &UnityGame, task: &Task) -> Result<Arc<dyn Gallery>> {
    let raw = Arc::new(vnab_unity_browser::gallery::UnityGallery::build(game, task)?);
    Ok(Arc::new(crate::composition::PlusGallery::build(game, raw, task)?))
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
