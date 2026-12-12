use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};

pub struct NvlUnityEngine;
register_engine!(NvlUnityEngine);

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

impl Engine for NvlUnityEngine {
    fn id(&self) -> &'static str {
        "nvlunity"
    }
    fn name(&self) -> &'static str {
        "NVLUnity"
    }
    fn description(&self) -> String {
        tr!("NVLUnity 加密 UnityFS 与 Unity 资源查看器", "NVLUnity encrypted UnityFS and Unity asset viewer").into()
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        Ok(GAMES.iter().find_map(|(title, relative)| {
            let data = dir.join(relative);
            (data.join("audios.nvldata").is_file() && data.join("scripts.nvldata").is_file() && data.join("textures.nvldata").is_file())
                .then(|| format!("{title} · NVLUnity"))
        }))
    }
    fn subdirs(&self) -> &'static [&'static str] {
        &["tinysnow_data", "epiphyllum_data", "dreamending_data"]
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(crate::game::NvlUnityGame::new(root)))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["NVLUnity XOR", "UnityFS v6 LZ4/LZ4HC", "SerializedFile"],
            image: vec!["Texture2D RGB/RGBA/BC1/BC3/BC7", "Sprite"],
            audio: vec!["AudioClip (supported embedded codecs)"],
            video: vec!["StreamingAssets MP4", "VideoClip (supported embedded codecs)"],
            script: vec!["TextAsset", "Unity type tree"],
        }
    }
    fn run(&self, _args: &[String], _task: &Task) -> Result<()> {
        Ok(())
    }
    fn help(&self) -> String {
        String::new()
    }
    fn menu(&self) -> Vec<MenuEntry> {
        Vec::new()
    }
}
