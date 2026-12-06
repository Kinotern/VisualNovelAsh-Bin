//! GR 图片（`.gr`）：加密 + LZSS 压缩的 BMP。
//!
//! ```text
//! 文件 = LZSS 流（开头最多 0x174B 字节加密）  +  u8 种子
//! ```
//!
//! - 加密：流的前 `min(流长, 0x174B)` 字节用 Lehmer 发生器按数据密钥逐字节异或，种子是文件最后一个字节（见 [`crate::crypt`]）。
//! - LZSS：4096 字节的环形窗口，写位置从 0xFEE 开始，窗口初值全 0；标志字节从低位起，1 = 原样一个字节，
//!   0 = 两个字节的引用（低 12 位是窗口里的位置，高 4 位 + 3 是长度，3–18）。流到头就结束；
//!   流在一项的中间断掉时就停（引擎也是读到输入的末尾为止）；解出来的 BMP 够不够引擎读的长度另外核对，不够报错。
//! - 解出来是一个 BMP 文件。引擎按固定的布局读它（逆向笔记 §9.1）：信息头从 +14 起、8 / 16 位的调色板固定在 +0x36（256 项）、
//!   像素固定从 +0x36（24 / 32 位）或 +0x436（8 / 16 位）起；`bfOffBits`、`biClrUsed`、`biCompression` 都不看；
//!   行长 8 位 = 宽、16 位 = 2 × 宽（下标 + 透明度）、32 位 = 4 × 宽、24 位老一代 = 3 × 宽、新一代 = 3 × 宽 + 宽 % 4；
//!   高度必须是正的（自下而上）；只接受 8 / 16 / 24 / 32 位。这里照这个读，引擎读不了的报错。
//!   24 位、宽不是 4 的倍数的图两代读法不同，本工具还不能从 exe 判断是哪一代：两种行长都算，只有一种和解出来的像素区长度
//!   对上才认：文件正好到像素区末尾，或再补到 4 字节整倍数为止（样本里这种图都是补齐的行 + 末尾 2 个 0）；都对不上或都对上报错。
//!
//! 压缩器照引擎用的那种（经典的 lzss.c）做，没改过的图重新压缩与原文件逐字节相同。

use anyhow::{Context, Result, bail, ensure};
use vnab_core::inspect::{InspectReport, MetaSection, hex_preview};
use vnab_kit::palette;

use crate::crypt;

/// 加密的范围：流的开头最多这么多字节。
pub const CRYPT_SPAN: usize = 0x174B;

const WINDOW: usize = 4096;
const START: usize = 0xFEE;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 18;

/// 种子（文件最后一个字节）。
pub fn seed_of(bytes: &[u8]) -> Result<u8> {
    bytes.last().copied().context(tr!("GR 文件是空的", "empty GR file"))
}

/// 解密出 LZSS 流（不含末尾的种子字节）：仅复制并异或开头的加密段（最多 `CRYPT_SPAN` 字节），
/// 其余未加密负载直接借用原切片，避免对多 MB 图片整份拷贝。`limit` 只取开头这么多字节（读文件头用）。
fn stream<'a>(bytes: &'a [u8], key: &[u8], limit: Option<usize>) -> Result<(Vec<u8>, &'a [u8])> {
    let (&seed, body) = bytes.split_last().context(tr!("GR 文件是空的", "empty GR file"))?;
    let body = &body[..limit.map_or(body.len(), |l| l.min(body.len()))];
    let span = body.len().min(CRYPT_SPAN);
    let mut head = body[..span].to_vec();
    crypt::xor_lehmer(&mut head, i32::from(seed), key)?;
    Ok((head, &body[span..]))
}

/// LZSS 解压；`limit` 是最多解出多少字节（None = 解完）。输入用完就停：引擎的解码循环也是 `while (in < 长度)`，
/// 末尾半个引用（样本里有）引擎读到的是缓冲区里的别的字节，落在 BMP 之后；BMP 需要的部分够不够由 [`Header::read`] 核对。
pub(crate) fn unpack(src: &[u8], limit: Option<usize>) -> Result<Vec<u8>> {
    unpack_from(&[], src, limit)
}

fn unpack_from(head: &[u8], tail: &[u8], limit: Option<usize>) -> Result<Vec<u8>> {
    let total = head.len() + tail.len();
    let mut out = Vec::with_capacity(limit.unwrap_or(total.saturating_mul(4)));
    let mut win = [0u8; WINDOW];
    let mut wp = START;
    let mut i = 0;
    let mut flags = 0u32;
    let byte_at = |idx: usize| if idx < head.len() { head[idx] } else { tail[idx - head.len()] };
    let full = |out: &Vec<u8>| limit.is_some_and(|l| out.len() >= l);
    while i < total && !full(&out) {
        flags >>= 1;
        if flags & 0x100 == 0 {
            flags = u32::from(byte_at(i)) | 0xFF00;
            i += 1;
            if i >= total {
                break;
            }
        }
        if flags & 1 != 0 {
            let b = byte_at(i);
            i += 1;
            out.push(b);
            win[wp] = b;
            wp = (wp + 1) & (WINDOW - 1);
        } else {
            if i + 1 >= total {
                break;
            }
            let (lo, hi) = (usize::from(byte_at(i)), usize::from(byte_at(i + 1)));
            i += 2;
            let pos = lo | ((hi & 0xF0) << 4);
            for k in 0..(hi & 0x0F) + MIN_MATCH {
                let b = win[(pos + k) & (WINDOW - 1)];
                out.push(b);
                win[wp] = b;
                wp = (wp + 1) & (WINDOW - 1);
            }
        }
    }
    if let Some(l) = limit {
        out.truncate(l);
    }
    Ok(out)
}

