//! 增量回封与原子落盘辅助：
//! * [`atomic_write`]：校验写入权限、建父目录、写同目录临时文件 `<dest>.vnab-part-<pid>-<seq>` 再原子替换，失败清理临时文件；
//! * [`base_archive`] 与 [`record_base_stamp`]：判断能否复用已存在的 `archive\out\<封包>` 作为增量回封底包，
//!   在原游戏封包变更时自动回退到原封包，避免把旧产物混进新版本游戏。

use std::io::{Read as _, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use anyhow::{Context as _, Result};
use vnab_core::cache::Stamp;
use vnab_core::{tr, trf};

/// 记录增量底包来源指纹的旁车后缀。
pub const BASE_STAMP_SUFFIX: &str = ".vnab-base";

static PART_SEQ: AtomicU64 = AtomicU64::new(0);

/// 返回输出封包旁边的底包指纹文件路径（`<out>.vnab-base`）。
#[must_use]
pub fn base_stamp_path(out: &Path) -> PathBuf {
    let mut s = out.as_os_str().to_os_string();
    s.push(BASE_STAMP_SUFFIX);
    PathBuf::from(s)
}

fn part_path(dest: &Path) -> PathBuf {
    let seq = PART_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut s = dest.as_os_str().to_os_string();
    s.push(format!(".vnab-part-{}-{seq}", std::process::id()));
    PathBuf::from(s)
}

/// 原子写文件：
/// 1. 校验 `dest` 不在受保护的游戏目录内（`vnab_core::fsx::check_writable`）；
/// 2. 自动创建父目录；
/// 3. 将临时路径 `<dest>.vnab-part-<pid>-<seq>` 交给 `write_fn` 写入；
/// 4. 写完后原子替换 `dest`，任一步出错都删除临时文件。
///
/// 若 `write_fn` 自己也读取了 `dest`（例如增量复用 `archive\out` 作为底包），调用方需确保在
/// `write_fn` 返回前释放对 `dest` 的文件句柄，避免 Windows 替换时发生占用冲突。
pub fn atomic_write<F>(dest: &Path, write_fn: F) -> Result<()>
where
    F: FnOnce(&Path) -> Result<()>,
{
    vnab_core::fsx::check_writable(dest)?;
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        vnab_core::fsx::create_dir(parent)?;
    }
    let tmp = part_path(dest);
    let _ = std::fs::remove_file(&tmp);
    if let Err(e) = write_fn(&tmp) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    if let Err(e) = std::fs::rename(&tmp, dest) {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "Cannot write {}", dest.display())));
    }
    Ok(())
}

/// 计算原封包的快速指纹：长度 + 修改时间 + 首尾各 4 KiB 内容摘要。
fn orig_fingerprint(orig: &Path) -> Result<String> {
    let mut file = std::fs::File::open(orig).with_context(|| trf!("无法读取 {}", "Cannot read {}", orig.display()))?;
    let meta = file.metadata().with_context(|| trf!("无法读取 {}", "Cannot read {}", orig.display()))?;
    let len = meta.len();
    let mtime_nanos: i128 = match meta.modified() {
        Ok(t) => match t.duration_since(UNIX_EPOCH) {
            Ok(d) => i128::try_from(d.as_nanos()).unwrap_or(i128::MAX),
            Err(e) => -i128::try_from(e.duration().as_nanos()).unwrap_or(i128::MAX),
        },
        Err(_) => 0,
    };

    const SAMPLE: usize = 4096;
    let head_len = usize::try_from(len.min(SAMPLE as u64)).unwrap_or(SAMPLE);
    let mut head = vec![0u8; head_len];
    file.read_exact(&mut head).with_context(|| trf!("无法读取 {}", "Cannot read {}", orig.display()))?;

    let mut tail = Vec::new();
    if len > SAMPLE as u64 {
        let tail_start = len - (SAMPLE as u64);
        file.seek(SeekFrom::Start(tail_start)).with_context(|| trf!("无法读取 {}", "Cannot read {}", orig.display()))?;
        tail.resize(SAMPLE, 0);
        file.read_exact(&mut tail).with_context(|| trf!("无法读取 {}", "Cannot read {}", orig.display()))?;
    }

    let mut stamp = Stamp::new("vnab-base", 1);
    stamp.u64(len).bytes(&mtime_nanos.to_le_bytes()).bytes(&head).bytes(&tail);
    let digest = stamp.finish_hex();
    Ok(format!("v1\nlen={len}\nmtime={mtime_nanos}\ndigest={digest}\n"))
}

