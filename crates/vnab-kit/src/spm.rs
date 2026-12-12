//! `SPM VER-2.00 / 2.02`：图集切片 + 帧动画元数据（`SPM.pac` 的 869 个成员）。
//!
//! ```text
//! char[13]  "SPM VER-2.0x\0"
//! i32       numPageData
//!   页：numChipData, pageWidth, pageHeight, pageRect(4×i32), pageOption(u32),
//!       rotateCenterX, rotateCenterY, hitFlag(u32)
//!       命中块（hitFlag 置位的槽）：hitRect(4×i32) + 3×i32
//!       chip：imageNo, dstRect(4×i32), chipWidth, chipHeight, srcRect(4×i32),
//!             drawOption(u32), drawOptionValue(u32), option
//! i32 numImageData → cstring imageName[]
//! i32 patPageNum
//! i32 numAnimData → 动画：cstring animName, numPat, rotDir, revDir,
//!                   帧：waitFrame + pageNo[patPageNum]
//! ```
//!
//! `2.02`（样本里只有 `MenuHelp.spm`）每条变长记录尾部多 1 字节。

use anyhow::{Context, Result, bail};
use vnab_core::{tr, trf};

const HEADER: usize = 13;

/// 图集页。
#[derive(Debug, Clone, Default)]
pub struct Page {
    pub chips: i32,
    pub width: i32,
    pub height: i32,
    pub rect: [i32; 4],
    pub option: u32,
    pub hit_flag: u32,
    pub chip_rows: Vec<Chip>,
}

/// 页内切片。
#[derive(Debug, Clone, Default)]
pub struct Chip {
    pub image_no: i32,
    pub dst: [i32; 4],
    pub width: i32,
    pub height: i32,
    pub src: [i32; 4],
    pub draw_option: u32,
    pub draw_option_value: u32,
    pub option: i32,
}

/// 动画。
#[derive(Debug, Clone, Default)]
pub struct Anim {
    pub name: String,
    pub rotate: i32,
    pub reverse: i32,
    pub pats: Vec<(i32, Vec<i32>)>,
}

/// 解析结果。
#[derive(Debug, Clone, Default)]
pub struct Spm {
    pub version: String,
    pub major: u8,
    pub minor: u8,
    pub pages: Vec<Page>,
    pub images: Vec<String>,
    pub pat_page: i32,
    pub anims: Vec<Anim>,
    /// 实际吃掉的字节数（自检用）。
    pub parsed: usize,
}

impl Spm {
    /// 概览文本（`Body::Info` 用）。
    #[must_use]
    pub fn summary(&self) -> Vec<String> {
        let chips: i32 = self.pages.iter().map(|p| p.chips.max(0)).sum();
        let mut out = vec![
            trf!(
                "SPM {} · {} 页 · {} 切片 · {} 图集 · {} 动画",
                "SPM {} · {} pages · {} chips · {} atlases · {} animations",
                self.version,
                self.pages.len(),
                chips,
                self.images.len(),
                self.anims.len()
            ),
            String::new(),
            trf!("图集：{}", "Atlases: {}", if self.images.is_empty() { tr!("（无）", "(none)").to_owned() } else { self.images.join(tr!("、", ", ")) }),
        ];
        for (i, p) in self.pages.iter().enumerate() {
            out.push(trf!(
                "页 {i:<3} {}×{}  矩形({}, {})  切片 {}  option 0x{:X}  hit 0x{:X}",
                "page {i:<3} {}×{}  rect({}, {})  {} chips  option 0x{:X}  hit 0x{:X}",
                p.width,
                p.height,
                p.rect[0],
                p.rect[1],
                p.chips,
                p.option,
                p.hit_flag
            ));
        }
        for a in &self.anims {
            let frames: Vec<String> = a
                .pats
                .iter()
                .map(|(wait, pages)| trf!("{}帧/{}", "{} frames/{}", wait, pages.iter().map(ToString::to_string).collect::<Vec<_>>().join(",")))
                .collect();
            out.push(trf!("动画 {:<28} rot {} rev {}  {}", "animation {:<28} rot {} rev {}  {}", a.name, a.rotate, a.reverse, frames.join("  ")));
        }
        out
    }