/// LZSS 压缩：照经典的 lzss.c（二叉查找树找最长匹配，窗口初值全 0）一步一步做，
/// 这样没改过的数据重新压缩能得到和原文件一样的流。节点下标用 `u16`（最大 N+256=4352）减小缓存占用。
pub(crate) fn pack(src: &[u8]) -> Vec<u8> {
    const N: usize = WINDOW;
    const F: usize = MAX_MATCH;
    const NIL: u16 = N as u16;
    struct Tree {
        text: Vec<u8>,
        lson: Vec<u16>,
        rson: Vec<u16>,
        dad: Vec<u16>,
        match_pos: usize,
        match_len: usize,
    }
    impl Tree {
        fn insert(&mut self, r: usize) {
            let r16 = r as u16;
            let mut cmp = 1i32;
            let mut p = N + 1 + usize::from(self.text[r]);
            self.rson[r] = NIL;
            self.lson[r] = NIL;
            self.match_len = 0;
            loop {
                if cmp >= 0 {
                    let next = self.rson[p];
                    if next != NIL {
                        p = usize::from(next);
                    } else {
                        self.rson[p] = r16;
                        self.dad[r] = p as u16;
                        return;
                    }
                } else {
                    let next = self.lson[p];
                    if next != NIL {
                        p = usize::from(next);
                    } else {
                        self.lson[p] = r16;
                        self.dad[r] = p as u16;
                        return;
                    }
                }
                let mut i = 1;
                while i < F {
                    cmp = i32::from(self.text[r + i]) - i32::from(self.text[p + i]);
                    if cmp != 0 {
                        break;
                    }
                    i += 1;
                }
                if i > self.match_len {
                    self.match_pos = p;
                    self.match_len = i;
                    if i >= F {
                        break;
                    }
                }
            }
            self.dad[r] = self.dad[p];
            self.lson[r] = self.lson[p];
            self.rson[r] = self.rson[p];
            let (l, rr) = (usize::from(self.lson[p]), usize::from(self.rson[p]));
            self.dad[l] = r16;
            self.dad[rr] = r16;
            let d = usize::from(self.dad[p]);
            if usize::from(self.rson[d]) == p {
                self.rson[d] = r16;
            } else {
                self.lson[d] = r16;
            }
            self.dad[p] = NIL;
        }

        fn delete(&mut self, p: usize) {
            if self.dad[p] == NIL {
                return;
            }
            let q = if self.rson[p] == NIL {
                self.lson[p]
            } else if self.lson[p] == NIL {
                self.rson[p]
            } else {
                let mut t = usize::from(self.lson[p]);
                if self.rson[t] != NIL {
                    while self.rson[t] != NIL {
                        t = usize::from(self.rson[t]);
                    }
                    let (dt, lt) = (usize::from(self.dad[t]), self.lson[t]);
                    self.rson[dt] = lt;
                    self.dad[usize::from(lt)] = dt as u16;
                    self.lson[t] = self.lson[p];
                    let lp = usize::from(self.lson[p]);
                    self.dad[lp] = t as u16;
                }
                self.rson[t] = self.rson[p];
                let rp = usize::from(self.rson[p]);
                self.dad[rp] = t as u16;
                t as u16
            };
            self.dad[usize::from(q)] = self.dad[p];
            let d = usize::from(self.dad[p]);
            if usize::from(self.rson[d]) == p {
                self.rson[d] = q;
            } else {
                self.lson[d] = q;
            }
            self.dad[p] = NIL;
        }
    }
    let mut out = Vec::with_capacity(src.len() / 2 + 16);
    if src.is_empty() {
        return out;
    }
    let mut t = Tree { text: vec![0; N + F - 1], lson: vec![NIL; N + 1], rson: vec![NIL; N + 257], dad: vec![NIL; N + 1], match_pos: 0, match_len: 0 };
    let mut input = src.iter().copied();
    let (mut s, mut r) = (0usize, N - F);
    let mut len = 0;
    while len < F {
        let Some(c) = input.next() else { break };
        t.text[r + len] = c;
        len += 1;
    }
    for i in 1..=F {
        t.insert(r - i);
    }
    t.insert(r);
    let mut code = [0u8; 17];
    let (mut code_len, mut mask) = (1usize, 1u8);
    loop {
        if t.match_len > len {
            t.match_len = len;
        }
        if t.match_len < MIN_MATCH {
            t.match_len = 1;
            code[0] |= mask;
            code[code_len] = t.text[r];
            code_len += 1;
        } else {
            code[code_len] = (t.match_pos & 0xFF) as u8;
            code[code_len + 1] = (((t.match_pos >> 4) & 0xF0) | (t.match_len - MIN_MATCH)) as u8;
            code_len += 2;
        }
        mask = mask.wrapping_shl(1);
        if mask == 0 {
            out.extend_from_slice(&code[..code_len]);
            code[0] = 0;
            code_len = 1;
            mask = 1;
        }
        let last = t.match_len;
        let mut i = 0;
        while i < last {
            let Some(c) = input.next() else { break };
            t.delete(s);
            t.text[s] = c;
            if s < F - 1 {
                t.text[s + N] = c;
            }
            s = (s + 1) & (N - 1);
            r = (r + 1) & (N - 1);
            t.insert(r);
            i += 1;
        }
        while i < last {
            i += 1;
            t.delete(s);
            s = (s + 1) & (N - 1);
            r = (r + 1) & (N - 1);
            len -= 1;
            if len > 0 {
                t.insert(r);
            }
        }
        if len == 0 {
            break;
        }
    }
    if code_len > 1 {
        out.extend_from_slice(&code[..code_len]);
    }
    out
}