/// 在 `out` 旁写入原封包指纹（`<out>.vnab-base`），供下次 [`base_archive`] 校验是否可增量复用。
pub fn record_base_stamp(orig: &Path, out: &Path) -> Result<()> {
    let fp = orig_fingerprint(orig)?;
    let path = base_stamp_path(out);
    vnab_core::fsx::write(&path, fp.as_bytes()).with_context(|| tr!("无法记录增量底包指纹", "Cannot record incremental base stamp"))
}

/// 选择本次回封应使用的底包路径：
/// 仅当 `out` 存在、旁车指纹与当前 `orig` 一致、且 `can_reuse(out)` 返回 `Ok(true)` 时复用 `out`；
/// 其余情况一律回退到 `orig`。
pub fn base_archive(orig: &Path, out: &Path, can_reuse: impl FnOnce(&Path) -> Result<bool>) -> Result<PathBuf> {
    if !out.is_file() {
        return Ok(orig.to_path_buf());
    }
    let stamp_path = base_stamp_path(out);
    let Ok(recorded) = std::fs::read_to_string(&stamp_path) else {
        return Ok(orig.to_path_buf());
    };
    let current = orig_fingerprint(orig)?;
    if recorded != current {
        return Ok(orig.to_path_buf());
    }
    if can_reuse(out)? { Ok(out.to_path_buf()) } else { Ok(orig.to_path_buf()) }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("vnab-kit-inc-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn atomic_write_replaces_and_cleans_up_on_error() {
        let t = Tmp::new("atomic");
        let dest = t.0.join("nested").join("data.arc");

        atomic_write(&dest, |tmp| {
            assert!(tmp.file_name().unwrap().to_string_lossy().contains(".vnab-part-"));
            std::fs::write(tmp, b"version-1")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"version-1");

        // 闭包报错时原有 `dest` 保持不变，且临时文件被清理。
        let err = atomic_write(&dest, |tmp| {
            std::fs::write(tmp, b"partial")?;
            anyhow::bail!("simulated failure")
        });
        assert!(err.is_err());
        assert_eq!(std::fs::read(&dest).unwrap(), b"version-1");
        let leftover: Vec<_> = std::fs::read_dir(dest.parent().unwrap()).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(leftover.len(), 1, "{leftover:?}");

        // 在 `write_fn` 内读取 `dest` 并在返回前关闭句柄，支持原地原子替换。
        atomic_write(&dest, |tmp| {
            let mut prev = std::fs::read(&dest)?;
            prev.extend_from_slice(b"+v2");
            std::fs::write(tmp, &prev)?;
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"version-1+v2");
    }

    #[test]
    fn base_archive_reuses_when_stamp_matches_and_falls_back_on_change() {
        let t = Tmp::new("base");
        let orig = t.0.join("orig.arc");
        let out = t.0.join("out.arc");
        std::fs::write(&orig, b"original-archive-bytes").unwrap();

        // `out` 不存在 → 使用 `orig`。
        assert_eq!(base_archive(&orig, &out, |_| Ok(true)).unwrap(), orig);

        // `out` 存在但缺少印记 → 拒绝盲目复用 → 使用 `orig`。
        std::fs::write(&out, b"repacked-v1").unwrap();
        assert_eq!(base_archive(&orig, &out, |_| Ok(true)).unwrap(), orig);

        // 写入印记且匹配 → 交由 `can_reuse` 决定是否复用。
        record_base_stamp(&orig, &out).unwrap();
        assert_eq!(base_archive(&orig, &out, |_| Ok(true)).unwrap(), out);
        assert_eq!(base_archive(&orig, &out, |_| Ok(false)).unwrap(), orig);

        // 修改 `orig` 内容（即使字节长度不变）使印记失效 → 回退使用 `orig`。
        std::fs::write(&orig, b"ORIGINAL-archive-bytes").unwrap();
        assert_eq!(base_archive(&orig, &out, |_| Ok(true)).unwrap(), orig);
    }
}
