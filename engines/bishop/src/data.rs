//! BISHOP 引擎配置文件、鉴赏表、存档数据与纯 Rust RFC 1321 MD5 摘要实现。
//!
//! 覆盖：
//! - `bsxx.ini`：4 个 NUL 结尾 UTF-16LE 字符串 + 8 字节运行标志（`sub_436C00`, RVA `0x36C00`）；
//! - `bsxx.cfg`：CP932 分节 INI 配置（`sub_4406E0`, RVA `0x406E0`）；
//! - `cg.dat`：`CCGGallery` v1 / v2 多层 CG 鉴赏表（`sub_465A20`, RVA `0x65A20`）；
//! - `scene.dat`：UTF-8 CSV 场景回想表（`sub_47B2D0`, RVA `0x7B2D0`）；
//! - `save/no%03d` 与 `save/common.dat`：字节码段 MD5 校验头、128×96 BGRA 缩略图与 UTF-16LE 元数据；
//! - `define.bsa` 内 `scene_name.db` 等 UTF-8 定义表文本解析；
//! - 纯 Rust RFC 1321 MD5（零外部密码学 crate 依赖）。

use std::collections::BTreeMap;
use std::fmt::Write as _;

use anyhow::{Context as _, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use vnab_core::browse::Frame;
use vnab_core::encoding::{self, Codepage};

// ============================================================================
// 纯 Rust RFC 1321 MD5
// ============================================================================

const MD5_SHIFT: [u32; 64] = [
    7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11,
    16, 23, 4, 11, 16, 23, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
];

const MD5_K: [u32; 64] = [
    0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122,
    0xfd987193, 0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6,
    0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60,
    0xbebfbc70, 0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039,
    0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1, 0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
];

/// 计算字节切片的 RFC 1321 MD5 摘要（16 字节）。
#[must_use]
pub fn md5(data: &[u8]) -> [u8; 16] {
    let mut state: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];

    let compress = |st: &mut [u32; 4], block: &[u8; 64]| {
        let mut m = [0u32; 16];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            m[i] = u32::from_le_bytes(*chunk);
        }
        let [mut a, mut b, mut c, mut d] = *st;
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) & 15),
                32..=47 => (b ^ c ^ d, (3 * i + 5) & 15),
                _ => (c ^ (b | !d), (7 * i) & 15),
            };
            let tmp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(MD5_K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(MD5_SHIFT[i]));
            a = tmp;
        }
        st[0] = st[0].wrapping_add(a);
        st[1] = st[1].wrapping_add(b);
        st[2] = st[2].wrapping_add(c);
        st[3] = st[3].wrapping_add(d);
    };

    let (chunks, rem) = data.as_chunks::<64>();
    for chunk in chunks {
        compress(&mut state, chunk);
    }

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut tail = [0u8; 128];
    tail[..rem.len()].copy_from_slice(rem);
    tail[rem.len()] = 0x80;
    let total_tail = if rem.len() < 56 { 64 } else { 128 };
    tail[total_tail - 8..total_tail].copy_from_slice(&bit_len.to_le_bytes());

    for blk in tail[..total_tail].as_chunks::<64>().0 {
        compress(&mut state, blk);
    }

    let mut out = [0u8; 16];
    for (i, word) in state.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// 计算字节切片的 32 字符小写十六进制 MD5 字符串（与引擎 `sub_473240` 一致）。
#[must_use]
pub fn md5_hex(data: &[u8]) -> String {
    let digest = md5(data);
    let mut s = String::with_capacity(32);
    for b in digest {
        let _ = write!(s, "{b:02x}");
    }
    s
}

// ============================================================================
// UTF-16LE 读取辅助
// ============================================================================

/// 从 `buf` 的 `pos` 字节处读取以 `0x0000` 结尾的 UTF-16LE 字符串，并推进 `pos` 越过终止符。
pub fn read_utf16le_nul(buf: &[u8], pos: &mut usize) -> Result<String> {
    let mut units = Vec::new();
    while *pos + 2 <= buf.len() {
        let u = u16::from_le_bytes([buf[*pos], buf[*pos + 1]]);
        *pos += 2;
        if u == 0 {
            return Ok(String::from_utf16_lossy(&units));
        }
        units.push(u);
    }
    bail!("{}", tr!("UTF-16LE 字符串缺少 NUL 终止符", "UTF-16LE string missing NUL terminator"))
}

/// 从定长 UTF-16LE 缓冲区读取到首个 NUL 终止符之前的字符串。
#[must_use]
pub fn read_utf16le_fixed(buf: &[u8]) -> String {
    let mut units = Vec::with_capacity(buf.len() / 2);
    for ch in buf.as_chunks::<2>().0 {
        let u = u16::from_le_bytes(*ch);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    String::from_utf16_lossy(&units)
}

/// 将字符串按 NUL 结尾 UTF-16LE 编码追加到目标缓冲。
pub fn push_utf16le_nul(dst: &mut Vec<u8>, s: &str) {
    for u in s.encode_utf16() {
        dst.extend_from_slice(&u.to_le_bytes());
    }
    dst.extend_from_slice(&0u16.to_le_bytes());
}

// ============================================================================
// bsxx.ini（二进制启动参数：4 个 UTF-16LE 字符串 + 8 字节标志）
// ============================================================================

/// `bsxx.ini` 解析结构（`sub_436C00`, RVA `0x36C00`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BsxxIni {
    /// 单实例互斥体名 / 窗口类名（`CSystemParameter+4`）。
    pub mutex_name: String,
    /// 主窗口标题（`CSystemParameter+32`）。
    pub window_title: String,
    /// 主角默认姓氏（`\A` 宏替换值）。
    pub hero_surname: String,
    /// 主角默认名字（`\B` 宏替换值）。
    pub hero_given_name: String,
    /// 4 字节运行控制标志（`+116..+119`）。
    pub flags: [u8; 4],
    /// 超时/自动推进间隔参数（`+120`，单位毫秒）。
    pub timeout_ms: u16,
    /// 功能位掩码（`+122`）。
    pub feature_mask: u16,
}