    /// 表格行：`类型 / 名字 / 尺寸 / 细节`。
    #[must_use]
    pub fn rows(&self) -> Vec<Vec<String>> {
        let mut rows = Vec::new();
        for (i, p) in self.pages.iter().enumerate() {
            rows.push(vec![
                tr!("页", "page").into(),
                i.to_string(),
                format!("{}×{}", p.width, p.height),
                trf!("切片 {} · 矩形 ({}, {}, {}, {})", "{} chips · rect ({}, {}, {}, {})", p.chips, p.rect[0], p.rect[1], p.rect[2], p.rect[3]),
            ]);
        }
        for (pi, p) in self.pages.iter().enumerate() {
            for (ci, c) in p.chip_rows.iter().enumerate() {
                rows.push(vec![
                    tr!("切片", "chip").into(),
                    format!("{pi}/{ci}"),
                    format!("{}×{}", c.width, c.height),
                    trf!(
                        "图集 #{} · src ({}, {}, {}, {}) · dst ({}, {}, {}, {})",
                        "atlas #{} · src ({}, {}, {}, {}) · dst ({}, {}, {}, {})",
                        c.image_no,
                        c.src[0],
                        c.src[1],
                        c.src[2],
                        c.src[3],
                        c.dst[0],
                        c.dst[1],
                        c.dst[2],
                        c.dst[3]
                    ),
                ]);
            }
        }
        for a in &self.anims {
            rows.push(vec![
                tr!("动画", "anim").into(),
                a.name.clone(),
                trf!("{} 帧", "{} frames", a.pats.len()),
                format!("rot {} rev {} · {}", a.rotate, a.reverse, a.pats.iter().map(|(w, _)| w.to_string()).collect::<Vec<_>>().join("/")),
            ]);
        }
        rows
    }
}

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
    pad: usize,
}

impl Cur<'_> {
    fn i32(&mut self) -> Result<i32> {
        let end = self.p + 4;
        let b = self.d.get(self.p..end).with_context(|| trf!("SPM：读取越界 @{}", "SPM: read out of bounds @{}", self.p))?;
        self.p = end;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn u32(&mut self) -> Result<u32> {
        self.i32().map(|v| v as u32)
    }

    fn rect(&mut self) -> Result<[i32; 4]> {
        Ok([self.i32()?, self.i32()?, self.i32()?, self.i32()?])
    }

    fn skip_pad(&mut self) {
        self.p += self.pad;
    }

    fn cstr(&mut self) -> Result<String> {
        let rest = self.d.get(self.p..).context(tr!("SPM：字符串越界", "SPM: string out of bounds"))?;
        let end = rest.iter().position(|&b| b == 0).context(tr!("SPM：字符串未终止", "SPM: unterminated string"))?;
        let raw = &rest[..end];
        self.p += end + 1;
        if let Ok(text) = std::str::from_utf8(raw) {
            return Ok(text.to_owned());
        }
        let (text, _, _) = encoding_rs::SHIFT_JIS.decode(raw);
        Ok(text.into_owned())
    }
}

