//! Source diagnostics are separate from image plans: registration IDs are not filenames.
use crate::{
    gallery::{Gallery, Tables},
    vpath::Table,
};
use std::path::Path;

/// A missing gallery table must not turn known CG registrations into a clean
/// zero-result audit. Keep this in the cached problem list, never as fake images.
pub(crate) fn append_problem(root: &Path, paths: &Table, tables: &Tables, gallery: &mut Gallery) {
    if !gallery.cg.is_empty() {
        return; // A patch can supply usable CGs without the original archive.
    }
    let Some(image) = paths.find("image") else { return };
    let mut expected = Vec::new();
    if !image.int.is_empty() {
        if root.join(&image.int).is_file() {
            return;
        }
        expected.push(image.int.clone());
    }
    if !image.dir.is_empty() {
        if root.join(&image.dir).is_dir() {
            return;
        }
        expected.push(format!("{}/", image.dir.trim_end_matches(['/', '\\'])));
    }
    if expected.is_empty() {
        return;
    }
    let registered = tables.refs.values().filter(|commands| commands.contains("cgreg")).count();
    let expected = expected.join(" / ");
    let problem = if registered > 0 {
        trf!(
            "已找到 {registered} 项 CG 登记，但配置中的图像来源尚未定位：{expected}",
            "Found {registered} CG registration IDs, but the configured image sources were not located: {expected}"
        )
    } else {
        trf!("配置中的图像来源尚未定位：{expected}", "Configured image sources were not located: {expected}")
    };
    if !gallery.missing.contains(&problem) {
        gallery.missing.push(problem);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn paths() -> Table {
        Table::parse(b"<INT><int00><name>image</name><int>image.lst</int><ext>hg3</ext><dir>image</dir></int00></INT>").unwrap()
    }
    fn tables() -> Tables {
        let mut out = Tables::default();
        // This ID deliberately differs from any image filename.
        out.refs.insert("unlock_only_id".into(), ["cgreg".into()].into());
        out
    }
    #[test]
    fn missing_sources_are_problems_not_fabricated_cg_images() {
        let dir = crate::samples::temp_dir("cg-source-missing");
        let mut gallery = Gallery::default();
        append_problem(&dir.0, &paths(), &tables(), &mut gallery);
        append_problem(&dir.0, &paths(), &tables(), &mut gallery);
        assert!(gallery.cg.is_empty() && gallery.plans.is_empty());
        assert_eq!(gallery.missing.len(), 1);
        let message = &gallery.missing[0];
        assert!(message.contains("image.lst") && message.contains("image/"));
        assert!(!message.contains("unlock_only_id.hg3"));
        let encoded = gallery.to_bytes(&Default::default());
        assert_eq!(Gallery::from_bytes(&encoded).unwrap().0.missing, gallery.missing);
    }
    #[test]
    fn an_available_list_or_loose_directory_is_not_called_missing() {
        let dir = crate::samples::temp_dir("cg-source-available");
        let mut gallery = Gallery::default();
        std::fs::write(dir.0.join("image.lst"), b"image/image00.int\r\n").unwrap();
        append_problem(&dir.0, &paths(), &tables(), &mut gallery);
        assert!(gallery.missing.is_empty());
        std::fs::remove_file(dir.0.join("image.lst")).unwrap();
        std::fs::create_dir(dir.0.join("image")).unwrap();
        append_problem(&dir.0, &paths(), &tables(), &mut gallery);
        assert!(gallery.missing.is_empty());
    }
    #[test]
    fn usable_cg_from_a_patch_does_not_require_the_base_archive() {
        let dir = crate::samples::temp_dir("cg-source-patch");
        let mut gallery = Gallery::default();
        gallery.cg.push(crate::gallery::Group {
            section: String::new(),
            name: "patched".into(),
            other: false,
            sizes: Vec::new(),
            variants: Vec::new(),
            plans: Vec::new(),
        });
        append_problem(&dir.0, &paths(), &tables(), &mut gallery);
        assert!(gallery.missing.is_empty());
    }
    #[test]
    #[ignore = "installed Amakano1: unresolved CG sources remain explicit without fabricated plans"]
    fn sample_initial_cg_sources() -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        let root = std::path::PathBuf::from(std::env::var_os("VNAB_CS_AUDIT_GAME").context("game")?);
        let loaded = crate::viewer::load(&root, &vnab_core::Task::silent())?;
        ensure!(loaded.data.cg.is_empty(), "this sample expects unlocated CG pixels");
        ensure!(loaded.models.len() == 306, "existing models were lost");
        ensure!(loaded.data.missing.iter().any(|m| m.contains("1375") && m.contains("image.lst")), "CG source diagnostic was lost");
        for issue in &loaded.data.missing {
            println!("CG_SOURCE {issue}");
        }
        println!("INITIAL_CG_SOURCE models={} other_groups={} CG={}", loaded.models.len(), loaded.data.sprites.len(), loaded.data.cg.len());
        Ok(())
    }
}
