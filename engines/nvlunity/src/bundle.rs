//! NVLUnity's repaired UnityFS v6 header and range-based bundle reader.
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

const HEADER_V101: [u8; 32] = [
    0x55, 0x6E, 0x69, 0x74, 0x79, 0x46, 0x53, 0, 0, 0, 0, 6, 0x35, 0x2E, 0x78, 0x2E, 0x78, 0, 0x32, 0x30, 0x31, 0x38, 0x2E, 0x34, 0x2E, 0x32, 0x36, 0x66, 0x31,
    0, 0, 0,
];
const HEADER_V100: [u8; 32] = [
    0x55, 0x6E, 0x69, 0x74, 0x79, 0x46, 0x53, 0, 0, 0, 0, 6, 0x35, 0x2E, 0x78, 0x2E, 0x78, 0, 0x32, 0x30, 0x31, 0x38, 0x2E, 0x34, 0x2E, 0x30, 0x66, 0x31, 0, 0,
    0, 0,
];

#[derive(Debug, Clone, Copy)]
struct CryptoProfile {
    name: &'static str,
    header: &'static [u8; 32],
    key: [u8; 12],
}

const PROFILES: [CryptoProfile; 3] = [
    CryptoProfile { name: "Tiny Snow", header: &HEADER_V101, key: [0x61, 0xBB, 0x79, 0xA8, 0x62, 0xD0, 0x7E, 0x7D, 0xEA, 0x6B, 0x76, 0xE4] },
    CryptoProfile { name: "Epiphyllum in Love", header: &HEADER_V100, key: [0x13, 0x97, 0x69, 0x3C, 0x12, 0x29, 0xD3, 0xB7, 0x8F, 0x53, 0x4C, 0x7E] },
    CryptoProfile { name: "Dream Ending", header: &HEADER_V100, key: [0xA3, 0x34, 0x55, 0xCC, 0xB5, 0xDF, 0xF2, 0x9B, 0xD8, 0x4C, 0x77, 0x62] },
];

#[derive(Debug, Clone)]
pub struct Node {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone, Copy)]
struct Block {
    output: u64,
    input: u64,
    compressed: u32,
    uncompressed: u32,
    flags: u16,
}

#[derive(Debug)]
pub struct Bundle {
    path: PathBuf,
    profile: Option<CryptoProfile>,
    pub profile_name: &'static str,
    pub version: u32,
    pub unity_version: String,
    pub nodes: Vec<Node>,
    blocks: Vec<Block>,
}

fn be32(data: &[u8], at: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(data.get(at..at + 4).context("UnityFS 块表截断")?.try_into()?))
}

fn be64(data: &[u8], at: usize) -> Result<u64> {
    Ok(u64::from_be_bytes(data.get(at..at + 8).context("UnityFS 块表截断")?.try_into()?))
}

fn cstr(data: &[u8], at: &mut usize) -> Result<String> {
    let tail = data.get(*at..).context("UnityFS 字符串越界")?;
    let n = tail.iter().position(|b| *b == 0).context("UnityFS 字符串未结束")?;
    let text = std::str::from_utf8(&tail[..n])?.to_owned();
    *at += n + 1;
    Ok(text)
}

fn decrypt(data: &mut [u8], absolute: u64, profile: CryptoProfile) {
    for (i, byte) in data.iter_mut().enumerate() {
        let at = absolute + i as u64;
        if at < profile.header.len() as u64 {
            *byte = profile.header[at as usize];
        } else {
            *byte ^= profile.key[(at % profile.key.len() as u64) as usize];
        }
    }
}

fn read_at(file: &mut File, offset: u64, len: usize, profile: Option<CryptoProfile>) -> Result<Vec<u8>> {
    ensure!(len <= 256 * 1024 * 1024, "UnityFS 单次读取过大");
    let mut bytes = vec![0; len];
    file.seek(SeekFrom::Start(offset))?;
    file.read_exact(&mut bytes)?;
    if let Some(profile) = profile {
        decrypt(&mut bytes, offset, profile);
    }
    Ok(bytes)
}

