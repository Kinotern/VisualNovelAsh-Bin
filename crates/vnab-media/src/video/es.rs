//! MPEG 视频基本流（`.m1v` / `.m2v` 这类，文件开头就是序列头 `00 00 01 B3`）的帧索引。
//!
//! 基本流里没有时间戳、没有总时长：FFmpeg 只能按码率估一个（EAGLS 样本里 1 秒的影片报 0.008 秒），按时间也跳不准
//! （跳到 0.6 秒落在开头）。所以 [`super::Decoder`] 打开基本流时先把文件扫一遍：数图像起始码（`00 00 01 00`）
//! 得到总帧数，帧率取序列头里写的，时长 = 帧数 ÷ 帧率；记下每个序列头 / 图组头的字节位置和它前面有几帧，
//! 跳转时按字节跳到目标时间之前最近的那个位置，每帧的时间按帧号算。样本实测见 vnab-eagls 的 `es_samples` 测试。
//!
//! MPEG-2（ISO 13818-2）：帧率还要乘序列扩展里的 `frame_rate_extension_n + 1`、除以 `frame_rate_extension_d + 1`；
//! 图像编码扩展里 `picture_structure` 是场（1、2）时两张场图合成一帧。`repeat_first_field`（下拉）让一帧显示得更久，
//! 按帧号算不出时间，遇到就报错。扫不出来（读出错、帧率代码不合法、各序列头的帧率不一样、头被截断、没有帧）都是错误。

