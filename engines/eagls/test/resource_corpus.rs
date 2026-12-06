//! 样本语料库中带资源注释脚本的逐字节回编回归测试。

use super::*;
use crate::script::Script;

#[test]
#[ignore = "requires VNAB_EAGLS_SAMPLES"]
fn annotated_sample_scripts_rebuild_the_original_bytes() -> Result<()> {
    let mut total = 0;
    for root in crate::samples::games() {
        let game = crate::game::Game::open(Some(root.clone()), None, None)?;
        let catalog = catalog(&game)?;
        let Some(idx) = game.archive_of(crate::ini::Category::Script) else { continue };
        let archive = game.open_archive(&idx)?;
        for (i, entry) in archive.index.entries.iter().enumerate() {
            let original = archive.read(i)?;
            let script = Script::parse(original, &game.keys.data)?;
            let qualified = format!("{}/{}", idx.strip_prefix(&root)?.to_string_lossy().replace('\\', "/"), entry.name);
            let named = script.to_text(&qualified, crate::game::ENGINE_CODEPAGE);
            let annotated = crate::resource_notes::annotate(&named, &catalog, &qualified);
            let rebuilt = Script::from_text(&annotated)?.0.build(&game.keys.data)?;
            assert_eq!(rebuilt.as_slice(), original, "{qualified}");
            total += 1;
        }
    }
    println!("Annotated and rebuilt {total} actual scripts with exact original bytes");
    assert!(total > 0);
    Ok(())
}
