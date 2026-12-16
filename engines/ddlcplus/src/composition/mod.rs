pub(crate) mod blocks;

#[cfg(test)]
mod tests {
    #[test]
    #[ignore = "requires local DDLC Plus installation"]
    fn ddlcplus_blocks_exact() -> anyhow::Result<()> {
        let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
        let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
        let blocks = super::blocks::load(&game, &vnab_core::Task::silent())?;
        println!("VERIFIED SCRIPT BLOCKS {}", blocks.len());
        anyhow::ensure!(blocks.len() == 2160);
        Ok(())
    }
}

#[derive(Debug, Clone)]
pub(crate) struct Asset {
    pub key: String,
    pub size: [u32; 2],
    pub alternatives: Vec<String>,
}
pub(crate) fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/").to_ascii_lowercase();
    if let Some((_, tail)) = path.split_once("/images/") {
        return format!("images/{tail}");
    }
    if path.starts_with("images/") || path.starts_with("gui/") { path } else { format!("images/{path}") }
}

#[cfg(test)]
mod assets_test {
    #[test]
    #[ignore = "requires local DDLC Plus installation"]
    fn ddlcplus_declared_assets() -> anyhow::Result<()> {
        let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
        let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
        let gallery = vnab_unity_browser::gallery::UnityGallery::build(&game, &vnab_core::Task::silent())?;
        let assets = super::assets::declared(&gallery)?;
        println!("DECLARED ASSETS {}", assets.len());
        for path in ["images/sayori/1l.png", "images/sayori/a.png", "images/cg/n_cg2_base.png"] {
            println!("{path}: {:?}", assets.get(path));
        }
        Ok(())
    }
}

pub(crate) mod render;

#[cfg(test)]
mod prefab_test {
    #[test]
    #[ignore = "requires local DDLC Plus installation"]
    fn ddlcplus_prefab_research() -> anyhow::Result<()> {
        let root = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_GAME")?);
        let game = vnab_unity_browser::game::UnityGame::new(&root, &crate::engine::ADAPTER);
        let task = vnab_core::Task::silent();
        let blocks = super::blocks::load(&game, &task)?;
        let keys: std::collections::HashSet<_> =
            blocks.values().flat_map(|b| super::blocks::array(b, "images").iter().map(|v| super::blocks::text(v, "key").to_owned())).collect();
        let raw = vnab_unity_browser::gallery::UnityGallery::build(&game, &task)?;
        let plans = super::prefab::collect(&raw, &keys, &task)?;
        println!("SCRIPT LOAD KEYS {}, PREFABS {}", keys.len(), plans.len());
        for key in ["sayori 1a", "monika 1a", "n_cg2 exp1", "n_cg2_bg_original"] {
            println!("PREFAB {key}: {:?}", plans.get(key));
        }
        for key in keys.difference(&plans.keys().cloned().collect()) {
            println!("MISSING PREFAB {key}");
        }
        for (key, plan) in &plans {
            if let Err(e) = plan {
                println!("BAD PREFAB {key}: {e}");
            }
        }
        for name in ["sayori 1a", "monika 1a", "n_cg2 exp1"] {
            let plan = plans.get(name).context("required prefab missing")?.as_ref().map_err(|e| anyhow::anyhow!("{e}"))?;
            let frame = plan.frame(&task, Some(384), |a| Ok(std::sync::Arc::new(raw.composition_frame(&a.key, &task)?)))?;
            let out = std::path::PathBuf::from(std::env::var("VNAB_DDLCPLUS_RESEARCH")?).join(format!("prefab-{}.png", name.replace(' ', "_")));
            let mut encoder = png::Encoder::new(std::fs::File::create(out)?, frame.width, frame.height);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.write_header()?.write_image_data(&frame.pixels)?;
        }
        Ok(())
    }
    use anyhow::Context;
}

mod definitions;
mod gallery;
mod placement;
mod scenes;
pub(crate) use gallery::PlusGallery;

#[cfg(test)]
mod assets;
mod prefab;

mod containers;
#[cfg(test)]
mod regressions;

mod finite_calls;
mod runtime;
