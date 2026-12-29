//! Utage's declared Sound namespace is not an image source.
use anyhow::Result;
use std::path::{Path, PathBuf};
use vnab_core::{Task, log::Cat};

fn declared_utage_root(dir: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(dir) else { return false };
    if !entries.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".scenarios.asset")) {
        return false;
    }
    let Some(name) = dir.file_name() else { return false };
    let mut manifest = name.to_os_string();
    manifest.push(".manifest");
    let file = dir.join(manifest);
    let Ok(meta) = std::fs::metadata(&file) else { return false };
    if meta.len() > 16 * 1024 * 1024 {
        return false;
    }
    let Ok(text) = std::fs::read_to_string(file) else { return false };
    text.contains("AssetBundleManifest:") && text.contains("Name: texture/") && text.contains("Name: sound/") && dir.join("texture").is_dir()
}
pub fn files(dir: &Path, task: &Task) -> Result<Vec<PathBuf>> {
    fn walk(dir: &Path, resource: bool, catboys: bool, task: &Task, out: &mut Vec<PathBuf>) -> Result<()> {
        let utage = resource && declared_utage_root(dir);
        for entry in std::fs::read_dir(dir)? {
            task.check()?;
            let entry = entry?;
            let path = entry.path();
            let name = entry.file_name();
            if entry.file_type()?.is_dir() {
                if name == "OSX" {
                    continue;
                }
                if utage && name.to_string_lossy().eq_ignore_ascii_case("sound") {
                    task.info(Cat::Read, format!("图库跳过音频目录：{}", path.display()));
                    continue;
                }
                if resource || name == "StreamingAssets" || name == "Resources" {
                    if catboys && name == "snd" && dir.file_name().is_some_and(|n| n == "preinst" || n == "fullinst") {
                        continue;
                    }
                    walk(&path, true, catboys, task, out)?
                }
            } else if !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("manifest"))
                && (vnab_unity_browser::game::is_bundle(&path, &[]) || vnab_unity_browser::game::is_serialized(&path))
            {
                out.push(path)
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir, false, super::catboys::applies(dir), task, &mut out)?;
    out.sort();
    Ok(out)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_or_incomplete_utage_evidence_does_not_prune_audio_folder() -> Result<()> {
        let root = std::env::temp_dir().join(format!("vnab-gallery-discovery-{}", std::process::id()));
        let dir = root.join("StreamingAssets/Example/Windows");
        std::fs::create_dir_all(dir.join("sound"))?;
        std::fs::create_dir_all(dir.join("texture"))?;
        // .assets files are discoverable by the existing SerializedFile naming rule.
        std::fs::write(dir.join("sound/mixed.assets"), [])?;
        std::fs::write(dir.join("texture/image.assets"), [])?;
        assert_eq!(files(&root, &Task::silent())?.len(), 2);
        std::fs::write(dir.join("example.scenarios.asset"), [])?;
        std::fs::write(dir.join("Windows.manifest"), "AssetBundleManifest:\n Name: texture/image.assets\n Name: sound/audio.asset\n")?;
        let found = files(&root, &Task::silent())?;
        assert_eq!(found, [dir.join("texture/image.assets")]);
        std::fs::remove_file(dir.join("example.scenarios.asset"))?;
        assert_eq!(files(&root, &Task::silent())?.len(), 2);
        anyhow::ensure!(
            root.parent() == Some(std::env::temp_dir().as_path())
                && root.file_name().is_some_and(|n| n.to_string_lossy().starts_with("vnab-gallery-discovery-"))
        );
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
