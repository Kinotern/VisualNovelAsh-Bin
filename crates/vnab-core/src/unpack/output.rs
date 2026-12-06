//! Publish an executable and its EVB files without replacing existing paths.
//! Rollback only removes files/directories created by this invocation.
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};

use super::UnpackedExe;
use crate::Task;

fn relative_path(name: &str) -> Result<PathBuf> {
    let mut path = PathBuf::new();
    for part in name.split(['/', '\\']) {
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && matches!(stem.as_bytes()[3], b'1'..=b'9'));
        ensure!(
            !part.is_empty()
                && part != "."
                && part != ".."
                && !device
                && !part.ends_with(['.', ' '])
                && !part.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c)),
            "{}",
            trf!("EVB 文件路径无效：{name}", "invalid EVB file path: {name}")
        );
        path.push(part);
    }
    Ok(path)
}

#[derive(Default)]
struct Created {
    files: Vec<PathBuf>,
    directories: Vec<PathBuf>,
    committed: bool,
}

impl Created {
    fn directory(&mut self, path: &Path) -> Result<()> {
        fs::create_dir(path).with_context(|| {
            trf!("无法新建目录 {}（已有目录不会合并）", "cannot create new directory {} (existing directories are never merged)", path.display())
        })?;
        self.directories.push(path.to_owned());
        Ok(())
    }

    fn write(&mut self, path: &Path, bytes: &[u8], task: &Task) -> Result<()> {
        task.check()?;
        let mut file =
            OpenOptions::new().write(true).create_new(true).open(path).with_context(|| {
                trf!("无法新建文件 {}（已有文件不会覆盖）", "cannot create new file {} (existing files are never overwritten)", path.display())
            })?;
        self.files.push(path.to_owned());
        for chunk in bytes.chunks(64 * 1024) {
            task.check()?;
            file.write_all(chunk).with_context(|| trf!("写入失败 {}", "failed writing {}", path.display()))?;
        }
        file.flush()?;
        Ok(())
    }

    fn rollback(&mut self) -> Vec<String> {
        let mut failures = Vec::new();
        for file in self.files.drain(..).rev() {
            if let Err(error) = fs::remove_file(&file) {
                failures.push(format!("{}: {error}", file.display()));
            }
        }
        // Never recurse: files added by another writer are preserved.
        for directory in self.directories.drain(..).rev() {
            if let Err(error) = fs::remove_dir(&directory) {
                failures.push(format!("{}: {error}", directory.display()));
            }
        }
        failures
    }
}

impl Drop for Created {
    fn drop(&mut self) {
        if !self.committed {
            self.rollback();
        }
    }
}

pub(super) fn publish(path: &Path, unpacked: &UnpackedExe, source_name: &OsStr, task: &Task) -> Result<Option<PathBuf>> {
    task.check()?;
    // Validate the entire manifest before creating anything on disk.
    let mut names = BTreeSet::new();
    let mut directories = BTreeSet::new();
    let mut paths = Vec::with_capacity(unpacked.evb_files.len());
    for file in &unpacked.evb_files {
        ensure!(file.original_size == file.data.len() as u64, "{}", trf!("EVB 文件长度不符：{}", "EVB file length mismatch: {}", file.path));
        let relative = relative_path(&file.path)?;
        let key = relative.to_string_lossy().replace('\\', "/").to_lowercase();
        ensure!(names.insert(key.clone()), "{}", trf!("EVB 文件路径重复：{}", "duplicate EVB file path: {}", file.path));
        let mut parent = key.as_str();
        while let Some((prefix, _)) = parent.rsplit_once('/') {
            directories.insert(prefix.to_owned());
            parent = prefix;
        }
        paths.push(relative);
    }
    ensure!(names.is_disjoint(&directories), "{}", tr!("EVB 文件与目录路径冲突", "EVB file and directory paths conflict"));
    ensure!(Path::new(source_name).file_name() == Some(source_name), "{}", tr!("源文件名无效", "invalid source filename"));
    let executable_key = source_name.to_string_lossy().to_lowercase();
    ensure!(
        !names.contains(&executable_key) && !directories.contains(&executable_key),
        "{}",
        tr!("EVB 内嵌路径与原程序名冲突", "EVB path conflicts with the original executable name")
    );

    let evb_dir = if paths.is_empty() {
        None
    } else {
        let mut name = path.file_name().context(tr!("输出路径缺少文件名", "output path has no filename"))?.to_os_string();
        name.push(".evb");
        Some(path.with_file_name(name))
    };
    task.stage(tr!("保存脱壳程序与内嵌文件", "Saving unpacked executable and embedded files"), paths.len() as u64 + 1 + u64::from(evb_dir.is_some()));
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let mut created = Created::default();
    let result = (|| -> Result<()> {
        if let Some(directory) = &evb_dir {
            created.directory(directory)?;
            let mut made = BTreeMap::new();
            for (file, relative) in unpacked.evb_files.iter().zip(&paths) {
                task.check()?;
                let mut parent = directory.to_owned();
                let components: Vec<_> = relative.components().collect();
                for component in &components[..components.len() - 1] {
                    parent.push(component.as_os_str());
                    let key = parent.to_string_lossy().to_lowercase();
                    if let Some(existing) = made.get(&key) {
                        parent = PathBuf::clone(existing);
                    } else {
                        created.directory(&parent)?;
                        made.insert(key, parent.clone());
                    }
                }
                task.detail(&file.path);
                let target = parent.join(relative.file_name().context(tr!("EVB 路径缺少文件名", "EVB path has no filename"))?);
                created.write(&target, &file.data, task)?;
                task.advance(1);
            }
            // The removed virtual filesystem no longer supplies these paths.
            // Keep an executable with its original basename at the bundle root.
            created.write(&directory.join(source_name), &unpacked.bytes, task)?;
            task.advance(1);
        }
        task.detail(path.display().to_string());
        created.write(path, &unpacked.bytes, task)?;
        task.check()?;
        task.advance(1);
        Ok(())
    })();
    if let Err(error) = result {
        let failures = created.rollback();
        return if failures.is_empty() {
            Err(error)
        } else {
            Err(error.context(trf!("部分新建输出清理失败：{}", "could not clean up some newly created outputs: {}", failures.join("; "))))
        };
    }
    created.committed = true;
    Ok(evb_dir)
}

#[cfg(test)]
#[path = "../../test/unpack_output.rs"]
mod tests;