/// 只解开头、读出图的宽高（不解整张图）。
pub fn size(bytes: &[u8], key: &[u8]) -> Result<(u32, u32)> {
    // 26 字节的文件头 + 信息头开头，压缩后最多也就这么长（每 8 个字节一个标志字节）。
    let (head, tail) = stream(bytes, key, Some(64))?;
    let head = unpack_from(&head, tail, Some(30))?;
    bmp_size(&head)
}

/// 只读 BMP 文件头取宽高（不解码整张图）。
pub fn bmp_size(bmp: &[u8]) -> Result<(u32, u32)> {
    let h = Header::read(bmp, true)?;
    Ok((h.width as u32, h.height as u32))
}

/// 解成 BMP 文件；不是 BMP（密钥不对或不是 GR）报错。
pub fn decode(bytes: &[u8], key: &[u8]) -> Result<Vec<u8>> {
    let (head, tail) = stream(bytes, key, None)?;
    let out = unpack_from(&head, tail, None)?;
    ensure!(out.starts_with(b"BM"), "{}", tr!("解出来不是 BMP（密钥不对，或不是 GR 图片）", "the result is not a BMP (wrong key, or not a GR image)"));
    Ok(out)
}

/// 把 BMP 文件压成 GR（`seed` 是写在末尾的种子）。
pub fn encode(bmp: &[u8], key: &[u8], seed: u8) -> Result<Vec<u8>> {
    let mut s = pack(bmp);
    let span = s.len().min(CRYPT_SPAN);
    crypt::xor_lehmer(&mut s[..span], i32::from(seed), key)?;
    s.push(seed);
    Ok(s)
}

/// BMP 的像素：RGBA8，从上到下。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// 原 BMP 每像素多少位（8 / 16 / 24 / 32）；写回时照它。
    pub bits: u16,
}

fn le16(b: &[u8], at: usize) -> Result<u16> {
    Ok(u16::from_le_bytes(b.get(at..at + 2).context(tr!("BMP 不完整", "truncated BMP"))?.try_into()?))
}

fn le32(b: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_le_bytes(b.get(at..at + 4).context(tr!("BMP 不完整", "truncated BMP"))?.try_into()?))
}

/// 引擎读 BMP 时用到的头部字段和由它们定下来的布局。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Header {
    width: usize,
    height: usize,
    bits: u16,
    /// 像素区起点（固定 0x36 / 0x436）。
    data: usize,
    /// 每行字节数（见模块说明）。
    stride: usize,
}

impl Header {
    /// `head_only`：只看头（读尺寸时），不要求文件里有整个像素区。
    fn read(bmp: &[u8], head_only: bool) -> Result<Self> {
        ensure!(bmp.starts_with(b"BM"), "{}", tr!("不是 BMP", "not a BMP"));
        let (w, h, bits) = (le32(bmp, 18)? as i32, le32(bmp, 22)? as i32, le16(bmp, 28)?);
        ensure!(
            w > 0 && h > 0,
            "{}",
            trf!(
                "BMP 尺寸 {w}×{h}：引擎只读宽高为正（自下而上）的图",
                "BMP size {w}×{h}: the engine only reads images with a positive width and height (bottom-up)"
            )
        );
        let (w, h) = (w as usize, h as usize);
        let mul = |a: usize, b: usize| a.checked_mul(b).context(tr!("BMP 尺寸太大", "BMP size is too large"));
        let add = |a: usize, b: usize| a.checked_add(b).context(tr!("BMP 尺寸太大", "BMP size is too large"));
        let (data, stride) = match bits {
            8 => (0x436, w),
            16 => (0x436, mul(2, w)?),
            32 => (0x36, mul(4, w)?),
            24 if w % 4 == 0 => (0x36, mul(3, w)?),
            // 两代读法不同（老一代 3×宽、新一代再跳过补齐 宽 % 4），exe 里还认不出是哪一代：两种都算，
            // 只有一种和文件的长度对上才认：文件正好到像素区末尾，或者再补到 4 字节的整倍数为止（样本里这种图全是后者：
            // 补齐的行 + 末尾 2 个 0，bfSize 也是这个长度）。只读头（尺寸）时用不到行长。
            24 if head_only => (0x36, mul(3, w)?),
            24 => {
                let raw_stride = mul(3, w)?;
                let pad_stride = add(raw_stride, w % 4)?;
                let matches = |s: usize| -> bool {
                    let Some(end) = s.checked_mul(h).and_then(|n| 0x36usize.checked_add(n)) else { return false };
                    bmp.len() == end || end.checked_next_multiple_of(4) == Some(bmp.len())
                };
                let fits: Vec<usize> = [raw_stride, pad_stride].into_iter().filter(|s| matches(*s)).collect();
                match fits.as_slice() {
                    [s] => (0x36, *s),
                    _ => {
                        let got = bmp.len().saturating_sub(0x36);
                        bail!(
                            "{}",
                            tr!(
                                format!(
                                    "24 位、宽 {w}（不是 4 的倍数）的图：像素区 {got} 字节，和不补齐（{raw_stride}×{h}）、补齐（{pad_stride}×{h}）两种行长都不匹配或都匹配，不能读写"
                                ),
                                format!(
                                    "a 24-bit image {w} wide (not a multiple of 4): the pixel data is {got} {}, matching neither or both of unpadded ({raw_stride}×{h}) and padded ({pad_stride}×{h}) rows; cannot read or write",
                                    vnab_core::log::noun(got, "bytes")
                                )
                            )
                        )
                    }
                }
            }
            _ => bail!("{}", trf!("{bits} 位的 BMP 引擎不读（只读 8、16、24、32 位）", "the engine does not read {bits}-bit BMPs (only 8, 16, 24, 32)")),
        };
        if !head_only {
            let need = add(data, mul(stride, h)?)?;
            ensure!(
                bmp.len() >= need,
                "{}",
                tr!(
                    format!("BMP 的像素数据不完整：引擎从 0x{data:X} 起读 {stride}×{h} 字节，文件只有 {} 字节", bmp.len()),
                    format!(
                        "truncated BMP pixel data: the engine reads {stride}×{h} bytes from 0x{data:X}, the file has {} {}",
                        bmp.len(),
                        vnab_core::log::noun(bmp.len(), "bytes")
                    )
                )
            );
        }
        Ok(Self { width: w, height: h, bits, data, stride })
    }

