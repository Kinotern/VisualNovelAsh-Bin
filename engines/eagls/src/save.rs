//! 存档（`Save\*.sav`）：一段说明文字 + 加密、压缩的引擎状态块。
//!
//! 两种布局，引擎按文件名分（`GlobalSave.sav` 是全局存档；`<前缀>NNN.sav`、`Auto<前缀>N.sav` 是存档槽），
//! 文件里没有标记：
//!
//! ```text
//! 全局存档                         存档槽
//! 0x00  说明文字[0x80]             0x00  说明文字[0x80]
//! 0x80  u32 流长 L                 0x80  u32 第一个流的长度 L1
//! 0x84  LZSS 流[L]（加密）         0x84  u32 第二个流的长度 L2
//! +L    u8 种子                    0x88  LZSS 流[L1]、LZSS 流[L2]（加密，首尾相接）
//! 之后  残留字节（见下）           +L1+L2  u8 种子
//!                                  之后  残留字节（见下）
//! ```
//!
//! - 说明文字：`[E]nhanced [A]dventure [G]ame [L]anguage [S]ystem E.A.G.L.S`，0 填充到 0x80。
//! - 加密：流用 C 运行库发生器按**索引密钥**逐字节异或，种子是流后面那一个字节按有符号数扩展
//!   （引擎写的时候取 `timeGetTime() % 255`）。存档槽的两个流共用一条密钥流：先异或完第一个，接着异或第二个。
//! - 压缩：和 GR 图片同一种 LZSS（见 [`crate::gr`]）。
//! - 残留字节：引擎用“有就打开、没有才新建”的方式写存档（`CreateFile` 的 `OPEN_ALWAYS`），写完不截断，
//!   所以新存档比旧的短时，文件末尾会留下旧文件的尾巴。引擎读的时候不看它，这里原样保留。
//! - 每个流解出来是引擎的一整块状态（一个按内存原样写出的结构，大小是这个版本编译时定死的）：
//!   - 全局存档一块：开头是处理器、显卡的名字，后面是变量区；
//!   - 存档槽两块，大小相同：开头都是存档时刻（Windows 的 `SYSTEMTIME`，16 字节）。第一块是当前的游戏状态，
//!     里面带一张存档界面用的缩略图（见 [`Thumb`]）；第二块是引擎另外保留的一份同样结构的状态
//!     （样本里它的缩略图位置全是 0），用途没有查。
//!   - 块里各个字段的位置随版本变，这里不再往下拆：导出成原样的二进制，改完再压回去。
//!
//! 压缩器和引擎的一致，没改过的存档写回与原文件逐字节相同；另外没改过的块直接沿用原来的压缩流。
//!
//! 依据：两个版本引擎的读、写存档函数（反编译）一致——写：说明文字、各个流的长度、`srand(种子)` 后依次异或、
//! 各个流、种子；读：照这个顺序读回，每个流解压后取结构大小那么多字节。

use anyhow::{Context, Result, ensure};

use crate::{crypt, gr};

/// 说明文字的长度。
pub const HEADER: usize = 0x80;

/// 存档的种类（= 状态块的个数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 全局存档：一块。
    Global,
    /// 存档槽：两块。
    Slot,
}

impl Kind {
    /// 状态块（压缩流）的个数。
    pub fn blocks(self) -> usize {
        match self {
            Kind::Global => 1,
            Kind::Slot => 2,
        }
    }
}

/// 一个状态块。
#[derive(Debug, Clone)]
pub struct Block {
    /// 解密、解压后的内容。
    pub data: Vec<u8>,
    /// 读进来时的压缩流（已解密）；内容没变就沿用它。
    stream: Option<Vec<u8>>,
}

impl Block {
    pub fn new(data: Vec<u8>) -> Self {
        Self { data, stream: None }
    }

    /// 压缩流：内容还是原来那份就用原来的流，否则重新压缩。
    fn pack(&self) -> Result<Vec<u8>> {
        Ok(match &self.stream {
            Some(s) if gr::unpack(s, None)? == self.data => s.clone(),
            _ => gr::pack(&self.data),
        })
    }
}

impl PartialEq for Block {
    fn eq(&self, other: &Self) -> bool {
        self.data == other.data
    }
}

impl Eq for Block {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Save {
    /// 开头 0x80 字节，原样。
    pub header: Vec<u8>,
    /// 状态块：全局存档 1 个，存档槽 2 个。
    pub blocks: Vec<Block>,
    pub seed: u8,
    /// 种子之后的残留字节，原样。
    pub tail: Vec<u8>,
}

fn le32(bytes: &[u8], at: usize) -> Option<usize> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize)
}

