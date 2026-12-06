//! 图片修图流程里成员的写法（[`vnab_kit::pic`]）：`pic\png`、`pic\fix_finish`、`pic\new` 下面是 `<封包>\<成员>`，
//! `<封包>` 是封包文件名（和 `archive\unpack` 一样，如 `image.int`）；游戏目录里的散文件是 [`LOOSE`]，成员是它相对游戏目录的路径。
//! 预览、立绘查看器在 `pic\new` 里有对应的图时显示它（[`vnab_core::workplace::localized`]）。

use std::path::Path;

use anyhow::Result;

use crate::game::Target;
use crate::merged::Src;

/// 游戏目录里散放的图在 pic 目录里的“封包”名。
pub const LOOSE: &str = "loose";

/// 资源在 pic 目录里的 (封包, 成员)。
pub fn key_of(t: &Target) -> (String, String) {
    match t {
        Target::Member { int, index } => (int.name(), int.archive.entries[*index].name.clone()),
        Target::Loose { rel, .. } => (LOOSE.to_owned(), rel.clone()),
    }
}

/// 游戏自己的文件在 pic 目录里的 (封包, 成员)：游戏目录里的封包成员、游戏目录下的散文件；别处的没有。
pub fn key_of_src(root: &Path, src: &Src) -> Option<(String, String)> {
    match src {
        Src::Member(a, i) if a.path.parent() == Some(root) => Some((a.name(), a.archive.entries.get(*i)?.name.clone())),
        Src::Member(..) => None,
        Src::Loose(p) => Some((LOOSE.to_owned(), p.strip_prefix(root).ok()?.to_string_lossy().replace('/', "\\"))),
    }
}

/// `pic\new` 里这个文件的汉化图（只看原图时、没有时 None）。
pub fn localized(work: &Path, key: Option<&(String, String)>) -> Result<Option<Vec<u8>>> {
    match key {
        Some((a, m)) => vnab_core::workplace::localized(work, a, m),
        None => Ok(None),
    }
}

/// 只读 `pic\new` 里汉化图的前 `max_len` 字节（读取 HG `stdinfo` 头用，避免整张图读入内存）。
pub fn localized_head(work: &Path, key: Option<&(String, String)>, max_len: usize) -> Result<Option<Vec<u8>>> {
    if vnab_core::workplace::originals_only() {
        return Ok(None);
    }
    let Some((a, m)) = key else { return Ok(None) };
    let p = vnab_core::workplace::pic_new(work, a, m)?;
    let file = match std::fs::File::open(&p) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display()))),
    };
    let mut buf = Vec::with_capacity(max_len);
    std::io::Read::read_to_end(&mut std::io::Read::take(file, max_len as u64), &mut buf)
        .map_err(|e| anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", p.display())))?;
    Ok(Some(buf))
}
