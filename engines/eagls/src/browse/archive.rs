//! 浏览用的封包与位置：`NAME.idx` + `NAME.pak` 一对是一个封包，封包里的成员、虚拟文件夹是引擎位置（[`EaglsLoc`]）。
//!
//! 封包只在看到它的时候才打开，列表只读索引；成员内容在预览时才读。游戏自己的封包内存映射，
//! 工作目录里的（如 archive\out 里回封出来的）每次按需读文件，免得占着文件、之后回封时替换不了。

use std::any::Any;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use vnab_core::browse::EngineLoc;

use super::groups::Node;
use crate::crypt::Keys;
use crate::game;
use crate::pak::{self, Archive, Index};

/// 封包的数据在哪。
enum Data {
    /// 游戏目录里的：内存映射。
    Mapped(Archive),
    /// 别处的：每次读的时候打开 `.pak`。
    Disk,
}

/// 打开的封包。
pub struct OpenArchive {
    /// `NAME.idx` 的路径。
    pub path: PathBuf,
    pub pak: PathBuf,
    pub index: Index,
    /// 所属游戏的密钥（成员的脚本、图片用数据密钥解）。
    pub keys: Keys,
    /// 所属游戏的目录。
    pub root: PathBuf,
    /// 封包在 `EAGLS.INI` 里的类别（打开时缓存，免得逐成员归一化路径）。
    pub category: Option<crate::ini::Category>,
    data: Data,
}

impl OpenArchive {
    /// 打开；`mapped` 时内存映射 `.pak`。
    pub fn open(idx: &Path, keys: Keys, root: &Path, category: Option<crate::ini::Category>, mapped: bool) -> Result<Self> {
        let pak = pak::pak_of(idx).with_context(|| trf!("{} 旁边没有同名的 .pak", "no .pak next to {}", idx.display()))?;
        let (index, data) = if mapped {
            let arc = Archive::open(idx, &keys.index)?;
            (arc.index.clone(), Data::Mapped(arc))
        } else {
            (Index::open_cached(idx, &keys.index)?, Data::Disk)
        };
        Ok(Self { path: idx.to_path_buf(), pak, index, keys, root: root.to_path_buf(), category, data })
    }

    /// 封包名（`.idx` 的文件名）。
    pub fn name(&self) -> String {
        game::file_name(&self.path)
    }

    pub fn entry(&self, i: usize) -> Result<&pak::Entry> {
        self.index.entries.get(i).context(tr!("成员序号越界", "member index out of range"))
    }

    /// 成员的一段：从 `pos` 起最多读满 `buf`，返回读到的字节数（到成员末尾为止）。
    pub fn read_at(&self, i: usize, pos: u64, buf: &mut [u8]) -> Result<usize> {
        let e = self.entry(i)?;
        let n = usize::try_from(e.size.saturating_sub(pos)).unwrap_or(usize::MAX).min(buf.len());
        if n == 0 {
            return Ok(0);
        }
        let dst = buf.get_mut(..n).context(tr!("缓冲区越界", "buffer out of range"))?;
        match &self.data {
            Data::Mapped(arc) => {
                let from = usize::try_from(pos)?;
                let src = arc.read(i)?.get(from..from + n).with_context(|| trf!("{} 的数据超出了封包", "data of {} runs past the archive", e.name))?;
                dst.copy_from_slice(src);
            }
            Data::Disk => {
                let mut f = std::fs::File::open(&self.pak).with_context(|| trf!("无法打开 {}", "Cannot open {}", self.pak.display()))?;
                f.seek(SeekFrom::Start(e.offset + pos))?;
                f.read_exact(dst).with_context(|| trf!("{} 的数据超出了封包", "data of {} runs past the archive", e.name))?;
            }
        }
        Ok(n)
    }

    /// 第 `i` 个成员的原始数据（没解密的）。
    pub fn read(&self, i: usize) -> Result<Vec<u8>> {
        match &self.data {
            Data::Mapped(arc) => Ok(arc.read(i)?.to_vec()),
            Data::Disk => {
                let e = self.entry(i)?;
                let mut buf = vec![0; usize::try_from(e.size)?];
                let n = self.read_at(i, 0, &mut buf)?;
                buf.truncate(n);
                Ok(buf)
            }
        }
    }
}

/// 封包里的位置。
#[derive(Clone)]
pub enum EaglsLoc {
    /// 封包的成员。
    Entry { arc: Arc<OpenArchive>, index: usize },
    /// 封包里的虚拟文件夹（见 [`super::groups`]）：封包里并没有它，只是把成员分开看。
    /// `path` 是从封包往下各层文件夹的名字。
    Group { arc: Arc<OpenArchive>, node: Arc<Node>, path: Vec<String> },
}

impl EaglsLoc {
    pub fn arc(&self) -> &Arc<OpenArchive> {
        match self {
            EaglsLoc::Entry { arc, .. } | EaglsLoc::Group { arc, .. } => arc,
        }
    }
}

impl EngineLoc for EaglsLoc {
    fn key(&self) -> String {
        match self {
            EaglsLoc::Entry { arc, index } => format!("{}#{index}", arc.path.display()),
            EaglsLoc::Group { arc, path, .. } => format!("{}#/{}", arc.path.display(), path.join("/")),
        }
    }

    fn name(&self) -> String {
        match self {
            EaglsLoc::Entry { arc, .. } => format!("{}\\{}", arc.name(), self.file_name()),
            EaglsLoc::Group { arc, path, .. } => format!("{}\\{}", arc.name(), path.join("\\")),
        }
    }

    fn file_name(&self) -> String {
        match self {
            EaglsLoc::Entry { arc, index } => arc.index.entries.get(*index).map_or_else(String::new, |e| e.name.clone()),
            EaglsLoc::Group { node, .. } => node.label(),
        }
    }

    fn is_container(&self) -> bool {
        matches!(self, EaglsLoc::Group { .. })
    }

    fn game_root(&self) -> Option<PathBuf> {
        Some(self.arc().root.clone())
    }

    fn read(&self) -> Result<Vec<u8>> {
        match self {
            EaglsLoc::Entry { arc, index } => arc.read(*index),
            EaglsLoc::Group { .. } => {
                anyhow::bail!("{}", tr!("这是封包里的虚拟文件夹，不是文件", "This is a virtual folder inside an archive, not a file"))
            }
        }
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

/// 是不是封包的索引：扩展名 `.idx` 的文件，旁边有同名的 `.pak`。
pub fn is_archive(path: &Path) -> bool {
    path.is_file() && game::ext_of(&game::file_name(path)) == "idx" && pak::pak_of(path).is_some()
}
