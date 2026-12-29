//! PAC 容器（`PAC VER-1.00`）：GX4 / NeXAS 的封包格式。
//!
//! 布局：
//! ```text
//! 0x00  "PAC VER-1.00"   12 字节
//! 0x0C  0                4 字节
//! 0x10  条目流，首尾相接，读到 EOF
//! ```
//!
//! 条目有两种变体（同一份数据里只会出现一种，靠整链自检判定）：
//!
//! | 变体 | 条目头 | 负载起点 |
//! | --- | --- | --- |
//! | 旧（`SPM.pac`） | `name[32]` + `i64 self_off` + `i64 len` | `self_off + 16` |
//! | 通用 | `name[32]` + `i64 self_off` + `u16` + `i64 len` + `u16` | `self_off + 20` |
//!
//! 变体里那两个 `u16` 是写盘工具留下的「值低 16 位」冗余副本，读时跳过。
//! `self_off` 恒等于该字段自身的绝对偏移（可当断言用）。

use std::io::{BufWriter, Seek, Write};
use std::path::Path;

use anyhow::{Context, Result};
use memmap2::Mmap;

/// 文件头魔术。
pub const MAGIC: &[u8] = b"PAC VER-1.00";
/// 文件头长度（魔术 12 + 4 字节 0）。
pub const HEADER_LEN: usize = 16;
/// 条目名字段长度。
pub const NAME_LEN: usize = 32;

/// 条目整数域变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Variant {
    /// 8 字节整数域，负载在 `self_off + 16`（`SPM.pac`）。
    Legacy,
    /// 10 字节整数域（`i64 + 冗余 u16`），负载在 `self_off + 20`。
    Generic,
}

impl Variant {
    const fn field(self) -> usize {
        match self {
            Variant::Legacy => 8,
            Variant::Generic => 10,
        }
    }

    const fn data_bias(self) -> u64 {
        match self {
            Variant::Legacy => 16,
            Variant::Generic => 20,
        }
    }
}

/// 一个封包成员。
#[derive(Debug, Clone)]
pub struct Entry {
    pub name: String,
    /// 负载在文件内的绝对偏移。
    pub offset: u64,
    /// 负载长度。
    pub length: u64,
}

/// 负载种类（按首字节判定，不解内容）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Payload {
    /// `UnityFS` 资产束。
    Bundle,
    /// QuickLZ 容器（`Stand_c.pac`）。
    Qlz,
    /// `SPM VER-2.0x` 图集元数据。
    Spm,
    /// 认不出来的二进制。
    Unknown,
}

/// 按负载首字节判定种类。
#[must_use]
pub fn sniff(payload: &[u8]) -> Payload {
    if payload.starts_with(b"UnityFS") {
        Payload::Bundle
    } else if payload.starts_with(b"SPM VER") {
        Payload::Spm
    } else if matches!(payload.first(), Some(0x5E | 0x5F)) && payload.len() >= 9 {
        Payload::Qlz
    } else {
        Payload::Unknown
    }
}

/// 已打开的只读封包（mmap）。
pub struct PacArchive {
    map: Mmap,
    variant: Variant,
    entries: Vec<Entry>,
}

impl std::fmt::Debug for PacArchive {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacArchive").field("variant", &self.variant).field("entries", &self.entries.len()).field("size", &self.map.len()).finish()
    }
}

impl PacArchive {
    /// 打开并解析条目表。
    pub fn open(path: &Path) -> Result<Self> {
        let file = std::fs::File::open(path).with_context(|| path.display().to_string())?;
        // SAFETY: 只读映射；文件由调用方保证不被并发改写（游戏目录是只读的）。
        let map = unsafe { Mmap::map(&file) }.with_context(|| path.display().to_string())?;
        let variant = detect(&map)?.with_context(|| trf!("{} 不是 PAC VER-1.00 封包", "{} is not a PAC VER-1.00 archive", path.display()))?;
        let entries = parse(&map, variant)?;
        Ok(Self { map, variant, entries })
    }
    pub const fn variant(&self) -> Variant {
        self.variant
    }

    #[must_use]
    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    #[must_use]
    pub fn file_size(&self) -> u64 {
        self.map.len() as u64
    }

