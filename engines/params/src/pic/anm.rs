//! 动画：ANM（AN00 / AN10 / AN20 / AN21）与 PLT（PL00 / PL01 / PL10 / PL11 / PL20 / PL30）。
//!
//! ```text
//! AN00/AN10  画布(x,y,w,h) u16 帧表项数 u8 循环 u8 · 帧表(u16 等待, u16 图片)×n
//!            u16 图片数 · 图片(x,y,w,h,[AN10: u32 通道],像素)
//! AN20       u16 命令数 u8 循环 u8 · 命令(u8 类型 + 0/8/4 字节参数) · u16 分支数 · 分支(2×i32) · 图片体 00
//! AN21       同 AN20，图片体前多一个 "[PIC]" + 2 字节子版本（00/01/10/11/20/30）
//! PLxx       "PL" + 2 字节子版本 · 图片体
//! ```
//!
//! 图片体（PL 文件与 AN21 `[PIC]` 相同，以 Start.exe 的解析为准）：
//!
//! ```text
//! u16 帧数（0 = 没有图片，后面什么都没有）· 画布(x,y,w,h)
//! 00  每帧 (x,y,w,h,u32 通道,像素)
//! 01  u32 通道 · 第一帧像素（画布大小）· 其后每帧是画布大小的原样差分
//! 10  第一帧 (x,y,w,h,通道,像素) · 其后每帧 (u8 通道步长, u32 长度, 交错 RLE 差分)
//! 11  第一帧 (x,y,w,h,通道,像素) · u16 未知 · 其后每帧 (u32 长度, Huffman 差分)
//! 20  u32 引擎跳过 · u16 压缩方式(3 BMR / 4 LZSS) · 每帧 (x,y,w,h,通道, u32 长度, 压缩像素)
//! 30  u32 通道 · u8 块大小 · 第一帧像素（画布大小）· 其后每帧 u8 标志：0 = 原样差分，否则 u32 长度 + 块变换
//! ```
//!
//! 像素都是自下而上的行；差分 = 本帧字节 − 上一帧字节（按字节回绕）。
//! 引擎贴图位置 = 帧的表面原点 + 画布原点；表面原点在 20 里是“画布原点 + 帧 x,y”，在 01 / 30 里是 0。
//! 这里 `FrameInfo` 的 x,y 记的就是表面原点，所以 `Info.x + FrameInfo.x` 就是画面上的位置。

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use vnab_core::inspect::{CanvasGuide, GuideKind, InspectReport, MetaSection, hex_preview};

use super::png::{self as pngio, Level};
use super::program::{self, ProgramDoc};
use super::{FrameInfo, Info, check_size, i32_at, rle, u16_at, u32_at};
use crate::compress::{bmr, huffman, lzss};
use crate::pic::Frame;

pub const FRAMES_TOML: &str = "frames.toml";
pub const PROGRAM_TOML: &str = "program.toml";

/// 一帧在文件里的存法。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Enc {
    /// 完整像素。
    Raw,
    /// `u8 步长, u32 长度, RLE 差分`（子版本 10）。
    Rle { step: u8 },
    /// 原样差分（子版本 01）。
    Plain,
    /// `u32 长度, Huffman 差分`（子版本 11）。
    Huffman,
    /// `u8 标志`：0 后跟原样差分；非 0 后跟 `u32 长度, 块变换`（子版本 30）。
    Block { flag: u8 },
    /// `u32 长度, 压缩像素`（子版本 20，3 = BMR，4 = LZSS）。
    Packed { mode: u16 },
}

impl Enc {
    fn is_delta(self) -> bool {
        !matches!(self, Enc::Raw | Enc::Packed { .. })
    }

    fn describe(self, block: u8) -> String {
        match self {
            Enc::Raw => String::new(),
            Enc::Rle { step } => trf!("差分 RLE（步长 {step}）", "delta RLE (step {step})"),
            Enc::Plain | Enc::Block { flag: 0 } => tr!("原样差分", "plain delta").into(),
            Enc::Huffman => tr!("差分 Huffman", "delta Huffman").into(),
            Enc::Block { .. } => trf!("块变换差分（块大小 {block}）", "block-transform delta (block size {block})"),
            Enc::Packed { mode: 3 } => tr!("BMR 压缩", "BMR compressed").into(),
            Enc::Packed { .. } => tr!("LZSS 压缩", "LZSS compressed").into(),
        }
    }
    fn storage_tag(self) -> String {
        match self {
            Enc::Raw => "raw".into(),
            Enc::Plain => "plain".into(),
            Enc::Rle { step } => format!("rle:{step}"),
            Enc::Huffman => "huffman".into(),
            Enc::Block { flag: 0 } => "block:0".into(),
            Enc::Block { flag } => format!("block:{flag}"),
            Enc::Packed { mode: 3 } => "bmr".into(),
            Enc::Packed { .. } => "lzss".into(),
        }
    }
}

#[derive(Debug, Clone)]
struct Record {
    /// 表面原点（见模块说明）。
    x: i32,
    y: i32,
    /// 文件头里直接存放的帧原点（除子版本 20 外与 x/y 相同）。
    raw_x: i32,
    raw_y: i32,
    w: u32,
    h: u32,
    channels: u8,
    enc: Enc,
    /// 这一帧可以整段重写的字节范围：像素，或差分 / 压缩记录（含其长度字段与标志）。
    start: usize,
    end: usize,
}

struct Layout {
    name: String,
    /// 容器大类："AN00" / "AN10" / "AN20" / "AN21" / "PL"。
    format: String,
    /// 图片体子版本：AN00/AN10 为 ""，AN20 为 "00"，AN21/PL 为 "00"～"30"。
    sub: String,
    /// 头部保留字节（AN00/AN10 偏移 23，AN20/AN21 偏移 7）。
    header_pad: u8,
    /// 原播放程序区在文件里的字节范围（PL 为 0..0）。
    program_range: (usize, usize),
    canvas: Option<(i32, i32, u32, u32)>,
    records: Vec<Record>,
    /// 容器级通道数（01/30 或首帧通道数）。
    channels: u8,
    /// 子版本 11 的 u16 未知字段。
    sub11_unknown: u16,
    /// 子版本 20 的引擎跳过 u32 和压缩方式（3 BMR / 4 LZSS）。
    sub20_skip: u32,
    sub20_mode: u16,
    /// 子版本 30 的块大小。
    block: u8,
    /// 图片体结束偏移（之后是尾随字节）。
    body_end: usize,
}

#[derive(Default)]
struct BodyMeta {
    channels: u8,
    sub11_unknown: u16,
    sub20_skip: u32,
    sub20_mode: u16,
    block: u8,
    end: usize,
}

fn channels(v: u32) -> Result<u8> {
    match v {
        1 | 3 | 4 => Ok(v as u8),
        _ => bail!("{}", tr!(format!("不支持 {v} 通道的帧"), format!("frames with {v} {} are not supported", vnab_core::log::noun(v, "channels")))),
    }
}

fn size_of(w: u32, h: u32, ch: u8) -> usize {
    w as usize * h as usize * usize::from(ch)
}

fn need(b: &[u8], end: usize, what: &str) -> Result<()> {
    if end > b.len() {
        bail!("{}", trf!("{what}被截断", "{what} truncated"));
    }
    Ok(())
}

/// 读一条完整记录 (x,y,w,h,[通道],像素)。
fn raw_record(b: &[u8], at: &mut usize, stored_channels: bool) -> Result<Record> {
    let (x, y, w, h) = (i32_at(b, *at)?, i32_at(b, *at + 4)?, u32_at(b, *at + 8)?, u32_at(b, *at + 12)?);
    *at += 16;
    let ch = if stored_channels {
        let c = channels(u32_at(b, *at)?)?;
        *at += 4;
        c
    } else {
        4
    };
    check_size(w, h)?;
    let start = *at;
    *at += size_of(w, h, ch);
    need(b, *at, tr!("帧像素", "frame pixels"))?;
    Ok(Record { x, y, raw_x: x, raw_y: y, w, h, channels: ch, enc: Enc::Raw, start, end: *at })
}