impl BsxxIni {
    /// 解析 `bsxx.ini` 二进制数据。
    pub fn parse(data: &[u8]) -> Result<Self> {
        let mut pos = 0usize;
        let mutex_name = read_utf16le_nul(data, &mut pos).context("bsxx.ini mutex_name")?;
        let window_title = read_utf16le_nul(data, &mut pos).context("bsxx.ini window_title")?;
        let hero_surname = read_utf16le_nul(data, &mut pos).context("bsxx.ini hero_surname")?;
        let hero_given_name = read_utf16le_nul(data, &mut pos).context("bsxx.ini hero_given_name")?;
        ensure!(
            pos + 8 <= data.len(),
            "{}",
            trf!("bsxx.ini 尾部标志区不足 8 字节（剩余 {} 字节）", "bsxx.ini trailing flags shorter than 8 bytes ({} left)", data.len().saturating_sub(pos))
        );
        let flags = [data[pos], data[pos + 1], data[pos + 2], data[pos + 3]];
        let timeout_ms = u16::from_le_bytes([data[pos + 4], data[pos + 5]]);
        let feature_mask = u16::from_le_bytes([data[pos + 6], data[pos + 7]]);
        Ok(Self { mutex_name, window_title, hero_surname, hero_given_name, flags, timeout_ms, feature_mask })
    }

    /// 重编码回 `bsxx.ini` 二进制格式。
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(96);
        push_utf16le_nul(&mut out, &self.mutex_name);
        push_utf16le_nul(&mut out, &self.window_title);
        push_utf16le_nul(&mut out, &self.hero_surname);
        push_utf16le_nul(&mut out, &self.hero_given_name);
        out.extend_from_slice(&self.flags);
        out.extend_from_slice(&self.timeout_ms.to_le_bytes());
        out.extend_from_slice(&self.feature_mask.to_le_bytes());
        out
    }

    /// 导出带 `#! ` 工具说明头的结构化 TOML。
    pub fn to_toml_string(&self) -> Result<String> {
        let mut out = String::new();
        out.push_str("#! BISHOP bsxx.ini\n");
        out.push_str("#! UTF-16LE startup metadata (mutex_name, window_title, \\A surname, \\B given_name)\n\n");
        out.push_str(&toml::to_string_pretty(self)?);
        Ok(out)
    }
}

// ============================================================================
// bsxx.cfg（CP932 分节 INI 配置）
// ============================================================================

/// `bsxx.cfg` 解析结果（`sub_4406E0`, RVA `0x406E0`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BsxxCfg {
    pub screen_width: Option<u32>,
    pub screen_height: Option<u32>,
    pub thumbnail_ratio: Option<f64>,
    pub fontface: Option<String>,
    pub eudc_fontface: Option<String>,
    pub font_size: Option<u32>,
    pub line_length: Option<u32>,
    pub number_of_lines: Option<u32>,
    pub bg_signature: Option<String>,
    pub hair_suffix: Option<String>,
    pub liquid_mode: Option<String>,
    /// 全部节的有序键值表（保留原始键顺序与字面值）。
    pub sections: BTreeMap<String, BTreeMap<String, String>>,
}

impl BsxxCfg {
    /// 从原始 CP932 字节解析 `bsxx.cfg`。
    pub fn parse(data: &[u8]) -> Result<Self> {
        let text = encoding::decode(data, Codepage::Cp932);
        Self::parse_text(&text)
    }

    /// 从已解码文本解析 `bsxx.cfg`（支持 `;` 注释）。
    pub fn parse_text(text: &str) -> Result<Self> {
        let mut cfg = Self::default();
        let mut cur_sec = String::new();
        for (line_no, raw) in text.lines().enumerate() {
            let stripped = strip_cfg_comment(raw).trim();
            if stripped.is_empty() {
                continue;
            }
            if stripped.starts_with('[') && stripped.ends_with(']') {
                cur_sec = stripped[1..stripped.len() - 1].trim().to_ascii_lowercase();
                cfg.sections.entry(cur_sec.clone()).or_default();
                continue;
            }
            let Some((k, v)) = stripped.split_once('=') else {
                bail!("{}", trf!("bsxx.cfg 第 {} 行缺少 '=' 分隔符：{stripped}", "bsxx.cfg line {} missing '=' separator: {stripped}", line_no + 1));
            };
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_owned();
            if key.is_empty() {
                continue;
            }
            cfg.sections.entry(cur_sec.clone()).or_default().insert(key.clone(), val.clone());
            match (cur_sec.as_str(), key.as_str()) {
                ("main window", "width") => {
                    cfg.screen_width =
                        Some(val.parse().with_context(|| trf!("bsxx.cfg [main window] width 无效：{val}", "Invalid bsxx.cfg [main window] width: {val}"))?);
                }
                ("main window", "height") => {
                    cfg.screen_height =
                        Some(val.parse().with_context(|| trf!("bsxx.cfg [main window] height 无效：{val}", "Invalid bsxx.cfg [main window] height: {val}"))?);
                }
                ("main window", "thumbnail ratio") => {
                    cfg.thumbnail_ratio = Some(val.parse().with_context(|| {
                        trf!("bsxx.cfg [main window] thumbnail ratio 无效：{val}", "Invalid bsxx.cfg [main window] thumbnail ratio: {val}")
                    })?);
                }
                ("main window", "bg signature") => cfg.bg_signature = Some(val),
                ("main window", "hair suffix") => cfg.hair_suffix = Some(val),
                ("default font", "fontface") => cfg.fontface = Some(val),
                ("default font", "eudcfontface") => cfg.eudc_fontface = Some(val),
                ("default font", "size") => {
                    cfg.font_size =
                        Some(val.parse().with_context(|| trf!("bsxx.cfg [default font] size 无效：{val}", "Invalid bsxx.cfg [default font] size: {val}"))?);
                }
                ("default font", "line length") => {
                    cfg.line_length = Some(
                        val.parse()
                            .with_context(|| trf!("bsxx.cfg [default font] line length 无效：{val}", "Invalid bsxx.cfg [default font] line length: {val}"))?,
                    );
                }
                ("default font", "number of lines") => {
                    cfg.number_of_lines = Some(val.parse().with_context(|| {
                        trf!("bsxx.cfg [default font] number of lines 无效：{val}", "Invalid bsxx.cfg [default font] number of lines: {val}")
                    })?);
                }
                (_, "liquid mode") => cfg.liquid_mode = Some(val),
                _ => {}
            }
        }
        Ok(cfg)
    }