    /// 取第 `i` 个成员的负载（未解压、未解码）。
    pub fn payload(&self, i: usize) -> Result<&[u8]> {
        let e = self.entries.get(i).with_context(|| trf!("成员下标越界：{i}", "member index out of bounds: {i}"))?;
        slice(&self.map, e.offset, e.length)
    }

    /// 按名字找成员下标（大小写不敏感，兼容引擎自身的 `ToUpper` 查表）。
    #[must_use]
    pub fn index_of(&self, name: &str) -> Option<usize> {
        self.entries.iter().position(|e| e.name.eq_ignore_ascii_case(name))
    }

    /// 整链自检：末条负载结束位置 == 文件大小。
    #[must_use]
    pub fn chain_ok(&self) -> bool {
        match self.entries.last() {
            Some(e) => e.offset.saturating_add(e.length) == self.file_size(),
            None => false,
        }
    }

    /// 将封包重写到新文件，可选择替换一个成员的原始负载。
    /// `replacement` 为 UnityFS / SPM 原件；原条目是 QLZ 容器时自动包成未压缩 QLZ。
    pub fn repack_one(&self, output: &Path, replacement: Option<(&str, &[u8])>) -> Result<()> {
        if self.entries.is_empty() {
            anyhow::bail!("{}", tr!("PAC：空封包不可回封", "PAC: empty archive cannot be repacked"));
        }
        if let Some((name, _)) = replacement
            && self.index_of(name).is_none()
        {
            anyhow::bail!("{}", trf!("PAC：没有成员 {name}", "PAC: member {name} not found"));
        }
        let file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(output)
            .with_context(|| trf!("回封输出必须是新文件：{}", "repack output must be a new file: {}", output.display()))?;
        let mut out = BufWriter::new(file);
        out.write_all(&self.map[..HEADER_LEN])?;
        let field = self.variant.field();
        let hdr = NAME_LEN + field * 2;
        for (i, entry) in self.entries.iter().enumerate() {
            let original = self.payload(i)?;
            let chosen = replacement.filter(|(name, _)| entry.name.eq_ignore_ascii_case(name)).map(|(_, data)| data);
            let mut wrapped = None;
            if let Some(data) = chosen
                && crate::qlz::is_qlz(original)
                && !crate::qlz::is_qlz(data)
            {
                let len = i32::try_from(data.len()).context(tr!("QLZ 未压缩替换数据超过 2 GiB", "uncompressed QLZ replacement exceeds 2 GiB"))?;
                let mut bytes = Vec::with_capacity(data.len() + 9);
                bytes.push(crate::qlz::TAG_STORED);
                bytes.extend_from_slice(&len.checked_add(9).context(tr!("QLZ 长度溢出", "QLZ length overflow"))?.to_le_bytes());
                bytes.extend_from_slice(&len.to_le_bytes());
                bytes.extend_from_slice(data);
                wrapped = Some(bytes);
            }
            let payload = wrapped.as_deref().or(chosen).unwrap_or(original);
            let at = out.stream_position()?;
            let self_off = at.checked_add(NAME_LEN as u64).context(tr!("PAC 偏移溢出", "PAC offset overflow"))?;
            let length = i64::try_from(payload.len()).context(tr!("PAC 成员过大", "PAC member too large"))?;
            let mut head = vec![0u8; hdr];
            let old_head = usize::try_from(entry.offset)
                .context(tr!("PAC 偏移过大", "PAC offset too large"))?
                .checked_sub(hdr)
                .context(tr!("PAC 头偏移异常", "invalid PAC header offset"))?;
            head[..NAME_LEN].copy_from_slice(self.map.get(old_head..old_head + NAME_LEN).context(tr!("PAC 原头越界", "original PAC header out of bounds"))?);
            head[NAME_LEN..NAME_LEN + 8].copy_from_slice(&i64::try_from(self_off)?.to_le_bytes());
            head[NAME_LEN + field..NAME_LEN + field + 8].copy_from_slice(&length.to_le_bytes());
            if self.variant == Variant::Generic {
                head[NAME_LEN + 8..NAME_LEN + 10].copy_from_slice(&(self_off as u16).to_le_bytes());
                head[NAME_LEN + field + 8..NAME_LEN + field + 10].copy_from_slice(&(length as u16).to_le_bytes());
            }
            out.write_all(&head)?;
            out.write_all(payload)?;
        }
        out.flush()?;
        out.into_inner()?.sync_all()?;
        Ok(())
    }
}