/// 切开后的文件：各个流（还是加密的）、种子、残留字节。
type Parts<'a> = (Vec<&'a [u8]>, u8, &'a [u8]);

/// 按 `kind` 的布局切开；长度不匹配就是 None。
fn split(bytes: &[u8], kind: Kind) -> Option<Parts<'_>> {
    let n = kind.blocks();
    let mut at = HEADER + 4 * n;
    let mut streams = Vec::with_capacity(n);
    for i in 0..n {
        let len = le32(bytes, HEADER + 4 * i)?;
        streams.push(bytes.get(at..at.checked_add(len)?)?);
        at += len;
    }
    Some((streams, *bytes.get(at)?, &bytes[at + 1..]))
}

/// 解密（各个流共用一条密钥流）并解压。解压失败（流坏了、密钥不对）报错。
fn decode(streams: &[&[u8]], seed: u8, index_key: &[u8]) -> Result<Vec<Block>> {
    let mut all = streams.concat();
    crypt::xor_crand(&mut all, i32::from(seed as i8) as u32, index_key, 1)?;
    let mut at = 0;
    let mut out = Vec::new();
    for (k, s) in streams.iter().enumerate() {
        let stream = all[at..at + s.len()].to_vec();
        at += s.len();
        let data = gr::unpack(&stream, None).with_context(|| trf!("第 {} 个状态块", "state block {}", k + 1))?;
        out.push(Block { data, stream: Some(stream) });
    }
    Ok(out)
}

/// 引擎写在存档开头的说明文字（0 填充到 0x80 字节）。
pub const TEXT: &[u8] = b"[E]nhanced [A]dventure [G]ame [L]anguage [S]ystem E.A.G.L.S";

/// 存档的种类按文件名定（引擎就是这样分的）：`GlobalSave.sav` 是全局存档，别的 `.sav`（`<前缀>NNN.sav`、`Auto<前缀>N.sav`）是存档槽。
pub fn kind_of(file_name: &str) -> Kind {
    if file_name.eq_ignore_ascii_case("GlobalSave.sav") { Kind::Global } else { Kind::Slot }
}

impl Save {
    pub fn kind(&self) -> Kind {
        if self.blocks.len() == 2 { Kind::Slot } else { Kind::Global }
    }

    /// 按 `kind` 的布局解析（种类见 [`kind_of`]）。开头不是引擎的说明文字、长度字段和文件不匹配、解压失败都报错。
    pub fn parse(bytes: &[u8], index_key: &[u8], kind: Kind) -> Result<Self> {
        let mut want = TEXT.to_vec();
        want.resize(HEADER, 0);
        ensure!(
            bytes.get(..HEADER) == Some(want.as_slice()),
            "{}",
            tr!(
                "开头不是引擎写的说明文字（[E]nhanced [A]dventure …），不是 EAGLS 存档",
                "the header is not the engine's text ([E]nhanced [A]dventure …); not an EAGLS save"
            )
        );
        let (streams, seed, tail) = split(bytes, kind).with_context(|| match kind {
            Kind::Global => tr!("全局存档的长度字段和文件大小不匹配", "the global save's length field does not fit the file size"),
            Kind::Slot => tr!("存档槽的两个长度字段和文件大小不匹配", "the save slot's two length fields do not fit the file size"),
        })?;
        Ok(Self { header: bytes[..HEADER].to_vec(), blocks: decode(&streams, seed, index_key)?, seed, tail: tail.to_vec() })
    }

    pub fn build(&self, index_key: &[u8]) -> Result<Vec<u8>> {
        ensure!(self.header.len() == HEADER, "{}", tr!("存档的说明文字应该是 0x80 字节", "the save header must be 0x80 bytes"));
        ensure!(
            matches!(self.blocks.len(), 1 | 2),
            "{}",
            tr!("存档应该有 1 个（全局）或 2 个（存档槽）状态块", "a save has 1 (global) or 2 (slot) state blocks")
        );
        let mut streams: Vec<Vec<u8>> = Vec::new();
        for b in &self.blocks {
            streams.push(b.pack()?);
        }
        let mut out = self.header.clone();
        for s in &streams {
            out.extend_from_slice(&u32::try_from(s.len()).context(tr!("存档太大", "save too large"))?.to_le_bytes());
        }
        let at = out.len();
        for s in &streams {
            out.extend_from_slice(s);
        }
        crypt::xor_crand(&mut out[at..], i32::from(self.seed as i8) as u32, index_key, 1)?;
        out.push(self.seed);
        out.extend_from_slice(&self.tail);
        Ok(out)
    }
}

