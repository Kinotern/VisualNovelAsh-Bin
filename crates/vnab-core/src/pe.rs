//! 面向引擎识别证据的极简 PE 读取器：解析节表与文件映射的节数据。
//!
//! 格式布局（小端序）：`MZ` 头（0x3C 处为 `e_lfanew`）→ `PE\0\0` → COFF 头（20 字节：
//! +2 为 `NumberOfSections`，+16 为 `SizeOfOptionalHeader`）→ Optional Header → 节表（每项 40 字节：
//! `Name[8]`、`VirtualSize`、`VirtualAddress`、+16 `SizeOfRawData`、+20 `PointerToRawData`）。
//!
//! `MZ` 文件要么是合法 PE 映像，要么是其他已知格式（`e_lfanew` 处为 `NE`/`LE`/`LX`，或重定位表
//! 位于 0x40 之前的纯 DOS 程序），否则按损坏报错而非忽略。插件内若因宿主通信失败无法完成检索，
//! 错误记录在 [`PeImage::fault`] 中并导致识别失败。

use std::ops::Range;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Context as _, Result, bail};

/// 单个节的名称及其在文件中的字节区间。
#[derive(Debug, Clone)]
pub struct Section {
    pub name: String,
    range: Range<usize>,
}

/// 已解析 PE 映像的底层存储：内存映射文件（避免复制大型 EXE）或自有字节缓冲区。
#[derive(Debug, Clone)]
enum Backing {
    Owned(Vec<u8>),
    Mmap(Arc<memmap2::Mmap>),
}

impl Backing {
    fn as_slice(&self) -> &[u8] {
        match self {
            Backing::Owned(v) => v.as_slice(),
            Backing::Mmap(m) => m.as_ref(),
        }
    }
}

/// 已解析的可执行文件 / DLL（仅保留引擎识别所需元数据）。
#[derive(Debug, Clone)]
pub struct PeImage {
    pub sections: Vec<Section>,
    bytes: Backing,
    /// 最后一个节之后的全部附加数据（加壳启动器常将真实程序体附于 overlay）。
    overlay: Range<usize>,
    /// 若存在节的原始数据超出文件末尾（文件被截断）则为 `true`：已存在的字节仍照常扫描，
    /// 仅在无引擎命中时向识别流程报告截断。
    pub truncated: bool,
    /// 插件侧代理标记：实际字节与检索由宿主持有并执行。
    remote: bool,
    fault: OnceLock<String>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at.checked_add(2)?)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

impl PeImage {
    /// 解析 PE 字节；非 PE 文件（无 `MZ` 或其他已知可执行格式）返回 `Ok(None)`，
    /// PE 头损坏时返回错误。
    pub fn parse(b: Vec<u8>) -> Result<Option<Self>> {
        Self::parse_backing(Backing::Owned(b))
    }

    fn parse_backing(backing: Backing) -> Result<Option<Self>> {
        let b = backing.as_slice();
        if b.get(..2) != Some(b"MZ") {
            return Ok(None);
        }
        let broken = |what: &str| -> Result<Option<Self>> { bail!("{}", trf!("PE 头已损坏：{what}", "broken PE header: {what}")) };
        let Some(pe) = u32_at(b, 0x3C).map(|v| v as usize) else { return broken("e_lfanew") };
        match b.get(pe..pe.saturating_add(4)) {
            Some(b"PE\0\0") => {}
            Some(s) if matches!(&s[..2], b"NE" | b"LE" | b"LX") => return Ok(None),
            // 纯 DOS 程序：重定位表起始于 0x40 之前，不可能包含扩展 PE 头。
            _ if u16_at(b, 0x18).is_some_and(|r| r < 0x40) => return Ok(None),
            _ => return broken(&trf!("0x{pe:X} 处没有 PE 标记", "no PE signature at 0x{pe:X}")),
        }
        let Some(coff) = pe.checked_add(4) else { return broken("COFF") };
        let (Some(count), Some(opt_size)) = (coff.checked_add(2).and_then(|o| u16_at(b, o)), coff.checked_add(16).and_then(|o| u16_at(b, o))) else {
            return broken("COFF");
        };
        let Some(table) = coff.checked_add(20).and_then(|o| o.checked_add(usize::from(opt_size))) else { return broken("section table") };
        let mut sections = Vec::with_capacity(usize::from(count));
        let (mut file_end, mut truncated) = (0usize, false);
        for i in 0..usize::from(count) {
            let Some(s) = i.checked_mul(40).and_then(|d| table.checked_add(d)) else {
                return broken(&trf!("节表第 {i} 项在文件外", "section table entry {i} is past the end"));
            };
            let Some(raw) = s.checked_add(40).and_then(|e| b.get(s..e)) else {
                return broken(&trf!("节表第 {i} 项在文件外", "section table entry {i} is past the end"));
            };
            let name = String::from_utf8_lossy(&raw[..8]).trim_end_matches('\0').to_owned();
            let (Some(size), Some(ptr)) = (u32_at(raw, 16), u32_at(raw, 20)) else { return broken("section") };
            let (size, ptr) = (size as usize, ptr as usize);
            if size > 0 {
                let end = ptr.saturating_add(size);
                truncated |= end > b.len();
                let end = end.min(b.len());
                file_end = file_end.max(end);
                sections.push(Section { name, range: ptr.min(end)..end });
            } else {
                sections.push(Section { name, range: 0..0 });
            }
        }
        let overlay = file_end..b.len();
        Ok(Some(Self { sections, bytes: backing, overlay, truncated, remote: false, fault: OnceLock::new() }))
    }

