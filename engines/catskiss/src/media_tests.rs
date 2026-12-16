#[cfg(test)]
mod catskiss_media_tests {
    use anyhow::{Context, Result, ensure};
    use std::path::PathBuf;
    use vnab_core::{
        Task,
        browse::{Body, EngineSettings},
        engine::Game,
    };
    use vnab_unity as unity;
    use vnab_unity_browser::game::{UnityGame, media_payload};
    #[test]
    #[ignore = "requires local CatKiss installation"]
    fn catskiss_media_payloads() -> Result<()> {
        let root = PathBuf::from(std::env::var("VNAB_CATSKISS_GAME")?);
        let game = UnityGame::new(&root, &crate::engine::ADAPTER);
        let task = Task::silent();
        let mut audio = 0;
        let mut text = 0;
        let mut setups = std::collections::BTreeSet::new();
        let mut failures = Vec::new();
        for name in ["resources.assets", "sharedassets0.assets", "sharedassets3.assets"] {
            let path = root.join("CatKiss_Data").join(name);
            let parsed = game.parsed(&path, 0)?;
            let mut sampled_audio = false;
            for (index, obj) in parsed.ser.objects.iter().enumerate() {
                let ty = parsed.ser.type_of(obj).context("missing type")?;
                if ty.class_id != unity::class_id::TEXT_ASSET && ty.class_id != unity::class_id::AUDIO_CLIP {
                    continue;
                }
                if ty.class_id == unity::class_id::AUDIO_CLIP {
                    let tree = ty.node.as_ref().or_else(|| unity::fallback_tree(&parsed.ser.unity_version, ty.class_id)).context("audio type tree missing")?;
                    let value = unity::read_object(tree, parsed.ser.object_bytes(&parsed.data, obj)?)?;
                    let payload = media_payload(&parsed, 0, &value, "m_AudioData")?;
                    if payload.starts_with(b"FSB5") && unity::fsb::parse(&payload)?.mode & 255 == 15 {
                        let sample = unity::fsb::vorbis_sample(&payload)?;
                        if !setups.insert(sample.setup_id) {
                            continue;
                        }
                    } else if sampled_audio {
                        continue;
                    }
                }
                let loc = game.object_loc(&path, 0, index);
                let content = game.load(&loc, &EngineSettings::default(), &task)?;
                if ty.class_id == unity::class_id::AUDIO_CLIP {
                    if !matches!(content.body, Body::Audio(_)) {
                        failures.push(format!("audio decode failed {name}: {:?}", content.notes));
                        continue;
                    }
                    sampled_audio = true;
                    audio += 1;
                    ensure!(!loc.read()?.is_empty());
                } else {
                    ensure!(!matches!(content.body, Body::Info(_)), "text preview unavailable");
                    text += 1;
                }
            }
        }
        println!("Vorbis setups: {setups:X?}");
        println!("MEDIA: {audio} decoded AudioClip samples, {text} TextAsset samples");
        for failure in &failures {
            eprintln!("{failure}");
        }
        ensure!(audio > 0 && text > 0 && failures.is_empty());
        Ok(())
    }
}
