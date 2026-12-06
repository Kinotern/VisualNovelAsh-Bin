//! 脚本资源名称按引擎查找优先级解析单元测试。

use super::*;

fn member(name: &str) -> pak::Entry {
    pak::Entry::new(name, pak::Layout::Long).unwrap()
}

#[test]
fn engine_priority_selects_actual_loose_or_packed_member() {
    let mut catalog = Catalog::new();
    catalog.add_archive("CG/CGPACK.idx", &[member("Scene.gr"), member("Scene.bmp"), member("MesPARTS.gr")]);
    assert_eq!(catalog.resolve_literal(Kind::Image, "scene").unique().unwrap().path(), "CG/CGPACK.idx/Scene.bmp");
    catalog.add_loose("CG/SCENE.gr", 13);
    assert_eq!(catalog.resolve_literal(Kind::Image, "scene").unique().unwrap().path(), "CG/SCENE.gr");
    catalog.add_loose("CG/Scene.bmp", 19);
    assert_eq!(catalog.resolve_literal(Kind::Image, "scene").unique().unwrap().path(), "CG/Scene.bmp");
    let explicit = catalog.resolve_literal(Kind::Image, "CG\\CGPACK.idx\\MesPARTS.gr");
    assert_eq!(explicit.status, Status::Explicit);
    assert_eq!(explicit.unique().unwrap().path(), "CG/CGPACK.idx/MesPARTS.gr");

    catalog.add_archive("wave/WAVEPACK.idx", &[member("voice.ogg"), member("voice.wav")]);
    catalog.add_loose("wave/voice.ogg", 37);
    assert_eq!(catalog.resolve_literal(Kind::Audio, "voice").unique().unwrap().path(), "wave/WAVEPACK.idx/voice.wav");
    catalog.add_loose("wave/VOICE.wav", 41);
    assert_eq!(catalog.resolve_literal(Kind::Audio, "voice").unique().unwrap().path(), "wave/VOICE.wav");

    catalog.add_archive("script/SCPACK.idx", &[member("Init.dat")]);
    catalog.add_loose("script/init.dat", 43);
    assert_eq!(catalog.resolve_literal(Kind::Script, "INIT.dat").unique().unwrap().path(), "script/init.dat");
}

#[test]
fn resource_lookup_distinguishes_ambiguity_and_movie_sources() {
    let mut catalog = Catalog::new();
    catalog.add_archive("CG/CG1.idx", &[member("face.gr")]);
    catalog.add_archive("CG/CG2.idx", &[member("face.gr")]);
    assert_eq!(catalog.resolve_literal(Kind::Image, "face").status, Status::Ambiguous);
    assert_eq!(catalog.resolve_literal(Kind::Image, "absent").status, Status::Missing);
    catalog.add_archive("movie/MOVPACK.idx", &[member("opening.mpg")]);
    assert_eq!(catalog.resolve_literal(Kind::Movie, "opening.mpg").status, Status::Missing);
    catalog.add_loose("movie/Opening.mpg", 47);
    assert_eq!(catalog.resolve_literal(Kind::Movie, "opening.mpg").unique().unwrap().path(), "movie/Opening.mpg");
}

#[test]
fn literal_resource_names_and_incomplete_indexes_are_explicit() {
    let mut catalog = Catalog::new();
    catalog.add_loose("CG/_icon.gr", 100);
    assert_eq!(catalog.resolve_literal(Kind::Image, "_icon").unique().unwrap().path(), "CG/_icon.gr");
    assert_eq!(catalog.resolve_literal(Kind::Image, "_absent").status, Status::Missing);
    catalog.add_unavailable("WAVE/WAVEPACK.idx", "index could not be decoded");
    assert_eq!(catalog.resolve_literal(Kind::Audio, "voice01").status, Status::Unavailable);
}