impl Bundle {
    pub fn open(path: &Path) -> Result<Self> {
        let encrypted = path.extension().is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("nvldata"));
        let mut file = File::open(path)?;
        let size = file.metadata()?.len();
        ensure!(size >= 64, "UnityFS 文件太短");
        let raw_head = read_at(&mut file, 0, size.min(128) as usize, None)?;
        let profile = if encrypted {
            Some(
                PROFILES
                    .iter()
                    .copied()
                    .find(|&candidate| {
                        let mut test = raw_head.clone();
                        decrypt(&mut test, 0, candidate);
                        if !test.starts_with(b"UnityFS\0") {
                            return false;
                        }
                        let mut at = 12;
                        if cstr(&test, &mut at).is_err() || cstr(&test, &mut at).is_err() {
                            return false;
                        }
                        be64(&test, at).is_ok_and(|declared| declared == size)
                    })
                    .with_context(|| format!("{}：NVLUnity 密钥或头版本未匹配", path.display()))?,
            )
        } else {
            None
        };
        let mut head = raw_head;
        if let Some(profile) = profile {
            decrypt(&mut head, 0, profile);
        }
        ensure!(head.starts_with(b"UnityFS\0"), "恢复后不是 UnityFS");
        let mut p = 8usize;
        let version = be32(&head, p)?;
        p += 4;
        ensure!((6..=8).contains(&version), "不支持的 UnityFS 版本 {version}");
        let _compat = cstr(&head, &mut p)?;
        let unity_version = cstr(&head, &mut p)?;
        let declared = be64(&head, p)?;
        p += 8;
        ensure!(declared == size, "UnityFS 声明长度 {declared} 与文件长度 {size} 不符");
        let info_c = be32(&head, p)? as usize;
        p += 4;
        let info_u = be32(&head, p)? as usize;
        p += 4;
        let flags = be32(&head, p)?;
        p += 4;
        ensure!(info_c <= 64 * 1024 * 1024 && info_u <= 64 * 1024 * 1024, "UnityFS 块表过大");
        if version >= 7 {
            p = (p + 15) & !15;
        }
        let info_at = if flags & 0x80 == 0 { p as u64 } else { size.checked_sub(info_c as u64).context("UnityFS 块表偏移无效")? };
        ensure!(info_at + info_c as u64 <= size, "UnityFS 块表越界");
        let raw = read_at(&mut file, info_at, info_c, profile)?;
        let info = match flags & 0x3f {
            0 => {
                ensure!(info_c == info_u, "UnityFS 未压缩块表长度不符");
                raw
            }
            2 | 3 => vnab_unity::lz4::block(&raw, info_u)?,
            other => bail!("UnityFS 块表压缩类型 {other} 暂不支持"),
        };
        ensure!(info.len() >= 20, "UnityFS 块表缺少哈希");
        let mut q = 16usize; // UnityFS v6 also stores the 16-byte bundle hash.
        let n_blocks = be32(&info, q)? as usize;
        q += 4;
        ensure!(n_blocks <= 1_000_000, "UnityFS 块数异常 {n_blocks}");
        let mut specs = Vec::with_capacity(n_blocks);
        for _ in 0..n_blocks {
            let u = be32(&info, q)?;
            let c = be32(&info, q + 4)?;
            let f = u16::from_be_bytes(info.get(q + 8..q + 10).context("UnityFS 块标志越界")?.try_into()?);
            ensure!(u <= 256 * 1024 * 1024 && c <= 256 * 1024 * 1024, "UnityFS 单块过大");
            specs.push((u, c, f));
            q += 10;
        }
        let n_nodes = be32(&info, q)? as usize;
        q += 4;
        ensure!(n_nodes <= 100_000, "UnityFS 节点数异常 {n_nodes}");
        let mut nodes = Vec::with_capacity(n_nodes);
        for _ in 0..n_nodes {
            let offset = be64(&info, q)?;
            let size = be64(&info, q + 8)?;
            q += 20; // flags after offset and size
            let name = cstr(&info, &mut q)?;
            nodes.push(Node { name, offset, size });
        }
        let mut input = if flags & 0x80 == 0 { info_at + info_c as u64 } else { p as u64 };
        if version >= 7 {
            input = (input + 15) & !15;
        }
        let mut output = 0u64;
        let mut blocks = Vec::with_capacity(specs.len());
        for (uncompressed, compressed, flags) in specs {
            ensure!(input + compressed as u64 <= size, "UnityFS 压缩块越界");
            blocks.push(Block { output, input, compressed, uncompressed, flags });
            output = output.checked_add(uncompressed as u64).context("UnityFS 解压长度溢出")?;
            input += compressed as u64;
        }
        for node in &nodes {
            ensure!(node.offset.checked_add(node.size).is_some_and(|end| end <= output), "UnityFS 节点 {} 越界", node.name);
        }
        Ok(Self { path: path.to_path_buf(), profile, profile_name: profile.map_or("UnityFS", |p| p.name), version, unity_version, nodes, blocks })
    }

    pub fn read_node(&self, index: usize) -> Result<Vec<u8>> {
        let node = self.nodes.get(index).context("UnityFS 节点索引越界")?;
        self.read_range(node.offset, node.size)
    }

    pub fn read_range(&self, offset: u64, size: u64) -> Result<Vec<u8>> {
        let len = usize::try_from(size).context("UnityFS 读取长度过大")?;
        ensure!(len <= 256 * 1024 * 1024, "资源超过 256 MB，需分段读取");
        let end = offset.checked_add(size).context("UnityFS 读取范围溢出")?;
        let mut out = Vec::with_capacity(len);
        let mut file = File::open(&self.path)?;
        for block in &self.blocks {
            let block_end = block.output + block.uncompressed as u64;
            if block_end <= offset {
                continue;
            }
            if block.output >= end {
                break;
            }
            let raw = read_at(&mut file, block.input, block.compressed as usize, self.profile)?;
            let plain = match block.flags & 0x3f {
                0 => {
                    ensure!(raw.len() == block.uncompressed as usize, "UnityFS 块长度不符");
                    raw
                }
                2 | 3 => vnab_unity::lz4::block(&raw, block.uncompressed as usize)?,
                other => bail!("UnityFS 数据块压缩类型 {other} 暂不支持"),
            };
            let from = offset.max(block.output) - block.output;
            let to = end.min(block_end) - block.output;
            out.extend_from_slice(&plain[from as usize..to as usize]);
        }
        ensure!(out.len() == len, "UnityFS 资源读取不完整：{} / {len}", out.len());
        Ok(out)
    }

    pub fn stream_for(&self, node: usize) -> Option<usize> {
        let name = &self.nodes.get(node)?.name;
        self.nodes
            .iter()
            .position(|n| n.name.eq_ignore_ascii_case(&format!("{name}.resS")))
            .or_else(|| self.nodes.iter().position(|n| n.name.eq_ignore_ascii_case(&format!("{name}.resource"))))
            .or_else(|| self.nodes.iter().position(|n| n.name.ends_with(".resS") || n.name.ends_with(".resource")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn decrypt_uses_absolute_offset_across_header() {
        let mut raw = vec![0xff; 48];
        raw[32..].fill(0);
        let mut expected = raw.clone();
        decrypt(&mut expected, 0, PROFILES[0]);
        assert_eq!(&expected[..32], &HEADER_V101);
        let mut part = raw[24..].to_vec();
        decrypt(&mut part, 24, PROFILES[0]);
        assert_eq!(part, expected[24..]);
    }
}
