//! 脚本资源目录缓存与松散文件变更失效测试。

use super::*;
use crate::resources::{Kind, Status};
use crate::script::Script;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let tag = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "vnab-eagls-resource-catalog-{}-{}-{tag}",
            std::process::id(),
            SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap().as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// 一个最小的游戏目录：引擎 exe、EAGLS.INI（脚本封包 SC、图片封包 PIC）、脚本封包。
fn game(root: &Path) -> crate::game::Game {
    let keys = Keys::default();
    fs::write(root.join("game.exe"), crate::exe::fake(0xA0, false)).unwrap();
    fs::write(root.join("EAGLS.INI"), "[SystemState]\nScriptClassName=SC\nCGClassName=PIC\n").unwrap();
    let script = Script { body: b"$start\r\n110(3,\"mes\")\r\n".to_vec(), tail: [0, 0x3a], labels: None };
    pak::create(&[("setup.dat".into(), script.build(&keys.data).unwrap())], pak::Layout::Long, 10000, 3, &root.join("Script/SC.idx"), &keys.index).unwrap();
    crate::game::Game::open(Some(root.to_path_buf()), None, None).unwrap()
}

#[test]
fn catalog_caches_archive_entries_and_refreshes_when_loose_assets_change() -> Result<()> {
    let temp = Temp::new();
    let root = &temp.0;
    fs::create_dir(root.join("CG"))?;
    fs::create_dir(root.join("Script"))?;
    let keys = Keys::default();
    pak::create(&[("mes.gr".into(), vec![1, 2, 3]), ("NPlate.gr".into(), vec![4, 5])], pak::Layout::Long, 10000, 3, &root.join("CG/PIC.idx"), &keys.index)?;
    let g = game(root);

    let first = catalog(&g)?;
    let repeated = catalog(&g)?;
    assert!(Arc::ptr_eq(&first, &repeated));
    let resolved = first.resolve_literal(Kind::Image, "mes");
    assert_eq!(resolved.unique().unwrap().path(), "CG/PIC.idx/mes.gr");

    fs::write(root.join("CG/mes.bmp"), [0u8])?;
    let changed = catalog(&g)?;
    assert!(!Arc::ptr_eq(&first, &changed));
    assert_eq!(changed.resolve_literal(Kind::Image, "mes").unique().unwrap().path(), "CG/mes.bmp");
    fs::remove_file(root.join("CG/mes.bmp"))?;
    let removed = catalog(&g)?;
    assert_eq!(removed.resolve_literal(Kind::Image, "mes").unique().unwrap().path(), "CG/PIC.idx/mes.gr");
    Ok(())
}

#[test]
fn inventory_ignores_save_backups_and_workplace_assets() -> Result<()> {
    let temp = Temp::new();
    let root = &temp.0;
    fs::create_dir(root.join("CG"))?;
    for path in ["Save", ".bk", "workplace", "CG/Save", "CG/.bk"] {
        fs::create_dir_all(root.join(path))?;
        fs::write(root.join(path).join("exclude.gr"), [1u8])?;
    }
    fs::write(root.join("CG/include.gr"), [1u8, 2, 3])?;
    let g = game(root);
    let dirs = ["cg".to_owned(), "wave".to_owned(), "script".to_owned()];
    let inventory = Inventory::read(root, &root.join("workplace"), &dirs)?;
    assert_eq!(inventory.loose, [root.join("CG/include.gr")]);
    let catalog = catalog(&g)?;
    assert_eq!(catalog.resolve_literal(Kind::Image, "include").unique().unwrap().path(), "CG/include.gr");
    assert_eq!(catalog.resolve_literal(Kind::Image, "exclude").status, Status::Missing);
    Ok(())
}