    /// 按 `[main window]` 的 `width`/`height` 与 `thumbnail ratio` 计算存档缩略图尺寸。
    #[must_use]
    pub fn save_thumb_dims(&self) -> Option<(u32, u32)> {
        let (w, h, ratio) = (self.screen_width?, self.screen_height?, self.thumbnail_ratio?);
        if !ratio.is_finite() || ratio <= 0.0 {
            return None;
        }
        let tw = (f64::from(w) * ratio).round() as u32;
        let th = (f64::from(h) * ratio).round() as u32;
        (tw > 0 && th > 0).then_some((tw, th))
    }

    /// 导出带 `#! ` 工具说明头的结构化 TOML。
    pub fn to_toml_string(&self) -> Result<String> {
        let mut out = String::new();
        out.push_str("#! BISHOP bsxx.cfg\n");
        out.push_str("#! Parsed engine configuration (CP932 INI)\n\n");
        out.push_str(&toml::to_string_pretty(self)?);
        Ok(out)
    }
}

fn strip_cfg_comment(line: &str) -> &str {
    // 跳过引号内的 `;`（若存在）
    let mut in_quote = false;
    for (i, ch) in line.char_indices() {
        match ch {
            '"' => in_quote = !in_quote,
            ';' if !in_quote => return &line[..i],
            _ => {}
        }
    }
    line
}

// ============================================================================
// cg.dat（CCGGallery v1 / v2）
// ============================================================================

/// `cg.dat` 中的单个 CG 差分变体。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgVariation {
    pub var_type: u8,
    /// 主叠合图层字符串表索引列表（按序自底向上叠加）。
    pub base_layers: Vec<u32>,
    /// 附加/液体/表情可选子图层组（每组为图层字符串表索引列表）。
    pub opt_groups: Vec<Vec<u32>>,
}

/// `cg.dat` 中的单个 CG 分组（鉴赏网格里的一个格位）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgGroup {
    /// 缩略图字符串表索引（`None` 表示 `0xFFFF` 或 v1 格式，采用首变体合成）。
    pub thumb_id: Option<u32>,
    pub variations: Vec<CgVariation>,
}

/// `cg.dat` 解析结构（`CCGGallery::Load`, RVA `0x65A20`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CgDat {
    /// 版本：`1`（32 位索引，无组缩略图 ID）或 `2`（前 4 字节全 0，16 位索引 + `thumb_id`）。
    pub version: u8,
    /// 按角色页组织的 CG 分组列表。
    pub pages: Vec<Vec<CgGroup>>,
    /// UTF-16LE 图像资源键字符串表（可能含前导 `*` 或后缀 `:s`）。
    pub strings: Vec<String>,
}

impl CgDat {
    /// 解析 `cg.dat` 二进制数据（自动识别 v1 / v2）。
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(data.len() >= 5, "{}", tr!("cg.dat 文件过短", "cg.dat file is too short"));
        let (version, mut pos) = if data[0..4] == [0, 0, 0, 0] { (2u8, 4usize) } else { (1u8, 0usize) };
        let read_u8 = |p: &mut usize| -> Result<u8> {
            ensure!(*p < data.len(), "{}", tr!("cg.dat 在读取字节时意外截断", "cg.dat truncated while reading u8"));
            let v = data[*p];
            *p += 1;
            Ok(v)
        };
        let read_u16 = |p: &mut usize| -> Result<u16> {
            ensure!(*p + 2 <= data.len(), "{}", tr!("cg.dat 在读取 u16 时意外截断", "cg.dat truncated while reading u16"));
            let v = u16::from_le_bytes([data[*p], data[*p + 1]]);
            *p += 2;
            Ok(v)
        };
        let read_idx = |p: &mut usize| -> Result<u32> {
            if version == 1 {
                ensure!(*p + 4 <= data.len(), "{}", tr!("cg.dat 在读取 u32 索引时意外截断", "cg.dat truncated while reading u32 index"));
                let v = u32::from_le_bytes([data[*p], data[*p + 1], data[*p + 2], data[*p + 3]]);
                *p += 4;
                Ok(v)
            } else {
                Ok(u32::from(read_u16(p)?))
            }
        };

