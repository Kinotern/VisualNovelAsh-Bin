//! 只读的 PE 视图：按虚拟地址取数据、导出表、资源。只看文件里有的内容，不装载、不执行。

use crate::io::{u16_at, u32_at};

/// 一个段。
#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    pub va: u32,
    pub raw: std::ops::Range<usize>,
    pub executable: bool,
}

/// 一个 PE 文件。
#[derive(Debug, Clone)]
pub struct Image<'a> {
    pub bytes: &'a [u8],
    pub base: u64,
    pub machine: u16,
    pub sections: Vec<Section>,
    /// 数据目录：(RVA, 长度)。
    dirs: Vec<(u32, u32)>,
}

pub const X86: u16 = 0x14C;

impl<'a> Image<'a> {
    pub fn parse(bytes: &'a [u8]) -> Option<Self> {
        if bytes.get(..2)? != b"MZ" {
            return None;
        }
        let pe = u32_at(bytes, 0x3C)? as usize;
        if bytes.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
            return None;
        }
        let coff = pe + 4;
        let count = usize::from(u16_at(bytes, coff + 2)?);
        let optional = coff + 20;
        let size = usize::from(u16_at(bytes, coff + 16)?);
        let (base, table) = match u16_at(bytes, optional)? {
            0x10B => (u64::from(u32_at(bytes, optional + 28)?), optional + 92),
            0x20B => (u64::from(u32_at(bytes, optional + 24)?) | u64::from(u32_at(bytes, optional + 28)?) << 32, optional + 108),
            _ => return None,
        };
        let n = u32_at(bytes, table)?.min(16) as usize;
        let dirs = (0..n).map(|i| Some((u32_at(bytes, table + 4 + i * 8)?, u32_at(bytes, table + 8 + i * 8)?))).collect::<Option<_>>()?;
        let mut sections = Vec::new();
        for i in 0..count {
            let s = optional + size + i * 40;
            let head = bytes.get(s..s + 40)?;
            let (len, at) = (u32_at(head, 16)? as usize, u32_at(head, 20)? as usize);
            let end = at.saturating_add(len).min(bytes.len());
            sections.push(Section {
                name: String::from_utf8_lossy(head.get(..8)?).trim_end_matches('\0').to_owned(),
                va: u32_at(head, 12)?,
                raw: at.min(end)..end,
                executable: u32_at(head, 36)? & 0x2000_0000 != 0,
            });
        }
        Some(Self { bytes, base, machine: u16_at(bytes, coff)?, sections, dirs })
    }

    pub fn data(&self, s: &Section) -> &'a [u8] {
        self.bytes.get(s.raw.clone()).unwrap_or_default()
    }

    /// 段在文件里的末尾（后面是附加数据）。
    pub fn end(&self) -> usize {
        self.sections.iter().map(|s| s.raw.end).max().unwrap_or_default()
    }

    /// 从 RVA 到所在段末尾的内容。
    pub fn at_rva(&self, rva: u32) -> Option<&'a [u8]> {
        self.sections.iter().find_map(|s| {
            let at = rva.checked_sub(s.va)? as usize;
            self.data(s).get(at..).filter(|d| !d.is_empty())
        })
    }

    /// 从虚拟地址到所在段末尾的内容。
    pub fn at(&self, va: u64) -> Option<&'a [u8]> {
        self.at_rva(u32::try_from(va.checked_sub(self.base)?).ok()?)
    }

    pub fn u32(&self, va: u64) -> Option<u32> {
        u32_at(self.at(va)?, 0)
    }

    /// 以 0 结尾的字节串。
    pub fn cstr(&self, va: u64) -> Option<&'a [u8]> {
        let b = self.at(va)?;
        b.get(..b.iter().position(|&c| c == 0)?)
    }

    /// 可执行的段：(起始虚拟地址, 内容)。
    pub fn code(&self) -> impl Iterator<Item = (u64, &'a [u8])> + '_ {
        self.sections.iter().filter(|s| s.executable).map(|s| (self.base + u64::from(s.va), self.data(s)))
    }

    /// 有没有这串字节（任何段里）。
    pub fn has(&self, marker: &[u8]) -> bool {
        self.sections.iter().any(|s| find(self.data(s), marker).is_some())
    }

    /// 导出函数的虚拟地址。
    pub fn export(&self, name: &[u8]) -> Option<u64> {
        let dir = self.at_rva(self.dirs.first().filter(|d| d.0 != 0)?.0)?;
        let n = u32_at(dir, 24)? as usize;
        let functions = self.at_rva(u32_at(dir, 28)?)?;
        let (names, ordinals) = (self.at_rva(u32_at(dir, 32)?)?, self.at_rva(u32_at(dir, 36)?)?);
        (0..n).find_map(|i| {
            let s = self.at_rva(u32_at(names, i * 4)?)?;
            if s.get(..name.len())? != name || *s.get(name.len())? != 0 {
                return None;
            }
            Some(self.base + u64::from(u32_at(functions, usize::from(u16_at(ordinals, i * 2)?) * 4)?))
        })
    }

    /// 资源（第一种语言）：返回 `(语言 ID, 内容)`。
    pub fn resource_with_lang(&self, kind: Id<'_>, name: Id<'_>) -> Option<(u16, &'a [u8])> {
        let root = self.at_rva(self.dirs.get(2).filter(|d| d.0 != 0)?.0)?;
        let is = |id: u32, want: Id<'_>| -> Option<bool> {
            Some(match want {
                Id::Number(x) => id == x,
                Id::Name(_) if id & 0x8000_0000 == 0 => false,
                Id::Name(x) => {
                    let s = (id & 0x7FFF_FFFF) as usize;
                    let len = usize::from(u16_at(root, s)?);
                    let units = (0..len).map(|k| u16_at(root, s + 2 + k * 2)).collect::<Option<Vec<u16>>>()?;
                    String::from_utf16_lossy(&units).eq_ignore_ascii_case(x)
                }
            })
        };
        let pick_entry = |dir: usize, want: Option<Id<'_>>| -> Option<(u32, usize)> {
            let n = usize::from(u16_at(root, dir + 12)?) + usize::from(u16_at(root, dir + 14)?);
            (0..n).find_map(|i| {
                let e = dir + 16 + i * 8;
                let id = u32_at(root, e)?;
                let hit = match want {
                    None => true,
                    Some(w) => is(id, w)?,
                };
                if hit { u32_at(root, e + 4).map(|v| (id, (v & 0x7FFF_FFFF) as usize)) } else { None }
            })
        };
        let (_, type_dir) = pick_entry(0, Some(kind))?;
        let (_, name_dir) = pick_entry(type_dir, Some(name))?;
        let (lang_id, leaf) = pick_entry(name_dir, None)?;
        let len = u32_at(root, leaf + 4)? as usize;
        let data = self.at_rva(u32_at(root, leaf)?)?.get(..len)?;
        Some((lang_id as u16, data))
    }

    /// 资源（第一种语言）：类型、名字是数字或字串（不分大小写）。
    pub fn resource(&self, kind: Id<'_>, name: Id<'_>) -> Option<&'a [u8]> {
        self.resource_with_lang(kind, name).map(|(_, data)| data)
    }
}

