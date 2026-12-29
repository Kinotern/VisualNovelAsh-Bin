use anyhow::Result;
use std::path::Path;
use std::sync::Arc;
use vnab_core::Task;
use vnab_core::engine::{Engine, Game, MenuEntry, Support};

pub struct NekoConneEngine;
register_engine!(NekoConneEngine);

impl Engine for NekoConneEngine {
    fn id(&self) -> &'static str {
        "nekocon"
    }
    fn name(&self) -> &'static str {
        "NekoConne / Unity"
    }
    fn description(&self) -> String {
        tr!("NekoConne UnityFS v8 与哈希资源缓存查看器", "NekoConne UnityFS v8 and hashed resource cache viewer").into()
    }
    fn layout_evidence(&self, dir: &Path) -> Result<Option<String>> {
        if dir.join("resources/28YjPqJGMh_8hRM42ELzOw").is_file()
            && dir.join("resources/E69yZWch_9xdcdvshi3Gdw").is_file()
            && dir.join("NekoConne_Data/data.unity3d").is_file()
        {
            Ok(Some(tr!("NekoConne 两份资源清单及 UnityFS 主包", "NekoConne resource catalogs and UnityFS data bundle").into()))
        } else {
            Ok(None)
        }
    }
    fn local_layout_evidence(&self, root: &Path) -> Result<Option<String>> {
        self.layout_evidence(root)
    }
    fn supersedes(&self) -> Option<&'static str> {
        Some("unity")
    }
    fn subdirs(&self) -> &'static [&'static str] {
        &["nekoconne_data", "resources"]
    }
    fn open(&self, root: &Path) -> Result<Arc<dyn Game>> {
        Ok(Arc::new(crate::game::NekoConneGame::open(root)?))
    }
    fn support(&self) -> Support {
        Support {
            archive: vec!["UnityFS v8", "name-only XOR resource cache"],
            image: vec!["DDS DX10 BC7", "Texture2D BC1/BC3/BC7/RGBA"],
            audio: vec!["CRI AWB/HCA (Rust, encrypted type 56)"],
            video: vec!["CRI USM first frame / experimental VP9 fragment (bundled FFmpeg 9.1)"],
            script: vec!["TextAsset", "type tree"],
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
