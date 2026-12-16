#[cfg(test)]
mod ddlcplus_media_tests {
    use anyhow::{Context, Result, ensure};
    use std::path::PathBuf;
    use vnab_core::{
        Task,
        browse::{Body, EngineSettings},
        engine::Game,
    };
    use vnab_unity as unity;
    use vnab_unity_browser::game::{UnityGame, media_payload, text_asset_payload};
    #[test]
    #[ignore = "requires local DDLC Plus installation"]
    fn ddlcplus_media() -> Result<()> {
        let root = PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
        let game = UnityGame::new(&root, &crate::engine::ADAPTER);
        let task = Task::silent();
        let mut seen = std::collections::BTreeSet::new();
        let mut failures = Vec::new();
        let mut audio = 0;
        let mut texts = 0;
        let data = root.join("Doki Doki Literature Club Plus_Data");
        let mut paths: Vec<_> =
            ["resources.assets", "sharedassets0.assets", "sharedassets1.assets", "sharedassets2.assets"].iter().map(|n| data.join(n)).collect();
        for entry in std::fs::read_dir(data.join("StreamingAssets/AssetBundles/Windows"))? {
            let p = entry?.path();
            if p.extension().is_some_and(|e| e == "cy") {
                paths.push(p)
            }
        }
        for path in paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let parsed = game.parsed(&path, 0)?;
            for (index, obj) in parsed.ser.objects.iter().enumerate() {
                let ty = parsed.ser.type_of(obj).context("missing type")?;
                if ty.class_id == unity::class_id::TEXT_ASSET {
                    let raw = parsed.ser.object_bytes(&parsed.data, obj)?;
                    text_asset_payload(raw)?;
                    texts += 1;
                    continue;
                }
                if ty.class_id != unity::class_id::AUDIO_CLIP {
                    continue;
                }
                let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)).context("audio tree missing")?;
                let value = unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, obj)?)?;
                let payload = media_payload(&parsed, 0, &value, "m_AudioData")?;
                let id = if payload.starts_with(b"FSB5") && unity::fsb::parse(&payload)?.mode & 255 == 15 {
                    unity::fsb::vorbis_sample(&payload)?.setup_id
                } else {
                    0
                };
                if !seen.insert(id) {
                    continue;
                }
                let loc = game.object_loc(&path, 0, index);
                let content = game.load(&loc, &EngineSettings::default(), &task)?;
                if matches!(content.body, Body::Audio(_)) {
                    audio += 1;
                } else {
                    failures.push(format!("{name}: {:?}", content.notes));
                }
            }
        }
        println!("DDLC PLUS MEDIA {audio} codec samples, {texts} text payloads, setups {seen:X?}");
        for f in &failures {
            eprintln!("FAILED {f}");
        }
        ensure!(audio > 0 && texts > 0 && failures.is_empty());
        Ok(())
    }
}