impl<'a> Image<'a> {
    /// 枚举指定资源类型下的全部条目（每项取第一种语言）：`(资源名或编号, 语言 ID, 内容)`。
    pub fn resources_of_with_lang(&self, kind: Id<'_>) -> Vec<(ResName, u16, &'a [u8])> {
        let Some(root) = self.dirs.get(2).filter(|d| d.0 != 0).and_then(|d| self.at_rva(d.0)) else { return Vec::new() };
        let decode_name = |id: u32| -> Option<ResName> {
            if id & 0x8000_0000 == 0 {
                Some(ResName::Number(id))
            } else {
                let s = (id & 0x7FFF_FFFF) as usize;
                let len = usize::from(u16_at(root, s)?);
                let units = (0..len).map(|k| u16_at(root, s + 2 + k * 2)).collect::<Option<Vec<u16>>>()?;
                Some(ResName::Name(String::from_utf16_lossy(&units)))
            }
        };
        let list = |dir: usize| -> Vec<(u32, u32)> {
            let n = u16_at(root, dir + 12).map_or(0, usize::from) + u16_at(root, dir + 14).map_or(0, usize::from);
            (0..n).filter_map(|i| Some((u32_at(root, dir + 16 + i * 8)?, u32_at(root, dir + 20 + i * 8)?))).collect()
        };
        let matches_kind = |id: u32| -> bool {
            match (kind, decode_name(id)) {
                (Id::Number(x), Some(ResName::Number(y))) => x == y,
                (Id::Name(x), Some(ResName::Name(y))) => y.eq_ignore_ascii_case(x),
                _ => false,
            }
        };
        let Some((_, type_off)) = list(0).into_iter().find(|&(id, off)| off & 0x8000_0000 != 0 && matches_kind(id)) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (name_id, name_off) in list((type_off & 0x7FFF_FFFF) as usize) {
            if name_off & 0x8000_0000 == 0 {
                continue;
            }
            let Some(name) = decode_name(name_id) else { continue };
            let lang_dir = (name_off & 0x7FFF_FFFF) as usize;
            let Some((lang_id, leaf_off)) = list(lang_dir).into_iter().find(|&(_, off)| off & 0x8000_0000 == 0) else {
                continue;
            };
            let leaf = leaf_off as usize;
            let (Some(rva), Some(len)) = (u32_at(root, leaf), u32_at(root, leaf + 4)) else { continue };
            if let Some(data) = self.at_rva(rva).and_then(|d| d.get(..len as usize)) {
                out.push((name, lang_id as u16, data));
            }
        }
        out
    }