/// 读图片体（PL 文件 4 字节之后、AN21 `[PIC]xx` 之后、AN20 命令表之后）。
fn body(b: &[u8], mut at: usize, sub: &str, records: &mut Vec<Record>, meta: &mut BodyMeta) -> Result<Option<(i32, i32, u32, u32)>> {
    let count = usize::from(u16_at(b, at)?);
    at += 2;
    if count == 0 {
        meta.end = at;
        return Ok(None);
    }
    let c = (i32_at(b, at)?, i32_at(b, at + 4)?, u32_at(b, at + 8)?, u32_at(b, at + 12)?);
    at += 16;
    // 画布大小的第一帧（01 / 30）。
    let canvas_first = |at: &mut usize, ch: u8| -> Result<Record> {
        check_size(c.2, c.3)?;
        let start = *at;
        *at += size_of(c.2, c.3, ch);
        need(b, *at, tr!("第一帧像素", "first frame pixels"))?;
        Ok(Record { x: 0, y: 0, raw_x: 0, raw_y: 0, w: c.2, h: c.3, channels: ch, enc: Enc::Raw, start, end: *at })
    };
    match sub {
        "00" => {
            for _ in 0..count {
                records.push(raw_record(b, &mut at, true)?);
            }
            meta.channels = records.first().map_or(0, |r| r.channels);
        }
        "01" => {
            let ch = channels(u32_at(b, at)?)?;
            meta.channels = ch;
            at += 4;
            let first = canvas_first(&mut at, ch)?;
            let size = first.end - first.start;
            records.push(first.clone());
            for i in 1..count {
                let start = at;
                at += size;
                need(b, at, &trf!("第 {i} 帧差分", "frame {i} delta"))?;
                records.push(Record { enc: Enc::Plain, start, end: at, ..first.clone() });
            }
        }
        "10" | "11" => {
            let first = raw_record(b, &mut at, true)?;
            meta.channels = first.channels;
            records.push(first.clone());
            if sub == "11" {
                meta.sub11_unknown = u16_at(b, at)?;
                at += 2;
            }
            for i in 1..count {
                let start = at;
                let enc = if sub == "10" {
                    let step = *b.get(at).with_context(|| trf!("第 {i} 帧的差分记录被截断", "frame {i} delta record truncated"))?;
                    if step == 0 {
                        bail!("{}", trf!("第 {i} 帧的 RLE 步长是 0", "frame {i} has an RLE step of 0"));
                    }
                    at += 1;
                    Enc::Rle { step }
                } else {
                    Enc::Huffman
                };
                at += 4 + u32_at(b, at)? as usize;
                need(b, at, &trf!("第 {i} 帧差分", "frame {i} delta"))?;
                records.push(Record { enc, start, end: at, ..first.clone() });
            }
        }
        "20" => {
            // 引擎在画布之后固定跳过一个 DWORD 再读压缩方式（BB16 Start.exe 的 436870）。YaneKit 生成的文件少这个 DWORD，
            // 游戏也读不了，这里同样报错。
            meta.sub20_skip = u32_at(b, at)?;
            let mode = u16_at(b, at + 4)?;
            if !matches!(mode, 3 | 4) {
                bail!("{}", trf!("不支持压缩方式 {mode}（只有 3 = BMR、4 = LZSS）", "unsupported compression mode {mode} (only 3 = BMR, 4 = LZSS)"));
            }
            meta.sub20_mode = mode;
            at += 6;
            for i in 0..count {
                let (x, y, w, h) = (i32_at(b, at)?, i32_at(b, at + 4)?, u32_at(b, at + 8)?, u32_at(b, at + 12)?);
                let ch = channels(u32_at(b, at + 16)?)?;
                check_size(w, h)?;
                at += 20;
                let start = at;
                at += 4 + u32_at(b, at)? as usize;
                need(b, at, &trf!("第 {i} 帧压缩数据", "frame {i} compressed data"))?;
                records.push(Record {
                    x: c.0.wrapping_add(x),
                    y: c.1.wrapping_add(y),
                    raw_x: x,
                    raw_y: y,
                    w,
                    h,
                    channels: ch,
                    enc: Enc::Packed { mode },
                    start,
                    end: at,
                });
            }
            meta.channels = records.first().map_or(0, |r| r.channels);
        }
        "30" => {
            let ch = channels(u32_at(b, at)?)?;
            meta.channels = ch;
            meta.block = *b.get(at + 4).context(tr!("块大小被截断", "block size truncated"))?;
            if meta.block == 0 {
                bail!("{}", tr!("块大小是 0", "block size is 0"));
            }
            at += 5;
            let first = canvas_first(&mut at, ch)?;
            let size = first.end - first.start;
            records.push(first.clone());
            for i in 1..count {
                let start = at;
                let flag = *b.get(at).with_context(|| trf!("第 {i} 帧被截断", "frame {i} truncated"))?;
                at += 1;
                at += if flag == 0 { size } else { 4 + u32_at(b, at)? as usize };
                need(b, at, &trf!("第 {i} 帧差分", "frame {i} delta"))?;
                records.push(Record { enc: Enc::Block { flag }, start, end: at, ..first.clone() });
            }
        }
        other => bail!("{}", trf!("未知的图片体子版本 {other}", "unknown picture body sub-version {other}")),
    }
    meta.end = at;
    Ok(Some(c))
}

fn layout(b: &[u8]) -> Result<Layout> {
    let magic = String::from_utf8_lossy(&b[..4.min(b.len())]).into_owned();
    let mut records = Vec::new();
    let mut meta = BodyMeta::default();
    let (name, format, sub, header_pad, program_range, canvas) = match magic.as_str() {
        "AN00" | "AN10" => {
            let c = (i32_at(b, 4)?, i32_at(b, 8)?, u32_at(b, 12)?, u32_at(b, 16)?);
            let entries = usize::from(u16_at(b, 20)?);
            let pad = *b.get(23).context(tr!("AN 头部被截断", "AN header truncated"))?;
            let prog_end = 24 + entries * 4;
            let mut at = prog_end;
            let images = usize::from(u16_at(b, at)?);
            at += 2;
            for _ in 0..images {
                records.push(raw_record(b, &mut at, magic == "AN10")?);
            }
            meta.channels = records.first().map_or(if magic == "AN00" { 4 } else { 0 }, |r| r.channels);
            meta.end = at;
            (magic.clone(), magic.clone(), String::new(), pad, (20, prog_end), Some(c))
        }
        "AN20" | "AN21" => {
            let commands = usize::from(u16_at(b, 4)?);
            let pad = *b.get(7).context(tr!("AN 头部被截断", "AN header truncated"))?;
            let mut at = 8;
            for _ in 0..commands {
                let kind = *b.get(at).context(tr!("命令表被截断", "command table truncated"))?;
                at += 1 + match kind {
                    0 => 0,
                    1 => 8,
                    2..=5 => 4,
                    k => bail!("{}", trf!("未知的动画命令 {k}", "unknown animation command {k}")),
                };
            }
            let branches = usize::from(u16_at(b, at)?);
            at += 2 + branches * 8;
            let prog_end = at;
            let mut sub = "00".to_owned();
            if magic == "AN21" {
                if b.get(at..at + 5) != Some(b"[PIC]") {
                    bail!("{}", tr!("AN21 缺少 [PIC] 标记", "AN21 is missing the [PIC] marker"));
                }
                sub = String::from_utf8_lossy(b.get(at + 5..at + 7).context(tr!("[PIC] 子版本被截断", "[PIC] sub-version truncated"))?).into_owned();
                at += 7;
            }
            let c = body(b, at, &sub, &mut records, &mut meta)?;
            let name = if magic == "AN21" { format!("{magic} [PIC]{sub}") } else { magic.clone() };
            (name, magic.clone(), sub, pad, (4, prog_end), c)
        }
        m if m.starts_with("PL") && m.len() == 4 => {
            let sub = m[2..].to_owned();
            let c = body(b, 4, &sub, &mut records, &mut meta)?;
            (magic.clone(), "PL".to_owned(), sub, 0, (0, 0), c)
        }
        other => bail!("{}", trf!("暂不支持动画格式 {other}", "animation format {other} is not supported yet")),
    };
    Ok(Layout {
        name,
        format,
        sub,
        header_pad,
        program_range,
        canvas,
        records,
        channels: meta.channels,
        sub11_unknown: meta.sub11_unknown,
        sub20_skip: meta.sub20_skip,
        sub20_mode: meta.sub20_mode,
        block: meta.block,
        body_end: meta.end,
    })
}

/// 自上而下的帧 ↔ 文件里自下而上的字节。
fn file_order(f: &Frame) -> Vec<u8> {
    let row = f.width as usize * usize::from(f.channels);
    f.pixels.chunks_exact(row).rev().flatten().copied().collect()
}

fn from_file_order(r: &Record, raw: &[u8]) -> Frame {
    let mut f = Frame::new(r.w, r.h, r.channels);
    let row = r.w as usize * usize::from(r.channels);
    for (dst, src) in f.pixels.chunks_exact_mut(row).zip(raw.chunks_exact(row).rev()) {
        dst.copy_from_slice(src);
    }
    f
}

fn add(prev: &[u8], diff: &[u8]) -> Vec<u8> {
    prev.iter().zip(diff).map(|(p, d)| p.wrapping_add(*d)).collect()
}

fn sub(cur: &[u8], prev: &[u8]) -> Vec<u8> {
    cur.iter().zip(prev).map(|(c, p)| c.wrapping_sub(*p)).collect()
}