    /// 构造指向宿主当前待识别映像的远端占位对象（供插件使用）。
    pub(crate) fn remote() -> Self {
        Self { sections: Vec::new(), bytes: Backing::Owned(Vec::new()), overlay: 0..0, truncated: false, remote: true, fault: OnceLock::new() }
    }

    /// 内存映射并解析 PE 文件；非 PE 映像返回 `Ok(None)`。
    pub fn open(path: &Path) -> Result<Option<Self>> {
        let file = std::fs::File::open(path).with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))?;
        let len = file.metadata().with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))?.len();
        // 跳过 0 字节文件（系统 mmap 会报错）；不足 2 字节不可能包含 `MZ` 头。
        if len < 2 {
            return Ok(None);
        }
        // SAFETY: the game directory is read-only; mapping a static executable for read-only marker inspection.
        let mmap = unsafe { memmap2::Mmap::map(&file) }.with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))?;
        Self::parse_backing(Backing::Mmap(Arc::new(mmap))).map_err(|e| e.context(path.display().to_string()))
    }

    /// 返回单个节的文件字节切片。
    #[must_use]
    pub fn data(&self, s: &Section) -> &[u8] {
        self.bytes.as_slice().get(s.range.clone()).unwrap_or_default()
    }

    /// 记录无法完成的检索错误，供识别流程失败时上报。
    pub fn fail(&self, e: &anyhow::Error) {
        let _ = self.fault.set(format!("{e:#}"));
    }

    /// 返回首个检索失败记录。
    #[must_use]
    pub fn fault(&self) -> Option<&str> {
        self.fault.get().map(String::as_str)
    }

    fn remote_has(&self, marker: &[u8], overlay: bool) -> bool {
        crate::plugin::guest::pe_has(marker, overlay).unwrap_or_else(|e| {
            self.fail(&e);
            false
        })
    }

    /// 检查 overlay 区域是否包含 `marker`（ASCII 匹配）。
    #[must_use]
    pub fn overlay_has(&self, marker: &[u8]) -> bool {
        if marker.is_empty() {
            return false;
        }
        if self.remote {
            return self.remote_has(marker, true);
        }
        let overlay = self.bytes.as_slice().get(self.overlay.clone()).unwrap_or_default();
        memchr::memmem::find(overlay, marker).is_some()
    }

    /// 检查任意节是否包含 ASCII 或 UTF-16LE 形式的 `marker`（ASCII 不区分大小写）。
    #[must_use]
    pub fn has(&self, marker: &[u8]) -> bool {
        if marker.is_empty() {
            return false;
        }
        if self.remote {
            return self.remote_has(marker, false);
        }
        let all_ascii = marker.iter().all(|&b| b < 0x80);
        // 快路径：marker 不含 ASCII 字母时，不区分大小写等价于精确 SIMD `memmem`。
        if !marker.iter().any(u8::is_ascii_alphabetic) {
            let ascii_finder = memchr::memmem::Finder::new(marker);
            let wide_buf = all_ascii.then(|| widen_ascii(marker));
            let wide_finder = wide_buf.as_deref().map(memchr::memmem::Finder::new);
            return self
                .sections
                .iter()
                .map(|s| self.data(s))
                .any(|data| ascii_finder.find(data).is_some() || wide_finder.as_ref().is_some_and(|f| f.find(data).is_some()));
        }

        // 否则选取含非零字节的最长连续非字母锚点，
        // 先用 SIMD `memmem` / `memchr` 过滤候选位置，再做不区分大小写复核。
        let anchor = longest_non_alpha_anchor(marker);
        let mlen = marker.len();
        let wlen = all_ascii.then(|| mlen.checked_mul(2)).flatten();

        if let Some((off, sub_len)) = anchor {
            let sub = &marker[off..off + sub_len];
            let tail = mlen - (off + sub_len);
            let ascii_finder = memchr::memmem::Finder::new(sub);
            let wide_sub = all_ascii.then(|| widen_ascii(sub));
            let wide_finder = wide_sub.as_deref().map(memchr::memmem::Finder::new);
            let woff = off * 2;
            let wsub_len = sub_len * 2;
            return self.sections.iter().map(|s| self.data(s)).any(|data| {
                if mlen <= data.len() {
                    let hay = &data[off..data.len() - tail];
                    if ascii_finder.find_iter(hay).any(|at| data[at..at + mlen].eq_ignore_ascii_case(marker)) {
                        return true;
                    }
                }
                if let (Some(wlen), Some(wf)) = (wlen, &wide_finder)
                    && wlen <= data.len()
                {
                    let wtail = wlen - (woff + wsub_len);
                    let hay = &data[woff..data.len() - wtail];
                    if wf.find_iter(hay).any(|at| eq_utf16le_ascii_ci(&data[at..at + wlen], marker)) {
                        return true;
                    }
                }
                false
            });
        }

        // 所有非零字节均为 ASCII 字母：对首字母使用 SIMD `memchr2` 扫描候选。
        let off = marker.iter().position(u8::is_ascii_alphabetic).unwrap_or(0);
        let lo = marker[off].to_ascii_lowercase();
        let hi = marker[off].to_ascii_uppercase();
        let tail = mlen - 1 - off;
        let woff = off * 2;
        self.sections.iter().map(|s| self.data(s)).any(|data| {
            if mlen <= data.len() {
                let hay = &data[off..data.len() - tail];
                if memchr::memchr2_iter(lo, hi, hay).any(|at| data[at..at + mlen].eq_ignore_ascii_case(marker)) {
                    return true;
                }
            }
            if let Some(wlen) = wlen
                && wlen <= data.len()
            {
                let wtail = wlen - 1 - woff;
                let hay = &data[woff..data.len() - wtail];
                if memchr::memchr2_iter(lo, hi, hay).any(|at| data[at + woff + 1] == 0 && eq_utf16le_ascii_ci(&data[at..at + wlen], marker)) {
                    return true;
                }
            }
            false
        })
    }
}