    /// 一项数字资源的各种语言：(语言号, 内容)。没有资源目录、没有这一项的是空。
    pub fn resource_languages(&self, kind: u32, name: u32) -> Vec<(u32, &'a [u8])> {
        let Some(root) = self.dirs.get(2).filter(|d| d.0 != 0).and_then(|d| self.at_rva(d.0)) else { return Vec::new() };
        // 目录里的各项：(名字或号, 下一层或叶子)。
        let list = |dir: usize| -> Vec<(u32, u32)> {
            let n = u16_at(root, dir + 12).map_or(0, usize::from) + u16_at(root, dir + 14).map_or(0, usize::from);
            (0..n).filter_map(|i| Some((u32_at(root, dir + 16 + i * 8)?, u32_at(root, dir + 20 + i * 8)?))).collect()
        };
        let sub = |dir: usize, id: u32| list(dir).into_iter().find(|e| e.0 == id).map(|e| (e.1 & 0x7FFF_FFFF) as usize);
        let Some(names) = sub(0, kind).and_then(|d| sub(d, name)) else { return Vec::new() };
        list(names)
            .into_iter()
            .filter_map(|(lang, leaf)| {
                let leaf = (leaf & 0x7FFF_FFFF) as usize;
                let len = u32_at(root, leaf + 4)? as usize;
                Some((lang, self.at_rva(u32_at(root, leaf)?)?.get(..len)?))
            })
            .collect()
    }
}

/// 资源的类型或名字（查询用）。
#[derive(Debug, Clone, Copy)]
pub enum Id<'a> {
    Number(u32),
    Name(&'a str),
}

/// 枚举出来的资源名或数字编号。
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ResName {
    Number(u32),
    Name(String),
}

impl std::fmt::Display for ResName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResName::Number(n) => write!(f, "{n}"),
            ResName::Name(s) => f.write_str(s),
        }
    }
}

/// 识别 SoftDenchi 拼接外壳（首 PE 含 `SoftDenchi`，段尾之后紧接完整的第二份宿主 PE），
/// 命中时返回宿主 PE 切片与解析结果；不执行代码、不改盘。
pub(crate) fn unwrap_softdenchi<'a>(bytes: &'a [u8], first: &Image<'a>) -> Option<(&'a [u8], Image<'a>)> {
    let has_marker = first.sections.iter().any(|s| first.data(s).windows(10).any(|w| w.eq_ignore_ascii_case(b"SoftDenchi")));
    if !has_marker {
        return None;
    }
    let start = first.end();
    let tail = bytes.get(start..)?;
    for (pos, pair) in tail.windows(2).enumerate() {
        if pair != b"MZ" {
            continue;
        }
        let cand = &tail[pos..];
        if let Some(host) = Image::parse(cand) {
            return Some((cand, host));
        }
    }
    None
}

/// 只读映射并截取 PE 头与各段（截至 `Image::end()`），跳过附在 exe 末尾的数 GB 自解压封包；
/// 若命中 SoftDenchi 拼接外壳则自动剥离并返回宿主 PE。文件不是合法 PE 时返回 `Ok(None)`。
pub(crate) fn read_pe(path: &std::path::Path) -> anyhow::Result<Option<Vec<u8>>> {
    read_pe_with_overlay(path, 0).map(|opt| opt.map(|(pe, _)| pe))
}

