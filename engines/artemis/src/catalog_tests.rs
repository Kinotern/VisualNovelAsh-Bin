//! Synthetic catalog tests plus an explicitly ignored installed-game audit.
use crate::catalog::Catalog;
use std::{
    fs,
    io::Write,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use vnab_core::Task;

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        static N: AtomicUsize = AtomicUsize::new(0);
        let p = std::env::temp_dir().join(format!("vnab-artemis-catalog-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn word(v: u32, out: &mut Vec<u8>) {
    out.extend(v.to_le_bytes())
}
fn pack(path: &std::path::Path, name: &str, data: &[u8]) {
    let name = name.as_bytes();
    let isize = 4 + 16 + name.len();
    let offset = 7 + isize;
    let mut idx = Vec::new();
    word(1, &mut idx);
    word(name.len() as u32, &mut idx);
    idx.extend(name);
    word(0, &mut idx);
    word(offset as u32, &mut idx);
    word(data.len() as u32, &mut idx);
    let mut f = fs::File::create(path).unwrap();
    f.write_all(b"pf6").unwrap();
    f.write_all(&(isize as u32).to_le_bytes()).unwrap();
    f.write_all(&idx).unwrap();
    f.write_all(data).unwrap();
}
#[test]
fn numbered_same_basename_volume_overrides_earlier_member() {
    let t = Temp::new();
    pack(&t.0.join("data.pfs"), "same.bin", b"base");
    pack(&t.0.join("data.pfs.000"), "same.bin", b"zero");
    pack(&t.0.join("data.pfs.010"), "same.bin", b"ten");
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    assert_eq!(c.read("same.bin", &Task::silent()).unwrap(), b"ten");
}
#[test]
fn different_basename_conflict_is_an_error() {
    let t = Temp::new();
    pack(&t.0.join("a.pfs"), "same.bin", b"a");
    pack(&t.0.join("b.pfs"), "same.bin", b"b");
    assert!(Catalog::open(&t.0, &Task::silent()).is_err());
}
#[test]
fn extensionless_ipt_reference_prefers_image_when_ipt_name_would_cycle() {
    let t = Temp::new();
    let png = image::RgbaImage::from_pixel(1, 1, image::Rgba([12, 34, 56, 255]));
    let mut bytes = std::io::Cursor::new(Vec::new());
    png.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    pack(&t.0.join("img.pfs"), "dir/p.png", bytes.get_ref());
    pack(&t.0.join("img.pfs.000"), "dir/p.ipt", b"ipt={mode='cut',base={w=1,h=1},{file='p',x=0,y=0}}");
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    let got = c.render("dir/p.ipt", &Task::silent()).unwrap();
    assert_eq!(got[0].pixels, [12, 34, 56, 255]);
}
#[test]
fn direct_resolution_reports_missing_instead_of_fabricating_source() {
    let t = Temp::new();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    assert!(c.resolve("missing.png").is_err());
}

#[test]
fn cg_declarations_and_original_patches_have_separate_shelves() {
    use vnab_core::engine::{Gallery, Shelf};
    let t = Temp::new();
    pack(&t.0.join("img.pfs"), "image/ev/face.png", b"raw patch");
    pack(&t.0.join("img.pfs.000"), "image/ev/face.ipt", b"ipt={mode='cut',base={w=1,h=1},{file='face',x=0,y=0}}");
    pack(&t.0.join("img.pfs.001"), "image/ev/full.png", b"full illustration");
    let lib = crate::gallery::Library::open(&t.0, &Task::silent()).unwrap();
    let groups = lib.index();
    let cg = groups.iter().find(|g| g.shelf == Shelf::Cg).unwrap();
    assert_eq!(cg.items.len(), 2);
    assert!(cg.items.iter().any(|i| i.key == "image/ev/face.ipt"));
    assert!(cg.items.iter().any(|i| i.key == "image/ev/full.png"));
    let raw = groups.iter().find(|g| g.name == "CG 原始切片").unwrap();
    assert_eq!(raw.shelf, Shelf::Other);
    assert_eq!(raw.items.len(), 1);
    assert_eq!(raw.items[0].key, "image/ev/face.png");
}

#[test]
fn loose_overrides_numbered_pack_and_falls_back_when_removed() {
    let t = Temp::new();
    pack(&t.0.join("data.pfs"), "dir/name.bin", b"base");
    pack(&t.0.join("data.pfs.010"), "dir/name.bin", b"patch");
    fs::create_dir(t.0.join("DIR")).unwrap();
    let path = t.0.join("DIR/Name.bin");
    fs::write(&path, b"loose").unwrap();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    let member = c.resolve("dir\\NAME.bin").unwrap();
    assert_eq!(member.read(&Task::silent()).unwrap(), b"loose");
    let loose_stamp = member.stamp().unwrap();
    fs::remove_file(path).unwrap();
    assert_eq!(member.read(&Task::silent()).unwrap(), b"patch");
    assert_ne!(member.stamp().unwrap(), loose_stamp);
}
#[test]
fn loose_ipt_dependencies_and_direct_pack_selection_use_their_own_sources() {
    let t = Temp::new();
    let mut bytes = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(1, 1, image::Rgba([42, 21, 7, 255])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    pack(&t.0.join("img.pfs"), "dir/base.png", b"old invalid image");
    pack(&t.0.join("img.pfs.000"), "dir/p.ipt", b"ipt={mode='cut',base={w=1,h=1},{file='base',x=0,y=0}}");
    fs::create_dir(t.0.join("dir")).unwrap();
    fs::write(t.0.join("dir/base.png"), bytes.get_ref()).unwrap();
    fs::write(t.0.join("dir/p.ipt"), b"invalid replacement").unwrap();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    // A readable replacement with invalid contents must not silently fall back.
    assert!(c.render("dir/p.ipt", &Task::silent()).is_err());
    let archive = c.packs.iter().find(|p| p.path.ends_with("img.pfs.000")).unwrap().clone();
    let direct = c.with_member(archive, 0);
    assert_eq!(direct.render("dir/p.ipt", &Task::silent()).unwrap()[0].pixels, [42, 21, 7, 255]);
}
#[test]
fn loose_only_assets_are_indexed_and_change_gallery_fingerprint() {
    let t = Temp::new();
    let empty = Catalog::open(&t.0, &Task::silent()).unwrap().stamp();
    fs::create_dir_all(t.0.join("image/bg")).unwrap();
    fs::write(t.0.join("image/bg/new.png"), b"image").unwrap();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    assert!(c.names().any(|n| n == "image/bg/new.png"));
    assert_ne!(empty, c.stamp());
    let first = c.stamp();
    fs::write(t.0.join("image/bg/new.png"), b"changed image").unwrap();
    assert_ne!(first, c.stamp());
    assert!(c.resolve("../outside.png").is_err());
}

#[test]
fn tool_outputs_are_not_inventory_and_loose_is_not_a_special_prefix() {
    let t = Temp::new();
    pack(&t.0.join("data.pfs"), "image/p.png", b"packed");
    let work = vnab_core::workplace::default_for(&t.0);
    fs::create_dir_all(work.join("image")).unwrap();
    fs::write(work.join("image/p.png"), b"exported").unwrap();
    fs::create_dir_all(t.0.join("Loose/image")).unwrap();
    fs::write(t.0.join("Loose/image/p.png"), b"ordinary nested file").unwrap();
    fs::create_dir_all(t.0.join("export")).unwrap();
    fs::write(t.0.join("export/real.png"), b"resource").unwrap();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    assert!(!c.names().any(|n| n.to_lowercase().starts_with("workplace/")));
    assert_eq!(c.read("image/p.png", &Task::silent()).unwrap(), b"packed");
    assert_eq!(c.read("loose/image/p.png", &Task::silent()).unwrap(), b"ordinary nested file");
    assert_eq!(c.read("export/real.png", &Task::silent()).unwrap(), b"resource");
}
#[test]
#[cfg(windows)]
fn locked_loose_file_falls_back_without_reusing_loose_source_stamp() {
    use std::os::windows::fs::OpenOptionsExt;
    let t = Temp::new();
    pack(&t.0.join("data.pfs"), "p.bin", b"packed");
    let path = t.0.join("p.bin");
    fs::write(&path, b"loose").unwrap();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    let m = c.resolve("p.bin").unwrap();
    let before = m.stamp().unwrap();
    let lock = fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
    assert_eq!(m.read(&Task::silent()).unwrap(), b"packed");
    assert_ne!(m.stamp().unwrap(), before);
    drop(lock);
    assert_eq!(m.read(&Task::silent()).unwrap(), b"loose");
    assert_eq!(m.stamp().unwrap(), before);
}
#[test]
#[ignore = "requires VNAB_ARTEMIS_GAME; read-only installed inventory, scratch fixture only"]
fn local_loose_inventory() -> anyhow::Result<()> {
    use anyhow::Context;
    let root = PathBuf::from(std::env::var_os("VNAB_ARTEMIS_GAME").context("set VNAB_ARTEMIS_GAME")?);
    let task = Task::silent();
    let source = Catalog::open(&root, &task)?;
    let mut ipts: Vec<_> = source.names().filter(|n| n.ends_with(".ipt")).collect();
    let mut pngs: Vec<_> = source.names().filter(|n| n.ends_with(".png")).collect();
    ipts.sort();
    pngs.sort();
    println!("installed packs={} IPT={} PNG={} PSB={}", source.packs.len(), ipts.len(), pngs.len(), source.names().filter(|n| n.ends_with(".psb")).count());
    let ipt_name = ipts.first().context("no real IPT")?;
    let png_name = pngs.first().context("no real PNG")?;
    let ipt = source.read(ipt_name, &task)?;
    let png = source.read(png_name, &task)?;
    assert!(crate::ipt::is_image(&ipt));
    let real_frame = crate::game::frame(&png)?;
    real_frame.check()?;
    let base = std::env::var_os("VNAB_ARTEMIS_FIXTURE_ROOT").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let path = base.join(format!("vnab-artemis-real-loose-{}", std::process::id()));
    anyhow::ensure!(!path.exists(), "scratch fixture already exists: {}", path.display());
    fs::create_dir_all(&path)?;
    let t = Temp(path);
    pack(&t.0.join("data.pfs"), "dir/p.png", &png);
    pack(&t.0.join("data.pfs.000"), "dir/p.ipt", &ipt);
    fs::create_dir(t.0.join("dir"))?;
    fs::write(t.0.join("dir/p.png"), &png)?;
    fs::write(t.0.join("dir/p.ipt"), b"readable invalid loose IPT")?;
    let c = Catalog::open(&t.0, &task)?;
    assert_eq!(c.read("dir/p.png", &task)?, png);
    assert_eq!(c.render("dir/p.png", &task)?[0].pixels, real_frame.pixels);
    assert!(c.render("dir/p.ipt", &task).is_err());
    let a = c.packs.iter().find(|p| p.path.ends_with("data.pfs.000")).context("missing fixture pack")?.clone();
    assert_eq!(c.with_member(a, 0).read("dir/p.ipt", &task)?, ipt);
    let member = c.resolve("dir/p.png")?;
    let before = member.stamp()?;
    fs::write(t.0.join("dir/p.png"), b"readable invalid loose PNG")?;
    assert!(c.render("dir/p.png", &task).is_err());
    fs::remove_file(t.0.join("dir/p.png"))?;
    assert_eq!(member.read(&task)?, png);
    assert_eq!(c.render("dir/p.png", &task)?[0].pixels, real_frame.pixels);
    assert_ne!(member.stamp()?, before);
    println!("real fixture passed IPT={ipt_name} ({} bytes), PNG={png_name} ({} bytes, {}x{})", ipt.len(), png.len(), real_frame.width, real_frame.height);
    Ok(())
}

#[test]
fn explicitly_selected_offline_output_is_pinned_but_dependencies_use_catalog() {
    let t = Temp::new();
    let task = Task::silent();
    let mut png = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(1, 1, image::Rgba([8, 16, 32, 255])).write_to(&mut png, image::ImageFormat::Png).unwrap();
    pack(&t.0.join("data.pfs"), "image/bg/base.png", png.get_ref());
    let work = vnab_core::workplace::default_for(&t.0);
    fs::create_dir_all(&work).unwrap();
    let selected = work.join("selected.ipt");
    fs::write(&selected, b"ipt={mode='cut',base={w=1,h=1},{file='image/bg/base.png',x=0,y=0}}").unwrap();
    let name = selected.strip_prefix(&t.0).unwrap().to_str().unwrap().replace('\\', "/");
    let catalog = Catalog::open(&t.0, &task).unwrap();
    assert!(catalog.resolve(&name).is_err());
    let direct = catalog.with_loose(&name, selected.clone());
    let frames = crate::gallery::Library::preview_catalog(&direct, &name, "0", 1600, &task).unwrap();
    assert_eq!(frames[0].pixels, [8, 16, 32, 255]);
    fs::remove_file(selected).unwrap();
    assert!(direct.render(&name, &task).is_err());
}

#[test]
fn animation_subdirectory_reference_is_relative_to_ipt() {
    let t = Temp::new();
    fs::create_dir_all(t.0.join("image/anime/frames")).unwrap();
    image::RgbaImage::from_pixel(1, 1, image::Rgba([1, 2, 3, 255])).save(t.0.join("image/anime/frames/a.png")).unwrap();
    fs::write(t.0.join("image/anime/a.ipt"), b"ipt={mode='anime_full',base={w=1,h=1,time=20},{'frames/a'}}").unwrap();
    let c = Catalog::open(&t.0, &Task::silent()).unwrap();
    let out = c.render("image/anime/a.ipt", &Task::silent()).unwrap();
    assert_eq!(out[0].pixels, [1, 2, 3, 255]);
    assert_eq!(out[0].delay_ms, 20);
}

#[test]
fn missing_composition_source_is_reported_without_aborting_gallery() {
    use vnab_core::engine::Gallery;
    let t = Temp::new();
    fs::create_dir_all(t.0.join("image/ev")).unwrap();
    fs::write(t.0.join("image/ev/x.ipt"), b"ipt={mode='diff',base={'missing',w=1,h=1}}").unwrap();
    let task = Task::silent();
    let lib = crate::gallery::Library::open(&t.0, &task).unwrap();
    assert!(lib.index().iter().any(|g| g.items.iter().any(|i| i.key == "image/ev/x.ipt")));
    assert!(lib.info("image/ev/x.ipt", "0").unwrap().problem.unwrap().contains("missing"));
    assert!(lib.render("image/ev/x.ipt", "0", &task).is_err());
}

#[test]
fn sequel_cg_size_folders_require_explicit_game_metadata() {
    let t = Temp::new();
    let task = Task::silent();
    fs::create_dir_all(t.0.join("system/table")).unwrap();
    fs::write(t.0.join("system/table/list_windows.tbl"), "init={mpath={image={cg='cg'}}};csv={extra_cgmode={ev={1,1,'ev_l','ev_1l','normal'}}}").unwrap();
    for (folder, file) in [("ev_l", "ev_l"), ("evl", "ev_1l"), ("ev", "normal")] {
        fs::create_dir_all(t.0.join(format!("image/cg/{folder}"))).unwrap();
        fs::write(t.0.join(format!("image/cg/{folder}/{file}.png")), b"fixture").unwrap();
    }
    let legacy = crate::gallery::declared_cg(&Catalog::open(&t.0, &task).unwrap(), &task).unwrap().unwrap();
    assert_eq!(legacy.resources.len(), 1);
    assert_eq!(legacy.missing.len(), 2);
    fs::write(t.0.join("system/table/list_windows_en.tbl"), "lang={gametitle='NUKITASHI2'}").unwrap();
    let sequel = crate::gallery::declared_cg(&Catalog::open(&t.0, &task).unwrap(), &task).unwrap().unwrap();
    assert!(sequel.missing.is_empty());
    assert_eq!(sequel.resources, ["image/cg/ev_l/ev_l.png", "image/cg/evl/ev_1l.png", "image/cg/ev/normal.png"]);
}

#[test]
fn story_cg_uses_explicit_paths_without_aliasing_gallery_names() {
    use vnab_core::engine::{Gallery, Shelf};
    let t = Temp::new();
    let task = Task::silent();
    for folder in ["system/table", "script", "image/cg/kcg05_l", "image/cg/tci2_m", "image/cg/test", "image/bg"] {
        fs::create_dir_all(t.0.join(folder)).unwrap();
    }
    fs::write(
        t.0.join("system/table/list_windows.tbl"),
        "init={mpath={image={cg='cg'}}};csv={extra_cgmode={kcg05={1,1,'kcg05_00001'},tci2_m={1,2,'tci2_m0102'}}}",
    )
    .unwrap();
    fs::write(
        t.0.join("script/chapter.ast"),
        r#"ast={
        {"evset",file="kcg05_00001",set="kcg05_000",path=":ev/kcg05_000/"},
        {"bg",file="kcg05_l_00001",path=":cg/kcg05_l/"},
        {"bg",file="kcg05_l_00001",path=":cg/kcg05_l/",style="blur"},
        {"bg",file="tci2_m0102-1-1",path=":cg/tci2_m/"},
        {"bg",file="background",path=":bg/"},
        [[ {"bg",file="test_only",path=":cg/test/"} ]]
    }"#,
    )
    .unwrap();
    fs::write(t.0.join("script/test3.ast"), "ast={{'bg',file='test_only',path=':cg/test/'}}").unwrap();
    for name in ["image/cg/kcg05_l/kcg05_l_00001.png", "image/cg/tci2_m/tci2_m0102-1-1.png", "image/cg/test/test_only.png", "image/bg/background.png"] {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(1, 1, image::Rgba([42, 21, 7, 255])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        fs::write(t.0.join(name), bytes.get_ref()).unwrap();
    }
    let catalog = Catalog::open(&t.0, &task).unwrap();
    let declarations = crate::gallery::declared_cg(&catalog, &task).unwrap().unwrap();
    assert_eq!(declarations.missing.len(), 2); // A story load is not an alias declaration.
    let story = crate::cg_story::load(&catalog, &task).unwrap();
    assert_eq!(story.resources.len(), 2);
    assert_eq!(story.resources["image/cg/kcg05_l/kcg05_l_00001.png"].iter().collect::<Vec<_>>(), [&"script/chapter.ast".to_owned()]);
    assert!(story.problems.is_empty());
    let legacy = crate::gallery::Library::open(&t.0, &task).unwrap();
    assert!(!legacy.index().iter().any(|g| g.shelf == Shelf::Cg));
    fs::write(t.0.join("system/table/list_windows_en.tbl"), "lang={gametitle='NUKITASHI2'}").unwrap();
    let lib = crate::gallery::Library::open(&t.0, &task).unwrap();
    let groups = lib.index();
    let cg = groups.iter().find(|g| g.shelf == Shelf::Cg).unwrap();
    assert_eq!(cg.items.len(), 2);
    assert!(cg.items.iter().all(|i| lib.preview(&i.key, "0", 128, &task).unwrap()[0].pixels == [42, 21, 7, 255]));
    assert!(!cg.items.iter().any(|i| i.key.contains("test_only")));
}

#[test]
fn story_cg_does_not_guess_missing_names_or_abort_other_scripts() {
    let t = Temp::new();
    for folder in ["script", "image/cg/scene"] {
        fs::create_dir_all(t.0.join(folder)).unwrap();
    }
    fs::write(t.0.join("script/a.ast"), "ast={{'bg',file=get_file(),path=':cg/scene/'}}").unwrap();
    fs::write(
        t.0.join("script/b.ast"),
        "ast={{'bg',file='missing',path=':cg/scene/'},{'bg',file='found',path=':cg/scene/'},{'bg',file='found',path=':cg/../scene/'}}",
    )
    .unwrap();
    fs::write(t.0.join("image/cg/scene/found.png"), b"fixture").unwrap();
    fs::write(t.0.join("image/cg/scene/missing-1.png"), b"similar name must not match").unwrap();
    let story = crate::cg_story::load(&Catalog::open(&t.0, &Task::silent()).unwrap(), &Task::silent()).unwrap();
    assert_eq!(story.resources.keys().map(String::as_str).collect::<Vec<_>>(), ["image/cg/scene/found.png"]);
    assert_eq!(story.problems.len(), 3);
    assert!(story.problems.iter().any(|p| p.contains("reference unmatched")));
    assert!(story.problems.iter().any(|p| p.contains("unsafe")));
}