/// 解出一帧（文件字节顺序）。`prev2` 是再前一帧：块变换遇到未知命令时引擎保留双缓冲里的旧内容。
fn decode_record(b: &[u8], r: &Record, block: u8, prev: &[u8], prev2: Option<&[u8]>) -> Result<Vec<u8>> {
    let size = size_of(r.w, r.h, r.channels);
    let data = &b[r.start..r.end];
    let sized = |v: Vec<u8>, what: &str| -> Result<Vec<u8>> {
        if v.len() != size {
            bail!(
                "{}",
                tr!(
                    format!("{what}解出 {} 字节，应为 {size}", v.len()),
                    format!("{what}decoded {} {}, expected {size}", v.len(), vnab_core::log::noun(v.len(), "bytes"))
                )
            );
        }
        Ok(v)
    };
    Ok(match r.enc {
        Enc::Raw => data.to_vec(),
        Enc::Plain | Enc::Block { flag: 0 } => add(prev, &data[data.len() - size..]),
        Enc::Rle { step } => add(prev, &rle::decode(&data[5..], size, usize::from(step))?),
        Enc::Huffman => add(prev, &huffman::decode(&data[4..], size)?),
        Enc::Block { .. } => block_decode(&data[5..], prev, prev2, r.w as usize, r.h as usize, usize::from(r.channels), usize::from(block))?,
        Enc::Packed { mode: 3 } => sized(bmr::decode(&data[4..])?, "BMR ")?,
        Enc::Packed { .. } => sized(lzss::decode(&data[4..])?, "LZSS ")?,
    })
}

/// 编码一帧，返回替换 `start..end` 的字节。
fn encode_record(r: &Record, block: u8, cur: &[u8], prev: &[u8]) -> Vec<u8> {
    let with_len = |head: &[u8], payload: Vec<u8>| -> Vec<u8> {
        let mut out = head.to_vec();
        out.extend((payload.len() as u32).to_le_bytes());
        out.extend(payload);
        out
    };
    match r.enc {
        Enc::Raw => cur.to_vec(),
        Enc::Plain => sub(cur, prev),
        Enc::Rle { step } => with_len(&[step], rle::encode(&sub(cur, prev), usize::from(step))),
        Enc::Huffman => with_len(&[], huffman::encode(&sub(cur, prev))),
        Enc::Block { flag } => {
            // 原来是原样差分的帧仍写原样差分；块变换编不了（块大小不适合、控制流太长）时也退回原样差分。
            let packed = (flag != 0).then(|| block_encode(cur, prev, r.w as usize, r.h as usize, usize::from(r.channels), usize::from(block))).flatten();
            match packed {
                Some(p) => with_len(&[flag], p),
                None => [&[0u8][..], &sub(cur, prev)].concat(),
            }
        }
        Enc::Packed { mode: 3 } => with_len(&[], bmr::encode(cur)),
        Enc::Packed { .. } => {
            // lzss::encode 自带 u32 输出大小，PL20 的帧载荷正是“u32 大小 + 位流”。
            with_len(&[], lzss::encode(cur))
        }
    }
}

// ---------------------------------------------------------------- 块变换（子版本 30）
//
// 载荷：u8[4] 命令映射 · u16 控制流字节数 · 控制流 · u32 辅助区字节数 · 辅助区 · 字面像素
// 每个 块大小×块大小 的块从控制流读一元码（最多 3 个 1）得到下标 k，命令 = 映射[k]：
//   0 沿用上一帧   1 整块字面像素   2 位图（辅助区固定 块大小²/8 字节）选出的像素取字面值
//   3 稀疏（辅助区 u8 个数 + 块内下标列表）选出的像素取字面值   其他：引擎什么也不写
// 位图的字节 = (行×块大小 + 列)/8，位 = (行×(块大小<8 ? 块大小 : 0) + 列) & 7，高位在前。

fn mask_pos(row: usize, col: usize, bs: usize) -> (usize, usize) {
    let stride = if bs < 8 { bs } else { 0 };
    ((row * bs + col) / 8, (row * stride + col) & 7)
}

