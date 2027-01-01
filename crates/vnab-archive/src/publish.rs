use std::path::Path;

use anyhow::{Context, Result, ensure};

pub(crate) fn safe_name(name: &str) -> Result<()> {
    ensure!(!name.contains(['/', '\\']), "not a plain output filename: {name}");
    vnab_core::fsx::check_path_part(name)?;
    let stem = name.split('.').next().unwrap_or_default().trim_end().to_ascii_lowercase();
    ensure!(!matches!(stem.as_str(), "conin$" | "conout$" | "com¹" | "com²" | "com³" | "lpt¹" | "lpt²" | "lpt³"), "reserved path: {name}");
    Ok(())
}

/// Build in a sibling temporary directory. Publish only after success, without replacing a target.
pub(crate) fn new_directory<T>(destination: &Path, estimate: (u64, usize), work: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
    let leaf = destination.file_name().and_then(|n| n.to_str()).context("invalid output directory name")?;
    safe_name(leaf)?;
    let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new(".")).canonicalize()?;
    let target = parent.join(leaf);
    vnab_core::fsx::check_writable(&target)?;
    match target.symlink_metadata() {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(err.into()),
        Ok(_) => ensure!(false, "output already exists: {}", target.display()),
    }
    crate::space::check(&parent, estimate.0, estimate.1)?;
    let stage = tempfile::Builder::new().prefix(".vnab-extract-").tempdir_in(parent)?;
    let value = work(stage.path())?;
    rename_new(stage.path(), &target).with_context(|| format!("cannot publish {}", target.display()))?;
    let _ = stage.keep();
    Ok(value)
}

#[cfg(windows)]
fn rename_new(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(Some(0)).collect::<Vec<_>>();
    let (src, dst) = (wide(source), wide(target));
    // Zero flags: an existing file or directory is never replaced.
    let move_directory = || {
        if unsafe { windows_sys::Win32::Storage::FileSystem::MoveFileExW(src.as_ptr(), dst.as_ptr(), 0) } != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    };
    let mut result = move_directory();
    for delay in [15, 30, 45, 60, 75] {
        let Err(ref error) = result else { break };
        // A newly created directory can briefly be held by another process. Never
        // retry an existing destination or change the no-replace operation.
        if !matches!(error.raw_os_error(), Some(5 | 32 | 33)) || !target.symlink_metadata().is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(delay));
        result = move_directory();
    }
    result
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn rename_new(source: &Path, target: &Path) -> std::io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let src = CString::new(source.as_os_str().as_bytes())?;
    let dst = CString::new(target.as_os_str().as_bytes())?;
    #[cfg(target_os = "linux")]
    let rc = unsafe { libc::renameat2(libc::AT_FDCWD, src.as_ptr(), libc::AT_FDCWD, dst.as_ptr(), libc::RENAME_NOREPLACE) };
    #[cfg(target_os = "macos")]
    let rc = unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_EXCL) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn rename_new(_source: &Path, _target: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "atomic no-replace directory publishing is unavailable on this target"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_work_and_existing_targets_do_not_publish() -> Result<()> {
        let root = tempfile::tempdir()?;
        let target = root.path().join("out");
        assert!(
            new_directory::<()>(&target, (7, 1), |stage| {
                std::fs::write(stage.join("partial"), b"partial")?;
                anyhow::bail!("test error");
            })
            .is_err()
        );
        assert!(!target.exists());
        std::fs::create_dir(&target)?;
        assert!(new_directory(&target, (0, 0), |_| Ok(())).is_err());
        Ok(())
    }

    #[test]
    fn insufficient_space_stops_before_creating_staging_or_output() -> Result<()> {
        let root = tempfile::tempdir()?;
        let target = root.path().join("out");
        assert!(new_directory::<()>(&target, (u64::MAX, 1), |_| panic!("extraction should not start")).is_err());
        assert_eq!(root.path().read_dir()?.count(), 0);
        Ok(())
    }
}