/// 存档槽第一块里的缩略图：自下而上的 BGR24，每行 `width * 3` 字节，不带文件头。
///
/// 位置和大小是各代 exe 编译时定的（命令 49 拷进状态块的那段，逆向笔记 §9.5）。文件里没有记，所以按状态块的大小查
/// [`KNOWN`]（核实过的四种 exe）；别的大小用 `--thumb 位置:宽x高` 指定，不指定就不导出缩略图并报错。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thumb {
    /// 在状态块里的位置。
    pub offset: usize,
    pub width: u32,
    pub height: u32,
}

/// 核实过的存档槽状态块：(块的大小, 缩略图的位置, 宽, 高)，涵盖四代 EAGLS 主程序。
pub const KNOWN: [(usize, usize, u32, u32); 4] =
    [(0xE4D90, 0xDBD3C, 128, 96), (0x152528, 0x1493E4, 128, 96), (0x152550, 0x149404, 128, 96), (0x248BE8, 0x23E648, 128, 72)];

impl Thumb {
    /// 占多少字节。
    pub fn len(&self) -> usize {
        self.width as usize * self.height as usize * 3
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 按状态块的大小查核实过的位置（[`KNOWN`]）；查不到是 None。
    pub fn known(block_len: usize) -> Option<Self> {
        KNOWN.iter().find(|k| k.0 == block_len).map(|&(_, offset, width, height)| Self { offset, width, height })
    }

    fn check(&self, block: &[u8]) -> Result<()> {
        ensure!(
            !self.is_empty() && self.offset.checked_add(self.len()).is_some_and(|end| end <= block.len()),
            "{}",
            trf!(
                "缩略图（0x{:X} 起 {}×{}）超出了状态块",
                "the thumbnail (at 0x{:X}, {}×{}) does not fit the state block",
                self.offset,
                self.width,
                self.height
            )
        );
        Ok(())
    }

    /// 取出像素：RGBA8，自上而下。
    pub fn rgba(&self, block: &[u8]) -> Result<Vec<u8>> {
        self.check(block)?;
        let (w, h) = (self.width as usize, self.height as usize);
        let mut out = Vec::with_capacity(w * h * 4);
        for y in (0..h).rev() {
            for p in block[self.offset + y * w * 3..][..w * 3].as_chunks::<3>().0 {
                out.extend_from_slice(&[p[2], p[1], p[0], 255]);
            }
        }
        Ok(out)
    }

    /// 把像素（RGBA8，自上而下）写进状态块。存档里没有透明度：有不是 255 的透明度时报错。
    pub fn put(&self, block: &mut [u8], rgba: &[u8]) -> Result<()> {
        self.check(block)?;
        let (w, h) = (self.width as usize, self.height as usize);
        ensure!(rgba.len() == w * h * 4, "{}", trf!("缩略图应该是 {w}×{h}", "the thumbnail must be {w}×{h}"));
        ensure!(
            rgba.as_chunks::<4>().0.iter().all(|p| p[3] == 255),
            "{}",
            tr!("缩略图有透明的像素，存档里的缩略图没有透明度", "the thumbnail has transparent pixels; save thumbnails have no alpha")
        );
        for y in 0..h {
            let row = &mut block[self.offset + (h - 1 - y) * w * 3..][..w * 3];
            for (d, s) in row.as_chunks_mut::<3>().0.iter_mut().zip(rgba[y * w * 4..].as_chunks::<4>().0) {
                d.copy_from_slice(&[s[2], s[1], s[0]]);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header() -> Vec<u8> {
        let mut header = TEXT.to_vec();
        header.resize(HEADER, 0);
        header
    }

    fn state(n: u32, salt: u32) -> Vec<u8> {
        (0..n).map(|i| ((i + salt) % 7 * (i / 300)) as u8).collect()
    }

    fn le(bytes: &[u8], at: usize) -> usize {
        le32(bytes, at).unwrap()
    }

    #[test]
    fn roundtrip() {
        let key = crypt::Keys::default().index;
        assert_eq!((kind_of("GlobalSave.sav"), kind_of("globalsave.SAV"), kind_of("Save003.sav")), (Kind::Global, Kind::Global, Kind::Slot));
        // 全局存档：一块。
        let s = Save { header: header(), blocks: vec![Block::new(state(5000, 0))], seed: 0xC3, tail: Vec::new() };
        let bytes = s.build(&key).unwrap();
        let back = Save::parse(&bytes, &key, Kind::Global).unwrap();
        assert_eq!((back.kind(), &back), (Kind::Global, &s));
        assert_eq!(back.build(&key).unwrap(), bytes);
        assert_eq!(le(&bytes, HEADER), bytes.len() - HEADER - 5);
        // 种子在流后面，不在文件末尾：带残留字节的也认，写回原样。
        let mut long = bytes.clone();
        long.extend_from_slice(&[0xEA, 0xDB, 0x18, 0x6C, 0xDB, 0x97, 0xCE]);
        let back = Save::parse(&long, &key, Kind::Global).unwrap();
        assert_eq!((back.tail.len(), &back.blocks), (7, &s.blocks));
        assert_eq!(back.build(&key).unwrap(), long);
        assert!(Save::parse(&bytes[..bytes.len() - 1], &key, Kind::Global).is_err());
        // 开头不是引擎的说明文字：报错。
        let mut bad = bytes.clone();
        bad[0] = b'?';
        assert!(Save::parse(&bad, &key, Kind::Global).is_err());

        // 存档槽：两块，共用一条密钥流。
        let s = Save { header: header(), blocks: vec![Block::new(state(6000, 1)), Block::new(state(6000, 3))], seed: 0xFE, tail: vec![1, 2, 3] };
        let bytes = s.build(&key).unwrap();
        let back = Save::parse(&bytes, &key, Kind::Slot).unwrap();
        assert_eq!((back.kind(), &back), (Kind::Slot, &s));
        assert_eq!(back.build(&key).unwrap(), bytes);
        let (l1, l2) = (le(&bytes, HEADER), le(&bytes, HEADER + 4));
        assert_eq!(HEADER + 8 + l1 + l2 + 1 + 3, bytes.len());
        // 改了一块：重新压缩后能读回，另一块不受影响。
        let mut edited = back.clone();
        edited.blocks[1].data[10] ^= 0x55;
        let out = edited.build(&key).unwrap();
        assert_eq!(Save::parse(&out, &key, Kind::Slot).unwrap(), edited);
        assert_eq!(le(&out, HEADER), l1);
        // 密钥不对：解压出错或内容不对。
        assert!(Save::parse(&bytes, b"wrong", Kind::Slot).map_or(true, |w| w.blocks != s.blocks));
    }

    #[test]
    fn thumb() {
        let mut block = vec![0u8; 4000];
        let t = Thumb { offset: 1204, width: 8, height: 5 };
        let rgba: Vec<u8> = (0..8 * 5u32).flat_map(|i| [(i * 5 + 1) as u8, (i * 3 + 2) as u8, (i + 3) as u8, 255]).collect();
        t.put(&mut block, &rgba).unwrap();
        // 自下而上的 BGR：第一行存在最后，第一个像素的 B 在前。
        assert_eq!(block[1204 + 4 * 24..][..3], [3, 2, 1]);
        assert_eq!(t.rgba(&block).unwrap(), rgba);
        assert!(Thumb { offset: 3990, ..t }.rgba(&block).is_err());
        assert!(t.put(&mut block, &rgba[4..]).is_err());
        let mut clear = rgba.clone();
        clear[3] = 0;
        assert!(t.put(&mut block, &clear).is_err());
        assert_eq!(Thumb::known(0x248BE8), Some(Thumb { offset: 0x23E648, width: 128, height: 72 }));
        assert_eq!(Thumb::known(1234), None);
    }

    /// 样本里所有的存档：按文件名定种类，解开再写回，与原文件逐字节相同；全部重新压缩也一样；列出缩略图位置核实过没有。
    #[test]
    #[ignore = "需要样本游戏"]
    fn samples_roundtrip() {
        let key = crypt::Keys::default().index;
        let mut files = Vec::new();
        let mut dirs = vec![crate::samples::root()];
        while let Some(dir) = dirs.pop() {
            for p in std::fs::read_dir(&dir).into_iter().flatten().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    dirs.push(p);
                } else if p.extension().is_some_and(|x| x.eq_ignore_ascii_case("sav")) {
                    files.push(p);
                }
            }
        }
        files.sort();
        assert!(!files.is_empty(), "样本目录里没有存档");
        for p in files {
            let bytes = std::fs::read(&p).unwrap();
            let kind = kind_of(&crate::game::file_name(&p));
            let s = Save::parse(&bytes, &key, kind).unwrap_or_else(|e| panic!("{}: {e:#}", p.display()));
            assert_eq!(s.build(&key).unwrap(), bytes, "{}", p.display());
            let fresh = Save { blocks: s.blocks.iter().map(|b| Block::new(b.data.clone())).collect(), ..s.clone() };
            assert_eq!(fresh.build(&key).unwrap(), bytes, "{}", p.display());
            println!(
                "{:?} 块 {:?} 缩略图 {:?}  {}",
                s.kind(),
                s.blocks.iter().map(|b| format!("0x{:X}", b.data.len())).collect::<Vec<_>>(),
                Thumb::known(s.blocks[0].data.len()).map(|t| t.offset),
                p.display()
            );
        }
    }
}