        let page_count = usize::from(read_u8(&mut pos)?);
        let mut pages = Vec::with_capacity(page_count);
        for _ in 0..page_count {
            let group_count = usize::from(read_u8(&mut pos)?);
            let mut groups = Vec::with_capacity(group_count);
            for _ in 0..group_count {
                let thumb_id = if version == 2 {
                    let t = read_u16(&mut pos)?;
                    if t == 0xFFFF { None } else { Some(u32::from(t)) }
                } else {
                    None
                };
                let var_count = usize::from(read_u8(&mut pos)?);
                let mut variations = Vec::with_capacity(var_count);
                for _ in 0..var_count {
                    let var_type = read_u8(&mut pos)?;
                    let base_cnt = usize::from(read_u8(&mut pos)?);
                    let mut base_layers = Vec::with_capacity(base_cnt);
                    for _ in 0..base_cnt {
                        base_layers.push(read_idx(&mut pos)?);
                    }
                    let opt_cnt = usize::from(read_u8(&mut pos)?);
                    let mut opt_groups = Vec::with_capacity(opt_cnt);
                    for _ in 0..opt_cnt {
                        let cnt = usize::from(read_u8(&mut pos)?);
                        let mut grp = Vec::with_capacity(cnt);
                        for _ in 0..cnt {
                            grp.push(read_idx(&mut pos)?);
                        }
                        opt_groups.push(grp);
                    }
                    variations.push(CgVariation { var_type, base_layers, opt_groups });
                }
                groups.push(CgGroup { thumb_id, variations });
            }
            pages.push(groups);
        }

        let str_count = usize::from(read_u16(&mut pos)?);
        let mut strings = Vec::with_capacity(str_count);
        for _ in 0..str_count {
            strings.push(read_utf16le_nul(data, &mut pos).context("cg.dat string table")?);
        }
        ensure!(pos == data.len(), "{}", trf!("cg.dat 尾部存在 {} 字节未解析数据", "cg.dat has {} trailing bytes", data.len().saturating_sub(pos)));
        Ok(Self { version, pages, strings })
    }

    /// 解析资源键名：剥离前导 `'*'`（初始解锁标记）与冒号修饰后缀（如 `":s"`），返回 `(干净逻辑键, 初始已解锁, 可选修饰符)`。
    #[must_use]
    pub fn split_key(raw: &str) -> (&str, bool, Option<&str>) {
        let (unlocked, rest) = match raw.strip_prefix('*') {
            Some(r) => (true, r),
            None => (false, raw),
        };
        match rest.split_once(':') {
            Some((k, modifier)) => (k, unlocked, Some(modifier)),
            None => (rest, unlocked, None),
        }
    }

    /// 统计总 CG 分组数。
    #[must_use]
    pub fn total_groups(&self) -> usize {
        self.pages.iter().map(Vec::len).sum()
    }

    /// 统计总差分变体数。
    #[must_use]
    pub fn total_variations(&self) -> usize {
        self.pages.iter().flat_map(|g| g.iter()).map(|g| g.variations.len()).sum()
    }

    /// 按索引取字符串表项。
    #[must_use]
    pub fn string(&self, idx: u32) -> Option<&str> {
        self.strings.get(idx as usize).map(String::as_str)
    }

    /// 导出结构化 TOML（带 `#! ` 工具说明头，展开索引为可读键名）。
    pub fn to_toml_string(&self) -> Result<String> {
        #[derive(Serialize)]
        struct ExportVar {
            var_type: u8,
            base_layers: Vec<String>,
            #[serde(skip_serializing_if = "Vec::is_empty")]
            opt_groups: Vec<Vec<String>>,
        }
        #[derive(Serialize)]
        struct ExportGroup {
            index: usize,
            #[serde(skip_serializing_if = "Option::is_none")]
            thumb: Option<String>,
            variations: Vec<ExportVar>,
        }
        #[derive(Serialize)]
        struct ExportPage {
            page: usize,
            groups: Vec<ExportGroup>,
        }
        #[derive(Serialize)]
        struct ExportCg {
            version: u8,
            page_count: usize,
            group_count: usize,
            variation_count: usize,
            string_count: usize,
            pages: Vec<ExportPage>,
        }

        let resolve = |idx: u32| self.string(idx).map_or_else(|| format!("#{idx}"), str::to_owned);
        let pages = self
            .pages
            .iter()
            .enumerate()
            .map(|(pi, groups)| ExportPage {
                page: pi,
                groups: groups
                    .iter()
                    .enumerate()
                    .map(|(gi, g)| ExportGroup {
                        index: gi,
                        thumb: g.thumb_id.map(resolve),
                        variations: g
                            .variations
                            .iter()
                            .map(|v| ExportVar {
                                var_type: v.var_type,
                                base_layers: v.base_layers.iter().copied().map(resolve).collect(),
                                opt_groups: v.opt_groups.iter().map(|og| og.iter().copied().map(resolve).collect()).collect(),
                            })
                            .collect(),
                    })
                    .collect(),
            })
            .collect();
        let doc = ExportCg {
            version: self.version,
            page_count: self.pages.len(),
            group_count: self.total_groups(),
            variation_count: self.total_variations(),
            string_count: self.strings.len(),
            pages,
        };
        let mut out = String::new();
        out.push_str("#! BISHOP cg.dat (CCGGallery)\n");
        out.push_str("#! Multi-layer CG gallery definitions\n\n");
        out.push_str(&toml::to_string_pretty(&doc)?);
        Ok(out)
    }

    /// 构造一个用于单元测试的合法 v2 `cg.dat` 字节流。
    #[cfg(test)]
    #[must_use]
    pub fn synthetic_v2(keys: &[&str]) -> Vec<u8> {
        let mut out = vec![0u8, 0, 0, 0];
        out.push(1); // 1 page
        out.push(1); // 1 group
        out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // thumb_id = None
        out.push(1); // 1 variation
        out.push(0); // var_type
        out.push(keys.len() as u8);
        for i in 0..keys.len() {
            out.extend_from_slice(&(i as u16).to_le_bytes());
        }
        out.push(0); // 0 opt_groups
        out.extend_from_slice(&(keys.len() as u16).to_le_bytes());
        for k in keys {
            push_utf16le_nul(&mut out, k);
        }
        out
    }
}

