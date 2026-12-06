//! 浏览预览中脚本文本资源标注与原字节保真集成测试。

use super::tests::{make_game, sample_gr};
use super::*;
use crate::crypt::Keys;
use crate::pak;
use crate::script::Script;
use vnab_core::browse::Body;

#[test]
fn script_preview_names_real_assets_and_preserves_original_bytes() -> Result<()> {
    let t = make_game("resource-preview");
    let dir = &t.0;
    let keys = Keys::default();
    let original = Script { body: b"$start\r\n0(\"background\")\r\n100(\"voice\",0,0,0,0)\r\n&1\"\x82\xa0\"\r\n".to_vec(), tail: [0, 0x3a], labels: None }
        .build(&keys.data)?;
    pak::create(&[("scene.dat".into(), original.clone())], pak::Layout::Long, 10000, 7, &dir.join("Script/SC.idx"), &keys.index)?;
    pak::create(&[("background.gr".into(), sample_gr())], pak::Layout::Long, 10000, 9, &dir.join("CG/PIC.idx"), &keys.index)?;
    pak::create(&[("voice.ogg".into(), vec![1, 2, 3])], pak::Layout::Long, 10000, 9, &dir.join("WAVE/WAVEPACK.idx"), &keys.index)?;

    let g = EaglsGame::open(dir)?;
    let s = EngineSettings::new();
    let members = g.children(&Loc::Path(dir.join("Script/SC.idx")), &s)?;
    let content = g.load(&members[0].loc, &s, &Task::silent())?;
    let Body::Text { lines, table, tree, .. } = &content.body else { panic!("expected annotated script") };
    let preview = lines.join("\r\n");
    assert!(preview.contains(r#"image="CG/PIC.idx/background.gr""#), "{preview}");
    assert!(preview.contains(r#"audio="WAVE/WAVEPACK.idx/voice.ogg""#), "{preview}");
    assert!(table.is_some() && tree.is_some());
    let (reparsed, _) = Script::from_text(&preview)?;
    assert_eq!(reparsed.build(&keys.data)?, original);
    Ok(())
}
