//! Space checks for staging and output; no extraction is published if a check fails.

use std::io;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use vnab_core::trf;

const RESERVE: u64 = 256 << 20;
const RECHECK: u64 = 32 << 20;

fn units(bytes: u64) -> String {
    if bytes >= 1 << 30 { format!("{:.2} GiB", bytes as f64 / (1u64 << 30) as f64) } else { format!("{:.1} MiB", bytes as f64 / (1u64 << 20) as f64) }
}

fn measure(dir: &Path) -> Result<(u64, u64)> {
    disk_space(dir).with_context(|| trf!("无法检查此盘的剩余空间：{}", "Could not check available disk space: {}", dir.display()))
}

fn demand(dir: &Path, available: u64, data: u64) -> Result<()> {
    let need = data.saturating_add(RESERVE);
    ensure!(
        available >= need,
        "{}",
        trf!(
            "磁盘空间不足：{}。预计需 {}（含 256 MiB 余量），可用 {}。",
            "Not enough disk space at {}. Estimated need: {} (including 256 MiB headroom); available: {}.",
            dir.display(),
            units(need),
            units(available)
        )
    );
    Ok(())
}

/// Allow for filesystem allocation rounding and retain headroom for metadata.
pub(crate) fn check(dir: &Path, bytes: u64, entries: usize) -> Result<()> {
    let (available, block) = measure(dir)?;
    let allocation = block.saturating_mul(entries as u64);
    demand(dir, available, bytes.saturating_add(allocation))
}

/// Bound writes when the expanded length is unknown (e.g. a compressed TAR
/// intermediate), and recheck space during writes in case another job uses it.
pub(crate) struct WriteGuard<'a> {
    dir: &'a Path,
    available: u64,
}

impl<'a> WriteGuard<'a> {
    pub(crate) fn new(dir: &'a Path) -> Self {
        Self { dir, available: 0 }
    }

    pub(crate) fn before_write(&mut self, bytes: usize) -> Result<()> {
        let n = bytes as u64;
        if self.available < n {
            let (available, block) = measure(self.dir)?;
            demand(self.dir, available, n.saturating_add(block))?;
            self.available = available.saturating_sub(RESERVE.saturating_add(block)).min(RECHECK.max(n));
        }
        self.available -= n;
        Ok(())
    }
}

#[cfg(windows)]
fn disk_space(dir: &Path) -> io::Result<(u64, u64)> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDiskFreeSpaceW, GetVolumePathNameW};
    let path: Vec<u16> = dir.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available = 0;
    let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut()) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    let mut volume = vec![0; 32768];
    let mut sectors = 0;
    let mut sector_bytes = 0;
    let mut free_clusters = 0;
    let mut total_clusters = 0;
    let geometry = unsafe {
        GetVolumePathNameW(path.as_ptr(), volume.as_mut_ptr(), volume.len() as u32) != 0
            && GetDiskFreeSpaceW(volume.as_ptr(), &mut sectors, &mut sector_bytes, &mut free_clusters, &mut total_clusters) != 0
    };
    let block = if geometry { (u64::from(sectors) * u64::from(sector_bytes)).max(1) } else { 64 << 10 };
    Ok((available, block))
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn disk_space(dir: &Path) -> io::Result<(u64, u64)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(dir.as_os_str().as_bytes())?;
    let mut stat = std::mem::MaybeUninit::uninit();
    let result = unsafe { libc::statvfs(path.as_ptr(), stat.as_mut_ptr()) };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    let stat = unsafe { stat.assume_init() };
    fn unsigned(value: impl TryInto<u64>) -> u64 {
        value.try_into().unwrap_or(u64::MAX)
    }
    let block = unsigned(stat.f_frsize).max(1);
    Ok((unsigned(stat.f_bavail).saturating_mul(block), block))
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
fn disk_space(_dir: &Path) -> io::Result<(u64, u64)> {
    Err(io::ErrorKind::Unsupported.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_is_included_in_the_capacity_gate() -> Result<()> {
        let dir = Path::new(".");
        assert!(demand(dir, RESERVE + 99, 100).is_err());
        demand(dir, RESERVE + 100, 100)?;
        assert!(demand(dir, u64::MAX - 1, u64::MAX).is_err());
        Ok(())
    }
}