// ============================================================================
// scene.dat（UTF-8 CSV 场景回想表）
// ============================================================================

/// `scene.dat` 单条场景回想记录（`CThumbnail::Load`, RVA `0x7B2D0`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SceneEntry {
    pub page_id: u32,
    pub slot_id: u32,
    pub replay_label: String,
    pub condition: String,
    pub thumb_layers: Vec<String>,
    pub unlock_flag_label: String,
}

/// 解析 `scene.dat` UTF-8 CSV 文本。
pub fn parse_scene_dat(data: &[u8]) -> Result<Vec<SceneEntry>> {
    let text = std::str::from_utf8(data).context(tr!("scene.dat 不是合法的 UTF-8 文本", "scene.dat is not valid UTF-8 text"))?;
    let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
    let mut out = Vec::new();
    for (idx, line) in text.lines().enumerate() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with(';') || trimmed.starts_with("//") || trimmed.starts_with('#') {
            continue;
        }
        let cols: Vec<&str> = trimmed.split(',').map(str::trim).collect();
        ensure!(
            cols.len() >= 6,
            "{}",
            trf!("scene.dat 第 {} 行列数不足（至少 6 列，实际 {} 列）", "scene.dat line {} has too few columns (need >= 6, got {})", idx + 1, cols.len())
        );
        let page_id: u32 = cols[0].parse().with_context(|| format!("scene.dat line {} page_id", idx + 1))?;
        let slot_id: u32 = cols[1].parse().with_context(|| format!("scene.dat line {} slot_id", idx + 1))?;
        let replay_label = cols[2].to_owned();
        let condition = cols[3].to_owned();
        let unlock_flag_label = cols[cols.len() - 1].to_owned();
        let thumb_layers = cols[4..cols.len() - 1].iter().filter(|s| !s.is_empty()).map(|s| (*s).to_owned()).collect();
        out.push(SceneEntry { page_id, slot_id, replay_label, condition, thumb_layers, unlock_flag_label });
    }
    Ok(out)
}

/// 将 `scene.dat` 列表导出为结构化 TOML。
pub fn scene_dat_to_toml(entries: &[SceneEntry]) -> Result<String> {
    #[derive(Serialize)]
    struct Doc<'a> {
        count: usize,
        scenes: &'a [SceneEntry],
    }
    let mut out = String::new();
    out.push_str("#! BISHOP scene.dat (CThumbnail)\n");
    out.push_str("#! Scene replay table\n\n");
    out.push_str(&toml::to_string_pretty(&Doc { count: entries.len(), scenes: entries })?);
    Ok(out)
}

// ============================================================================
// save/no%03d 与 save/common.dat
// ============================================================================

/// 存档元数据固定区大小（日期/时间/天数/时段/BGM/标签号/预览文本）。
pub const SAVE_META_BYTES: usize = 592;

/// 单个存档槽位（`save/no%03d` / `save/no-01`）解析结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveSlot {
    /// 头部 32 字节 `bsxx.dat` 字节码段 ASCII MD5。
    pub code_md5: String,
    /// 缩略图 + 元数据块总长（`thumb_width * thumb_height * 4 + 592`）。
    pub block_len: u32,
    pub thumb_width: u32,
    pub thumb_height: u32,
    pub date: String,
    pub time: String,
    pub day: i32,
    pub time_zone: i32,
    pub bgm_id: i32,
    pub label_id: i32,
    pub preview_text: String,
    /// VM 状态快照区字节数（`36 + block_len..EOF`）。
    pub vm_state_bytes: usize,
    /// 解码后的顶行在前 RGBA8 缩略图（不参与 TOML 序列化）。
    #[serde(skip)]
    pub thumbnail: Option<Frame>,
}