    /// 第 `y` 行（从上往下数）在文件里的起点（自下而上存放）。
    fn row(&self, y: usize) -> usize {
        self.data + (self.height - 1 - y) * self.stride
    }
}

/// 调色板（RGB）：引擎固定从 +0x36 取 256 项，每项 B G R 0。
fn palette_of(bmp: &[u8]) -> Result<Vec<[u8; 3]>> {
    let table = bmp.get(0x36..0x436).context(tr!("BMP 的调色板不完整", "truncated BMP palette"))?;
    Ok(table.as_chunks::<4>().0.iter().map(|c| [c[2], c[1], c[0]]).collect())
}

/// BMP 文件 → 像素（按引擎的读法，见模块说明）。8 位没有透明度（255）；16 位的第二个字节是透明度。
pub fn bmp_pixels(bmp: &[u8]) -> Result<Pixels> {
    let hd = Header::read(bmp, false)?;
    let (w, h) = (hd.width, hd.height);
    let palette = if hd.bits <= 16 { palette_of(bmp)? } else { Vec::new() };
    let rgba_len = w.checked_mul(h).and_then(|n| n.checked_mul(4)).context(tr!("BMP 尺寸太大", "BMP size is too large"))?;
    let mut rgba = vec![0u8; rgba_len];
    for y in 0..h {
        let row = &bmp[hd.row(y)..][..hd.stride];
        for x in 0..w {
            let d = &mut rgba[(y * w + x) * 4..][..4];
            match hd.bits {
                8 => {
                    let c = palette[usize::from(row[x])];
                    d.copy_from_slice(&[c[0], c[1], c[2], 255]);
                }
                16 => {
                    let c = palette[usize::from(row[x * 2])];
                    d.copy_from_slice(&[c[0], c[1], c[2], row[x * 2 + 1]]);
                }
                24 => d.copy_from_slice(&[row[x * 3 + 2], row[x * 3 + 1], row[x * 3], 255]),
                _ => d.copy_from_slice(&[row[x * 4 + 2], row[x * 4 + 1], row[x * 4], row[x * 4 + 3]]),
            }
        }
    }
    Ok(Pixels { width: w as u32, height: h as u32, rgba, bits: hd.bits })
}