/// 读取 PE 时的外壳来源：区分原生直读、同级 `.crack.exe`、可静态脱壳的外壳，以及只读 SoftDenchi 拼接壳。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeOrigin {
    /// 原始 PE 文件本身（无外层壳）。
    Direct,
    /// 通过同级 `<stem>.crack.<ext>` 读取的已脱壳宿主 PE。
    SiblingCrack(std::path::PathBuf),
    /// 经内置静态脱壳器在内存中剥离外壳的宿主 PE（SteamStub / MPRESS / SdWrap / Enigma）。
    StaticUnpacked(String),
    /// 未被静态脱壳器覆盖的 SoftDenchi 拼接外壳（内嵌文件只读）。
    SoftDenchi,
}

impl PeOrigin {
    /// 此来源的内嵌文件是否允许基于原生或脱壳 PE 安全回写到 `workplace/archive/out/`。
    #[must_use]
    pub(crate) fn is_editable(&self) -> bool {
        !matches!(self, Self::SoftDenchi)
    }

    /// 供 PE 概要预览页展示的外壳描述（原生直读返回 `None`）。
    #[must_use]
    pub(crate) fn wrapper_note(&self) -> Option<String> {
        match self {
            Self::Direct => None,
            Self::SiblingCrack(path) => {
                let name = path.file_name().map_or_else(|| ".crack.exe".to_owned(), |n| n.to_string_lossy().into_owned());
                Some(trf!(
                    "已加载同级脱壳版 {name}（修改将安全输出到 {}）",
                    "Loaded sibling unpacked {name} (edits write safely to {})",
                    vnab_core::workplace::ARCHIVE_OUT.note()
                ))
            }
            Self::StaticUnpacked(packer) => Some(trf!(
                "{packer}（已内存静态脱壳，修改将基于脱壳版安全输出到 {}）",
                "{packer} (statically unpacked in memory; edits write unpacked PE safely to {})",
                vnab_core::workplace::ARCHIVE_OUT.note()
            )),
            Self::SoftDenchi => Some(tr!("SoftDenchi 拼接壳（内嵌文件只读）", "SoftDenchi concatenated wrapper (embedded files read-only)").to_owned()),
        }
    }

    /// 供单个内嵌文件属性页展示的写回基底说明（原生直读返回 `None`）。
    #[must_use]
    pub(crate) fn write_back_note(&self) -> Option<String> {
        match self {
            Self::Direct => None,
            Self::SiblingCrack(path) => {
                let name = path.file_name().map_or_else(|| ".crack.exe".to_owned(), |n| n.to_string_lossy().into_owned());
                Some(trf!("基于同级脱壳版 {name} 回写", "patched from sibling unpacked {name}"))
            }
            Self::StaticUnpacked(packer) => Some(trf!("自动剥离 {packer} 壳后回写", "auto-unpacked from {packer} before patching")),
            Self::SoftDenchi => Some(tr!("只读（SoftDenchi 拼接壳，需先脱壳后再修改）", "Read-only (SoftDenchi wrapper; unpack first to edit)").to_owned()),
        }
    }
}

/// `read_pe_with_overlay_wrapped` 返回的 PE 映像、附加区字节与外层壳来源。
pub(crate) struct PeWithOverlay {
    pub pe: Vec<u8>,
    pub overlay: Vec<u8>,
    pub origin: PeOrigin,
}

/// 只读映射并截取 PE 本体段，以及紧随 `Image::end()` 之后最多 `max_overlay` 字节的附加数据（如 KrKr2 `XOPT_EMBED_AREA_`）。
/// 若首 PE 为 SoftDenchi 拼接外壳或支持静态脱壳的壳，则自动剥离并切到宿主 PE 本体与宿主附加区。
pub(crate) fn read_pe_with_overlay(path: &std::path::Path, max_overlay: usize) -> anyhow::Result<Option<(Vec<u8>, Vec<u8>)>> {
    read_pe_with_overlay_wrapped(path, max_overlay).map(|opt| opt.map(|p| (p.pe, p.overlay)))
}