impl SaveSlot {
    /// 解析 `save/no%03d` 存档文件；`expected_thumb` 来自 `bsxx.cfg`（`width/height * thumbnail ratio`）。
    pub fn parse(data: &[u8], expected_thumb: Option<(u32, u32)>) -> Result<Self> {
        ensure!(data.len() >= 36, "{}", tr!("存档文件过短，无法读取 MD5 头", "Save file too short to read MD5 header"));
        let code_md5 = std::str::from_utf8(&data[0..32]).context(tr!("存档 MD5 头不是合法 ASCII", "Save MD5 header is not valid ASCII"))?.to_owned();
        ensure!(code_md5.bytes().all(|b| b.is_ascii_hexdigit()), "{}", tr!("存档头部前 32 字节不是十六进制 MD5", "First 32 bytes of save are not hex MD5"));
        let block_len = u32::from_le_bytes([data[32], data[33], data[34], data[35]]);
        let meta_end = 36usize.checked_add(block_len as usize).context("save block_len overflow")?;
        ensure!(
            block_len as usize >= SAVE_META_BYTES && meta_end <= data.len(),
            "{}",
            trf!(
                "存档缩略图/元数据块越界（block_len={block_len}，文件大小 {}）",
                "Save thumbnail/meta block out of range (block_len={block_len}, file size {})",
                data.len()
            )
        );

        let thumb_bytes = (block_len as usize) - SAVE_META_BYTES;
        let meta_start = 36 + thumb_bytes;
        let meta = &data[meta_start..meta_end];

        let date = read_utf16le_fixed(&meta[0..32]);
        let time = read_utf16le_fixed(&meta[32..64]);
        let day = i32::from_le_bytes([meta[64], meta[65], meta[66], meta[67]]);
        let time_zone = i32::from_le_bytes([meta[68], meta[69], meta[70], meta[71]]);
        let bgm_id = i32::from_le_bytes([meta[72], meta[73], meta[74], meta[75]]);
        let label_id = i32::from_le_bytes([meta[76], meta[77], meta[78], meta[79]]);
        let preview_text = read_utf16le_fixed(&meta[80..SAVE_META_BYTES]);

        let (thumb_width, thumb_height, thumbnail) = if thumb_bytes == 0 {
            (0, 0, None)
        } else {
            let (tw, th) = expected_thumb.ok_or_else(|| {
                anyhow::anyhow!(
                    "{}",
                    trf!(
                        "存档含 {thumb_bytes} 字节缩略图，但缺少 bsxx.cfg 窗口尺寸或 thumbnail ratio，无法确定缩略图宽高",
                        "Save contains {thumb_bytes} B thumbnail, but bsxx.cfg screen size or thumbnail ratio is missing"
                    )
                )
            })?;
            let expected_bytes = (tw as usize).checked_mul(th as usize).and_then(|n| n.checked_mul(4)).context("save thumbnail byte size overflow")?;
            ensure!(
                thumb_bytes == expected_bytes,
                "{}",
                trf!(
                    "存档缩略图区大小（{thumb_bytes} 字节）与 bsxx.cfg 计算尺寸 {tw}×{th}（{expected_bytes} 字节）不符",
                    "Save thumbnail byte length ({thumb_bytes} B) does not match bsxx.cfg dimensions {tw}×{th} ({expected_bytes} B)"
                )
            );
            let raw = &data[36..36 + expected_bytes];
            let w = tw as usize;
            let h = th as usize;
            // BISHOP 使用标准 Windows DIB（Bottom-Up BGRA）保存缩略图，转换为 Top-Down RGBA。
            let mut rgba = vec![0u8; expected_bytes];
            let row_bytes = w * 4;
            for y in 0..h {
                let src_row = &raw[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
                let dst_row = &mut rgba[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w {
                    let s = x * 4;
                    dst_row[s] = src_row[s + 2];
                    dst_row[s + 1] = src_row[s + 1];
                    dst_row[s + 2] = src_row[s];
                    dst_row[s + 3] = 0xFF;
                }
            }
            (tw, th, Some(Frame { width: tw, height: th, channels: 4, pixels: rgba, delay_ms: 0 }))
        };

        Ok(Self {
            code_md5,
            block_len,
            thumb_width,
            thumb_height,
            date,
            time,
            day,
            time_zone,
            bgm_id,
            label_id,
            preview_text,
            vm_state_bytes: data.len() - meta_end,
            thumbnail,
        })
    }

    /// 导出带 `#! ` 工具说明头的结构化 TOML（可附带字节码 MD5 校验结果与场景名）。
    pub fn to_toml_string(&self, expected_code_md5: Option<&str>, scene_title: Option<&str>) -> Result<String> {
        let mut out = String::new();
        out.push_str("#! BISHOP save slot metadata\n");
        if let Some(exp) = expected_code_md5 {
            let matched = self.code_md5.eq_ignore_ascii_case(exp);
            let _ = writeln!(out, "#! bytecode_md5_match = {matched} (expected {exp})");
        }
        if let Some(title) = scene_title {
            let _ = writeln!(out, "#! scene_title = {title}");
        }
        out.push('\n');
        out.push_str(&toml::to_string_pretty(self)?);
        Ok(out)
    }

    /// 将编辑后的 [`SaveSlot`] 元数据（及可选新缩略图）回写到原存档二进制，保留尾部 VM 快照不变。
    pub fn patch_binary(&self, original: &[u8], new_thumb: Option<&Frame>, expected_thumb: Option<(u32, u32)>) -> Result<Vec<u8>> {
        ensure!(original.len() >= 36, "{}", tr!("原始存档文件过短", "Original save file too short"));
        ensure!(
            self.code_md5.len() == 32 && self.code_md5.bytes().all(|b| b.is_ascii_hexdigit()),
            "{}",
            tr!("存档 code_md5 必须是 32 位十六进制字符串", "Save code_md5 must be a 32-char hex string")
        );
        let block_len = u32::from_le_bytes([original[32], original[33], original[34], original[35]]) as usize;
        let meta_end = 36usize.checked_add(block_len).context("save block_len overflow")?;
        ensure!(block_len >= SAVE_META_BYTES && meta_end <= original.len(), "{}", tr!("原始存档元数据区越界", "Original save metadata range out of bounds"));

        let mut out = original.to_vec();
        out[0..32].copy_from_slice(self.code_md5.as_bytes());

        let thumb_bytes = block_len - SAVE_META_BYTES;
        if let Some(frame) = new_thumb {
            let (tw, th) = expected_thumb.ok_or_else(|| {
                anyhow::anyhow!(
                    "{}",
                    tr!(
                        "缺少 bsxx.cfg 窗口尺寸或 thumbnail ratio，无法校验并回写存档缩略图",
                        "Missing bsxx.cfg screen size or thumbnail ratio to validate save thumbnail"
                    )
                )
            })?;
            let expected_bytes = (tw as usize).checked_mul(th as usize).and_then(|n| n.checked_mul(4)).context("save thumbnail byte size overflow")?;
            ensure!(
                thumb_bytes == expected_bytes && frame.width == tw && frame.height == th,
                "{}",
                trf!(
                    "存档缩略图尺寸须为 {tw}×{th}（原块 {thumb_bytes} 字节，新图 {}×{}）",
                    "Save thumbnail must be {tw}×{th} (slot {thumb_bytes} B, input {}×{})",
                    frame.width,
                    frame.height
                )
            );
            let rgba = frame.to_rgba()?;
            let w = tw as usize;
            let h = th as usize;
            let row_bytes = w * 4;
            let dst = &mut out[36..36 + expected_bytes];
            for y in 0..h {
                let src_row = &rgba[(h - 1 - y) * row_bytes..(h - y) * row_bytes];
                let dst_row = &mut dst[y * row_bytes..(y + 1) * row_bytes];
                for x in 0..w {
                    let s = x * 4;
                    dst_row[s] = src_row[s + 2];
                    dst_row[s + 1] = src_row[s + 1];
                    dst_row[s + 2] = src_row[s];
                    dst_row[s + 3] = 0xFF;
                }
            }
        }

        let meta_start = 36 + thumb_bytes;
        let meta = &mut out[meta_start..meta_end];
        meta.fill(0);
        write_utf16le_fixed(&mut meta[0..32], &self.date);
        write_utf16le_fixed(&mut meta[32..64], &self.time);
        meta[64..68].copy_from_slice(&self.day.to_le_bytes());
        meta[68..72].copy_from_slice(&self.time_zone.to_le_bytes());
        meta[72..76].copy_from_slice(&self.bgm_id.to_le_bytes());
        meta[76..80].copy_from_slice(&self.label_id.to_le_bytes());
        write_utf16le_fixed(&mut meta[80..SAVE_META_BYTES], &self.preview_text);
        Ok(out)
    }
}

fn write_utf16le_fixed(dst: &mut [u8], s: &str) {
    let max_units = dst.len() / 2;
    if max_units == 0 {
        return;
    }
    for (i, u) in s.encode_utf16().take(max_units.saturating_sub(1)).enumerate() {
        dst[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
    }
}

/// `save/common.dat` 公共存档摘要。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommonSave {
    pub code_md5: String,
    pub total_bytes: usize,
    pub payload_bytes: usize,
}

impl CommonSave {
    /// 解析 `save/common.dat` 头部与大小。
    pub fn parse(data: &[u8]) -> Result<Self> {
        ensure!(data.len() >= 32, "{}", tr!("common.dat 文件过短，无法读取 MD5 头", "common.dat too short to read MD5 header"));
        let code_md5 =
            std::str::from_utf8(&data[0..32]).context(tr!("common.dat MD5 头不是合法 ASCII", "common.dat MD5 header is not valid ASCII"))?.to_owned();
        ensure!(
            code_md5.bytes().all(|b| b.is_ascii_hexdigit()),
            "{}",
            tr!("common.dat 头部前 32 字节不是十六进制 MD5", "First 32 bytes of common.dat are not hex MD5")
        );
        Ok(Self { code_md5, total_bytes: data.len(), payload_bytes: data.len() - 32 })
    }

    /// 导出带 `#! ` 工具说明头的结构化 TOML。
    pub fn to_toml_string(&self, expected_code_md5: Option<&str>) -> Result<String> {
        let mut out = String::new();
        out.push_str("#! BISHOP save/common.dat\n");
        if let Some(exp) = expected_code_md5 {
            let matched = self.code_md5.eq_ignore_ascii_case(exp);
            let _ = writeln!(out, "#! bytecode_md5_match = {matched} (expected {exp})");
        }
        out.push('\n');
        out.push_str(&toml::to_string_pretty(self)?);
        Ok(out)
    }
}

// ============================================================================
// define.bsa UTF-8 定义表解析（scene_name.db 等）
// ============================================================================

/// 从 `define.bsa` 的 `scene_name.db`（BISHOP JSON-like UTF-8 文本）提取 `标签名 → 场景标题` 映射。
#[must_use]
pub fn parse_scene_name_db(data: &[u8]) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let Ok(text) = std::str::from_utf8(data) else { return map };
    for line in text.lines() {
        let trimmed = line.trim().trim_end_matches(',');
        // 匹配 `"key": "value"` 或 `"key" : "value"`
        let Some(rest) = trimmed.strip_prefix('"') else { continue };
        let Some((key, after_key)) = parse_quoted_prefix(rest) else { continue };
        let Some(after_colon) = after_key.trim_start().strip_prefix(':') else { continue };
        let Some(val_rest) = after_colon.trim_start().strip_prefix('"') else { continue };
        let Some((val, _)) = parse_quoted_prefix(val_rest) else { continue };
        if !key.is_empty() {
            map.insert(key, val);
        }
    }
    map
}

fn parse_quoted_prefix(s: &str) -> Option<(String, &str)> {
    let mut out = String::new();
    let mut chars = s.char_indices();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '\\' => {
                if let Some((_, next)) = chars.next() {
                    match next {
                        'n' => out.push('\n'),
                        'r' => out.push('\r'),
                        't' => out.push('\t'),
                        '"' => out.push('"'),
                        '\\' => out.push('\\'),
                        other => {
                            out.push('\\');
                            out.push(other);
                        }
                    }
                }
            }
            '"' => return Some((out, &s[idx + 1..])),
            _ => out.push(ch),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn md5_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(md5_hex(b"message digest"), "f96b697d7cb7938d525a2f31aaf161d0");
        assert_eq!(md5_hex(b"abcdefghijklmnopqrstuvwxyz"), "c3fcd3d76192e4007dfb496cca67e13b");
        assert_eq!(md5_hex(b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"), "d174ab98d277d9f5a5611c2c9f419d9f");
    }

    #[test]
    fn bsxx_ini_roundtrip() {
        let ini = BsxxIni {
            mutex_name: "SAMPLE@BISHOP".into(),
            window_title: "Sample Visual Novel".into(),
            hero_surname: "山田".into(),
            hero_given_name: "太郎".into(),
            flags: [1, 3, 1, 0],
            timeout_ms: 2000,
            feature_mask: 0,
        };
        let bytes = ini.encode();
        assert_eq!(bytes.len(), 88);
        let parsed = BsxxIni::parse(&bytes).unwrap();
        assert_eq!(parsed, ini);
        let toml_text = parsed.to_toml_string().unwrap();
        assert!(toml_text.starts_with("#! "));
        assert!(toml_text.contains("SAMPLE@BISHOP"));
    }

    #[test]
    fn bsxx_cfg_parses_dimensions_and_font() {
        let text = "; comment\n[main window]\nwidth = 1024 ; screen w\nheight = 768\nthumbnail ratio = .125\n[default font]\nfontface = ＭＳ 明朝\neudcfontface = bsxx.ttf\nline length = 25\nnumber of lines = 3\n";
        let cfg = BsxxCfg::parse_text(text).unwrap();
        assert_eq!(cfg.screen_width, Some(1024));
        assert_eq!(cfg.screen_height, Some(768));
        assert_eq!(cfg.save_thumb_dims(), Some((128, 96)));
        assert_eq!(cfg.fontface.as_deref(), Some("ＭＳ 明朝"));
        assert_eq!(cfg.eudc_fontface.as_deref(), Some("bsxx.ttf"));
        assert_eq!(cfg.line_length, Some(25));
        assert_eq!(cfg.number_of_lines, Some(3));
    }

    #[test]
    fn cg_dat_v2_and_v1_and_split_key() {
        let bytes = CgDat::synthetic_v2(&["*ev01_001", "ev01_001_t:s"]);
        let cg = CgDat::parse(&bytes).unwrap();
        assert_eq!(cg.version, 2);
        assert_eq!(cg.total_groups(), 1);
        assert_eq!(cg.total_variations(), 1);
        assert_eq!(CgDat::split_key("*ev01_001"), ("ev01_001", true, None));
        assert_eq!(CgDat::split_key("ev01_001_t:s"), ("ev01_001_t", false, Some("s")));
        assert_eq!(CgDat::split_key("*ev01_001_t:s"), ("ev01_001_t", true, Some("s")));

        // 构造 v1 格式（无 4B 零头，u32 索引）
        let mut v1 = vec![1, 1, 1, 0, 1];
        v1.extend_from_slice(&0u32.to_le_bytes());
        v1.push(0); // 0 opt groups
        v1.extend_from_slice(&1u16.to_le_bytes());
        push_utf16le_nul(&mut v1, "ev_v1");
        let parsed_v1 = CgDat::parse(&v1).unwrap();
        assert_eq!(parsed_v1.version, 1);
        assert_eq!(parsed_v1.strings, ["ev_v1"]);
    }

    #[test]
    fn scene_dat_and_save_slot_parse() {
        let csv = b"0,0,L01_008_replay,,ev01_008_1p00,ev01_008_1f100,label_01_008\n";
        let scenes = parse_scene_dat(csv).unwrap();
        assert_eq!(scenes.len(), 1);
        assert_eq!(scenes[0].replay_label, "L01_008_replay");
        assert_eq!(scenes[0].thumb_layers, ["ev01_008_1p00", "ev01_008_1f100"]);
        assert_eq!(scenes[0].unlock_flag_label, "label_01_008");

        let thumb_bytes = 128usize * 96 * 4;
        let block_len = (thumb_bytes + SAVE_META_BYTES) as u32;
        let mut save = Vec::new();
        save.extend_from_slice(b"2bda1fdf1f3e45c7881ce12c6040957f");
        save.extend_from_slice(&block_len.to_le_bytes());
        save.extend_from_slice(&vec![0x40u8; thumb_bytes]);
        let mut meta = vec![0u8; SAVE_META_BYTES];
        for (i, u) in "2022/09/25".encode_utf16().enumerate() {
            meta[i * 2..i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        for (i, u) in "17:35:04".encode_utf16().enumerate() {
            meta[32 + i * 2..32 + i * 2 + 2].copy_from_slice(&u.to_le_bytes());
        }
        meta[64..68].copy_from_slice(&3i32.to_le_bytes());
        meta[76..80].copy_from_slice(&42i32.to_le_bytes());
        save.extend_from_slice(&meta);
        save.extend_from_slice(&[0u8; 128]);
        let slot = SaveSlot::parse(&save, Some((128, 96))).unwrap();
        assert_eq!(slot.date, "2022/09/25");
        assert_eq!(slot.time, "17:35:04");
        assert_eq!(slot.day, 3);
        assert_eq!(slot.label_id, 42);
        assert_eq!(slot.vm_state_bytes, 128);
        assert_eq!(slot.thumbnail.as_ref().map(|f| (f.width, f.height)), Some((128, 96)));
        assert!(SaveSlot::parse(&save, Some((64, 48))).is_err());
    }
}