/// 解析一份 SPM。
pub fn parse(data: &[u8]) -> Result<Spm> {
    if data.len() < HEADER || !data.starts_with(b"SPM VER-") {
        bail!("{}", tr!("不是 SPM 文件", "not an SPM file"));
    }
    let version = data[..HEADER].split(|&b| b == 0).next().unwrap_or(&data[..HEADER]);
    let version = String::from_utf8_lossy(version).into_owned();
    let major = data[8].wrapping_sub(b'0');
    let minor: u8 = std::str::from_utf8(&data[10..12]).ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let mut c = Cur { d: data, p: HEADER, pad: usize::from(minor >= 2) };

    let mut out = Spm { version, major, minor, ..Spm::default() };

    let n_pages = c.i32()?;
    if !(0..=16384).contains(&n_pages) {
        bail!("{}", trf!("SPM：页数异常 {n_pages}", "SPM: invalid page count {n_pages}"));
    }
    for _ in 0..n_pages {
        let mut page = Page { chips: c.i32()?, width: c.i32()?, height: c.i32()?, rect: c.rect()?, option: c.u32()?, ..Page::default() };
        c.i32()?; // rotateCenterX
        c.i32()?; // rotateCenterY
        page.hit_flag = c.u32()?;
        c.skip_pad();
        for bit in 0..32 {
            if page.hit_flag & (1 << bit) != 0 {
                c.rect()?;
                c.i32()?;
                c.i32()?;
                c.i32()?;
                c.skip_pad();
            }
        }
        if page.chips > 1024 {
            bail!("{}", trf!("SPM：切片数异常 {}", "SPM: invalid chip count {}", page.chips));
        }
        for _ in 0..page.chips.max(0) {
            let chip = Chip {
                image_no: c.i32()?,
                dst: c.rect()?,
                width: c.i32()?,
                height: c.i32()?,
                src: c.rect()?,
                draw_option: c.u32()?,
                draw_option_value: c.u32()?,
                option: c.i32()?,
            };
            c.skip_pad();
            page.chip_rows.push(chip);
        }
        out.pages.push(page);
    }

    let n_images = c.i32()?;
    if !(0..=1024).contains(&n_images) {
        bail!("{}", trf!("SPM：图集数异常 {n_images}", "SPM: invalid atlas count {n_images}"));
    }
    for _ in 0..n_images {
        out.images.push(c.cstr()?);
    }

    out.pat_page = c.i32()?;
    let n_anims = c.i32()?;
    if !(0..=1024).contains(&n_anims) {
        bail!("{}", trf!("SPM：动画数异常 {n_anims}", "SPM: invalid animation count {n_anims}"));
    }
    for _ in 0..n_anims {
        let mut a = Anim { name: c.cstr()?, rotate: 0, reverse: 0, pats: Vec::new() };
        let n_pat = c.i32()?;
        a.rotate = c.i32()?;
        a.reverse = c.i32()?;
        let frames = n_pat & 0xFFFF;
        if !(0..=1024).contains(&frames) {
            bail!("{}", trf!("SPM：帧数异常 {frames}", "SPM: invalid frame count {frames}"));
        }
        for _ in 0..frames {
            let wait = c.i32()?;
            let mut pages = Vec::new();
            for _ in 0..out.pat_page.max(0) {
                pages.push(c.i32()?);
            }
            a.pats.push((wait, pages));
        }
        out.anims.push(a);
    }

    out.parsed = c.p;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn build(minor: u8) -> Vec<u8> {
        let pad = usize::from(minor >= 2);
        let mut v = Vec::new();
        v.extend_from_slice(b"SPM VER-2.0");
        v.push(b'0' + minor);
        v.push(0);
        v.extend_from_slice(&1i32.to_le_bytes()); // 1 页
        v.extend_from_slice(&1i32.to_le_bytes()); // chips
        v.extend_from_slice(&64i32.to_le_bytes()); // w
        v.extend_from_slice(&32i32.to_le_bytes()); // h
        for n in [0i32, 0, 64, 32] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        v.extend_from_slice(&0u32.to_le_bytes()); // option
        v.extend_from_slice(&0i32.to_le_bytes()); // rot x
        v.extend_from_slice(&0i32.to_le_bytes()); // rot y
        v.extend_from_slice(&0u32.to_le_bytes()); // hit flag
        v.extend(std::iter::repeat_n(0u8, pad));
        // 1 chip
        v.extend_from_slice(&0i32.to_le_bytes()); // imageNo
        for n in [0i32, 0, 16, 16] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        v.extend_from_slice(&16i32.to_le_bytes());
        v.extend_from_slice(&16i32.to_le_bytes());
        for n in [0i32, 0, 16, 16] {
            v.extend_from_slice(&n.to_le_bytes());
        }
        v.extend_from_slice(&0u32.to_le_bytes());
        v.extend_from_slice(&256u32.to_le_bytes());
        v.extend_from_slice(&0i32.to_le_bytes());
        v.extend(std::iter::repeat_n(0u8, pad));
        // images
        v.extend_from_slice(&1i32.to_le_bytes());
        v.extend_from_slice(b"Backlog.png\0");
        // anims
        v.extend_from_slice(&1i32.to_le_bytes()); // patPageNum
        v.extend_from_slice(&1i32.to_le_bytes()); // numAnimData
        v.extend_from_slice(b"idle\0");
        v.extend_from_slice(&1i32.to_le_bytes()); // numPat
        v.extend_from_slice(&0i32.to_le_bytes());
        v.extend_from_slice(&0i32.to_le_bytes());
        v.extend_from_slice(&2i32.to_le_bytes()); // waitFrame
        v.extend_from_slice(&0i32.to_le_bytes()); // pageNo[0]
        v
    }

    #[test]
    fn parses_both_minors() {
        for minor in [0u8, 2] {
            let s = parse(&build(minor)).unwrap();
            assert_eq!(s.minor, minor);
            assert_eq!(s.pages.len(), 1);
            assert_eq!(s.pages[0].chip_rows.len(), 1);
            assert_eq!(s.images, vec!["Backlog.png".to_owned()]);
            assert_eq!(s.anims[0].name, "idle");
            assert_eq!(s.parsed, build(minor).len(), "2.0{minor} 应正好吃完整份");
        }
    }

    #[test]
    fn rejects_foreign() {
        assert!(parse(b"PAC VER-1.00\0\0\0\0").is_err());
    }

    #[test]
    fn decodes_shift_jis_expression_names() {
        let mut cur = Cur { d: b"\x93\x7B\x82\xE8A\0", p: 0, pad: 0 };
        assert_eq!(cur.cstr().unwrap(), "怒りA");
    }

    #[test]
    fn summary_follows_language() {
        let sample = parse(&build(0)).unwrap();
        let zh = vnab_core::i18n::with_zh(true, || sample.summary().join("\n"));
        let en = vnab_core::i18n::with_zh(false, || sample.summary().join("\n"));
        assert!(zh.contains("1 页") && zh.contains("图集："));
        assert!(en.contains("1 pages") && en.contains("Atlases:"));
        assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)));
    }
}