/// 生成 EAGLS BMP / GR 的完整结构化检视报告（GR 种子与压缩率、BMP 文件头、24 位行对齐变体、256 色调色板与保留字节告警、尾部字节）。
pub fn inspect_bmp(bmp: &[u8], gr_wrap: Option<(u8, usize)>) -> Result<InspectReport> {
    let hd = Header::read(bmp, false)?;
    let mut rep = InspectReport::default();

    if let Some((seed, compressed_len)) = gr_wrap {
        let mut gsec = MetaSection::new("gr", tr!("GR 封装", "GR Container"));
        let ratio = compressed_len as f64 * 100.0 / bmp.len().max(1) as f64;
        let enc_span = compressed_len.saturating_sub(1).min(CRYPT_SPAN);
        gsec.push(tr!("加密种子", "Cipher seed"), format!("0x{seed:02X} ({seed})"));
        gsec.push(tr!("加密跨度", "Encrypted span"), format!("{enc_span} B (max 0x{CRYPT_SPAN:X})"));
        gsec.push(tr!("GR 大小", "GR size"), format!("{compressed_len} B"));
        gsec.push(tr!("解压后 BMP 大小", "Uncompressed BMP size"), format!("{} B", bmp.len()));
        gsec.push(tr!("压缩率", "Compression ratio"), format!("{ratio:.1}%"));
        rep.push_section(gsec);
    }

    let mut hdr = MetaSection::new("engine", tr!("EAGLS BMP 文件头", "EAGLS BMP Header"));
    let bf_size = le32(bmp, 2).unwrap_or(0);
    let bf_off = le32(bmp, 10).unwrap_or(0);
    let bi_size = le32(bmp, 14).unwrap_or(0);
    let bi_planes = le16(bmp, 26).unwrap_or(0);
    let bi_comp = le32(bmp, 30).unwrap_or(0);
    let bi_size_img = le32(bmp, 34).unwrap_or(0);
    let bi_xppm = le32(bmp, 38).unwrap_or(0) as i32;
    let bi_yppm = le32(bmp, 42).unwrap_or(0) as i32;
    let bi_clr_used = le32(bmp, 46).unwrap_or(0);
    let bi_clr_imp = le32(bmp, 50).unwrap_or(0);

    hdr.push(tr!("尺寸", "Dimensions"), format!("{}×{}", hd.width, hd.height));
    let bits_desc = match hd.bits {
        8 => tr!("8 位调色板", "8-bit palette").to_owned(),
        16 => tr!("16 位（8 位索引 + 8 位 Alpha）", "16-bit (8-bit indexed + 8-bit alpha)").to_owned(),
        n => trf!("{n} 位", "{n}-bit"),
    };
    hdr.push(tr!("位深", "Bit depth"), &bits_desc);
    rep.color_summary = Some(match hd.bits {
        8 => tr!("索引 8 位（256 色调色板）", "Indexed 8-bit (256-color palette)").to_owned(),
        16 => tr!("16 位（8 位索引 + 8 位 Alpha）", "16-bit (8-bit indexed + 8-bit alpha)").to_owned(),
        24 => "BGR/8".to_owned(),
        _ => "BGRA/8".to_owned(),
    });
    hdr.push(tr!("行步幅", "Row stride"), format!("{} B", hd.stride));
    if hd.bits == 24 {
        let variant = if hd.width.is_multiple_of(4) {
            tr!("宽为 4 的倍数（无行填充）", "Width multiple of 4 (no padding)").to_owned()
        } else if hd.stride == 3 * hd.width {
            tr!("老一代无补齐（3×宽）", "Legacy unpadded (3×width)").to_owned()
        } else {
            trf!("新一代 4 字节对齐（3×宽 + {} B）", "New-gen 4-byte padded (3×width + {} B)", hd.width % 4)
        };
        hdr.push(tr!("24 位行对齐变体", "24-bit row-padding variant"), variant);
    }
    hdr.push("bfSize", format!("{bf_size} B (actual {} B)", bmp.len()));
    if bf_off as usize != hd.data {
        hdr.push_detail(
            "bfOffBits",
            format!("0x{bf_off:X} ({bf_off})"),
            trf!("引擎固定从 0x{:X} 读取像素，忽略 bfOffBits", "Engine reads pixels from fixed 0x{:X}, ignoring bfOffBits", hd.data),
        );
    } else {
        hdr.push("bfOffBits", format!("0x{bf_off:X} ({bf_off})"));
    }
    hdr.push("biSize / biPlanes", format!("{bi_size} B / {bi_planes}"));
    let comp_name = match bi_comp {
        0 => "0 (BI_RGB)",
        1 => "1 (BI_RLE8)",
        2 => "2 (BI_RLE4)",
        3 => "3 (BI_BITFIELDS)",
        _ => "other",
    };
    if bi_comp != 0 {
        let msg = trf!(
            "biCompression={bi_comp} ({comp_name}) 非零（引擎固定按未压缩读取）",
            "Non-zero biCompression={bi_comp} ({comp_name}); engine reads uncompressed"
        );
        hdr.push_warn("biCompression", format!("{bi_comp} ({comp_name})"), Some(msg.clone()));
        rep.warnings.push(msg);
    } else {
        hdr.push("biCompression", comp_name);
    }
    hdr.push("biSizeImage", format!("{bi_size_img} B"));
    hdr.push("biXPelsPerMeter / biYPelsPerMeter", format!("{bi_xppm} / {bi_yppm} px/m"));
    if bi_xppm > 0 && bi_yppm > 0 {
        rep.dpi = Some((f64::from(bi_xppm) * 0.0254, f64::from(bi_yppm) * 0.0254));
    }
    hdr.push("biClrUsed / biClrImportant", format!("{bi_clr_used} / {bi_clr_imp}"));
    rep.push_section(hdr);

    let mut unk = MetaSection::new("unknown", tr!("未解析 / 保留字节", "Unparsed / Reserved Bytes"));
    if let Some(res) = bmp.get(6..10)
        && res.iter().any(|&b| b != 0)
    {
        let msg = tr!("BMP 头保留字段 bfReserved (6..10) 非零", "BMP header bfReserved (6..10) is non-zero").to_owned();
        unk.push_warn("bfReserved (6..10)", hex_preview(res, 4), Some(msg.clone()));
        rep.warnings.push(msg);
    }

    if hd.bits <= 16
        && let Some(table) = bmp.get(0x36..0x436)
    {
        let mut pal = Vec::with_capacity(256);
        let mut nz_alpha_count = 0usize;
        let mut sample_nz: Vec<String> = Vec::new();
        for (idx, c) in table.as_chunks::<4>().0.iter().enumerate() {
            pal.push([c[2], c[1], c[0], 255]);
            if c[3] != 0 {
                nz_alpha_count += 1;
                if sample_nz.len() < 6 {
                    sample_nz.push(format!("#{idx}=0x{:02X}", c[3]));
                }
            }
        }
        rep.palette = Some(pal);
        if nz_alpha_count > 0 {
            let msg = trf!(
                "调色板有 {nz_alpha_count} 项第 4 字节（rgbReserved）非零（例：{}）",
                "{nz_alpha_count} palette entries have non-zero 4th byte (rgbReserved, e.g. {})",
                sample_nz.join(", ")
            );
            unk.push_warn(tr!("调色板第 4 字节", "Palette 4th byte"), &msg, None);
            rep.warnings.push(msg);
        }
    }

    let pixel_end = hd.data.saturating_add(hd.stride.saturating_mul(hd.height));
    if pixel_end < bmp.len() {
        let tail = &bmp[pixel_end..];
        let hex = hex_preview(tail, 32);
        if tail.iter().any(|&b| b != 0) {
            let msg = trf!("像素区末尾后存在 {} B 非零尾部字节", "{} B non-zero trailing bytes after pixel data", tail.len());
            unk.push_warn(tr!("尾部字节", "Trailing bytes"), hex, Some(msg.clone()));
            rep.warnings.push(msg);
        } else {
            unk.push(tr!("尾部字节", "Trailing bytes"), trf!("{} B 全零（对齐填充）", "{} B all zeros (alignment padding)", tail.len()));
        }
    }
    rep.push_section(unk);

    Ok(rep)
}