/// 同 [`read_pe_with_overlay`]，同时返回 [`PeOrigin`] 以区分原生 PE、同级 `.crack.exe`、静态可脱壳外壳与只读 SoftDenchi 拼接壳。
///
/// 优先使用同目录已有的 `<原名>.crack.exe`；若首 PE 为支持静态解壳的壳（MPRESS / SdWrap / Enigma Protector / SteamStub）
/// 或未覆盖的 SoftDenchi 拼接外壳，在内存中剥离后返回宿主 PE 与附加区。
pub(crate) fn read_pe_with_overlay_wrapped(path: &std::path::Path, max_overlay: usize) -> anyhow::Result<Option<PeWithOverlay>> {
    use anyhow::Context as _;
    const SDWRAP_INLINE_MAX: usize = 256 << 20;
    let crack_path = vnab_core::unpack::sibling_crack_path(path);
    let open_path = crack_path.as_deref().unwrap_or(path);
    let file = std::fs::File::open(open_path).with_context(|| trf!("无法读取 {}", "cannot read {}", open_path.display()))?;
    if file.metadata().with_context(|| trf!("无法读取 {}", "cannot read {}", open_path.display()))?.len() < 64 {
        return Ok(None);
    }
    // SAFETY: read-only mapping of the game executable; the game directory is never modified.
    let map = unsafe { memmap2::Mmap::map(&file) }.with_context(|| trf!("无法读取 {}", "cannot read {}", open_path.display()))?;
    let Some(first) = Image::parse(&map) else { return Ok(None) };
    let split_pe = |buf: &[u8], img: &Image<'_>, origin: PeOrigin| -> PeWithOverlay {
        let end = img.end().min(buf.len());
        let pe = buf.get(..end).unwrap_or_default().to_vec();
        let ov_end = end.saturating_add(max_overlay).min(buf.len());
        let overlay = buf.get(end..ov_end).unwrap_or_default().to_vec();
        PeWithOverlay { pe, overlay, origin }
    };
    if crack_path.is_none()
        && open_path.extension().is_some_and(|e| e.eq_ignore_ascii_case("exe"))
        && let Some(packer) = vnab_core::unpack::detect(&map)
        && packer.kind != vnab_core::unpack::PackerKind::EnigmaEvb
        && (packer.kind != vnab_core::unpack::PackerKind::SdWrap || map.len() <= SDWRAP_INLINE_MAX)
    {
        let unpacked = vnab_core::unpack::unpack(&map)
            .with_context(|| trf!("{} 静态脱壳失败（{}）", "Static unpack failed for {} ({})", open_path.display(), packer.name))?;
        if let Some(img) = Image::parse(&unpacked.bytes) {
            let label = if packer.version.is_empty() { packer.name } else { format!("{} {}", packer.name, packer.version) };
            return Ok(Some(split_pe(&unpacked.bytes, &img, PeOrigin::StaticUnpacked(label))));
        }
    }
    if let Some((slice, img)) = unwrap_softdenchi(&map, &first) {
        return Ok(Some(split_pe(slice, &img, PeOrigin::SoftDenchi)));
    }
    let origin = match crack_path {
        Some(crack) => PeOrigin::SiblingCrack(crack),
        None => PeOrigin::Direct,
    };
    Ok(Some(split_pe(&map, &first, origin)))
}

/// 找一串字节第一次出现的位置。
pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    let (&first, rest) = needle.split_first()?;
    let mut at = 0;
    while let Some(i) = hay.get(at..)?.iter().position(|&b| b == first) {
        let start = at + i;
        if hay.get(start + 1..start + needle.len()) == Some(rest) {
            return Some(start);
        }
        at = start + 1;
    }
    None
}

/// 一串字节出现的全部位置。
pub fn find_all<'a>(hay: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    let mut at = 0;
    std::iter::from_fn(move || {
        let i = at + find(hay.get(at..)?, needle)?;
        at = i + 1;
        Some(i)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_bytes() {
        assert_eq!(find(b"aabab", b"ab"), Some(1));
        assert_eq!(find(b"aab", b"abc"), None);
        assert_eq!(find(b"", b"a"), None);
        assert_eq!(find_all(b"abab", b"ab").collect::<Vec<_>>(), [0, 2]);
        assert!(Image::parse(b"MZ").is_none());
    }
}
