//! 编译 `src/shim.c` 并将仓库内的 LGPL FFmpeg（`third_party/ffmpeg`）唯一静态链接进
//! `lib/vnab_media.dll`；`vnab.exe` 与各引擎插件均不直接链接 FFmpeg。

use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let Some(dir) = std::env::var_os("CARGO_MANIFEST_DIR") else {
        println!("cargo:warning=CARGO_MANIFEST_DIR not set");
        return;
    };
    let root = PathBuf::from(dir);
    let ff = root.join("..").join("..").join("third_party").join("ffmpeg");
    let shim = root.join("src").join("shim.c");
    println!("cargo:rerun-if-changed={}", shim.display());
    println!("cargo:rerun-if-changed={}", ff.join("lib").display());
    cc::Build::new()
        .file(&shim)
        .include(ff.join("include"))
        .flag_if_supported("/utf-8")
        .warnings(false)
        .compile("vnab_video");
    println!("cargo:rustc-link-search=native={}", ff.join("lib").display());
    for lib in ["avformat", "avcodec", "swscale", "swresample", "avutil"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
    for lib in ["bcrypt", "ole32", "user32", "mfuuid", "strmiids"] {
        println!("cargo:rustc-link-lib={lib}");
    }
}