fn block_decode(p: &[u8], prev: &[u8], prev2: Option<&[u8]>, w: usize, h: usize, ch: usize, bs: usize) -> Result<Vec<u8>> {
    if p.len() < 10 {
        bail!("{}", tr!("块变换数据不足 10 字节", "block-transform data is shorter than 10 bytes"));
    }
    let map = [p[0], p[1], p[2], p[3]];
    let control_len = usize::from(u16::from_le_bytes([p[4], p[5]]));
    let aux_at = 6 + control_len + 4;
    if aux_at > p.len() {
        bail!("{}", tr!("块变换控制流被截断", "block-transform control stream truncated"));
    }
    let aux_len = u32::from_le_bytes([p[aux_at - 4], p[aux_at - 3], p[aux_at - 2], p[aux_at - 1]]) as usize;
    let Some(aux) = p.get(aux_at..aux_at + aux_len) else { bail!("{}", tr!("块变换辅助区被截断", "block-transform auxiliary area truncated")) };
    let lit = &p[aux_at + aux_len..];
    let mut control = crate::compress::BitReader::new(&p[6..6 + control_len]);
    let mut out = prev2.filter(|p| p.len() == prev.len()).map_or_else(|| vec![0; prev.len()], <[u8]>::to_vec);
    let (mut a, mut l) = (0usize, 0usize);
    let mask_bytes = bs * bs / 8;
    let literal = |out: &mut [u8], dst: usize, l: &mut usize| -> Result<()> {
        let Some(px) = lit.get(*l..*l + ch) else { bail!("{}", tr!("块变换字面像素被截断", "block-transform literal pixels truncated")) };
        out[dst..dst + ch].copy_from_slice(px);
        *l += ch;
        Ok(())
    };
    for by in (0..h).step_by(bs) {
        let bh = bs.min(h - by);
        for bx in (0..w).step_by(bs) {
            let bw = bs.min(w - bx);
            let mut k = 0;
            while k < 3 && control.bit().context(tr!("块变换控制流用完了", "block-transform control stream exhausted"))? == 1 {
                k += 1;
            }
            let at = |row: usize, col: usize| ((by + row) * w + bx + col) * ch;
            match map[k] {
                0 => {
                    for row in 0..bh {
                        let s = at(row, 0);
                        out[s..s + bw * ch].copy_from_slice(&prev[s..s + bw * ch]);
                    }
                }
                1 => {
                    for row in 0..bh {
                        for col in 0..bw {
                            literal(&mut out, at(row, col), &mut l)?;
                        }
                    }
                }
                2 => {
                    for row in 0..bh {
                        for col in 0..bw {
                            let (byte, bit) = mask_pos(row, col, bs);
                            let Some(&m) = aux.get(a + byte) else { bail!("{}", tr!("块变换位图越界", "block-transform bitmap out of bounds")) };
                            let dst = at(row, col);
                            if m & (0x80 >> bit) != 0 {
                                literal(&mut out, dst, &mut l)?;
                            } else {
                                out[dst..dst + ch].copy_from_slice(&prev[dst..dst + ch]);
                            }
                        }
                    }
                    a += mask_bytes;
                    if a > aux.len() {
                        bail!("{}", tr!("块变换位图被截断", "block-transform bitmap truncated"));
                    }
                }
                3 => {
                    let n = usize::from(*aux.get(a).context(tr!("块变换稀疏个数被截断", "block-transform sparse count truncated"))?);
                    let Some(list) = aux.get(a + 1..a + 1 + n) else {
                        bail!("{}", tr!("块变换稀疏下标被截断", "block-transform sparse indices truncated"))
                    };
                    let mut s = 0;
                    for row in 0..bh {
                        for col in 0..bw {
                            let dst = at(row, col);
                            if s < n && usize::from(list[s]) == row * bs + col {
                                literal(&mut out, dst, &mut l)?;
                                s += 1;
                            } else {
                                out[dst..dst + ch].copy_from_slice(&prev[dst..dst + ch]);
                            }
                        }
                    }
                    a += 1 + n;
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

/// 块变换编码：每块在“沿用 / 整块 / 位图 / 稀疏”里选最省的；编不了时返回 None。
fn block_encode(cur: &[u8], prev: &[u8], w: usize, h: usize, ch: usize, bs: usize) -> Option<Vec<u8>> {
    let mask_ok = (bs * bs).is_multiple_of(8) && (bs < 8 || bs.is_multiple_of(8));
    let sparse_ok = bs * bs <= 256;
    let mut ops = Vec::new();
    let (mut aux, mut lit) = (Vec::new(), Vec::new());
    let mut changed: Vec<(usize, usize)> = Vec::with_capacity(bs * bs);
    for by in (0..h).step_by(bs) {
        let bh = bs.min(h - by);
        for bx in (0..w).step_by(bs) {
            let bw = bs.min(w - bx);
            let at = |row: usize, col: usize| ((by + row) * w + bx + col) * ch;
            changed.clear();
            for row in 0..bh {
                for col in 0..bw {
                    let p = at(row, col);
                    if cur[p..p + ch] != prev[p..p + ch] {
                        changed.push((row, col));
                    }
                }
            }
            let n = changed.len();
            if n == 0 {
                ops.push(0u8);
                continue;
            }
            let raw = bw * bh * ch;
            let mask = if mask_ok { bs * bs / 8 + n * ch } else { usize::MAX };
            let sparse = if sparse_ok && n <= 255 { 1 + n + n * ch } else { usize::MAX };
            if raw <= mask && raw <= sparse {
                ops.push(1);
                (0..bh).for_each(|row| lit.extend_from_slice(&cur[at(row, 0)..at(row, 0) + bw * ch]));
            } else if mask <= sparse {
                ops.push(2);
                let base = aux.len();
                aux.resize(base + bs * bs / 8, 0);
                for &(row, col) in &changed {
                    let (byte, bit) = mask_pos(row, col, bs);
                    aux[base + byte] |= 0x80 >> bit;
                    lit.extend_from_slice(&cur[at(row, col)..at(row, col) + ch]);
                }
            } else {
                ops.push(3);
                aux.push(n as u8);
                aux.extend(changed.iter().map(|&(row, col)| (row * bs + col) as u8));
                changed.iter().for_each(|&(row, col)| lit.extend_from_slice(&cur[at(row, col)..at(row, col) + ch]));
            }
        }
    }
    // 出现次数多的命令用短码。
    let mut order = [0u8, 1, 2, 3];
    let count = |op: u8| ops.iter().filter(|&&o| o == op).count();
    order.sort_by_key(|&op| std::cmp::Reverse(count(op)));
    let mut bits = crate::compress::BitWriter::default();
    for op in &ops {
        let k = order.iter().position(|o| o == op).unwrap_or(3);
        (0..k).for_each(|_| bits.bit(1));
        if k < 3 {
            bits.bit(0);
        }
    }
    let control = bits.finish();
    let control_len = u16::try_from(control.len()).ok()?;
    let mut out = order.to_vec();
    out.extend(control_len.to_le_bytes());
    out.extend(control);
    out.extend((aux.len() as u32).to_le_bytes());
    out.extend(aux);
    out.extend(lit);
    // 自检：位图在少数块大小下会有位重叠，解不回来就不用块变换。
    (block_decode(&out, prev, None, w, h, ch, bs).ok()? == cur).then_some(out)
}

// ---------------------------------------------------------------- 对外接口

pub fn decode(b: &[u8]) -> Result<(Vec<Frame>, Info)> {
    let l = layout(b)?;
    let mut frames = Vec::with_capacity(l.records.len());
    let (mut prev, mut prev2): (Vec<u8>, Option<Vec<u8>>) = (Vec::new(), None);
    for (i, r) in l.records.iter().enumerate() {
        let raw = decode_record(b, r, l.block, &prev, prev2.as_deref()).with_context(|| trf!("第 {i} 帧", "frame {i}"))?;
        frames.push(from_file_order(r, &raw));
        prev2 = Some(std::mem::replace(&mut prev, raw));
    }
    let (x, y, width, height) = l.canvas.unwrap_or_default();
    let info = Info {
        format: l.name,
        width,
        height,
        x,
        y,
        channels: l.records.first().map_or(0, |r| r.channels),
        frames: l
            .records
            .iter()
            .map(|r| FrameInfo { x: r.x, y: r.y, width: r.w, height: r.h, channels: r.channels, storage: r.enc.describe(l.block) })
            .collect(),
        note: String::new(),
    };
    Ok((frames, info))
}

/// 生成 ANM / PLT 的完整结构化检视报告（`header_pad`、`sub11_unknown`、`sub20_skip`、`Enc::Block.flag`、每帧坐标/通道/存储、`Op::Result` 与尾部字节）。
pub fn inspect(b: &[u8]) -> Result<InspectReport> {
    let l = layout(b)?;
    let mut rep = InspectReport::default();
    let mut hdr = MetaSection::new("engine", tr!("ANM / PLT 文件头", "ANM / PLT Header"));
    hdr.push(tr!("格式", "Format"), &l.name);
    if !l.sub.is_empty() {
        hdr.push(tr!("图片体子版本", "Picture body sub-version"), &l.sub);
    }
    if let Some((cx, cy, cw, ch)) = l.canvas {
        hdr.push(tr!("画布尺寸", "Canvas dimensions"), format!("{cw}×{ch}"));
        hdr.push(tr!("画布原点", "Canvas origin"), format!("({cx}, {cy})"));
        if cx != 0 || cy != 0 {
            rep.guides.push(CanvasGuide {
                label: tr!("画布原点", "Canvas Origin").to_owned(),
                left: i64::from(cx),
                top: i64::from(cy),
                width: 0,
                height: 0,
                kind: GuideKind::Origin,
            });
        }
    }
    hdr.push(tr!("帧数", "Frame count"), l.records.len().to_string());
    if l.channels > 0 {
        hdr.push(tr!("通道数", "Channels"), l.channels.to_string());
        rep.color_summary = Some(match l.channels {
            1 => "Gray/8".to_owned(),
            3 => "BGR/8".to_owned(),
            _ => "BGRA/8".to_owned(),
        });
    }
    if l.sub == "20" {
        let mode_desc = match l.sub20_mode {
            3 => "3 (BMR)",
            4 => "4 (LZSS)",
            _ => "other",
        };
        hdr.push(tr!("PL20 压缩方式", "PL20 compression mode"), mode_desc);
        hdr.push("sub20_skip", format!("0x{:08X} ({})", l.sub20_skip, l.sub20_skip));
    }
    if l.sub == "30" {
        hdr.push(tr!("PL30 块大小", "PL30 block size"), format!("{}×{}", l.block, l.block));
    }
    if l.format != "PL" {
        hdr.push("header_pad", format!("0x{:02X} ({})", l.header_pad, l.header_pad));
    }
    if l.sub == "11" {
        hdr.push("sub11_unknown", format!("0x{:04X} ({})", l.sub11_unknown, l.sub11_unknown));
    }
    rep.push_section(hdr);

    let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
    if l.format != "PL" && l.header_pad != 0 {
        let msg = trf!("头部保留字节 header_pad=0x{:02X} 非零", "Header pad byte header_pad=0x{:02X} is non-zero", l.header_pad);
        unk.push_warn("header_pad", format!("0x{:02X} ({})", l.header_pad, l.header_pad), Some(msg.clone()));
        rep.warnings.push(msg);
    }
    if l.sub == "11" && l.sub11_unknown != 0 {
        let msg = trf!("子版本 11 未知字段 sub11_unknown=0x{:04X} 非零", "Sub-version 11 unknown field sub11_unknown=0x{:04X} is non-zero", l.sub11_unknown);
        unk.push_warn("sub11_unknown", format!("0x{:04X} ({})", l.sub11_unknown, l.sub11_unknown), Some(msg.clone()));
        rep.warnings.push(msg);
    }
    if l.sub == "20" && l.sub20_skip != 0 {
        let msg = trf!("子版本 20 跳过字段 sub20_skip=0x{:08X} 非零", "Sub-version 20 skipped field sub20_skip=0x{:08X} is non-zero", l.sub20_skip);
        unk.push_warn("sub20_skip", format!("0x{:08X} ({})", l.sub20_skip, l.sub20_skip), Some(msg.clone()));
        rep.warnings.push(msg);
    }

    let mut fsec = MetaSection::new("frames", tr!("帧元数据", "Frame Metadata"));
    for (i, r) in l.records.iter().enumerate() {
        let storage = match r.enc {
            Enc::Raw => tr!("完整像素", "raw").to_owned(),
            Enc::Block { flag } => {
                if flag > 1 {
                    let msg = trf!("第 {i} 帧块变换标志 flag={flag}（非常规值）", "Frame {i} block-transform flag={flag} (unusual value)");
                    unk.push_warn(trf!("帧 #{i} block flag", "Frame #{i} block flag"), format!("{flag} (0x{flag:02X})"), Some(msg.clone()));
                    rep.warnings.push(msg);
                }
                format!("{} (flag={flag})", r.enc.describe(l.block))
            }
            other => other.describe(l.block),
        };
        if i < 128 {
            let raw_pos = if r.raw_x != r.x || r.raw_y != r.y { format!(" [raw ({}, {})]", r.raw_x, r.raw_y) } else { String::new() };
            fsec.push(trf!("帧 #{i}", "Frame #{i}"), format!("({}, {}){raw_pos}, {}×{}, {} ch, {storage}", r.x, r.y, r.w, r.h, r.channels));
        }
    }
    if l.records.len() > 128 {
        fsec.push(tr!("其余帧", "Remaining frames"), trf!("共 {} 帧（仅展开前 128 帧）", "{} frames total (showing first 128)", l.records.len()));
    }
    rep.push_section(fsec);

    if let Ok(Some(prog)) = program::parse(b) {
        let mut psec = MetaSection::new("program", tr!("动画播放程序", "Animation Program"));
        psec.push(tr!("循环标志", "Looping"), if prog.looping { tr!("是", "yes") } else { tr!("否", "no") });
        psec.push(tr!("命令数", "Op count"), prog.ops.len().to_string());
        if !prog.tables.is_empty() {
            let tbl = prog.tables.iter().enumerate().map(|(i, (t, c))| format!("#{i}(target={t}, count={c})")).collect::<Vec<_>>().join(", ");
            psec.push(tr!("循环表", "Loop tables"), tbl);
        }
        let results: Vec<String> = prog
            .ops
            .iter()
            .enumerate()
            .filter_map(|(idx, op)| match *op {
                program::Op::Result(v) => Some(format!("#{idx}={v}")),
                _ => None,
            })
            .collect();
        if !results.is_empty() {
            psec.push_detail(
                "Op::Result",
                results.join(", "),
                tr!("动画向脚本返回的同步结果值（供脚本等待信号）", "Synchronization result values emitted to scripts"),
            );
        }
        rep.push_section(psec);
    }

    if l.body_end < b.len() {
        let tail = &b[l.body_end..];
        let hex = hex_preview(tail, 32);
        if tail.iter().any(|&x| x != 0) {
            let msg = trf!("图片体后存在 {} B 非零尾部字节", "{} B non-zero trailing bytes after picture body", tail.len());
            unk.push_warn(tr!("尾部字节", "Trailing bytes"), hex, Some(msg.clone()));
            rep.warnings.push(msg);
        } else {
            unk.push(tr!("尾部字节", "Trailing bytes"), trf!("{} B 全零", "{} B all zeros", tail.len()));
        }
    }
    rep.push_section(unk);

    Ok(rep)
}

/// 以原文件为底回封：记录之间的字节原样复制；本帧（以及差分帧的上一帧）没改的记录沿用原字节。
pub fn rebuild(orig: &[u8], old: &[Frame], new: &[Frame]) -> Result<Vec<u8>> {
    let l = layout(orig)?;
    if new.len() != l.records.len() {
        bail!(
            "{}",
            tr!(
                format!("动画有 {} 帧，PNG 有 {} 张（不支持增删帧）", l.records.len(), new.len()),
                format!(
                    "the animation has {} {} but there {} {} {} (adding/removing frames is not supported)",
                    l.records.len(),
                    vnab_core::log::noun(l.records.len(), "frames"),
                    vnab_core::log::verb(new.len(), "is", "are"),
                    new.len(),
                    vnab_core::log::noun(new.len(), "PNGs")
                )
            )
        );
    }
    let mut frames = Vec::with_capacity(new.len());
    for (i, (r, f)) in l.records.iter().zip(new).enumerate() {
        if f.width != r.w || f.height != r.h {
            bail!(
                "{}",
                trf!(
                    "第 {i} 帧尺寸应为 {}×{}，PNG 是 {}×{}（动画不支持改尺寸）",
                    "frame {i} should be {}×{} but the PNG is {}×{} (animations cannot be resized)",
                    r.w,
                    r.h,
                    f.width,
                    f.height
                )
            );
        }
        frames.push(super::convert_channels(f, r.channels)?);
    }
    let same = |i: usize| old.get(i) == Some(&frames[i]);
    let mut out = Vec::with_capacity(orig.len());
    let mut cursor = 0;
    let mut prev = Vec::new();
    for (i, r) in l.records.iter().enumerate() {
        out.extend_from_slice(&orig[cursor..r.start]);
        let cur = file_order(&frames[i]);
        let prev_ok = !r.enc.is_delta() || (i > 0 && same(i - 1));
        let prev2_ok = !matches!(r.enc, Enc::Block { flag } if flag != 0) || i < 2 || same(i - 2);
        if same(i) && prev_ok && prev2_ok {
            out.extend_from_slice(&orig[r.start..r.end]);
        } else {
            out.extend(encode_record(r, l.block, &cur, &prev));
        }
        cursor = r.end;
        prev = cur;
    }
    out.extend_from_slice(&orig[cursor..]);
    Ok(out)
}

// ---------------------------------------------------------------- 自由编辑目录（frames.toml + program.toml）

fn is_zero_u8(v: &u8) -> bool {
    *v == 0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FramesManifest {
    pub format: String,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas: Option<[i64; 4]>,
    #[serde(default)]
    pub channels: u8,
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub block_size: u8,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compression: Option<u16>,
    #[serde(default)]
    pub frame: Vec<FrameEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FrameEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<usize>,
    pub png: String,
    #[serde(default)]
    pub x: i32,
    #[serde(default)]
    pub y: i32,
    #[serde(default)]
    pub channels: u8,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub storage: String,
}

fn manifest_of(l: &Layout, stem: &str) -> FramesManifest {
    FramesManifest {
        format: l.format.clone(),
        version: l.sub.clone(),
        canvas: l.canvas.map(|(x, y, w, h)| [i64::from(x), i64::from(y), i64::from(w), i64::from(h)]),
        channels: l.channels,
        block_size: l.block,
        compression: (l.sub == "20").then_some(l.sub20_mode),
        frame: l
            .records
            .iter()
            .enumerate()
            .map(|(i, r)| FrameEntry {
                source: Some(i),
                png: format!("{stem}_{i:04}.png"),
                x: r.raw_x,
                y: r.raw_y,
                channels: r.channels,
                storage: r.enc.storage_tag(),
            })
            .collect(),
    }
}

/// 导出动画到目录：写出各帧 `<stem>_0000.png`、`frames.toml`，ANM 另写出 `program.toml`（含 0 帧纯程序动画）。
pub fn export_dir(orig: &[u8], dir: &Path, stem: &str, level: Level) -> Result<usize> {
    let l = layout(orig)?;
    let (frames, _) = decode(orig)?;
    crate::fsx::create_dir(dir)?;
    for (i, f) in frames.iter().enumerate() {
        crate::fsx::write(&dir.join(format!("{stem}_{i:04}.png")), &pngio::encode(f, level)?)?;
    }
    let manifest = manifest_of(&l, stem);
    let toml = crate::tomlfmt::to_string(
        &manifest,
        tr!(
            "ANM / PLT 动画帧清单：可修改 canvas、各帧 x/y/channels/png，或增删/重排 [[frame]]；未修改且保留 source 的帧沿用原压缩数据",
            "ANM / PLT frame manifest: edit canvas, per-frame x/y/channels/png, or add/remove/reorder [[frame]]; untouched frames keeping source reuse original compressed bytes"
        ),
    )?;
    crate::fsx::write(&dir.join(FRAMES_TOML), toml.as_bytes())?;
    if let Some(doc) = program::parse_doc(orig)? {
        crate::fsx::write(&dir.join(PROGRAM_TOML), doc.to_toml()?.as_bytes())?;
    }
    Ok(frames.len())
}

fn parse_canvas(c: [i64; 4]) -> Result<(i32, i32, u32, u32)> {
    let x = i32::try_from(c[0]).map_err(|_| anyhow::anyhow!("{}", tr!("frames.toml 的 canvas[0] 超出 i32 范围", "frames.toml canvas[0] out of i32 range")))?;
    let y = i32::try_from(c[1]).map_err(|_| anyhow::anyhow!("{}", tr!("frames.toml 的 canvas[1] 超出 i32 范围", "frames.toml canvas[1] out of i32 range")))?;
    let w = u32::try_from(c[2]).map_err(|_| anyhow::anyhow!("{}", tr!("frames.toml 的 canvas[2] 超出 u32 范围", "frames.toml canvas[2] out of u32 range")))?;
    let h = u32::try_from(c[3]).map_err(|_| anyhow::anyhow!("{}", tr!("frames.toml 的 canvas[3] 超出 u32 范围", "frames.toml canvas[3] out of u32 range")))?;
    Ok((x, y, w, h))
}

fn parse_enc(sub: &str, idx: usize, storage: &str, ch: u8, mode20: u16) -> Result<Enc> {
    if sub == "20" {
        return Ok(Enc::Packed { mode: mode20 });
    }
    if idx == 0 || sub == "00" || sub.is_empty() {
        return Ok(Enc::Raw);
    }
    let s = storage.trim().to_ascii_lowercase();
    Ok(match sub {
        "01" => Enc::Plain,
        "10" => {
            let step = if s.is_empty() || s == "rle" {
                ch
            } else if let Some(n) = s.strip_prefix("rle:") {
                let v: u8 = n.parse().with_context(|| trf!("第 {idx} 帧的 storage “{storage}”无效", "frame {idx}: invalid storage \"{storage}\""))?;
                ensure!(v > 0, "{}", trf!("第 {idx} 帧的 RLE 步长不能为 0", "frame {idx}: RLE step cannot be 0"));
                v
            } else {
                bail!(
                    "{}",
                    trf!("子版本 10 的第 {idx} 帧需要 rle:<步长>，不是 “{storage}”", "sub-version 10 frame {idx} expects rle:<step>, got \"{storage}\"")
                );
            };
            Enc::Rle { step }
        }
        "11" => Enc::Huffman,
        "30" => {
            let flag = if s.is_empty() || s == "block" {
                1
            } else if s == "plain" {
                0
            } else if let Some(n) = s.strip_prefix("block:") {
                n.parse().with_context(|| trf!("第 {idx} 帧的 storage “{storage}”无效", "frame {idx}: invalid storage \"{storage}\""))?
            } else {
                bail!(
                    "{}",
                    trf!(
                        "子版本 30 的第 {idx} 帧需要 block:<标志> 或 plain，不是 “{storage}”",
                        "sub-version 30 frame {idx} expects block:<flag> or plain, got \"{storage}\""
                    )
                );
            };
            Enc::Block { flag }
        }
        _ => bail!("{}", trf!("不支持的图片体子版本 {sub}", "unsupported picture body sub-version {sub}")),
    })
}

fn write_rect(out: &mut Vec<u8>, x: i32, y: i32, w: u32, h: u32) {
    out.extend(x.to_le_bytes());
    out.extend(y.to_le_bytes());
    out.extend(w.to_le_bytes());
    out.extend(h.to_le_bytes());
}

/// 从编辑目录回封动画（须包含 `frames.toml` 或 `program.toml`）。
pub fn rebuild_from_dir(orig: &[u8], dir: &Path) -> Result<Vec<u8>> {
    let frames_toml = dir.join(FRAMES_TOML);
    let prog_toml = dir.join(PROGRAM_TOML);
    let has_frames = frames_toml.try_exists().with_context(|| trf!("无法读取 {}", "cannot read {}", frames_toml.display()))?;
    let has_prog = prog_toml.try_exists().with_context(|| trf!("无法读取 {}", "cannot read {}", prog_toml.display()))?;
    ensure!(
        has_frames || has_prog,
        "{}",
        trf!(
            "{} 缺少 frames.toml 和 program.toml，请先导出动画目录再回封",
            "{} has neither frames.toml nor program.toml; export the animation folder before repacking",
            dir.display()
        )
    );

    let l = layout(orig)?;
    let (old_frames, _) = decode(orig)?;
    let manifest = if has_frames {
        let text = crate::fsx::read_text(&frames_toml)?;
        toml::from_str::<FramesManifest>(&text).map_err(|e| anyhow::anyhow!("{}", trf!("frames.toml 格式错误：{e}", "frames.toml syntax error: {e}")))?
    } else {
        manifest_of(&l, "frame")
    };

    let format = manifest.format.trim().to_ascii_uppercase();
    let is_an0 = matches!(format.as_str(), "AN00" | "AN10");
    let is_an2 = matches!(format.as_str(), "AN20" | "AN21");
    ensure!(
        is_an0 || is_an2 || format == "PL",
        "{}",
        trf!(
            "frames.toml 的 format “{}”无效（应为 AN00 / AN10 / AN20 / AN21 / PL）",
            "invalid frames.toml format \"{}\" (expected AN00 / AN10 / AN20 / AN21 / PL)",
            manifest.format
        )
    );
    let sub = if is_an0 {
        String::new()
    } else if format == "AN20" {
        "00".to_owned()
    } else {
        let v = if manifest.version.trim().is_empty() { "00" } else { manifest.version.trim() };
        ensure!(
            matches!(v, "00" | "01" | "10" | "11" | "20" | "30"),
            "{}",
            trf!("frames.toml 的 version “{v}”无效（应为 00/01/10/11/20/30）", "invalid frames.toml version \"{v}\" (expected 00/01/10/11/20/30)")
        );
        v.to_owned()
    };

    // 处理播放程序（AN00/AN10/AN20/AN21）。
    if has_prog && format == "PL" {
        bail!("{}", tr!("PL 格式没有播放程序，不能包含 program.toml", "PL format has no playback program and cannot use program.toml"));
    }
    let orig_prog_doc = program::parse_doc(orig)?;
    let prog_bytes = if is_an0 || is_an2 {
        let pad = if format == l.format { l.header_pad } else { 0 };
        if has_prog {
            let doc = ProgramDoc::from_toml(&crate::fsx::read_text(&prog_toml)?)?;
            if format == l.format && orig_prog_doc.as_ref() == Some(&doc) {
                orig[l.program_range.0..l.program_range.1].to_vec()
            } else if is_an0 {
                doc.encode_an0(pad)?
            } else {
                doc.encode_an2(pad)?
            }
        } else if format == l.format {
            orig[l.program_range.0..l.program_range.1].to_vec()
        } else if let Some(doc) = &orig_prog_doc {
            if is_an0 { doc.encode_an0(pad)? } else { doc.encode_an2(pad)? }
        } else {
            bail!("{}", tr!("缺少 program.toml", "missing program.toml"));
        }
    } else {
        Vec::new()
    };

    let count = manifest.frame.len();
    let count_u16 = u16::try_from(count).map_err(|_| anyhow::anyhow!("{}", tr!("帧数超过 65535", "frame count exceeds 65535")))?;

    // 读入所有帧 PNG。
    let mut loaded: Vec<(FrameEntry, Frame)> = Vec::with_capacity(count);
    for (i, e) in manifest.frame.into_iter().enumerate() {
        ensure!(
            !e.png.contains(['/', '\\', ':']) && e.png != ".." && e.png.to_ascii_lowercase().ends_with(".png"),
            "{}",
            trf!("第 {i} 帧的 png 必须是本目录里的 .png 文件名：{}", "frame {i}: png must be a .png file name in this directory: {}", e.png)
        );
        let f = pngio::read(&dir.join(&e.png))?;
        check_size(f.width, f.height)?;
        loaded.push((e, f));
    }

    let mode20 = manifest.compression.unwrap_or(if l.sub == "20" && matches!(l.sub20_mode, 3 | 4) { l.sub20_mode } else { 4 });
    ensure!(
        sub != "20" || matches!(mode20, 3 | 4),
        "{}",
        trf!("compression 只能是 3（BMR）或 4（LZSS），不是 {mode20}", "compression must be 3 (BMR) or 4 (LZSS), not {mode20}")
    );
    let block = if sub == "30" {
        let b = if manifest.block_size != 0 {
            manifest.block_size
        } else if l.block != 0 {
            l.block
        } else {
            8
        };
        ensure!(b > 0, "{}", tr!("block_size 不能为 0", "block_size cannot be 0"));
        b
    } else {
        0
    };

    // 规范化各帧通道与编码方式。
    let container_ch = if manifest.channels != 0 {
        channels(u32::from(manifest.channels))?
    } else if let Some((_, f0)) = loaded.first() {
        f0.channels
    } else if l.channels != 0 {
        l.channels
    } else {
        4
    };
    let mut frames: Vec<Frame> = Vec::with_capacity(count);
    let mut entries = Vec::with_capacity(count);
    let mut encs = Vec::with_capacity(count);
    for (i, (e, raw_f)) in loaded.into_iter().enumerate() {
        let ch = if format == "AN00" {
            4
        } else if matches!(sub.as_str(), "01" | "30") {
            container_ch
        } else if matches!(sub.as_str(), "10" | "11") {
            if i == 0 { if e.channels != 0 { channels(u32::from(e.channels))? } else { container_ch } } else { frames[0].channels }
        } else if e.channels != 0 {
            channels(u32::from(e.channels))?
        } else {
            raw_f.channels
        };
        let converted = super::convert_channels(&raw_f, ch).with_context(|| trf!("第 {i} 帧（{}）", "frame {i} ({})", e.png))?;
        let enc = parse_enc(&sub, i, &e.storage, ch, mode20)?;
        frames.push(converted);
        entries.push(e);
        encs.push(enc);
    }

    // 决定画布，并校验差分格式的一致尺寸约束。
    let mut canvas = match manifest.canvas {
        Some(c) => Some(parse_canvas(c)?),
        None => l.canvas.or_else(|| frames.first().map(|f| (0, 0, f.width, f.height))),
    };
    if count > 0 && matches!(sub.as_str(), "01" | "10" | "11" | "30") {
        let (w0, h0) = (frames[0].width, frames[0].height);
        for (i, f) in frames.iter().enumerate().skip(1) {
            if f.width != w0 || f.height != h0 {
                bail!(
                    "{}",
                    trf!(
                        "子版本 {sub} 要求所有帧尺寸一致：第 0 帧是 {w0}×{h0}，第 {i} 帧是 {}×{}（需要不同尺寸请把 frames.toml 的 version 改为 \"00\" 或 \"20\"）",
                        "sub-version {sub} requires uniform frame dimensions: frame 0 is {w0}×{h0}, frame {i} is {}×{} (set version = \"00\" or \"20\" in frames.toml for mixed sizes)",
                        f.width,
                        f.height
                    )
                );
            }
        }
        if matches!(sub.as_str(), "01" | "30") {
            let (cx, cy, cw, ch) = canvas.unwrap_or((0, 0, w0, h0));
            // 若用户统一改了全部帧尺寸而未手动改 canvas，则自动同步 canvas 宽高；若手动改了与帧不同的 canvas 则报错。
            if (cw, ch) != (w0, h0) {
                if l.canvas == Some((cx, cy, cw, ch)) {
                    canvas = Some((cx, cy, w0, h0));
                } else {
                    bail!(
                        "{}",
                        trf!(
                            "子版本 {sub} 要求帧尺寸（{w0}×{h0}）与画布宽高（{cw}×{ch}）一致",
                            "sub-version {sub} requires frame size ({w0}×{h0}) to match canvas ({cw}×{ch})"
                        )
                    );
                }
            }
        }
    }

    // 检查某帧能否直接复用原文件压缩字节（像素、尺寸、通道、编码方式及差分前驱均未变）。
    let frame_same = |i: usize| -> Option<&Record> {
        let src = entries[i].source?;
        let r = l.records.get(src)?;
        let f = &frames[i];
        (r.w == f.width && r.h == f.height && r.channels == f.channels && r.enc == encs[i] && old_frames.get(src) == Some(f)).then_some(r)
    };
    let can_reuse = |i: usize| -> Option<&Record> {
        let r = frame_same(i)?;
        if r.enc.is_delta() {
            let src = entries[i].source?;
            if i == 0 || src == 0 || entries[i - 1].source != Some(src - 1) || old_frames.get(src - 1) != Some(&frames[i - 1]) {
                return None;
            }
            if let Enc::Block { flag } = r.enc {
                if l.block != block {
                    return None;
                }
                if flag != 0 && src >= 2 && (i < 2 || entries[i - 2].source != Some(src - 2) || old_frames.get(src - 2) != Some(&frames[i - 2])) {
                    return None;
                }
            }
        }
        Some(r)
    };

    let mut out = Vec::with_capacity(orig.len());
    if is_an0 {
        let (cx, cy, cw, ch) = canvas.unwrap_or((0, 0, 0, 0));
        out.extend_from_slice(format.as_bytes());
        write_rect(&mut out, cx, cy, cw, ch);
        out.extend_from_slice(&prog_bytes);
        out.extend(count_u16.to_le_bytes());
        for i in 0..count {
            let f = &frames[i];
            write_rect(&mut out, entries[i].x, entries[i].y, f.width, f.height);
            if format == "AN10" {
                out.extend(u32::from(f.channels).to_le_bytes());
            }
            if let Some(r) = can_reuse(i) {
                out.extend_from_slice(&orig[r.start..r.end]);
            } else {
                out.extend(file_order(f));
            }
        }
    } else {
        if is_an2 {
            out.extend_from_slice(format.as_bytes());
            out.extend_from_slice(&prog_bytes);
            if format == "AN21" {
                out.extend_from_slice(b"[PIC]");
                out.extend_from_slice(sub.as_bytes());
            }
        } else {
            out.extend_from_slice(b"PL");
            out.extend_from_slice(sub.as_bytes());
        }
        out.extend(count_u16.to_le_bytes());
        if count > 0 {
            let (cx, cy, cw, ch) = canvas.unwrap_or((0, 0, frames[0].width, frames[0].height));
            write_rect(&mut out, cx, cy, cw, ch);
            match sub.as_str() {
                "01" => out.extend(u32::from(frames[0].channels).to_le_bytes()),
                "20" => {
                    out.extend((if l.sub == "20" { l.sub20_skip } else { 0 }).to_le_bytes());
                    out.extend(mode20.to_le_bytes());
                }
                "30" => {
                    out.extend(u32::from(frames[0].channels).to_le_bytes());
                    out.push(block);
                }
                _ => {}
            }
            let mut prev = Vec::new();
            for i in 0..count {
                let f = &frames[i];
                let cur = file_order(f);
                if sub == "00" || sub == "20" || (i == 0 && matches!(sub.as_str(), "10" | "11")) {
                    write_rect(&mut out, entries[i].x, entries[i].y, f.width, f.height);
                    out.extend(u32::from(f.channels).to_le_bytes());
                }
                if let Some(r) = can_reuse(i) {
                    out.extend_from_slice(&orig[r.start..r.end]);
                } else {
                    let rec = Record {
                        x: entries[i].x,
                        y: entries[i].y,
                        raw_x: entries[i].x,
                        raw_y: entries[i].y,
                        w: f.width,
                        h: f.height,
                        channels: f.channels,
                        enc: encs[i],
                        start: 0,
                        end: 0,
                    };
                    out.extend(encode_record(&rec, block, &cur, &prev));
                }
                if i == 0 && sub == "11" {
                    out.extend((if l.sub == "11" { l.sub11_unknown } else { 0 }).to_le_bytes());
                }
                prev = cur;
            }
        }
    }
    if format == l.format && sub == l.sub && l.body_end <= orig.len() {
        out.extend_from_slice(&orig[l.body_end..]);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: u32 = 13;
    const H: u32 = 9;

    fn le(v: &[i32]) -> Vec<u8> {
        v.iter().flat_map(|x| x.to_le_bytes()).collect()
    }

    /// 三帧测试图：第 2 帧改一小块（走稀疏 / 位图），第 3 帧大面积改（走整块）。
    fn pictures(ch: usize) -> Vec<Vec<u8>> {
        let n = W as usize * H as usize * ch;
        let a: Vec<u8> = (0..n).map(|i| (i * 7 % 251) as u8).collect();
        let mut b = a.clone();
        b[ch * 3..ch * 5].fill(9);
        let c: Vec<u8> = b.iter().enumerate().map(|(i, v)| if i % 3 == 0 { v ^ 0x5A } else { *v }).collect();
        vec![a, b, c]
    }

    /// 拼一个文件：`head` 之后跟由 `encode_record` 写出的各帧。
    fn build(head: Vec<u8>, sub: &str, block: u8, ch: u8, extra_after_first: &[u8]) -> Vec<u8> {
        let pics = pictures(usize::from(ch));
        let mut b = head;
        let base = Record { x: 0, y: 0, raw_x: 0, raw_y: 0, w: W, h: H, channels: ch, enc: Enc::Raw, start: 0, end: 0 };
        for (i, p) in pics.iter().enumerate() {
            let enc = match (sub, i) {
                ("20", _) => Enc::Packed { mode: if ch == 4 { 3 } else { 4 } },
                (_, 0) => Enc::Raw,
                ("01", _) => Enc::Plain,
                ("10", _) => Enc::Rle { step: ch },
                ("11", _) => Enc::Huffman,
                _ => Enc::Block { flag: 1 },
            };
            if sub == "20" || (i == 0 && matches!(sub, "10" | "11")) {
                b.extend(le(&[0, 0, W as i32, H as i32, i32::from(ch)]));
            }
            b.extend(encode_record(&Record { enc, ..base.clone() }, block, p, if i == 0 { p } else { &pics[i - 1] }));
            if i == 0 {
                b.extend(extra_after_first);
            }
        }
        b
    }

    fn check(b: &[u8], ch: u8) {
        let (frames, _) = decode(b).unwrap();
        let want: Vec<Frame> = pictures(usize::from(ch))
            .iter()
            .map(|p| from_file_order(&Record { x: 0, y: 0, raw_x: 0, raw_y: 0, w: W, h: H, channels: ch, enc: Enc::Raw, start: 0, end: 0 }, p))
            .collect();
        assert_eq!(frames, want);
        assert_eq!(rebuild(b, &frames, &frames).unwrap(), b);
        let mut changed = frames.clone();
        changed[1].pixels[7] ^= 0x33;
        let out = rebuild(b, &frames, &changed).unwrap();
        assert_eq!(decode(&out).unwrap().0, changed);
        // 全部重新编码也要解回同样的像素。
        assert_eq!(decode(&rebuild(b, &[], &frames).unwrap()).unwrap().0, frames);
    }

    fn pl(sub: &str) -> Vec<u8> {
        let mut h = format!("PL{sub}").into_bytes();
        h.extend(3u16.to_le_bytes());
        h.extend(le(&[5, -3, W as i32, H as i32]));
        h
    }

    #[test]
    fn pl01() {
        let mut h = pl("01");
        h.extend(le(&[3]));
        check(&build(h, "01", 0, 3, &[]), 3);
    }

    #[test]
    fn pl10() {
        check(&build(pl("10"), "10", 0, 4, &[]), 4);
    }

    #[test]
    fn pl11() {
        check(&build(pl("11"), "11", 0, 4, &[0x34, 0x12]), 4);
    }

    #[test]
    fn pl20_bmr_and_lzss() {
        for (ch, mode) in [(4u8, 3u16), (3, 4)] {
            let mut h = pl("20");
            h.extend(0u32.to_le_bytes());
            h.extend(mode.to_le_bytes());
            let b = build(h, "20", 0, ch, &[]);
            check(&b, ch);
            let (_, info) = decode(&b).unwrap();
            assert_eq!((info.frames[0].x, info.frames[0].y), (5, -3));
        }
    }

    #[test]
    fn pl30_block_sizes() {
        for bs in [4u8, 8, 16, 12, 3] {
            let mut h = pl("30");
            h.extend(le(&[4]));
            h.push(bs);
            let b = build(h, "30", bs, 4, &[]);
            check(&b, 4);
            if bs % 4 == 0 && bs != 12 {
                assert!(decode(&b).unwrap().1.frames[1].storage.starts_with(tr!("块变换", "block-transform")), "块大小 {bs} 应当用块变换");
            }
        }
    }

    /// 没有图片的 AN20（vrm 的 MAP.anm 那种：只有命令表，图片数 0，后面没有画布）。
    #[test]
    fn an20_without_images() {
        let mut b = b"AN20".to_vec();
        b.extend(2u16.to_le_bytes());
        b.extend([0u8, 0]);
        b.extend([0u8, 2, 7, 0, 0, 0]);
        b.extend(1u16.to_le_bytes());
        b.extend(le(&[0, 1]));
        b.extend(0u16.to_le_bytes());
        let (frames, info) = decode(&b).unwrap();
        assert!(frames.is_empty());
        assert_eq!((info.width, info.height), (0, 0));
        assert_eq!(rebuild(&b, &frames, &frames).unwrap(), b);
        assert_eq!(crate::pic::rebuild(&b, &[]).unwrap(), b);
    }

    #[test]
    fn an21_pic30() {
        let mut h = b"AN21".to_vec();
        h.extend(0u16.to_le_bytes());
        h.extend([0u8, 0]);
        h.extend(0u16.to_le_bytes());
        h.extend(b"[PIC]30");
        h.extend(3u16.to_le_bytes());
        h.extend(le(&[0, 0, W as i32, H as i32, 1]));
        h.push(8);
        let b = build(h, "30", 8, 1, &[]);
        check(&b, 1);
        assert_eq!(decode(&b).unwrap().1.format, "AN21 [PIC]30");
    }

    /// 自由编辑目录：逐字节往返、增删/重排帧、改尺寸/偏移、编辑 program.toml（含 0 帧 MAP.anm）。
    #[test]
    fn free_edit_frames_and_program_roundtrip() {
        let dir = std::env::temp_dir().join(format!("vnab-params-anm-free-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        // 1) PL20 逐字节往返 + 增帧 + 改尺寸与偏移 + 保留未改帧压缩字节。
        let mut h = pl("20");
        h.extend(0u32.to_le_bytes());
        h.extend(4u16.to_le_bytes());
        let pl20 = build(h, "20", 0, 3, &[]);
        let d1 = dir.join("pl20");
        assert_eq!(export_dir(&pl20, &d1, "spr", Level::Fast).unwrap(), 3);
        assert!(d1.join(FRAMES_TOML).is_file());
        assert!(!d1.join(PROGRAM_TOML).exists());
        assert_eq!(rebuild_from_dir(&pl20, &d1).unwrap(), pl20, "PL20 未修改必须逐字节一致");

        // 新增第 4 帧（不同尺寸 4×3，新偏移 (7, 9)），重排 0 和 2，并修改画布。
        let extra = Frame { width: 4, height: 3, channels: 3, pixels: vec![42; 4 * 3 * 3] };
        crate::fsx::write(&d1.join("extra.png"), &pngio::encode(&extra, Level::Fast).unwrap()).unwrap();
        let mut m: FramesManifest = toml::from_str(&std::fs::read_to_string(d1.join(FRAMES_TOML)).unwrap()).unwrap();
        m.canvas = Some([10, 20, 64, 64]);
        m.frame.swap(0, 2);
        m.frame.push(FrameEntry { source: None, png: "extra.png".into(), x: 7, y: 9, channels: 3, storage: String::new() });
        std::fs::write(d1.join(FRAMES_TOML), toml::to_string(&m).unwrap()).unwrap();
        let rebuilt = rebuild_from_dir(&pl20, &d1).unwrap();
        let (frames, info) = decode(&rebuilt).unwrap();
        assert_eq!(frames.len(), 4);
        assert_eq!((info.x, info.y, info.width, info.height), (10, 20, 64, 64));
        assert_eq!(frames[3], extra);
        assert_eq!((info.frames[3].x, info.frames[3].y), (17, 29));

        // 2) AN21 [PIC]30 逐字节往返 + 增帧（复用前面未改帧）+ 修改 program.toml。
        let mut h2 = b"AN21".to_vec();
        h2.extend(2u16.to_le_bytes());
        h2.extend([1u8, 0]);
        h2.extend([1u8]);
        h2.extend(0i32.to_le_bytes());
        h2.extend(0i32.to_le_bytes());
        h2.extend([2u8]);
        h2.extend(5i32.to_le_bytes());
        h2.extend(0u16.to_le_bytes());
        h2.extend(b"[PIC]30");
        h2.extend(3u16.to_le_bytes());
        h2.extend(le(&[0, 0, W as i32, H as i32, 4]));
        h2.push(8);
        let an21 = build(h2, "30", 8, 4, &[]);
        let d2 = dir.join("an21");
        assert_eq!(export_dir(&an21, &d2, "fx", Level::Fast).unwrap(), 3);
        assert!(d2.join(PROGRAM_TOML).is_file());
        assert_eq!(rebuild_from_dir(&an21, &d2).unwrap(), an21, "AN21 未修改必须逐字节一致");
        let mut pd = ProgramDoc::from_toml(&std::fs::read_to_string(d2.join(PROGRAM_TOML)).unwrap()).unwrap();
        pd.looping = false;
        pd.op.push(program::An2Op::Wait { ticks: 12 });
        std::fs::write(d2.join(PROGRAM_TOML), pd.to_toml().unwrap()).unwrap();
        let an21_mod = rebuild_from_dir(&an21, &d2).unwrap();
        let prog_back = program::parse_doc(&an21_mod).unwrap().unwrap();
        assert!(!prog_back.looping && prog_back.op.len() == 3);
        assert_eq!(decode(&an21_mod).unwrap().0, decode(&an21).unwrap().0);

        // 3) 0 帧纯程序 AN20（MAP.anm）：导出 frames.toml + program.toml，改程序后回封成功。
        let mut map = b"AN20".to_vec();
        map.extend(1u16.to_le_bytes());
        map.extend([0u8, 0]);
        map.extend([2u8]);
        map.extend(7i32.to_le_bytes());
        map.extend(0u16.to_le_bytes());
        map.extend(0u16.to_le_bytes());
        let d3 = dir.join("map");
        assert_eq!(export_dir(&map, &d3, "MAP", Level::Fast).unwrap(), 0);
        assert_eq!(rebuild_from_dir(&map, &d3).unwrap(), map);
        let mut mp = ProgramDoc::from_toml(&std::fs::read_to_string(d3.join(PROGRAM_TOML)).unwrap()).unwrap();
        mp.looping = true;
        mp.op.push(program::An2Op::Result { value: 42 });
        std::fs::write(d3.join(PROGRAM_TOML), mp.to_toml().unwrap()).unwrap();
        let map2 = rebuild_from_dir(&map, &d3).unwrap();
        assert!(decode(&map2).unwrap().0.is_empty());
        assert_eq!(program::parse_doc(&map2).unwrap().unwrap(), mp);
        // inspect 应报告 Op::Result 与 header_pad / sub20_skip / trailing bytes。
        let rep_map = inspect(&map2).unwrap();
        assert!(rep_map.sections.iter().flat_map(|s| &s.rows).any(|r| r.key == "Op::Result" && r.value.contains("42")));
        let mut pl20_tail = pl20.clone();
        pl20_tail.extend_from_slice(&[0xAA, 0xBB]);
        let rep_pl = inspect(&pl20_tail).unwrap();
        assert!(rep_pl.sections.iter().flat_map(|s| &s.rows).any(|r| r.key == "sub20_skip"));
        assert!(!rep_pl.warnings.is_empty());

        // 4) 仅有 PNG 而无 frames.toml / program.toml 的目录必须报错。
        let d4 = dir.join("no_manifest");
        let (pl_frames, _) = decode(&pl20).unwrap();
        for (i, f) in pl_frames.iter().enumerate() {
            crate::fsx::write(&d4.join(format!("f_{i:04}.png")), &pngio::encode(f, Level::Fast).unwrap()).unwrap();
        }
        assert!(rebuild_from_dir(&pl20, &d4).is_err());

        std::fs::remove_dir_all(&dir).unwrap();
    }
}
