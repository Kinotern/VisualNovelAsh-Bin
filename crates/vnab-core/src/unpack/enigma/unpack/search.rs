//! 节密钥盐值验证与搜索调度：无盐直验 → Windows Direct3D 11 Compute Shader GPU 加速 → 多核 CPU 回退。

use anyhow::{Context, Result, ensure};

use super::extract::{StoredSection, decode};
use crate::Task;
use crate::log::{Cat, Line};
#[cfg(windows)]
use crate::task::is_cancelled;

pub const UINT32_END: u64 = 1u64 << 32;

/// 盐值搜索命中详情（供脱壳报告与控制台日志展示）。
#[derive(Clone, Debug)]
pub struct SearchHit {
    pub salt: u32,
    pub backend: String,
    pub elapsed_secs: f64,
    pub checked: u64,
}

/// CPU 验证才是候选命中的依据；在节边界传播取消，不能把取消当成坏密钥。
pub(crate) fn verify(sections: &[StoredSection], salt: Option<u32>, task: &Task) -> Result<()> {
    task.check()?;
    ensure!(!sections.is_empty(), "no sections to verify");
    for section in sections {
        task.check()?;
        let result = decode(section, salt, false);
        task.check()?;
        result?;
    }
    Ok(())
}

/// 先验证无盐（16 字节裸种子），失败时挑选最小非空 RC4 节做全 32 位盐值搜索。
pub fn search(sections: &[StoredSection], task: &Task) -> Result<Option<SearchHit>> {
    task.check()?;
    ensure!(!sections.is_empty(), "no sections to search");
    for section in sections {
        let descriptor = &section.descriptor;
        ensure!(section.ciphertext.len() == descriptor.packed_size, "section {} stored length mismatch", descriptor.index);
        if descriptor.packed_size != 0 {
            ensure!(descriptor.expanded_size != 0, "section {} has empty declared output", descriptor.index);
            ensure!(descriptor.flags & 1 != 0 || descriptor.packed_size == descriptor.expanded_size, "section {} uncompressed size mismatch", descriptor.index);
        }
    }
    if verify(sections, None, task).is_ok() {
        return Ok(None);
    }
    task.check()?;
    // 未加密节的损坏无法通过换盐值修复，必须在枚举前报告。
    for section in sections.iter().filter(|s| s.descriptor.flags & 8 == 0 || s.ciphertext.is_empty()) {
        task.check()?;
        decode(section, None, false)?;
    }
    let screen = sections
        .iter()
        .filter(|s| s.descriptor.flags & 8 != 0 && !s.ciphertext.is_empty())
        .min_by_key(|s| s.ciphertext.len())
        .context(tr!("未找到可用于盐值搜索的非空 RC4 加密节", "no nonempty RC4 section available for salt search"))?;

    #[cfg(windows)]
    match super::d3d11_search::search(sections, screen, task) {
        Ok(Some(hit)) => return Ok(Some(hit)),
        Ok(None) => {
            anyhow::bail!("{}", tr!("全 32 位盐值空间均未通过节 CRC-32 与 LZ 校验", "no salt passed section CRC-32 and LZ verification"));
        }
        Err(err) if is_cancelled(&err) => return Err(err),
        Err(err) => {
            task.put(Line::warn(
                Cat::Key,
                trf!("Direct3D 11 GPU 搜索不可用，回退至多核 CPU：{err:#}", "Direct3D 11 GPU search unavailable, falling back to CPU: {err:#}"),
            ));
        }
    }

    super::cpu_search::search(sections, screen, task).map(Some)
}