fn slice(map: &[u8], off: u64, len: u64) -> Result<&[u8]> {
    let start = usize::try_from(off).context(tr!("偏移过大", "offset too large"))?;
    let n = usize::try_from(len).context(tr!("长度过大", "length too large"))?;
    let end = start.checked_add(n).context(tr!("偏移溢出", "offset overflow"))?;
    map.get(start..end).with_context(|| trf!("负载越界：0x{start:X}+{n}", "payload out of bounds: 0x{start:X}+{n}"))
}

/// 判定变体：能整链走到 EOF 且首条负载魔术对得上的那个。
fn detect(map: &[u8]) -> Result<Option<Variant>> {
    if map.len() < HEADER_LEN || !map.starts_with(MAGIC) {
        return Ok(None);
    }
    for v in [Variant::Generic, Variant::Legacy] {
        if let Ok(entries) = parse(map, v)
            && let Some(last) = entries.last()
            && last.offset.checked_add(last.length) == Some(map.len() as u64)
        {
            return Ok(Some(v));
        }
    }
    Ok(None)
}

/// 只读文件头判定（识别用，不解析负载）：`Ok(None)` = 不是 PAC。
pub fn probe_head(head: &[u8]) -> bool {
    head.len() >= HEADER_LEN && head.starts_with(MAGIC)
}

