//! 将主体运行库 DLL（`vnab_gui.dll`、`vnab_media.dll`）构建到可执行文件同级的 `lib/`，
//! 并将全部引擎插件（`engines/*` → `vnab_<engine>.dll`）构建到 `plugin/`。
//!
//! Cargo 默认只能把 DLL 放在可执行文件同级目录，因此这里通过二次调用 Cargo（使用独立目标目录
//! `target/plugin-build`，避免与外层构建抢占 `target` 锁）完成编译，再复制到 `lib/` 或 `plugin/`。
//! 未改动的 crate 不会重编；本包仅用于承载构建脚本，避免改动引擎或 UI DLL 时重编轻量入口 `vnab.exe`。

use std::path::{Path, PathBuf};
use std::process::Command;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn main() -> Result<()> {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-env-changed=VNAB_SKIP_PLUGINS");
    let var = |n: &str| std::env::var_os(n).ok_or_else(|| format!("{n} not set"));
    // clippy 也会执行构建脚本，此时无需编译 DLL。
    let checking = std::env::var_os("RUSTC_WORKSPACE_WRAPPER").is_some_and(|w| w.to_string_lossy().contains("clippy"));
    if checking || std::env::var_os("VNAB_SKIP_PLUGINS").is_some_and(|v| !v.is_empty()) {
        return Ok(());
    }
    let root = PathBuf::from(var("CARGO_MANIFEST_DIR")?).join("..").join("..");
    // 目录结构：<target>/<profile>/build/<package>/out
    let out = PathBuf::from(var("OUT_DIR")?);
    let profile_dir = out.ancestors().nth(3).ok_or("unexpected OUT_DIR")?.to_path_buf();
    let target = profile_dir.parent().ok_or("unexpected OUT_DIR")?.to_path_buf();
    let dir_name = profile_dir.file_name().ok_or("unexpected OUT_DIR")?.to_string_lossy().into_owned();
    let profile = if dir_name == "debug" { "dev" } else { &dir_name };

    for p in [
        "engines",
        "crates/vnab-core",
        "crates/vnab-archive",
        "crates/vnab-unity",
        "crates/vnab-unity-browser",
        "crates/vnab-kit",
        "crates/vnab-model",
        "crates/vnab-media",
        "crates/vnab-media-dll",
        "crates/vnab-cli",
        "crates/vnab-studio",
        "crates/vnab-gui",
        "crates/vnab-scene",
        "Cargo.toml",
        "Cargo.lock",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(p).display());
    }
    let mut engine_pkgs = Vec::new();
    for e in std::fs::read_dir(root.join("engines"))? {
        let e = e?;
        if e.path().join("Cargo.toml").is_file() {
            engine_pkgs.push(format!("vnab-{}", e.file_name().to_string_lossy()));
        }
    }
    engine_pkgs.sort();

    let build_dir = target.join("plugin-build");
    let mut cargo = Command::new(var("CARGO")?);
    cargo.arg("build").args(["--locked", "--profile", profile]).arg("--manifest-path").arg(root.join("Cargo.toml"));
    cargo.arg("--target-dir").arg(&build_dir);
    cargo.args(["-p", "vnab-media-dll", "-p", "vnab-gui"]);
    for n in &engine_pkgs {
        cargo.args(["-p", n]);
    }
    // 这些环境变量由外层 Cargo 注入；移除后让内层 Cargo 自行解析。
    for k in ["CARGO_ENCODED_RUSTFLAGS", "RUSTC_WORKSPACE_WRAPPER", "CARGO_TARGET_DIR", "CARGO_BUILD_TARGET_DIR"] {
        cargo.env_remove(k);
    }
    let done = cargo.output()?;
    if !done.status.success() {
        return Err(format!("building the DLLs failed\n{}", String::from_utf8_lossy(&done.stderr)).into());
    }

    let lib_dir = profile_dir.join("lib");
    let plugin_dir = profile_dir.join("plugin");
    std::fs::create_dir_all(&lib_dir)?;
    std::fs::create_dir_all(&plugin_dir)?;
    for dir in [&lib_dir, &plugin_dir] {
        for e in std::fs::read_dir(dir)?.flatten() {
            // 运行中程序占用旧 DLL 时改名遗留的副本。
            if e.path().extension().is_some_and(|x| x == "old") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }

    let dll_name = |stem: &str| format!("{}{}{}", std::env::consts::DLL_PREFIX, stem, std::env::consts::DLL_SUFFIX);

    // 1. 主体运行库 DLL → `lib/`。
    for stem in ["vnab_media", "vnab_gui"] {
        let file = dll_name(stem);
        let (src, dst) = (build_dir.join(&dir_name).join(&file), lib_dir.join(&file));
        println!("cargo:rerun-if-changed={}", dst.display());
        if std::fs::read(&src)? != std::fs::read(&dst).unwrap_or_default() {
            replace(&src, &dst)?;
        }
    }

    // 2. 引擎插件 DLL → `plugin/`（严格不含主体运行库）。
    for pkg in &engine_pkgs {
        let stem = pkg.replace('-', "_");
        let file = dll_name(&stem);
        let (src, dst) = (build_dir.join(&dir_name).join(&file), plugin_dir.join(&file));
        println!("cargo:rerun-if-changed={}", dst.display());
        if std::fs::read(&src)? != std::fs::read(&dst).unwrap_or_default() {
            replace(&src, &dst)?;
        }
    }
    Ok(())
}

/// 复制覆盖目标 DLL；若旧文件正被占用则先改名挪开。
fn replace(src: &Path, dst: &Path) -> Result<()> {
    if dst.is_file() && std::fs::remove_file(dst).is_err() {
        let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis();
        std::fs::rename(dst, dst.with_extension(format!("dll.{n}.old")))?;
    }
    std::fs::copy(src, dst)?;
    Ok(())
}