/// 像素 → BMP：以原 BMP `like` 为底写回像素区（保持原位深）：
/// - 尺寸未变且像素颜色都在原调色板里时，文件头、调色板、原下标与尾部字节全部原样保留（未改动时与原文件逐字节相同）；
/// - 尺寸改变时自动重写 BMP 头部的宽高、像素区大小与文件大小；
/// - 8 / 16 位调色板图遇到新颜色时自动量化生成最优 256 色调色板并写入 `+0x36..+0x436`；
/// - 8 / 24 位没有透明度，PNG 里有不是 255 的透明度时报错。
pub fn pixels_bmp(p: &Pixels, like: &[u8]) -> Result<Vec<u8>> {
    let hd = Header::read(like, false)?;
    let (w, h) = (p.width as usize, p.height as usize);
    ensure!(w > 0 && h > 0, "{}", tr!("BMP 尺寸必须大于 0", "BMP dimensions must be positive"));
    let expected = w.checked_mul(h).and_then(|n| n.checked_mul(4)).context(tr!("BMP 尺寸太大", "BMP size is too large"))?;
    ensure!(p.rgba.len() == expected, "{}", tr!("像素数据和尺寸不匹配", "pixel data does not match the size"));
    if matches!(hd.bits, 8 | 24)
        && let Some(at) = p.rgba.as_chunks::<4>().0.iter().position(|c| c[3] != 255)
    {
        bail!(
            "{}",
            trf!(
                "({}, {}) 有透明度 {}，可原图是 {} 位、没有透明度",
                "({}, {}) has alpha {}, but the original is {}-bit without alpha",
                at % w,
                at / w,
                p.rgba[at * 4 + 3],
                hd.bits
            )
        );
    }

    let same_size = (w, h) == (hd.width, hd.height);
    let stride = if same_size {
        hd.stride
    } else {
        let mul = |a: usize, b: usize| a.checked_mul(b).context(tr!("BMP 尺寸太大", "BMP size is too large"));
        match hd.bits {
            8 => w,
            16 => mul(2, w)?,
            32 => mul(4, w)?,
            24 => {
                let raw_stride = mul(3, w)?;
                // 保持原图 24 位行对齐习惯（老一代不补齐，其余按 4 字节对齐）。
                if hd.width % 4 != 0 && hd.stride == 3 * hd.width {
                    raw_stride
                } else {
                    raw_stride.checked_add(w % 4).context(tr!("BMP 尺寸太大", "BMP size is too large"))?
                }
            }
            _ => mul(4, w)?,
        }
    };

    let mut out = if same_size {
        like.to_vec()
    } else {
        let img_size = stride.checked_mul(h).context(tr!("BMP 尺寸太大", "BMP size is too large"))?;
        let total = hd.data.checked_add(img_size).context(tr!("BMP 尺寸太大", "BMP size is too large"))?;
        let total_u32 = u32::try_from(total).ok().context(tr!("BMP 文件超过 4 GiB 上限", "BMP file exceeds 4 GiB limit"))?;
        let img_u32 = u32::try_from(img_size).ok().context(tr!("BMP 像素区超过 4 GiB 上限", "BMP image data exceeds 4 GiB limit"))?;
        let w_i32 = i32::try_from(w).ok().context(tr!("BMP 宽度超出上限", "BMP width exceeds limit"))?;
        let h_i32 = i32::try_from(h).ok().context(tr!("BMP 高度超出上限", "BMP height exceeds limit"))?;
        let mut buf = vec![0u8; total];
        let copy_head = hd.data.min(like.len());
        buf[..copy_head].copy_from_slice(&like[..copy_head]);
        buf[2..6].copy_from_slice(&total_u32.to_le_bytes());
        buf[10..14].copy_from_slice(&(hd.data as u32).to_le_bytes());
        buf[18..22].copy_from_slice(&w_i32.to_le_bytes());
        buf[22..26].copy_from_slice(&h_i32.to_le_bytes());
        buf[34..38].copy_from_slice(&img_u32.to_le_bytes());
        buf
    };

    if hd.bits <= 16 {
        let orig_pal = palette_of(like)?;
        let (indices, kept_orig) = match palette::exact_indices(&p.rgba, &orig_pal) {
            Some(idx) => (idx, true),
            None => {
                let new_pal = palette::build_palette(&p.rgba, 256);
                for slot in out[0x36..0x436].as_chunks_mut::<4>().0 {
                    *slot = [0, 0, 0, 0];
                }
                for (i, &[r, g, b]) in new_pal.iter().take(256).enumerate() {
                    let p_at = 0x36 + i * 4;
                    out[p_at] = b;
                    out[p_at + 1] = g;
                    out[p_at + 2] = r;
                    out[p_at + 3] = 0;
                }
                (palette::map_to_palette(&p.rgba, &new_pal), false)
            }
        };
        let px = usize::from(hd.bits / 8);
        for y in 0..h {
            let at = hd.data + (h - 1 - y) * stride;
            for x in 0..w {
                let s = &p.rgba[(y * w + x) * 4..][..4];
                let o = at + x * px;
                if hd.bits == 16 {
                    out[o + 1] = s[3];
                }
                if same_size && kept_orig && orig_pal[usize::from(out[o])] == s[..3] {
                    continue;
                }
                out[o] = indices[y * w + x];
            }
        }
        return Ok(out);
    }

    for y in 0..h {
        let at = hd.data + (h - 1 - y) * stride;
        for x in 0..w {
            let s = &p.rgba[(y * w + x) * 4..][..4];
            if hd.bits == 24 {
                out[at + x * 3..][..3].copy_from_slice(&[s[2], s[1], s[0]]);
            } else {
                out[at + x * 4..][..4].copy_from_slice(&[s[2], s[1], s[0], s[3]]);
            }
        }
    }
    Ok(out)
}