fn widen_ascii(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 2);
    for &b in s {
        out.push(b);
        out.push(0);
    }
    out
}

fn eq_utf16le_ascii_ci(slice: &[u8], marker: &[u8]) -> bool {
    slice.as_chunks::<2>().0.iter().zip(marker).all(|(&[b0, b1], m)| b1 == 0 && b0 < 0x80 && b0.eq_ignore_ascii_case(m))
}

fn longest_non_alpha_anchor(marker: &[u8]) -> Option<(usize, usize)> {
    let mut best: Option<(usize, usize)> = None;
    let mut i = 0;
    while i < marker.len() {
        if marker[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        let start = i;
        let mut has_nonzero = false;
        while i < marker.len() && !marker[i].is_ascii_alphabetic() {
            has_nonzero |= marker[i] != 0;
            i += 1;
        }
        let len = i - start;
        if has_nonzero && best.is_none_or(|(_, bl)| len > bl) {
            best = Some((start, len));
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn image() -> Vec<u8> {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x18] = 0x40;
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46..0x48].copy_from_slice(&1u16.to_le_bytes());
        // Optional Header 大小为 0，节表位于 0x40 + 24。
        let t = 0x40 + 24;
        b[t..t + 5].copy_from_slice(b".data");
        b[t + 16..t + 20].copy_from_slice(&0x40u32.to_le_bytes());
        b[t + 20..t + 24].copy_from_slice(&0x100u32.to_le_bytes());
        b[0x100..0x106].copy_from_slice(b"Hello!");
        b[0x110..0x118].copy_from_slice(&[b'a', 0, b'b', 0, b'c', 0, b'd', 0]);
        b
    }

    #[test]
    fn finds_ascii_and_utf16_markers() {
        let mut b = image();
        b.extend(std::iter::repeat_n(0, 70 << 20));
        b.extend(b"TAIL");
        let pe = PeImage::parse(b).unwrap().unwrap();
        assert!(pe.has(b"hello"));
        assert!(pe.has(b"ABCD"));
        assert!(!pe.has(b"missing"));
        // 完整扫描 overlay，即使超过 64 MiB 也能命中。
        assert!(pe.overlay_has(b"TAIL") && !pe.truncated);
        assert!(PeImage::parse(b"not a pe".to_vec()).unwrap().is_none());
    }

    #[test]
    fn other_executables_and_broken_ones() {
        // 纯 DOS 程序与 16 位 Windows NE 程序均不属于 PE 映像。
        let mut dos = vec![0u8; 0x80];
        dos[..2].copy_from_slice(b"MZ");
        dos[0x18] = 0x1C;
        assert!(PeImage::parse(dos).unwrap().is_none());
        let mut ne = image();
        ne[0x40..0x44].copy_from_slice(b"NE\0\0");
        assert!(PeImage::parse(ne).unwrap().is_none());
        // 越界扩展头或截断节表应判为 PE 损坏。
        let mut bad = image();
        bad[0x40..0x44].copy_from_slice(b"XX\0\0");
        assert!(PeImage::parse(bad).is_err());
        assert!(PeImage::parse(image()[..0x60].to_vec()).is_err());
        // 节数据越过文件尾时：扫描已有部分并标记 `truncated`。
        let cut = PeImage::parse(image()[..0x108].to_vec()).unwrap().unwrap();
        assert!(cut.truncated && cut.has(b"hello"));
    }

    #[test]
    fn zero_raw_size_section_does_not_hide_overlay() {
        let mut b = vec![0u8; 0x200];
        b[..2].copy_from_slice(b"MZ");
        b[0x18] = 0x40;
        b[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
        b[0x40..0x44].copy_from_slice(b"PE\0\0");
        b[0x46..0x48].copy_from_slice(&2u16.to_le_bytes());
        let t = 0x40 + 24;
        // 节 0：常规 `.data` 节（0x100..0x140）。
        b[t..t + 5].copy_from_slice(b".data");
        b[t + 16..t + 20].copy_from_slice(&0x40u32.to_le_bytes());
        b[t + 20..t + 24].copy_from_slice(&0x100u32.to_le_bytes());
        // 节 1：`.bss` 节（`SizeOfRawData = 0` 且 `PointerToRawData` 很大）。
        let t2 = t + 40;
        b[t2..t2 + 4].copy_from_slice(b".bss");
        b[t2 + 16..t2 + 20].copy_from_slice(&0u32.to_le_bytes());
        b[t2 + 20..t2 + 24].copy_from_slice(&0x1000_0000u32.to_le_bytes());
        b[0x100..0x104].copy_from_slice(b"EDGE");
        b[0x13F] = b'Z';
        b[0x180..0x184].copy_from_slice(b"OVLY");
        let pe = PeImage::parse(b).unwrap().unwrap();
        assert!(!pe.truncated);
        assert!(pe.has(b"edge") && pe.has(b"z"));
        assert!(pe.overlay_has(b"OVLY") && !pe.overlay_has(b"ovly"));
    }

    #[test]
    fn mmap_open_empty_and_anchor_variants() {
        let dir = std::env::temp_dir().join(format!("vnab-pe-mmap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let empty = dir.join("empty.exe");
        std::fs::write(&empty, b"").unwrap();
        assert!(PeImage::open(&empty).unwrap().is_none());

        let one = dir.join("one.exe");
        std::fs::write(&one, b"M").unwrap();
        assert!(PeImage::open(&one).unwrap().is_none());

        let mut img = image();
        img[0x120..0x12D].copy_from_slice(b"TVP(KIRIKIRI)");
        img[0x130..0x138].copy_from_slice(&[b'.', 0, b'x', 0, b'p', 0, b'3', 0]);
        img[0x138..0x13C].copy_from_slice(b"1234");
        img.extend_from_slice(b"OVER_MARK");
        let exe = dir.join("game.exe");
        std::fs::write(&exe, &img).unwrap();
        {
            let pe = PeImage::open(&exe).unwrap().unwrap();
            assert!(!pe.has(b""));
            assert!(!pe.overlay_has(b""));
            assert!(pe.has(b"hello!"));
            assert!(pe.has(b"tvp(kirikiri)"));
            assert!(pe.has(b".XP3"));
            assert!(pe.has(b"1234"));
            assert!(pe.has(b"abcd"));
            assert!(!pe.has(b"1235"));
            assert!(pe.overlay_has(b"OVER_MARK"));
            assert!(!pe.overlay_has(b"over_mark"));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