use std::collections::VecDeque;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::{LazyLock, Mutex, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

const ES_CACHE_SCOPE: vnab_core::cache::Scope<'static> = vnab_core::cache::Scope::host("media/es_index");
const ES_CACHE_NAMESPACE: &str = "host/media/es_index";
const ES_CACHE_MAGIC: &[u8; 8] = b"VNABES01";
const ES_MEM_CACHE_CAP: usize = 64;
const ES_FINGERPRINT_WINDOW: usize = 16 * 1024;
const ES_START_CODE_PREFIX: &[u8; 3] = &[0, 0, 1];

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EsIndex {
    pub fps: f64,
    /// 图像总数（帧；两张场图算一帧）。
    pub frames: u64,
    /// 能跳到的位置：(字节位置, 这之前的帧数)，按位置从小到大。
    pub points: Vec<(u64, u64)>,
    /// 序列头宽高比代码（ISO 11172-2 / 13818-2）。
    pub aspect_code: u8,
    /// 序列头 18-bit 码率值（单位 400 bps；0x3FFFF = VBR）。
    pub bitrate_raw: u32,
    /// 序列头 10-bit VBV 缓冲大小（单位 16 KiB）。
    pub vbv_buffer: u16,
    /// MPEG-2 序列扩展 profile_and_level_indication。
    pub profile_level: Option<u8>,
    /// MPEG-2 序列扩展 chroma_format（1=4:2:0, 2=4:2:2, 3=4:4:4）。
    pub chroma_format: Option<u8>,
    /// MPEG-2 序列扩展 progressive_sequence。
    pub progressive: Option<bool>,
    /// 首个 GOP 头时间码（`HH:MM:SS:FF`）。
    pub first_gop_timecode: Option<String>,
    /// 用户数据起始码（`0xB2`）出现次数。
    pub user_data_blocks: usize,
}

/// 起始码后面要读的头：起始码、已经读到的字节。
struct Capture {
    code: u8,
    bytes: [u8; 8],
    len: usize,
}

impl Capture {
    /// 这个头要读多少字节。
    fn need(&self) -> usize {
        match self.code {
            // 序列头：前 8 字节含宽高、宽高比、帧率、码率、VBV 缓冲大小。
            0xB3 => 8,
            // GOP 头：4 字节（时间码 + closed_gop + broken_link）。
            0xB8 => 4,
            // 扩展：序列扩展 6 字节，图像编码扩展 5 字节；先读第一个字节认出是哪种。
            _ => match self.bytes[0] >> 4 {
                _ if self.len == 0 => 1,
                1 => 6,
                8 => 5,
                _ => 1,
            },
        }
    }
}

/// 扫描的状态。
#[derive(Default)]
struct Scan {
    /// 序列头的帧率代码、序列扩展的 (n, d)。
    code: Option<u8>,
    ext: Option<(u8, u8)>,
    aspect_code: u8,
    bitrate_raw: u32,
    vbv_buffer: u16,
    profile_level: Option<u8>,
    chroma_format: Option<u8>,
    progressive: Option<bool>,
    first_gop_timecode: Option<String>,
    user_data_blocks: usize,
    /// 半帧数：帧图像算 2，场图像算 1。
    halves: u64,
    /// 最近一个图像起始码是否还未被图像编码扩展调整。
    pending_picture: bool,
    points: Vec<(u64, u64)>,
}

impl Scan {
    fn header(&mut self, c: &Capture, at: u64) -> Result<()> {
        let b = &c.bytes;
        match (c.code, b[0] >> 4) {
            (0xB3, _) => {
                let code = b[3] & 0x0F;
                ensure!((1..=8).contains(&code), "MPEG: 序列头（第 {at} 字节）的帧率代码 {code} 不合法");
                match self.code {
                    Some(c) if c != code => bail!("MPEG: 序列头（第 {at} 字节）的帧率代码 {code} 和前面的 {c} 不一样"),
                    None => {
                        self.code = Some(code);
                        self.aspect_code = b[3] >> 4;
                        self.bitrate_raw = (u32::from(b[4]) << 10) | (u32::from(b[5]) << 2) | (u32::from(b[6]) >> 6);
                        self.vbv_buffer = ((u16::from(b[6] & 0x1F)) << 5) | (u16::from(b[7]) >> 3);
                    }
                    Some(_) => {}
                }
            }
            (0xB8, _) => {
                if self.first_gop_timecode.is_none() {
                    let h = (b[0] >> 2) & 0x1F;
                    let m = ((b[0] & 0x03) << 4) | (b[1] >> 4);
                    let s = ((b[1] & 0x07) << 3) | (b[2] >> 5);
                    let f = ((b[2] & 0x1F) << 1) | (b[3] >> 7);
                    self.first_gop_timecode = Some(format!("{h:02}:{m:02}:{s:02}:{f:02}"));
                }
            }
            (_, 1) => {
                let ext = ((b[5] >> 5) & 3, b[5] & 0x1F);
                match self.ext {
                    Some(e) if e != ext => bail!("MPEG: 序列扩展（第 {at} 字节）的帧率扩展 {ext:?} 和前面的 {e:?} 不一样"),
                    None => {
                        self.ext = Some(ext);
                        self.profile_level = Some(((b[0] & 0x0F) << 4) | (b[1] >> 4));
                        self.progressive = Some((b[1] & 0x08) != 0);
                        self.chroma_format = Some((b[1] >> 1) & 0x03);
                    }
                    Some(_) => {}
                }
            }
            (_, 8) => {
                ensure!(self.pending_picture, "MPEG: 第 {at} 字节的图像编码扩展前面没有对应的图像起始码");
                self.pending_picture = false;
                ensure!(b[3] & 2 == 0, "MPEG: 第 {at} 字节的图像用了 repeat_first_field（下拉），按帧号无法求值时间");
                match b[2] & 3 {
                    // 场图像：前面按一帧数了，改成半帧。
                    1 | 2 => {
                        self.halves = self.halves.checked_sub(1).context("MPEG: 场图像计数下溢")?;
                    }
                    3 => {}
                    s => bail!("MPEG: 第 {at} 字节的图像结构 {s} 不合法"),
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// 把一段字节的最后至多 3 个字节移入 24 位窗口。
fn push_window(mut w: u32, slice: &[u8]) -> u32 {
    let tail = &slice[slice.len().saturating_sub(3)..];
    for &b in tail {
        w = ((w << 8) | u32::from(b)) & 0xFF_FFFF;
    }
    w
}

struct EsMemCache {
    entries: VecDeque<(String, EsIndex)>,
}

impl EsMemCache {
    fn new() -> Self {
        Self { entries: VecDeque::with_capacity(ES_MEM_CACHE_CAP) }
    }

    fn get(&mut self, key: &str) -> Option<EsIndex> {
        let pos = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(pos)?;
        let val = entry.1.clone();
        self.entries.push_back(entry);
        Some(val)
    }

    fn put(&mut self, key: String, val: EsIndex) {
        if let Some(pos) = self.entries.iter().position(|(k, _)| k == &key) {
            self.entries.remove(pos);
        } else if self.entries.len() >= ES_MEM_CACHE_CAP {
            self.entries.pop_front();
        }
        self.entries.push_back((key, val));
    }
}

static ES_MEM_CACHE: LazyLock<Mutex<EsMemCache>> = LazyLock::new(|| Mutex::new(EsMemCache::new()));

fn encode_index(idx: &EsIndex) -> Vec<u8> {
    let mut out = Vec::with_capacity(64 + idx.points.len() * 16);
    out.extend_from_slice(&idx.fps.to_le_bytes());
    out.extend_from_slice(&idx.frames.to_le_bytes());
    out.push(idx.aspect_code);
    out.extend_from_slice(&idx.bitrate_raw.to_le_bytes());
    out.extend_from_slice(&idx.vbv_buffer.to_le_bytes());
    match idx.profile_level {
        Some(v) => out.extend_from_slice(&[1, v]),
        None => out.push(0),
    }
    match idx.chroma_format {
        Some(v) => out.extend_from_slice(&[1, v]),
        None => out.push(0),
    }
    out.push(match idx.progressive {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    });
    out.extend_from_slice(&(idx.user_data_blocks as u64).to_le_bytes());
    match &idx.first_gop_timecode {
        Some(tc) => {
            let b = tc.as_bytes();
            let len = u32::try_from(b.len()).unwrap_or(0);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&b[..len as usize]);
        }
        None => out.extend_from_slice(&u32::MAX.to_le_bytes()),
    }
    let plen = u32::try_from(idx.points.len()).unwrap_or(0);
    out.extend_from_slice(&plen.to_le_bytes());
    for &(off, frame) in &idx.points[..plen as usize] {
        out.extend_from_slice(&off.to_le_bytes());
        out.extend_from_slice(&frame.to_le_bytes());
    }
    out
}

fn decode_index(raw: &[u8]) -> Option<EsIndex> {
    let mut cur = 0usize;
    let take = |cur: &mut usize, n: usize| -> Option<&[u8]> {
        let end = cur.checked_add(n)?;
        let s = raw.get(*cur..end)?;
        *cur = end;
        Some(s)
    };
    let fps = f64::from_le_bytes(take(&mut cur, 8)?.try_into().ok()?);
    if !fps.is_finite() || fps <= 0.0 {
        return None;
    }
    let frames = u64::from_le_bytes(take(&mut cur, 8)?.try_into().ok()?);
    let aspect_code = take(&mut cur, 1)?[0];
    let bitrate_raw = u32::from_le_bytes(take(&mut cur, 4)?.try_into().ok()?);
    let vbv_buffer = u16::from_le_bytes(take(&mut cur, 2)?.try_into().ok()?);
    let profile_level = match take(&mut cur, 1)?[0] {
        0 => None,
        1 => Some(take(&mut cur, 1)?[0]),
        _ => return None,
    };
    let chroma_format = match take(&mut cur, 1)?[0] {
        0 => None,
        1 => Some(take(&mut cur, 1)?[0]),
        _ => return None,
    };
    let progressive = match take(&mut cur, 1)?[0] {
        0 => None,
        1 => Some(false),
        2 => Some(true),
        _ => return None,
    };
    let user_data_blocks = usize::try_from(u64::from_le_bytes(take(&mut cur, 8)?.try_into().ok()?)).ok()?;
    let tc_len = u32::from_le_bytes(take(&mut cur, 4)?.try_into().ok()?);
    let first_gop_timecode = if tc_len == u32::MAX {
        None
    } else {
        let s = std::str::from_utf8(take(&mut cur, tc_len as usize)?).ok()?;
        Some(s.to_owned())
    };
    let plen = u32::from_le_bytes(take(&mut cur, 4)?.try_into().ok()?) as usize;
    if plen > 10_000_000 || raw.len().saturating_sub(cur) != plen.checked_mul(16)? {
        return None;
    }
    let mut points = Vec::with_capacity(plen);
    for _ in 0..plen {
        let off = u64::from_le_bytes(take(&mut cur, 8)?.try_into().ok()?);
        let frame = u64::from_le_bytes(take(&mut cur, 8)?.try_into().ok()?);
        points.push((off, frame));
    }
    if cur != raw.len() {
        return None;
    }
    Some(EsIndex { fps, frames, points, aspect_code, bitrate_raw, vbv_buffer, profile_level, chroma_format, progressive, first_gop_timecode, user_data_blocks })
}

fn fingerprint_seekable<R: Read + Seek + ?Sized>(src: &mut R) -> Result<String> {
    let start = src.stream_position().context("MPEG: 无法获取流位置")?;
    let end = src.seek(SeekFrom::End(0)).context("MPEG: 无法定位到流末尾")?;
    let len = end.saturating_sub(start);
    let mut stamp = vnab_core::cache::Stamp::new(ES_CACHE_NAMESPACE, 1);
    stamp.u64(len);
    let mut sample = |off: u64, want: usize| -> Result<()> {
        if want == 0 {
            return Ok(());
        }
        src.seek(SeekFrom::Start(off)).context("MPEG: 采样定位失败")?;
        let mut buf = vec![0u8; want];
        let mut filled = 0usize;
        while filled < want {
            match src.read(&mut buf[filled..]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(anyhow::Error::new(e).context("MPEG: 采样读取失败")),
            }
        }
        stamp.u64(off.saturating_sub(start));
        stamp.bytes(&buf[..filled]);
        Ok(())
    };
    if len <= (ES_FINGERPRINT_WINDOW as u64) * 3 {
        let n = usize::try_from(len).unwrap_or(ES_FINGERPRINT_WINDOW * 3);
        sample(start, n)?;
    } else {
        let w = ES_FINGERPRINT_WINDOW as u64;
        sample(start, ES_FINGERPRINT_WINDOW)?;
        sample(start.saturating_add(len / 2).saturating_sub(w / 2), ES_FINGERPRINT_WINDOW)?;
        sample(end.saturating_sub(w), ES_FINGERPRINT_WINDOW)?;
    }
    src.seek(SeekFrom::Start(start)).context("MPEG: 无法回到流起点")?;
    Ok(stamp.finish_hex())
}

fn fingerprint_bytes(bytes: &[u8]) -> String {
    let len = bytes.len() as u64;
    let mut stamp = vnab_core::cache::Stamp::new(ES_CACHE_NAMESPACE, 1);
    stamp.u64(len);
    if bytes.len() <= ES_FINGERPRINT_WINDOW * 3 {
        if !bytes.is_empty() {
            stamp.u64(0);
            stamp.bytes(bytes);
        }
    } else {
        let mid = bytes.len() / 2 - ES_FINGERPRINT_WINDOW / 2;
        let tail = bytes.len() - ES_FINGERPRINT_WINDOW;
        for (off, slice) in [(0, &bytes[..ES_FINGERPRINT_WINDOW]), (mid, &bytes[mid..mid + ES_FINGERPRINT_WINDOW]), (tail, &bytes[tail..])] {
            stamp.u64(off as u64);
            stamp.bytes(slice);
        }
    }
    stamp.finish_hex()
}

impl EsIndex {
    /// 是不是 MPEG 视频基本流（看开头）。
    pub fn applies(head: &[u8]) -> bool {
        head.starts_with(&[0, 0, 1, 0xB3])
    }

    pub fn seconds(&self) -> f64 {
        self.frames as f64 / self.fps
    }

    /// 优先查进程内 LRU 缓存与本地磁盘缓存（`vnab_core::cache`），未命中再全流扫描并回填缓存。
    pub fn scan_cached_key(key: &str, src: &mut dyn Read) -> Result<Self> {
        Self::scan_cached_key_with_source(key, src, None)
    }

    fn scan_cached_key_with_source(key: &str, src: &mut dyn Read, source: Option<&Path>) -> Result<Self> {
        if let Some(hit) = ES_MEM_CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(key) {
            return Ok(hit);
        }
        if let Some(raw) = vnab_core::cache::read_bytes(ES_CACHE_SCOPE, key, ES_CACHE_MAGIC)
            && let Some(hit) = decode_index(&raw)
        {
            ES_MEM_CACHE.lock().unwrap_or_else(PoisonError::into_inner).put(key.to_owned(), hit.clone());
            return Ok(hit);
        }
        let idx = Self::scan(src)?;
        let encoded = encode_index(&idx);
        let _ = match source {
            Some(p) => vnab_core::cache::write_bytes_for(ES_CACHE_SCOPE, key, ES_CACHE_MAGIC, &encoded, p),
            None => vnab_core::cache::write_bytes(ES_CACHE_SCOPE, key, ES_CACHE_MAGIC, &encoded),
        };
        ES_MEM_CACHE.lock().unwrap_or_else(PoisonError::into_inner).put(key.to_owned(), idx.clone());
        Ok(idx)
    }

    /// 对磁盘 MPEG ES 文件按（路径 + 大小 + 修改时间）走内存 LRU + 磁盘缓存扫描。
    pub fn scan_file_cached(path: &Path) -> Result<Self> {
        let mut stamp = vnab_core::cache::Stamp::new(ES_CACHE_NAMESPACE, 1);
        stamp.file(path);
        let key = stamp.finish_hex();
        if let Some(hit) = ES_MEM_CACHE.lock().unwrap_or_else(PoisonError::into_inner).get(&key) {
            return Ok(hit);
        }
        if let Some(raw) = vnab_core::cache::read_bytes(ES_CACHE_SCOPE, &key, ES_CACHE_MAGIC)
            && let Some(hit) = decode_index(&raw)
        {
            ES_MEM_CACHE.lock().unwrap_or_else(PoisonError::into_inner).put(key, hit.clone());
            return Ok(hit);
        }
        let mut file = std::fs::File::open(path).with_context(|| format!("MPEG: 无法打开 {}", path.display()))?;
        Self::scan_cached_key_with_source(&key, &mut file, Some(path))
    }

    /// 对可定位流（文件、封包区间、内存游标）用头/中/尾三段采样指纹查缓存，避免预览时重复扫描数百 MB。
    pub fn scan_seekable_cached<R: Read + Seek>(src: &mut R) -> Result<Self> {
        let key = fingerprint_seekable(src)?;
        Self::scan_cached_key(&key, src)
    }

    /// 对内存字节切片走采样指纹缓存扫描。
    pub fn scan_bytes_cached(bytes: &[u8]) -> Result<Self> {
        let key = fingerprint_bytes(bytes);
        let mut slice = bytes;
        Self::scan_cached_key(&key, &mut slice)
    }

    /// 把整个流扫一遍（使用 SIMD `00 00 01` 起始码前缀搜索加速）。
    pub fn scan(src: &mut dyn Read) -> Result<Self> {
        /// 序列头里的帧率代码 → 帧率（ISO 11172-2 / 13818-2 的表）。
        const RATES: [f64; 9] = [0.0, 24000.0 / 1001.0, 24.0, 25.0, 30000.0 / 1001.0, 30.0, 50.0, 60000.0 / 1001.0, 60.0];
        let mut buf = vec![0u8; 1 << 20];
        // 最近读到的 3 个字节（找 00 00 01 用，跨块也认得出）。
        let mut window = 0x00FF_FFFF_u32;
        let mut at = 0u64;
        let mut s = Scan::default();
        let mut capture: Option<(Capture, u64)> = None;
        let mut first = true;
        loop {
            let n = match src.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(anyhow::Error::new(e).context(format!("MPEG: 第 {at} 字节无法读取"))),
            };
            let chunk = buf.get(..n).unwrap_or_default();
            let mut i = 0usize;
            while i < chunk.len() {
                if capture.is_none() && window != 1 {
                    // 先处理跨块边界（前 2 字节为 `00 00` 或前 1 字节为 `00` 的情况），其余整段走 SIMD `00 00 01` 搜索。
                    if (window & 0xFFFF) == 0 && chunk[i] == 1 {
                        window = 1;
                        at += 1;
                        i += 1;
                        continue;
                    }
                    if (window & 0xFF) == 0 && chunk.get(i..i + 2) == Some(&[0u8, 1][..]) {
                        window = 1;
                        at += 2;
                        i += 2;
                        continue;
                    }
                    match vnab_core::search::find_bytes_first(&chunk[i..], ES_START_CODE_PREFIX, false) {
                        Some(rel) => {
                            let step = rel + 3;
                            window = 1;
                            at += step as u64;
                            i += step;
                            continue;
                        }
                        None => {
                            window = push_window(window, &chunk[i..]);
                            at += (chunk.len() - i) as u64;
                            break;
                        }
                    }
                }
                let b = chunk[i];
                if window == 1 {
                    // 起始码从 3 个字节之前开始。
                    let start = at.saturating_sub(3);
                    if first && (b != 0xB3 || start != 0) {
                        bail!("MPEG: 不是从序列头开始的基本流");
                    }
                    first = false;
                    if let Some((c, from)) = &capture {
                        bail!("MPEG: 第 {from} 字节的头（{:02X}）没读完就遇到了下一个起始码", c.code);
                    }
                    match b {
                        0x00 => {
                            s.halves += 2;
                            s.pending_picture = true;
                        }
                        0xB3 | 0xB8 => {
                            s.pending_picture = false;
                            ensure!(s.halves % 2 == 0, "MPEG: 第 {start} 字节的头前面只有一张场图像");
                            let frames = s.halves / 2;
                            // 序列头后面紧跟的图组头是同一个位置（前面的帧数一样）：留前一个。
                            if s.points.last().is_none_or(|p| p.1 != frames) {
                                s.points.push((start, frames));
                            }
                        }
                        0xB2 => {
                            s.user_data_blocks += 1;
                        }
                        _ => {}
                    }
                    if matches!(b, 0xB3 | 0xB5 | 0xB8) {
                        capture = Some((Capture { code: b, bytes: [0; 8], len: 0 }, start));
                    }
                } else if let Some((c, from)) = &mut capture {
                    if let Some(slot) = c.bytes.get_mut(c.len) {
                        *slot = b;
                    }
                    c.len += 1;
                    if c.len >= c.need() {
                        let from = *from;
                        if let Some((c, _)) = capture.take() {
                            s.header(&c, from)?;
                        }
                    }
                }
                window = ((window << 8) | u32::from(b)) & 0xFF_FFFF;
                at += 1;
                i += 1;
            }
        }
        if let Some((c, from)) = capture {
            bail!("MPEG: 第 {from} 字节的头（{:02X}）被截断", c.code);
        }
        let code = s.code.context("MPEG: 没有序列头")?;
        let base = RATES.get(usize::from(code)).copied().context("MPEG: 帧率代码不合法")?;
        let fps = s.ext.map_or(base, |(n, d)| base * f64::from(n + 1) / f64::from(d + 1));
        ensure!(s.halves % 2 == 0, "MPEG: 最后只有一张场图像");
        let frames = s.halves / 2;
        ensure!(frames > 0, "MPEG: 一帧也没有");
        Ok(Self {
            fps,
            frames,
            points: s.points,
            aspect_code: s.aspect_code,
            bitrate_raw: s.bitrate_raw,
            vbv_buffer: s.vbv_buffer,
            profile_level: s.profile_level,
            chroma_format: s.chroma_format,
            progressive: s.progressive,
            first_gop_timecode: s.first_gop_timecode,
            user_data_blocks: s.user_data_blocks,
        })
    }

    /// 导出 MPEG-1/2 基本流序列头 / GOP / 用户数据元数据供检视面板展示。
    #[must_use]
    pub fn extra_fields(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        out.push((tr!("MPEG ES 关键点", "MPEG ES seek points").to_owned(), format!("{}（{} 帧）", self.points.len(), self.frames)));
        let aspect = if self.profile_level.is_some() {
            match self.aspect_code {
                1 => "1:1 (Square)",
                2 => "4:3 DAR",
                3 => "16:9 DAR",
                4 => "2.21:1 DAR",
                _ => "other",
            }
            .to_owned()
        } else {
            format!("code {}", self.aspect_code)
        };
        out.push((tr!("序列头宽高比", "Sequence aspect").to_owned(), aspect));
        if self.bitrate_raw == 0x3_FFFF {
            out.push((tr!("序列头码率", "Sequence bitrate").to_owned(), "VBR (0x3FFFF)".to_owned()));
        } else if self.bitrate_raw > 0 {
            out.push((tr!("序列头码率", "Sequence bitrate").to_owned(), format!("{} kbps", u64::from(self.bitrate_raw) * 400 / 1000)));
        }
        if self.vbv_buffer > 0 {
            out.push(("VBV Buffer".to_owned(), format!("{} KiB", u32::from(self.vbv_buffer) * 16)));
        }
        if let Some(pl) = self.profile_level {
            out.push(("MPEG-2 Profile/Level".to_owned(), format!("0x{pl:02X}")));
        }
        if let Some(ch) = self.chroma_format {
            let s = match ch {
                1 => "4:2:0",
                2 => "4:2:2",
                3 => "4:4:4",
                _ => "reserved",
            };
            out.push((tr!("色度子采样", "Chroma format").to_owned(), s.to_owned()));
        }
        if let Some(prog) = self.progressive {
            out.push((
                tr!("逐行序列", "Progressive sequence").to_owned(),
                if prog { tr!("是", "Yes") } else { tr!("否（隔行）", "No (interlaced)") }.to_owned(),
            ));
        }
        if let Some(tc) = &self.first_gop_timecode {
            out.push((tr!("首 GOP 时间码", "First GOP timecode").to_owned(), tc.clone()));
        }
        if self.user_data_blocks > 0 {
            out.push((tr!("用户数据块 (0xB2)", "User data blocks (0xB2)").to_owned(), self.user_data_blocks.to_string()));
        }
        out
    }

    /// `seconds` 秒那一帧之前最近的可跳位置：(字节位置, 那里是第几帧)。
    pub fn point(&self, seconds: f64) -> (u64, u64) {
        let frame = (seconds.max(0.0) * self.fps) as u64;
        let i = self.points.partition_point(|p| p.1 <= frame);
        // 第一个位置总是文件开头的序列头（帧数 0），所以 i ≥ 1。
        self.points.get(i.saturating_sub(1)).copied().unwrap_or((0, 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_es(rate: u8, gops: usize, gop: usize, pad: usize, header_each: bool) -> Vec<u8> {
        let mut b = Vec::new();
        for g in 0..gops {
            if g == 0 || header_each {
                b.extend_from_slice(&[0, 0, 1, 0xB3, 0x14, 0x00, 0xF0, 0x10 | rate, 0xFF, 0xFF, 0xE0, 0x00]);
            }
            b.extend_from_slice(&[0, 0, 1, 0xB8, 0, 8, 0, 0]);
            for _ in 0..gop {
                b.extend_from_slice(&[0, 0, 1, 0x00, 0, 0x0F, 0xFF, 0xF8]);
                // 片（slice）的起始码不算帧。
                b.extend_from_slice(&[0, 0, 1, 0x01]);
                b.extend(std::iter::repeat_n(0x55, pad));
            }
        }
        b.extend_from_slice(&[0, 0, 1, 0xB7]);
        b
    }

    /// 每次最多给 `step` 个字节的读取器（起始码会被切在两次读取之间）。
    struct Drip<'a>(&'a [u8], usize);
    impl Read for Drip<'_> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.0.len().min(self.1).min(buf.len());
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::Error::other("disk"))
        }
    }

    #[test]
    fn es_index_counts_pictures() {
        // 30 fps（代码 5）、4 个图组各 15 帧：60 帧 = 2 秒；每个图组一个可跳位置。
        let es = fake_es(5, 4, 15, 7, true);
        assert!(EsIndex::applies(&es));
        let whole = EsIndex::scan(&mut es.as_slice()).unwrap();
        assert_eq!((whole.fps, whole.frames, whole.points.len()), (30.0, 60, 4));
        assert!((whole.seconds() - 2.0).abs() < 1e-9);
        assert_eq!(whole.points[0], (0, 0));
        assert_eq!(whole.points[1].1, 15);
        assert_eq!(&es[whole.points[2].0 as usize..][..4], [0, 0, 1, 0xB3]);
        for step in [1, 2, 3, 5] {
            assert_eq!(EsIndex::scan(&mut Drip(&es, step)).unwrap(), whole);
        }
        assert_eq!(whole.point(0.0).1, 0);
        assert_eq!(whole.point(0.49).1, 0);
        assert_eq!(whole.point(0.5).1, 15);
        assert_eq!(whole.point(1.99).1, 45);
        assert_eq!(whole.point(99.0).1, 45);
        let one = EsIndex::scan(&mut fake_es(8, 3, 10, 0, false).as_slice()).unwrap();
        assert_eq!((one.fps, one.frames, one.points.iter().map(|p| p.1).collect::<Vec<_>>()), (60.0, 30, vec![0, 10, 20]));
        assert!(!EsIndex::applies(&[0, 0, 1, 0xBA]));
    }

    #[test]
    fn es_index_errors() {
        let err = |b: &[u8]| format!("{:#}", EsIndex::scan(&mut &b[..]).unwrap_err());
        assert!(err(&[0u8, 0, 1, 0xBA, 0, 0, 1, 0xB3, 0, 0, 0, 5, 0, 0, 1, 0]).contains("序列头开始"));
        assert!(err(&fake_es(0, 1, 5, 0, true)).contains("帧率代码 0"));
        assert!(err(&fake_es(5, 1, 0, 0, true)).contains("一帧也没有"));
        // 两个序列头帧率不一样。
        let mut mixed = fake_es(5, 1, 3, 0, true);
        mixed.extend(fake_es(3, 1, 3, 0, true));
        assert!(err(&mixed).contains("不一样"));
        // 序列头被截断。
        assert!(err(&[0, 0, 1, 0xB3, 0x14]).contains("截断"));
        assert!(format!("{:#}", EsIndex::scan(&mut Broken).unwrap_err()).contains("disk"));
    }

    /// MPEG-2：序列扩展改帧率，两张场图像算一帧，下拉报错。
    #[test]
    fn mpeg2_extensions() {
        let seq = [0, 0, 1, 0xB3, 0x14, 0x00, 0xF0, 0x10 | 4, 0xFF, 0xFF, 0xE0, 0x00];
        // 序列扩展：n = 1、d = 0（帧率 × 2）。
        let seq_ext = [0, 0, 1, 0xB5, 0x14, 0x8A, 0x00, 0x01, 0x00, 0b0010_0000];
        let picture = |structure: u8, rff: bool| -> Vec<u8> {
            let mut p = vec![0, 0, 1, 0x00, 0, 0x0F, 0xFF, 0xF8];
            p.extend([0, 0, 1, 0xB5, 0x8F, 0xFF, 0xF0 | structure, if rff { 2 } else { 0 }, 0x80]);
            p.extend([0, 0, 1, 0x01, 0x55]);
            p
        };
        let mut b = [&seq[..], &seq_ext].concat();
        for _ in 0..4 {
            b.extend(picture(1, false));
            b.extend(picture(2, false));
        }
        b.extend(picture(3, false));
        let i = EsIndex::scan(&mut b.as_slice()).unwrap();
        assert_eq!(i.frames, 5);
        assert!((i.fps - 60000.0 / 1001.0).abs() < 1e-9);
        let mut odd = b.clone();
        odd.extend(picture(1, false));
        assert!(EsIndex::scan(&mut odd.as_slice()).is_err());
        let mut pulldown = b;
        pulldown.extend(picture(3, true));
        assert!(format!("{:#}", EsIndex::scan(&mut pulldown.as_slice()).unwrap_err()).contains("repeat_first_field"));

        // 图像编码扩展出现在图像起始码之前：报错且不发生 halves 下溢 panic。
        let mut stray_ext = seq.to_vec();
        stray_ext.extend([0, 0, 1, 0xB5, 0x8F, 0xFF, 0xF1, 0x00, 0x80]);
        stray_ext.extend(picture(3, false));
        assert!(EsIndex::scan(&mut stray_ext.as_slice()).is_err());

        // 同一图像后连续两个场图像编码扩展：第二个报错。
        let mut dup_ext = seq.to_vec();
        dup_ext.extend([0, 0, 1, 0x00, 0, 0x0F, 0xFF, 0xF8]);
        dup_ext.extend([0, 0, 1, 0xB5, 0x8F, 0xFF, 0xF1, 0x00, 0x80]);
        dup_ext.extend([0, 0, 1, 0xB5, 0x8F, 0xFF, 0xF1, 0x00, 0x80]);
        assert!(EsIndex::scan(&mut dup_ext.as_slice()).is_err());
    }

    #[test]
    fn es_index_zero_stuffing_and_codec_and_cache() {
        // 覆盖各类分块边界尺寸下的填充零字节（`00 00 00 00 01`）。
        let mut es = fake_es(5, 3, 10, 11, true);
        // 在最后一个 GOP 的序列头前插入额外填充零字节。
        let last_off = EsIndex::scan(&mut es.as_slice()).unwrap().points[2].0 as usize;
        es.splice(last_off..last_off, [0u8, 0, 0, 0]);
        let expected = EsIndex::scan(&mut es.as_slice()).unwrap();
        assert_eq!(expected.frames, 30);
        assert_eq!(expected.points.len(), 3);
        for step in [1, 2, 3, 4, 5, 7, 13] {
            assert_eq!(EsIndex::scan(&mut Drip(&es, step)).unwrap(), expected);
        }

        // 二进制编解码往返与损坏数据拒绝测试。
        let enc = encode_index(&expected);
        assert_eq!(decode_index(&enc), Some(expected.clone()));
        assert_eq!(decode_index(&enc[..enc.len() - 1]), None);
        assert_eq!(decode_index(&[]), None);

        // 按键缓存命中时第二次调用不重读流（第二次故意传入 `Broken` reader）。
        let unique_key = format!("test_es_key_{}", std::process::id());
        let first = EsIndex::scan_cached_key(&unique_key, &mut es.as_slice()).unwrap();
        let second = EsIndex::scan_cached_key(&unique_key, &mut Broken).unwrap();
        assert_eq!(first, expected);
        assert_eq!(second, expected);

        // 可寻址流缓存命中时二次打开仅读取指纹字节，不扫描完整负载。
        let big = fake_es(5, 4, 15, 2000, true);
        assert!(big.len() > ES_FINGERPRINT_WINDOW * 3);
        struct CountingCursor {
            inner: std::io::Cursor<Vec<u8>>,
            read_bytes: usize,
        }
        impl Read for CountingCursor {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                let n = self.inner.read(buf)?;
                self.read_bytes += n;
                Ok(n)
            }
        }
        impl Seek for CountingCursor {
            fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
                self.inner.seek(pos)
            }
        }
        let mut c1 = CountingCursor { inner: std::io::Cursor::new(big.clone()), read_bytes: 0 };
        let i1 = EsIndex::scan_seekable_cached(&mut c1).unwrap();
        let mut c2 = CountingCursor { inner: std::io::Cursor::new(big.clone()), read_bytes: 0 };
        let i2 = EsIndex::scan_seekable_cached(&mut c2).unwrap();
        assert_eq!(i1, i2);
        assert!(c2.read_bytes <= ES_FINGERPRINT_WINDOW * 3, "cache hit must not rescan full stream: {} bytes", c2.read_bytes);

        // 内存字节切片共享相同指纹并直接命中缓存。
        let i3 = EsIndex::scan_bytes_cached(&big).unwrap();
        assert_eq!(i3, i1);
    }
}