/// 测试用：新建一个引擎读得了的 BMP（24 位宽要是 4 的倍数；8 / 16 位带 256 项的调色板 `palette`）。
#[cfg(test)]
pub fn new_bmp(p: &Pixels, palette: &[[u8; 3]]) -> Vec<u8> {
    let (w, h) = (p.width as usize, p.height as usize);
    let (data, stride) = match p.bits {
        8 => (0x436, w),
        16 => (0x436, 2 * w),
        24 => (0x36, 3 * w),
        _ => (0x36, 4 * w),
    };
    let total = data + stride * h;
    let mut b = vec![0u8; total];
    b[..2].copy_from_slice(b"BM");
    b[2..6].copy_from_slice(&(total as u32).to_le_bytes());
    b[10..14].copy_from_slice(&(data as u32).to_le_bytes());
    b[14..18].copy_from_slice(&40u32.to_le_bytes());
    b[18..22].copy_from_slice(&(w as i32).to_le_bytes());
    b[22..26].copy_from_slice(&(h as i32).to_le_bytes());
    b[26..28].copy_from_slice(&1u16.to_le_bytes());
    b[28..30].copy_from_slice(&p.bits.to_le_bytes());
    for (k, c) in palette.iter().take(256).enumerate() {
        b[0x36 + k * 4..][..3].copy_from_slice(&[c[2], c[1], c[0]]);
    }
    let rows: Vec<usize> = (0..h).map(|y| data + (h - 1 - y) * stride).collect();
    for (y, at) in rows.into_iter().enumerate() {
        for x in 0..w {
            let s = &p.rgba[(y * w + x) * 4..][..4];
            match p.bits {
                8 | 16 => {
                    let px = usize::from(p.bits / 8);
                    b[at + x * px] = palette.iter().position(|c| *c == s[..3]).unwrap_or(0) as u8;
                    if p.bits == 16 {
                        b[at + x * 2 + 1] = s[3];
                    }
                }
                24 => b[at + x * 3..][..3].copy_from_slice(&[s[2], s[1], s[0]]),
                _ => b[at + x * 4..][..4].copy_from_slice(&[s[2], s[1], s[0], s[3]]),
            }
        }
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> Vec<u8> {
        crypt::Keys::default().data
    }

    #[test]
    fn lzss_roundtrip() {
        let mut long = Vec::new();
        for i in 0..20000u32 {
            long.extend_from_slice(&(i / 7).to_le_bytes());
            long.push((i % 251) as u8);
        }
        for src in [&b""[..], b"a", b"abcabcabcabcabcabcabc", &[0u8; 9000], &long] {
            assert_eq!(unpack(&pack(src), None).unwrap(), src);
        }
        assert!(pack(&[0u8; 9000]).len() < 1200);
        // 断在引用中间：读到输入的末尾为止（和引擎一样），解出来的少了。
        let p = pack(b"abcabcabcabcabcabcabc");
        assert!(unpack(&p[..p.len() - 1], None).unwrap().len() < 21);
    }

    #[test]
    fn bmp_and_gr() {
        for bits in [24u16, 32] {
            let rgba: Vec<u8> = (0..8u8).flat_map(|i| [i * 10, i * 20, i * 30, if bits == 32 { 200 + i } else { 255 }]).collect();
            let p = Pixels { width: 4, height: 2, rgba, bits };
            let bmp = new_bmp(&p, &[]);
            assert_eq!(bmp_pixels(&bmp).unwrap(), p);
            assert_eq!(pixels_bmp(&p, &bmp).unwrap(), bmp);
            let gr = encode(&bmp, &key(), 0x5A).unwrap();
            assert_eq!(seed_of(&gr).unwrap(), 0x5A);
            assert_eq!(decode(&gr, &key()).unwrap(), bmp);
            assert_eq!(size(&gr, &key()).unwrap(), (4, 2));
            assert!(decode(&gr, b"wrong").is_err() || decode(&gr, b"wrong").unwrap() != bmp);
            // 尺寸变更：自由缩放重写头并可无损解回；截断仍报错。
            let small =
                Pixels { width: 2, height: 3, rgba: (0..6u8).flat_map(|i| [i * 30, i * 20, i * 10, if bits == 32 { 150 + i } else { 255 }]).collect(), bits };
            let resized = pixels_bmp(&small, &bmp).unwrap();
            assert_eq!(bmp_pixels(&resized).unwrap(), small);
            assert!(bmp_pixels(&bmp[..bmp.len() - 1]).is_err());
        }
        // 24 位不能有透明度。
        let mut p = Pixels { width: 4, height: 1, rgba: vec![255; 16], bits: 24 };
        let bmp = new_bmp(&p, &[]);
        p.rgba[3] = 0;
        assert!(pixels_bmp(&p, &bmp).is_err());
        // 24 位、宽不是 4 的倍数：按像素区长度认行长（不补齐 / 补齐），写回逐字节相同；两种都对不上报错。
        for (w, pad) in [(3u32, 0usize), (3, 3), (5, 0), (5, 1), (6, 2)] {
            let row = 3 * w as usize + pad;
            let mut b = vec![0u8; 0x36 + row * 2];
            b[..2].copy_from_slice(b"BM");
            b[18..22].copy_from_slice(&w.to_le_bytes());
            b[22..26].copy_from_slice(&2u32.to_le_bytes());
            b[28..30].copy_from_slice(&24u16.to_le_bytes());
            for (i, v) in b[0x36..].iter_mut().enumerate() {
                *v = (i % row) as u8 + 1;
            }
            let p = bmp_pixels(&b).unwrap();
            assert_eq!(p.rgba[..4], [3, 2, 1, 255], "宽 {w} 补 {pad}");
            assert_eq!(pixels_bmp(&p, &b).unwrap(), b);
            // 文件补到 4 字节整倍数（样本的样子）也认，写回原样带着末尾的字节。
            let aligned = b.len().next_multiple_of(4);
            let mut c = b.clone();
            c.resize(aligned, 0);
            assert_eq!(bmp_pixels(&c).unwrap(), p);
            assert_eq!(pixels_bmp(&p, &c).unwrap(), c);
            // 多出来的字节对不上任何一种：报错。
            c.resize(aligned + 1, 0);
            assert!(bmp_pixels(&c).is_err(), "宽 {w} 补 {pad}：多出来的字节两种都不匹配");
        }
        // 引擎读不了的：1 / 4 位、自上而下。
        let mut b = new_bmp(&Pixels { width: 4, height: 1, rgba: vec![9; 16], bits: 32 }, &[]);
        b[28] = 4;
        assert!(bmp_pixels(&b).is_err());
        b[28] = 32;
        b[22..26].copy_from_slice(&(-1i32).to_le_bytes());
        assert!(bmp_pixels(&b).is_err());
    }

    #[test]
    fn gr_roundtrip_past_crypt_span() {
        // 压缩后流长度超过 CRYPT_SPAN (0x174B)，验证只解密前 0x174B 字节并跨段无损解压。
        let (w, h) = (96u32, 96u32);
        let mut rgba = Vec::with_capacity((w * h * 4) as usize);
        let mut x = 0x1234_5678u32;
        for _ in 0..(w * h) {
            x = x.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            rgba.extend_from_slice(&[(x >> 24) as u8, (x >> 16) as u8, (x >> 8) as u8, 255]);
        }
        let bmp = new_bmp(&Pixels { width: w, height: h, rgba, bits: 24 }, &[]);
        let gr = encode(&bmp, &key(), 0x3C).unwrap();
        assert!(gr.len() > CRYPT_SPAN + 512, "expected compressed GR > CRYPT_SPAN, got {}", gr.len());
        assert_eq!(decode(&gr, &key()).unwrap(), bmp);
        assert_eq!(size(&gr, &key()).unwrap(), (w, h));
    }

    /// 调色板图：原调色板命中时逐字节保原调色板，新增颜色与尺寸变更时自动量化生成新 256 色调色板；16 位保留透明度。
    #[test]
    fn palette_roundtrip() {
        let pal = [[0, 0, 0], [255, 0, 0], [0, 255, 0], [255, 0, 0]];
        for bits in [8u16, 16] {
            let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 255, 255, 0, 0, 255];
            let p = Pixels { width: 4, height: 1, rgba, bits };
            let bmp = new_bmp(&p, &pal);
            let back = bmp_pixels(&bmp).unwrap();
            assert_eq!(back, p);
            assert_eq!(pixels_bmp(&back, &bmp).unwrap(), bmp);
            let mut q = back.clone();
            q.rgba[..3].copy_from_slice(&[0, 255, 0]);
            let changed = pixels_bmp(&q, &bmp).unwrap();
            assert_eq!(bmp_pixels(&changed).unwrap().rgba[..3], [0, 255, 0]);
            // 新颜色（不在原调色板）自动量化重建调色板并精确保留 <= 256 色。
            q.rgba[..3].copy_from_slice(&[1, 2, 3]);
            if bits == 16 {
                q.rgba[3] = 123;
            }
            let recolored = pixels_bmp(&q, &bmp).unwrap();
            let decoded = bmp_pixels(&recolored).unwrap();
            assert_eq!(decoded, q);

            // 超过 256 种颜色 + 改尺寸 -> 中位切分量化到 256 色并保持尺寸与位深。
            let mut rich = Vec::with_capacity(20 * 20 * 4);
            for y in 0..20u8 {
                for x in 0..20u8 {
                    rich.extend_from_slice(&[x * 12, y * 12, (x + y) * 6, if bits == 16 { 180 } else { 255 }]);
                }
            }
            let big = Pixels { width: 20, height: 20, rgba: rich, bits };
            let quantized = pixels_bmp(&big, &bmp).unwrap();
            let qdec = bmp_pixels(&quantized).unwrap();
            assert_eq!((qdec.width, qdec.height, qdec.bits), (20, 20, bits));
            if bits == 16 {
                assert!(qdec.rgba.chunks(4).all(|px| px[3] == 180));
            }
        }
    }

    /// 样本：每隔若干个取一张 GR，按引擎的读法解出来、重建与原 BMP 逐字节相同；重新压缩再解回来相同。
    #[test]
    #[ignore]
    fn samples_decode() {
        let ikey = crypt::Keys::default().index;
        let (mut n, mut same, mut refused, mut bits): (usize, usize, usize, std::collections::BTreeMap<u16, usize>) = (0, 0, 0, Default::default());
        for g in crate::samples::games() {
            for p in crate::samples::find(&g, "idx") {
                let Ok(arc) = crate::pak::Archive::open(&p, &ikey) else { continue };
                for (i, e) in arc.index.entries.iter().enumerate().filter(|(i, e)| e.name.to_lowercase().ends_with(".gr") && i % 97 == 0) {
                    let raw = arc.read(i).unwrap();
                    let bmp = decode(raw, &key()).unwrap_or_else(|err| panic!("{}: {err:#}", e.name));
                    let px = match bmp_pixels(&bmp) {
                        Ok(px) => px,
                        Err(err) => {
                            eprintln!("{} / {}: {err:#}", p.display(), e.name);
                            refused += 1;
                            continue;
                        }
                    };
                    *bits.entry(px.bits).or_default() += 1;
                    assert!(pixels_bmp(&px, &bmp).unwrap() == bmp, "{} 的 BMP 重建不同", e.name);
                    let re = encode(&bmp, &key(), seed_of(raw).unwrap()).unwrap();
                    assert_eq!(decode(&re, &key()).unwrap(), bmp, "{} 重新压缩", e.name);
                    same += usize::from(re == raw);
                    n += 1;
                }
            }
        }
        eprintln!("{n} 张：位深 {bits:?}；重新压缩后与原文件逐字节相同的 {same} 张；引擎读法没核实、拒绝的 {refused} 张");
        assert!(n > 80);
    }
}