fn parse(map: &[u8], variant: Variant) -> Result<Vec<Entry>> {
    let field = variant.field();
    let bias = variant.data_bias();
    let hdr = NAME_LEN + field * 2;
    let total = map.len() as u64;
    let mut out = Vec::new();
    let mut pos: u64 = HEADER_LEN as u64;
    while pos <= total.saturating_sub(hdr as u64) {
        let start = usize::try_from(pos).context(tr!("偏移过大", "offset too large"))?;
        let raw = &map[start..start + hdr];
        let name_end = raw[..NAME_LEN].iter().position(|&b| b == 0).unwrap_or(NAME_LEN);
        let name = String::from_utf8_lossy(&raw[..name_end]).into_owned();
        let self_off = i64::from_le_bytes(raw[NAME_LEN..NAME_LEN + 8].try_into().unwrap_or_default());
        let len_off = NAME_LEN + field;
        let length = i64::from_le_bytes(raw[len_off..len_off + 8].try_into().unwrap_or_default());
        if self_off < 0 || length <= 0 {
            anyhow::bail!(
                "{}",
                trf!("条目 {name:?} 字段非法：self_off={self_off} len={length}", "entry {name:?} has invalid fields: self_off={self_off} len={length}")
            );
        }
        if self_off as u64 != pos + NAME_LEN as u64 {
            anyhow::bail!("{}", trf!("条目 {name:?} 自身偏移不符：{self_off}", "entry {name:?} has invalid self offset: {self_off}"));
        }
        let offset = (self_off as u64).checked_add(bias).context(tr!("条目负载偏移溢出", "entry payload offset overflow"))?;
        let end = offset.checked_add(length as u64).context(tr!("条目负载长度溢出", "entry payload length overflow"))?;
        if end > total {
            anyhow::bail!("{}", trf!("条目 {name:?} 越界：0x{offset:X}+{length}", "entry {name:?} out of bounds: 0x{offset:X}+{length}"));
        }
        if name.is_empty() {
            anyhow::bail!("{}", trf!("空名字条目在 0x{pos:X}", "empty entry name at 0x{pos:X}"));
        }
        out.push(Entry { name, offset, length: length as u64 });
        pos = end;
    }
    if out.is_empty() {
        anyhow::bail!("{}", tr!("没有解析出任何条目", "no entries found"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(variant: Variant, items: &[(&str, &[u8])]) -> Vec<u8> {
        let field = variant.field();
        let hdr = NAME_LEN + field * 2;
        let mut out = Vec::new();
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&[0u8; 4]);
        let mut pos = HEADER_LEN;
        for (name, data) in items {
            let mut head = vec![0u8; hdr];
            head[..name.len()].copy_from_slice(name.as_bytes());
            head[NAME_LEN..NAME_LEN + 8].copy_from_slice(&((pos + NAME_LEN) as i64).to_le_bytes());
            let len_at = NAME_LEN + field;
            head[len_at..len_at + 8].copy_from_slice(&(data.len() as i64).to_le_bytes());
            if variant == Variant::Generic {
                head[NAME_LEN + 8..NAME_LEN + 10].copy_from_slice(&((pos + NAME_LEN) as u16).to_le_bytes());
                let low = (data.len() as u16).to_le_bytes();
                head[len_at + 8..len_at + 10].copy_from_slice(&low);
            }
            out.extend_from_slice(&head);
            out.extend_from_slice(data);
            pos = out.len();
        }
        out
    }

    /// 内存里复现 `PacArchive::open` 的解析：变体嗅探 + 条目表。
    fn reparse(bytes: &[u8]) -> Option<(Variant, Vec<Entry>)> {
        let v = detect(bytes).ok()??;
        parse(bytes, v).ok().map(|e| (v, e))
    }

    #[test]
    fn parses_both_variants() {
        for v in [Variant::Legacy, Variant::Generic] {
            let bytes = build(v, &[("A", b"UnityFSaa"), ("BackLog", b"SPM VER-2.00\0")]);
            let (got, entries) = reparse(&bytes).unwrap();
            assert_eq!(got, v);
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[1].name, "BackLog");
            let e = &entries[1];
            assert_eq!(&bytes[e.offset as usize..(e.offset + e.length) as usize], b"SPM VER-2.00\0");
            assert_eq!((e.offset + e.length) as usize, bytes.len(), "末条应正好到 EOF");
        }
    }

    #[test]
    fn rejects_foreign_header() {
        assert!(detect(b"NOTAPAC0\0\0\0\0\0\0\0\0\0\0\0\0").unwrap().is_none());
        assert!(!probe_head(b"UnityFS\0\0\0\0"));
        assert!(probe_head(b"PAC VER-1.00\0\0\0\0"));
    }

    #[test]
    fn sniffs_payload() {
        assert_eq!(sniff(b"UnityFS\0\0\0"), Payload::Bundle);
        assert_eq!(sniff(b"SPM VER-2.00\0"), Payload::Spm);
        assert_eq!(sniff(&[0x5F, 0, 0, 0, 0, 0, 0, 0, 0]), Payload::Qlz);
        assert_eq!(sniff(b"????"), Payload::Unknown);
    }

    #[test]
    fn malformed_offsets_do_not_panic() {
        let mut bytes = build(Variant::Legacy, &[("A", b"UnityFSaa")]);
        bytes[HEADER_LEN + NAME_LEN..HEADER_LEN + NAME_LEN + 8].copy_from_slice(&i64::MAX.to_le_bytes());
        bytes[HEADER_LEN + NAME_LEN + 8..HEADER_LEN + NAME_LEN + 16].copy_from_slice(&i64::MAX.to_le_bytes());
        assert!(detect(&bytes).unwrap().is_none());
        let mut bytes = build(Variant::Legacy, &[("A", b"UnityFSaa")]);
        bytes[HEADER_LEN + NAME_LEN..HEADER_LEN + NAME_LEN + 8].copy_from_slice(&0i64.to_le_bytes());
        assert!(detect(&bytes).unwrap().is_none());
    }

    #[test]
    fn repack_both_variants_preserves_and_replaces() {
        for variant in [Variant::Legacy, Variant::Generic] {
            let dir = std::env::temp_dir().join(format!("vnab_gx4_pac_repack_{}_{}", std::process::id(), variant as u8));
            std::fs::create_dir_all(&dir).unwrap();
            let src = dir.join("src.pac");
            let dst = dir.join("dst.pac");
            let changed = dir.join("changed.pac");
            let original = build(variant, &[("A", b"UnityFSaa"), ("B", b"SPM VER-2.00\0")]);
            std::fs::write(&src, &original).unwrap();
            let pac = PacArchive::open(&src).unwrap();
            pac.repack_one(&dst, None).unwrap();
            assert_eq!(std::fs::read(&dst).unwrap(), original);
            pac.repack_one(&changed, Some(("A", b"UnityFSlonger"))).unwrap();
            let got = PacArchive::open(&changed).unwrap();
            assert_eq!(got.variant(), variant);
            assert!(got.chain_ok());
            assert_eq!(got.payload(0).unwrap(), b"UnityFSlonger");
            assert_eq!(got.payload(1).unwrap(), b"SPM VER-2.00\0");
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
