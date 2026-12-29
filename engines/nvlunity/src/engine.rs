use anyhow::{Context, Result};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};
use vnab_core::{
    Task,
    engine::{Engine, Game, MenuEntry, Shelf, Support},
};
use vnab_unity_browser::{Adapter, game::UnityGame};
pub struct NvlUnityEngine;
register_engine!(NvlUnityEngine);
pub(crate) use crate::crypto::PROFILES;
const GAMES: [(&str, &str); 3] = [
    ("Tiny Snow", "TinySnow_Data/StreamingAssets/StandaloneWindows/TinySnow"),
    ("Epiphyllum in Love", "Epiphyllum_Data/StreamingAssets/StandaloneWindows/Epiphyllum"),
    ("Dream Ending", "DreamEnding_Data/StreamingAssets/StandaloneWindows/DreamEnding"),
];

pub(crate) fn resource_dir(root: &Path) -> Option<(&'static str, PathBuf)> {
    GAMES.iter().find_map(|(title, relative)| {
        let dir = root.join(relative);
        (dir.join("textures.nvldata").is_file() && dir.join("scripts.nvldata").is_file() && dir.join("audios.nvldata").is_file()).then_some((*title, dir))
    })
}

pub(crate) static ADAPTER: Adapter = Adapter {
    engine: &NvlUnityEngine,
    resource_dir,
    gallery_paths,
    classify,
    crypto: &PROFILES,
    compiled_text: Some(crate::script::reader_lines),
    gallery: vnab_unity_browser::gallery::create,
    include_textures: false,
};
fn gallery_paths(root: &Path, _task: &Task) -> Result<Vec<PathBuf>> {
    let (_, dir) = resource_dir(root).context("NVLUnity 资源目录不存在")?;
    let mut out = vec![dir.join("textures.nvldata")];
    let patch = dir.join("patch.nvldata");
    if patch.is_file() {
        out.push(patch)
    }
    Ok(out)
}
#[allow(unused_variables)]
fn classify(title: &str, dir: &Path, path: &Path, name: &str, class_id: i32) -> (Shelf, String) {
    crate::classify::classify(title, name)
}
pub(crate) fn game(root: &Path) -> UnityGame {
    UnityGame::new(root, &ADAPTER)
}
impl Engine for NvlUnityEngine {
    fn id(&self) -> &'static str {
        "nvlunity"
    }
    fn name(&self) -> &'static str {
        "NVLUnity"
    }
    fn description(&self) -> String {
        "NVLUnity 资源查看器".into()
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
        &["tinysnow_data", "epiphyllum_data", "dreamending_data"]
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        anyhow::ensure!(resource_dir(root).is_some(), "目录与 {} 适配器不匹配", self.name());
        Ok(Arc::new(game(root)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["NVLUnity XOR", "UnityFS", "SerializedFile"],
            image: vec!["Texture2D", "Sprite"],
            audio: vec!["AudioClip PCM16/Vorbis"],
            video: vec!["VideoClip", "StreamingAssets"],
            script: vec!["NVLMaker compiled AST", "TextAsset"],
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

#[cfg(test)]
mod installation_tests {
    use super::*;
    use vnab_core::browse::EngineSettings;
    #[test]
    #[ignore = "requires local NVLUnity installations"]
    fn nvlunity_installation_galleries() -> Result<()> {
        let common = PathBuf::from(std::env::var("VNAB_STEAM_COMMON")?);
        for title in ["Tiny Snow", "Epiphyllum in Love", "Dream Ending"] {
            let root = common.join(title);
            let game = ADAPTER.engine.open(&root)?;
            assert_eq!(game.engine().id(), "nvlunity");
            let task = Task::silent();
            let gallery = game.gallery(&EngineSettings::default(), &task)?.context("gallery missing")?;
            let item = gallery.index().into_iter().flat_map(|g| g.items).next().context("gallery empty")?;
            let (key, _) = gallery.variants(&item.key).into_iter().next().context("no variants")?;
            let frames = gallery.render(&item.key, &key, &task)?;
            anyhow::ensure!(!frames.is_empty());
            for f in frames {
                f.check()?
            }
            println!("NVLUnity actual gallery verified: {title}");
        }
        Ok(())
    }
}
