//! UnityFS 资产束 → SerializedFile → 类型树驱动的对象反序列化。
//!
//! 只做这个引擎需要的那部分：
//! * UnityFS v6/v7/v8 头、块表（LZ4/LZ4HC，LZMA 明确报不支持）、目录；
//! * SerializedFile v17/v22 元数据：内嵌类型树、对象表；
//! * 通用类型树读取（`Value`），主包无树时补充本作同版本、可审计的三种类型树；
//! * Texture2D → RGBA8（RGBA32/RGB24/ARGB32/BC1/BC3/BC7）。

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;
use vnab_core::inspect::{InspectReport, MetaSection};

use crate::lz4;

/// 束魔术。
pub const BUNDLE_MAGIC: &[u8] = b"UnityFS\0";

/// Decode only the prefix needed by a range request, avoiding image-stream work when listing metadata.
pub fn lzma_prefix(data: &[u8], expected: usize, prefix: usize) -> Result<Vec<u8>> {
    anyhow::ensure!(prefix <= expected && expected <= 256 * 1024 * 1024, "invalid LZMA prefix range");
    if prefix == expected {
        return lzma_block(data, expected);
    }
    struct Prefix {
        bytes: Vec<u8>,
        limit: usize,
        stopped: bool,
    }
    impl std::io::Write for Prefix {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let count = bytes.len().min(self.limit - self.bytes.len());
            self.bytes.extend_from_slice(&bytes[..count]);
            if self.bytes.len() == self.limit {
                self.stopped = true;
                return Err(std::io::Error::other("Unity prefix complete"));
            }
            Ok(count)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let options = lzma_rs::decompress::Options {
        unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(expected as u64)),
        memlimit: Some(256 * 1024 * 1024),
        ..Default::default()
    };
    let mut out = Prefix { bytes: Vec::new(), limit: prefix, stopped: false };
    let result = lzma_rs::lzma_decompress_with_options(&mut std::io::Cursor::new(data), &mut out, &options);
    anyhow::ensure!(out.stopped && out.bytes.len() == prefix, "LZMA prefix incomplete: {result:?}");
    Ok(out.bytes)
}

/// UnityFS LZMA stores five property bytes and omits the usual size header.
pub fn lzma_block(data: &[u8], expected: usize) -> Result<Vec<u8>> {
    anyhow::ensure!(expected <= 256 * 1024 * 1024, "UnityFS LZMA output too large");
    let options = lzma_rs::decompress::Options {
        unpacked_size: lzma_rs::decompress::UnpackedSize::UseProvided(Some(expected as u64)),
        memlimit: Some(256 * 1024 * 1024),
        ..Default::default()
    };
    let mut output = Vec::new();
    lzma_rs::lzma_decompress_with_options(&mut std::io::Cursor::new(data), &mut output, &options).map_err(|e| anyhow::anyhow!("UnityFS LZMA: {e}"))?;
    anyhow::ensure!(output.len() == expected, "UnityFS LZMA size mismatch");
    Ok(output)
}

/// 常见 classID。
pub mod class_id {
    pub const TEXTURE2D: i32 = 28;
    pub const SPRITE: i32 = 213;
    pub const SPRITE_ATLAS: i32 = 687_078_895;
    pub const TEXT_ASSET: i32 = 49;
    pub const AUDIO_CLIP: i32 = 83;
    pub const VIDEO_CLIP: i32 = 329;
    pub const ASSET_BUNDLE: i32 = 142;
    pub const RESOURCE_MANAGER: i32 = 147;
    #[must_use]
    pub fn label(id: i32) -> &'static str {
        match id {
            TEXTURE2D => "Texture2D",
            SPRITE => "Sprite",
            SPRITE_ATLAS => "SpriteAtlas",
            TEXT_ASSET => "TextAsset",
            AUDIO_CLIP => "AudioClip",
            VIDEO_CLIP => "VideoClip",
            ASSET_BUNDLE => "AssetBundle",
            RESOURCE_MANAGER => "ResourceManager",
            21 => "Material",
            48 => "Shader",
            1 => "GameObject",
            114 => "MonoBehaviour",
            _ => "Object",
        }
    }
}

/// 束内的数据块。
#[derive(Debug, Clone, Copy)]
pub struct Block {
    pub uncompressed: u32,
    pub compressed: u32,
    pub flags: u16,
}

/// 目录项（解压后的整块数据里的切片）。
#[derive(Debug, Clone)]
pub struct Node {
    pub offset: u64,
    pub size: u64,
    pub name: String,
}

/// 已解压的 UnityFS 束。
#[derive(Debug)]
pub struct Bundle {
    pub version: u32,
    pub unity_version: String,
    pub revision: String,
    /// 压缩类型：0 无 / 1 LZMA / 2 LZ4 / 3 LZ4HC
    pub compress: u8,
    pub blocks: Vec<Block>,
    pub nodes: Vec<Node>,
    blob: Vec<u8>,
}

impl Bundle {
    /// 解析并解压块数据。
    pub fn parse(raw: &[u8]) -> Result<Self> {
        if !raw.starts_with(BUNDLE_MAGIC) {
            bail!("{}", tr!("不是 UnityFS 资产束", "not a UnityFS bundle"));
        }
        let mut c = Cur { d: raw, p: BUNDLE_MAGIC.len() };
        let version = c.be_u32()?;
        let unity_version = c.cstr()?;
        let revision = c.cstr()?;
        let size = c.be_i64()?;
        let info_c = c.be_u32()? as usize;
        let info_u = c.be_u32()? as usize;
        let flags = c.be_u32()?;
        anyhow::ensure!(info_u <= 64 * 1024 * 1024, "{}", tr!("UnityFS：块表解压长度异常", "UnityFS: blocksInfo decompressed size is too large"));
        let compress = (flags & 0x3F) as u8;
        let info_at_end = flags & 0x80 != 0;
        // v7 起头部与块数据之间按 16 字节对齐（2019.4.15+ 的补丁引入）
        if version >= 7 {
            let rem = c.p % 16;
            if rem != 0 {
                c.skip(16 - rem)?;
            }
        }
        let head_end = c.p;

        let info_pos = if info_at_end {
            let declared = usize::try_from(size).context(tr!("UnityFS：文件长度非法", "UnityFS: invalid file size"))?;
            anyhow::ensure!(declared <= raw.len(), "{}", tr!("UnityFS：文件长度超过输入", "UnityFS: file size exceeds input"));
            declared.checked_sub(info_c).context(tr!("UnityFS：块表位置越界", "UnityFS: blocksInfo position out of bounds"))?
        } else {
            head_end
        };
        let info_end = info_pos.checked_add(info_c).context(tr!("UnityFS：块表偏移溢出", "UnityFS: blocksInfo offset overflow"))?;
        let info_raw = raw.get(info_pos..info_end).context(tr!("UnityFS：blocksInfo 越界", "UnityFS: blocksInfo out of bounds"))?;
        let info = match compress {
            0 => info_raw.to_vec(),
            2 | 3 => lz4::block(info_raw, info_u)?,
            1 => lzma_block(info_raw, info_u)?,
            other => bail!("{}", trf!("UnityFS：未知压缩类型 {other}", "UnityFS: unknown compression type {other}")),
        };
        let mut data_start = if info_at_end { head_end } else { info_end };
        if flags & 0x200 != 0 {
            data_start = data_start.checked_add(15).context("UnityFS data offset overflow")? & !15;
        }

        let (blocks, nodes) = parse_info(&info, version)?;

        let total = blocks
            .iter()
            .try_fold(0usize, |sum, b| sum.checked_add(b.uncompressed as usize))
            .context(tr!("UnityFS：块解压长度溢出", "UnityFS: block decompressed size overflow"))?;
        anyhow::ensure!(total <= 1024 * 1024 * 1024, "{}", tr!("UnityFS：块解压总长度异常", "UnityFS: total decompressed size is too large"));
        let mut blob = Vec::new();
        blob.try_reserve(total).context(tr!("UnityFS：无法分配块缓冲区", "UnityFS: cannot allocate block buffer"))?;
        let mut at = data_start;
        for b in &blocks {
            let end = at.checked_add(b.compressed as usize).context(tr!("UnityFS：块偏移溢出", "UnityFS: block offset overflow"))?;
            let src = raw.get(at..end).context(tr!("UnityFS：块数据越界", "UnityFS: block data out of bounds"))?;
            at = end;
            anyhow::ensure!(b.uncompressed <= 256 * 1024 * 1024, "{}", tr!("UnityFS：单块解压长度异常", "UnityFS: block decompressed size is too large"));
            let out = match b.flags & 0x3F {
                0 => {
                    anyhow::ensure!(src.len() == b.uncompressed as usize, "{}", tr!("UnityFS：未压缩块长度不符", "UnityFS: uncompressed block size mismatch"));
                    src.to_vec()
                }
                2 | 3 => lz4::block(src, b.uncompressed as usize)?,
                1 => lzma_block(src, b.uncompressed as usize)?,
                other => bail!("{}", trf!("UnityFS：块压缩类型 {other} 未知", "UnityFS: unknown block compression type {other}")),
            };
            blob.extend_from_slice(&out);
        }

        Ok(Self { version, unity_version, revision, compress, blocks, nodes, blob })
    }

    /// 取序列化文件（第一条非流数据项）。
    pub fn serialized(&self) -> Result<&[u8]> {
        let n = self.nodes.iter().find(|n| !is_stream(&n.name)).context(tr!("UnityFS：没有序列化文件节点", "UnityFS: serialized file node missing"))?;
        self.slice(n)
    }

    /// 取外部流（`CAB-*.resS` / `*.resource`）。
    #[must_use]
    pub fn stream(&self) -> Option<(&str, &[u8])> {
        let n = self.nodes.iter().find(|n| is_stream(&n.name))?;
        let bytes = self.slice(n).ok()?;
        Some((n.name.as_str(), bytes))
    }

    pub fn slice(&self, n: &Node) -> Result<&[u8]> {
        let s = usize::try_from(n.offset).context(tr!("节点偏移过大", "node offset too large"))?;
        let l = usize::try_from(n.size).context(tr!("节点长度过大", "node length too large"))?;
        let end = s.checked_add(l).context(tr!("节点长度溢出", "node length overflow"))?;
        self.blob.get(s..end).with_context(|| trf!("节点 {} 越界", "node {} out of bounds", n.name))
    }
}

fn is_stream(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l.ends_with(".ress") || l.ends_with(".resource")
}

fn parse_info(info: &[u8], version: u32) -> Result<(Vec<Block>, Vec<Node>)> {
    let mut c = Cur { d: info, p: 0 };
    if version >= 6 {
        c.skip(16)?; // 束哈希
    }
    let n_blocks = c.be_i32()?;
    if !(0..=1_000_000).contains(&n_blocks) {
        bail!("{}", trf!("UnityFS：块表长度异常 {n_blocks}", "UnityFS: invalid block count {n_blocks}"));
    }
    let mut blocks = Vec::with_capacity(n_blocks as usize);
    for _ in 0..n_blocks {
        blocks.push(Block { uncompressed: c.be_u32()?, compressed: c.be_u32()?, flags: c.be_u16()? });
    }
    let n_nodes = c.be_i32()?;
    if !(0..=1_000_000).contains(&n_nodes) {
        bail!("{}", trf!("UnityFS：目录长度异常 {n_nodes}", "UnityFS: invalid directory count {n_nodes}"));
    }
    let mut nodes = Vec::with_capacity(n_nodes as usize);
    for _ in 0..n_nodes {
        let offset = c.be_i64()? as u64;
        let size = c.be_i64()? as u64;
        c.be_u32()?; // flags
        nodes.push(Node { offset, size, name: c.cstr()? });
    }
    Ok((blocks, nodes))
}

/// SerializedFile 的类型项。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SerType {
    pub class_id: i32,
    pub node: Option<TypeNode>,
}

/// 类型树节点。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TypeNode {
    pub type_name: String,
    pub name: String,
    pub meta: u32,
    pub children: Vec<TypeNode>,
}

/// 从同版本资源束导出的内置类型树，以可审计 JSON 存储（包含 Cat’sKiss 2018.4.19f1）。
/// 主包禁用内嵌类型树时只对完全相同的 Unity 版本启用。
pub fn fallback_tree(version: &str, class_id: i32) -> Option<&'static TypeNode> {
    static MODERN: OnceLock<Vec<SerType>> = OnceLock::new();
    static DDLCPLUS: OnceLock<Vec<SerType>> = OnceLock::new();
    static CATSKISS: OnceLock<Vec<SerType>> = OnceLock::new();
    static TRICOLOUR: OnceLock<Vec<SerType>> = OnceLock::new();
    let trees = match version {
        "6000.2.15f1" => MODERN.get_or_init(|| serde_json::from_str(include_str!("../data/unity_6000_2_15f1.json")).unwrap_or_default()),
        "2019.4.20f1" => DDLCPLUS.get_or_init(|| serde_json::from_str(include_str!("../data/unity_2019_4_20f1.json")).unwrap_or_default()),
        // Catboys Steam embeds the same Texture2D tree. Its stripped Sprite
        // and AudioClip records also match this schema byte-for-byte.
        "2019.4.28f1" if matches!(class_id, 28 | 83 | 213) => {
            TRICOLOUR.get_or_init(|| serde_json::from_str(include_str!("../data/unity_2019_4_33f1.json")).unwrap_or_default())
        }
        "2019.4.33f1" => TRICOLOUR.get_or_init(|| serde_json::from_str(include_str!("../data/unity_2019_4_33f1.json")).unwrap_or_default()),
        "2018.4.19f1" => CATSKISS.get_or_init(|| serde_json::from_str(include_str!("../data/unity_2018_4_19f1.json")).unwrap_or_default()),
        _ => return None,
    };
    trees.iter().find(|t| t.class_id == class_id).and_then(|t| t.node.as_ref())
}

impl TypeNode {
    fn aligned(&self) -> bool {
        self.meta & 0x4000 != 0
    }
}

/// 对象表项。
#[derive(Debug, Clone, Copy)]
pub struct ObjectInfo {
    pub path_id: i64,
    pub start: u64,
    pub size: u32,
    pub type_id: i32,
}

/// 已解析的 SerializedFile 元数据（不含对象负载）。
#[derive(Debug)]
pub struct Serialized {
    pub version: u32,
    pub unity_version: String,
    pub types: Vec<SerType>,
    pub objects: Vec<ObjectInfo>,
    pub externals: Vec<String>,
    data_offset: u64,
}

impl Serialized {
    /// 解析元数据。
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        let mut c = Cur { d: bytes, p: 0 };
        // 本作（以及同类 Unity 2020 定制构建）的序列化文件头是 **大端**：前 4 个 u32 与
        // v22 追加的块都按 BE 读；而头之后的元数据（类型树/对象表）按 `endian` 字节决定。
        let _meta_size_32 = c.be_u32()?;
        let _file_size_32 = c.be_u32()?;
        let version = c.be_u32()?;
        let _data_offset_32 = c.be_u32()?;
        let endian = c.u8()?;
        c.skip(3)?;
        let data_offset = if version >= 22 {
            let _meta = c.be_u32()?;
            let _size = c.be_i64()?;
            let off = c.be_i64()?;
            let _unknown = c.be_i64()?;
            off as u64
        } else {
            u64::from(_data_offset_32)
        };
        if endian != 0 {
            bail!("{}", trf!("SerializedFile：大端元数据（{endian}）暂不支持", "SerializedFile: big-endian metadata ({endian}) is unsupported"));
        }
        let unity_version = c.cstr()?;
        let _platform = c.u32()?;
        let enable_tree = if version >= 13 { c.u8()? != 0 } else { true };

        let type_count = c.i32()?;
        if !(0..=100_000).contains(&type_count) {
            bail!("{}", trf!("SerializedFile：类型数异常 {type_count}", "SerializedFile: invalid type count {type_count}"));
        }
        let mut types = Vec::with_capacity(type_count as usize);
        for _ in 0..type_count {
            let class_id = c.i32()?;
            if version >= 16 {
                c.u8()?; // is_stripped
            }
            let script_index = if version >= 17 { c.i16()? } else { -1 };
            if version >= 13 {
                if (version < 16 && class_id < 0) || (version >= 16 && class_id == 114) || script_index >= 0 && class_id < 0 {
                    c.skip(16)?;
                }
                c.skip(16)?; // old_type_hash
            }
            let node = if enable_tree { Some(read_type_tree_blob(&mut c, version)?) } else { None };
            if version >= 21 && enable_tree {
                let n = c.i32()?;
                if !(0..=100_000).contains(&n) {
                    bail!("{}", trf!("SerializedFile：type_dependencies 长度异常 {n}", "SerializedFile: invalid type_dependencies length {n}"));
                }
                c.skip(n as usize * 4)?;
            }
            types.push(SerType { class_id, node });
        }

        let object_count = c.i32()?;
        if !(0..=10_000_000).contains(&object_count) {
            bail!("{}", trf!("SerializedFile：对象数异常 {object_count}", "SerializedFile: invalid object count {object_count}"));
        }
        let mut objects = Vec::with_capacity(object_count as usize);
        for _ in 0..object_count {
            if version >= 14 {
                c.align4()?;
            }
            let path_id = c.i64()?;
            let start = if version >= 22 { c.i64()? as u64 } else { u64::from(c.u32()?) };
            let size = c.u32()?;
            let type_id = c.i32()?;
            objects.push(ObjectInfo { path_id, start, size, type_id });
        }

        let mut externals = Vec::new();
        if c.p + 4 <= data_offset as usize {
            let scripts = c.i32()?;
            anyhow::ensure!((0..=100000).contains(&scripts), "invalid Unity script reference count");
            for _ in 0..scripts {
                c.i32()?;
                c.align4()?;
                c.i64()?;
            }
            let count = c.i32()?;
            anyhow::ensure!((0..=100000).contains(&count), "invalid Unity external count");
            for _ in 0..count {
                c.cstr()?;
                c.skip(16)?;
                c.i32()?;
                externals.push(c.cstr()?);
            }
        }
        Ok(Self { version, unity_version, types, objects, externals, data_offset })
    }

    /// 取某对象的字节。
    pub fn object_bytes<'a>(&self, bytes: &'a [u8], o: &ObjectInfo) -> Result<&'a [u8]> {
        let s = usize::try_from(o.start + self.data_offset).context(tr!("对象偏移过大", "object offset too large"))?;
        let l = o.size as usize;
        bytes.get(s..s + l).context(tr!("对象数据越界", "object data out of bounds"))
    }

    /// 类型项。
    #[must_use]
    pub fn type_of(&self, o: &ObjectInfo) -> Option<&SerType> {
        usize::try_from(o.type_id).ok().and_then(|i| self.types.get(i))
    }
}

/// UnityFS 块、目录、对象和类型树的结构检视报告。
#[must_use]
pub fn inspect(bundle: &Bundle, ser: &Serialized) -> InspectReport {
    let mut report = InspectReport::default();
    let mut header = MetaSection::new("gx4_bundle", "UnityFS");
    header.push(tr!("版本", "Version"), bundle.version.to_string());
    header.push("Unity", &bundle.unity_version);
    header.push(tr!("修订号", "Revision"), &bundle.revision);
    header.push(tr!("压缩", "Compression"), bundle.compress.to_string());
    header.push(tr!("块数", "Blocks"), bundle.blocks.len().to_string());
    header.push(tr!("节点数", "Nodes"), bundle.nodes.len().to_string());
    report.push_section(header);

    let mut blocks = MetaSection::new("gx4_blocks", tr!("UnityFS 块", "UnityFS blocks"));
    for (i, b) in bundle.blocks.iter().enumerate() {
        blocks.push_detail(
            format!("#{i}"),
            trf!("{} → {} 字节", "{} → {} bytes", b.compressed, b.uncompressed),
            trf!("标志 0x{:04X}", "flags 0x{:04X}", b.flags),
        );
    }
    report.push_section(blocks);

    let mut nodes = MetaSection::new("gx4_nodes", tr!("UnityFS 节点", "UnityFS nodes"));
    for n in &bundle.nodes {
        nodes.push_detail(&n.name, trf!("{} 字节", "{} bytes", n.size), trf!("偏移 0x{:X}", "offset 0x{:X}", n.offset));
    }
    report.push_section(nodes);

    let mut objects = MetaSection::new("gx4_objects", tr!("SerializedFile 对象", "SerializedFile objects"));
    objects.push(tr!("版本", "Version"), ser.version.to_string());
    objects.push("Unity", &ser.unity_version);
    objects.push(tr!("数据偏移", "Data offset"), format!("0x{:X}", ser.data_offset));
    for o in &ser.objects {
        let label = ser.type_of(o).map_or("Object", |t| class_id::label(t.class_id));
        objects.push_detail(
            format!("{label} #{}", o.path_id),
            trf!("{} 字节", "{} bytes", o.size),
            trf!("偏移 0x{:X}, 类型 #{}", "offset 0x{:X}, type #{}", o.start, o.type_id),
        );
    }
    report.push_section(objects);

    let mut types = MetaSection::new("gx4_types", tr!("类型树", "Type trees"));
    fn walk(section: &mut MetaSection, node: &TypeNode, depth: usize, remaining: &mut usize) {
        if *remaining == 0 {
            return;
        }
        *remaining -= 1;
        section.push(format!("{}{}", "  ".repeat(depth), node.name), &node.type_name);
        for child in &node.children {
            walk(section, child, depth + 1, remaining);
        }
    }
    let mut remaining = 1000usize;
    for (i, ty) in ser.types.iter().enumerate() {
        types.push(trf!("类型 #{i}", "Type #{i}"), format!("{} ({})", class_id::label(ty.class_id), ty.class_id));
        if let Some(node) = &ty.node {
            walk(&mut types, node, 1, &mut remaining);
        }
    }
    if remaining == 0 {
        types.push_warn("…", tr!("类型树超过 1000 个节点，已截断", "Type tree truncated at 1000 nodes"), None);
    }
    report.push_section(types);
    report
}

fn read_type_tree_blob(c: &mut Cur<'_>, version: u32) -> Result<TypeNode> {
    let count = c.i32()?;
    let buf_size = c.i32()?;
    if !(0..=1_000_000).contains(&count) || !(0..=100_000_000).contains(&buf_size) {
        bail!("{}", trf!("类型树：长度异常 count={count} buf={buf_size}", "type tree: invalid lengths count={count} buf={buf_size}"));
    }
    let mut raw = Vec::with_capacity(count as usize);
    for _ in 0..count {
        // 节点 v17 为 24 字节、v19+ 为 32 字节：u16 version / u8 level / u8 flags / u32 类型串偏移 /
        // u32 名字串偏移 / i32 字节长 / i32 index / u32 meta / u64 ref_type_hash
        let _v = c.u16()?;
        let level = c.u8()?;
        let _flags = c.u8()?;
        let type_off = c.u32()?;
        let name_off = c.u32()?;
        let _byte_size = c.i32()?;
        let _index = c.i32()?;
        let meta = c.u32()?;
        if version >= 19 {
            c.u64()?; // ref_type_hash（v19+）
        }
        raw.push((level, type_off, name_off, meta));
    }
    let buf = c.take(buf_size as usize)?.to_vec();
    let str_at = |off: u32| -> String {
        // 高位为 1 → Unity 内置公共字符串表的下标；否则是本地字符串缓冲的偏移
        if off & 0x8000_0000 != 0 {
            let idx = (off & 0x7FFF_FFFF) as usize;
            return crate::common_strings::COMMON_STRINGS.get(idx).copied().unwrap_or_default().to_owned();
        }
        let start = off as usize;
        let Some(tail) = buf.get(start..) else {
            return String::new();
        };
        let end = tail.iter().position(|&b| b == 0).map_or(buf.len(), |p| start + p);
        String::from_utf8_lossy(&buf[start..end]).into_owned()
    };
    let _ = version;

    // 依据 level 重建层级
    let mut stack: Vec<TypeNode> = Vec::new();
    let mut roots: Vec<TypeNode> = Vec::new();
    let mut prev_level = 0u8;
    for (level, type_off, name_off, meta) in raw {
        let node = TypeNode { type_name: str_at(type_off), name: str_at(name_off), meta, children: Vec::new() };
        while stack.len() > usize::from(level) {
            let done = stack.pop().context(tr!("类型树：层级错乱", "type tree: invalid nesting"))?;
            match stack.last_mut() {
                Some(parent) => parent.children.push(done),
                None => roots.push(done),
            }
        }
        if level > prev_level + 1 && level > 1 {
            // 允许（有些类型有空洞），只要栈不溢出
        }
        stack.push(node);
        prev_level = level;
    }
    while let Some(done) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.children.push(done),
            None => roots.push(done),
        }
    }
    roots.into_iter().next().context(tr!("类型树为空", "type tree is empty"))
}

/// 通用类型树读取结果。
#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Null,
    Bool(bool),
    Int(i64),
    UInt(u64),
    Float(f32),
    Double(f64),
    Str(String),
    Bytes(Vec<u8>),
    Obj(Vec<(String, Value)>),
    Arr(Vec<Value>),
}

impl Value {
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Value> {
        match self {
            Value::Obj(fields) => fields.iter().find(|(k, _)| k == name).map(|(_, v)| v),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(v) => Some(*v),
            Value::UInt(v) => i64::try_from(*v).ok(),
            Value::Bool(v) => Some(i64::from(*v)),
            Value::Float(v) => Some(*v as i64),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_u64(&self) -> Option<u64> {
        self.as_i64().and_then(|v| u64::try_from(v).ok())
    }

    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Str(s) => Some(s),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::Bytes(b) => Some(b),
            _ => None,
        }
    }
}

/// 按类型树读一个对象。
pub fn read_object(root: &TypeNode, bytes: &[u8]) -> Result<Value> {
    let mut c = Cur { d: bytes, p: 0 };
    read_value(root, &mut c)
}

/// Parse a fixed, verified object layout and reject any unconsumed tail.
pub fn read_object_exact(root: &TypeNode, bytes: &[u8]) -> Result<Value> {
    let mut c = Cur { d: bytes, p: 0 };
    let value = read_value(root, &mut c)?;
    anyhow::ensure!(c.p == bytes.len(), "Unity object layout mismatch: consumed {} of {}", c.p, bytes.len());
    Ok(value)
}

fn read_value(node: &TypeNode, c: &mut Cur<'_>) -> Result<Value> {
    let mut align = node.aligned();
    let v = match node.type_name.as_str() {
        "bool" => Value::Bool(c.u8()? != 0),
        "SInt8" => Value::Int(i64::from(c.u8()? as i8)),
        "UInt8" | "char" => Value::UInt(u64::from(c.u8()?)),
        "SInt16" | "short" => Value::Int(i64::from(c.i16()?)),
        "UInt16" | "unsigned short" => Value::UInt(u64::from(c.u16()?)),
        "SInt32" | "int" => Value::Int(i64::from(c.i32()?)),
        "UInt32" | "unsigned int" | "Type*" => Value::UInt(u64::from(c.u32()?)),
        "SInt64" | "long long" => Value::Int(c.i64()?),
        "UInt64" | "unsigned long long" | "FileSize" => Value::UInt(c.u64()?),
        "float" => Value::Float(c.f32()?),
        "double" => Value::Double(c.f64()?),
        "string" => Value::Str(c.aligned_string()?),
        "TypelessData" => {
            let n = c.i32()?;
            Value::Bytes(c.take(n.max(0) as usize)?.to_vec())
        }
        _ => {
            if let Some(first) = node.children.first()
                && first.type_name == "Array"
            {
                if first.aligned() {
                    align = true;
                }
                let size = c.i32()?;
                if size < 0 {
                    bail!("{}", tr!("类型树：数组长度为负", "type tree: negative array length"));
                }
                let item = first.children.get(1).context(tr!("类型树：数组缺少元素类型", "type tree: array element type missing"))?;
                let mut out = Vec::with_capacity(usize::try_from(size).unwrap_or(0).min(1 << 20));
                for _ in 0..size {
                    out.push(read_value(item, c)?);
                }
                Value::Arr(out)
            } else {
                let mut fields = Vec::with_capacity(node.children.len());
                for child in &node.children {
                    let v = read_value(child, c)?;
                    fields.push((child.name.clone(), v));
                }
                Value::Obj(fields)
            }
        }
    };
    if align {
        c.align4()?;
    }
    Ok(v)
}

// ---------------------------------------------------------------- 贴图

/// Texture2D 的元数据 + 像素字节（未解码）。
#[derive(Debug, Clone)]
pub struct Texture {
    pub name: String,
    pub width: u32,
    pub height: u32,
    pub format: i32,
    pub mips: u32,
    pub data: Vec<u8>,
}

/// 从 Texture2D 的值里取出元数据与像素（`stream` 是束内的 `.resS` 数据）。
pub fn texture(value: &Value, stream: Option<&[u8]>) -> Result<Texture> {
    let name = value.get("m_Name").and_then(Value::as_str).unwrap_or("<unnamed>").to_owned();
    let width = value.get("m_Width").and_then(Value::as_i64).unwrap_or(0);
    let height = value.get("m_Height").and_then(Value::as_i64).unwrap_or(0);
    let format = value.get("m_TextureFormat").and_then(Value::as_i64).unwrap_or(0) as i32;
    let mips = value.get("m_MipCount").and_then(Value::as_i64).unwrap_or(1);
    if width <= 0 || height <= 0 {
        bail!("{}", trf!("Texture2D {name}：尺寸无效 {width}×{height}", "Texture2D {name}: invalid dimensions {width}×{height}"));
    }
    let inline = value.get("image data").or_else(|| value.get("m_ImageData")).and_then(Value::as_bytes).map(<[u8]>::to_vec).unwrap_or_default();
    if !inline.is_empty() {
        return Ok(Texture { name, width: width as u32, height: height as u32, format, mips: mips.max(1) as u32, data: inline });
    }
    let sd = value.get("m_StreamData").context(tr!("Texture2D：既无内联数据也无流信息", "Texture2D: neither inline pixels nor stream data found"))?;
    let path = sd.get("path").or_else(|| sd.get("m_Path")).and_then(Value::as_str).unwrap_or("");
    let offset = sd.get("offset").or_else(|| sd.get("m_Offset")).and_then(Value::as_i64).unwrap_or(0);
    let size = sd.get("size").or_else(|| sd.get("m_Size")).and_then(Value::as_i64).unwrap_or(0);
    let stream =
        stream.with_context(|| trf!("Texture2D {name}：需要外部流 {path}，但束内没有", "Texture2D {name}: external stream {path} is missing from bundle"))?;
    let s = usize::try_from(offset).context(tr!("纹理流偏移过大", "texture stream offset too large"))?;
    let l = usize::try_from(size).context(tr!("纹理流长度过大", "texture stream length too large"))?;
    let data = stream
        .get(s..s + l)
        .with_context(|| trf!("Texture2D {name}：流偏移 0x{s:X}+{l} 越界", "Texture2D {name}: stream offset 0x{s:X}+{l} out of bounds"))?
        .to_vec();
    Ok(Texture { name, width: width as u32, height: height as u32, format, mips: mips.max(1) as u32, data })
}

/// 纹理格式标签。
#[must_use]
pub fn format_label(format: i32) -> String {
    match format {
        1 => "Alpha8".into(),
        3 => "RGB24".into(),
        4 => "RGBA32".into(),
        5 => "ARGB32".into(),
        12 => "BC3/DXT5".into(),
        10 => "BC1/DXT1".into(),
        25 => "BC7".into(),
        13 => "RGBA4444".into(),
        14 => "BGRA32".into(),
        other => format!("#{other}"),
    }
}

/// 解成 RGBA8（Unity 纹理自下而上，这里顺手翻正）。
pub fn decode_rgba(t: &Texture) -> Result<Vec<u8>> {
    let (w, h) = (t.width as usize, t.height as usize);
    let n = w.checked_mul(h).context(tr!("纹理尺寸溢出", "texture dimensions overflow"))?;
    let mut rgba = vec![0u8; n * 4];
    match t.format {
        4 => {
            let need = n * 4;
            let src = t.data.get(..need).context(tr!("Texture2D：RGBA32 数据不足", "Texture2D: insufficient RGBA32 data"))?;
            rgba.copy_from_slice(src);
        }
        3 => {
            let need = n * 3;
            let src = t.data.get(..need).context(tr!("Texture2D：RGB24 数据不足", "Texture2D: insufficient RGB24 data"))?;
            for (i, px) in src.as_chunks::<3>().0.iter().enumerate() {
                rgba[i * 4] = px[0];
                rgba[i * 4 + 1] = px[1];
                rgba[i * 4 + 2] = px[2];
                rgba[i * 4 + 3] = 255;
            }
        }
        5 => {
            let src = t.data.get(..n * 4).context(tr!("Texture2D：ARGB32 数据不足", "Texture2D: insufficient ARGB32 data"))?;
            for (i, px) in src.as_chunks::<4>().0.iter().enumerate() {
                rgba[i * 4] = px[1];
                rgba[i * 4 + 1] = px[2];
                rgba[i * 4 + 2] = px[3];
                rgba[i * 4 + 3] = px[0];
            }
        }
        1 => {
            let src = t.data.get(..n).context(tr!("Texture2D：Alpha8 数据不足", "Texture2D: insufficient Alpha8 data"))?;
            for (i, a) in src.iter().enumerate() {
                rgba[i * 4 + 3] = *a;
            }
        }
        10 | 12 | 25 => decode_bc(t, &mut rgba)?,
        other => bail!(
            "{}",
            trf!("Texture2D {}：不支持的颜色格式 {other}（{}）", "Texture2D {}: unsupported color format {other} ({})", t.name, format_label(other))
        ),
    }
    flip_vertical(&mut rgba, w, h);
    Ok(rgba)
}

fn decode_bc(t: &Texture, out: &mut [u8]) -> Result<()> {
    let (w, h) = (t.width as usize, t.height as usize);
    let block_bytes = if t.format == 10 { 8 } else { 16 };
    let bw = w.div_ceil(4);
    let bh = h.div_ceil(4);
    let need = bw * bh * block_bytes;
    let src = t.data.get(..need).with_context(|| trf!("Texture2D {}：BC 数据不足（需 {need}）", "Texture2D {}: insufficient BC data (need {need})", t.name))?;
    let mut tile = [0u8; 64];
    for by in 0..bh {
        for bx in 0..bw {
            let off = (by * bw + bx) * block_bytes;
            let block = src.get(off..off + block_bytes).context(tr!("Texture2D：BC 块越界", "Texture2D: BC block out of bounds"))?;
            match t.format {
                10 => bcdec_rs::bc1(block, &mut tile, 4 * 4),
                12 => bcdec_rs::bc3(block, &mut tile, 4 * 4),
                _ => bcdec_rs::bc7(block, &mut tile, 4 * 4),
            }
            for py in 0..4 {
                let y = by * 4 + py;
                if y >= h {
                    break;
                }
                for px in 0..4 {
                    let x = bx * 4 + px;
                    if x >= w {
                        break;
                    }
                    let s = (py * 4 + px) * 4;
                    let d = (y * w + x) * 4;
                    out[d..d + 4].copy_from_slice(&tile[s..s + 4]);
                }
            }
        }
    }
    Ok(())
}

fn flip_vertical(buf: &mut [u8], w: usize, h: usize) {
    let stride = w * 4;
    for y in 0..h / 2 {
        let a = y * stride;
        let b = (h - 1 - y) * stride;
        for x in 0..stride {
            buf.swap(a + x, b + x);
        }
    }
}

// ---------------------------------------------------------------- 游标

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.p.checked_add(n).context(tr!("读取越界", "read out of bounds"))?;
        let s = self.d.get(self.p..end).context(tr!("读取越界", "read out of bounds"))?;
        self.p = end;
        Ok(s)
    }

    fn skip(&mut self, n: usize) -> Result<()> {
        self.take(n).map(|_| ())
    }

    fn u8(&mut self) -> Result<u8> {
        self.take(1).map(|b| b[0])
    }

    fn u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn i16(&mut self) -> Result<i16> {
        self.u16().map(|v| v as i16)
    }

    fn u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self) -> Result<i32> {
        self.u32().map(|v| v as i32)
    }

    fn u64(&mut self) -> Result<u64> {
        let lo = u64::from(self.u32()?);
        let hi = u64::from(self.u32()?);
        Ok(lo | (hi << 32))
    }

    fn i64(&mut self) -> Result<i64> {
        self.u64().map(|v| v as i64)
    }

    fn f32(&mut self) -> Result<f32> {
        self.u32().map(f32::from_bits)
    }

    fn f64(&mut self) -> Result<f64> {
        self.u64().map(f64::from_bits)
    }

    fn be_u16(&mut self) -> Result<u16> {
        let b = self.take(2)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn be_u32(&mut self) -> Result<u32> {
        let b = self.take(4)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn be_i32(&mut self) -> Result<i32> {
        self.be_u32().map(|v| v as i32)
    }

    fn be_i64(&mut self) -> Result<i64> {
        let b = self.take(8)?;
        Ok(i64::from_be_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }

    fn cstr(&mut self) -> Result<String> {
        let rest = self.d.get(self.p..).context(tr!("字符串越界", "string out of bounds"))?;
        let end = rest.iter().position(|&b| b == 0).context(tr!("字符串未终止", "unterminated string"))?;
        let s = String::from_utf8_lossy(&rest[..end]).into_owned();
        self.p += end + 1;
        Ok(s)
    }

    fn aligned_string(&mut self) -> Result<String> {
        let n = self.i32()?;
        if !(0..=10_000_000).contains(&n) {
            bail!("{}", trf!("字符串长度异常 {n}", "invalid string length {n}"));
        }
        let b = self.take(n as usize)?.to_vec();
        self.align4()?;
        Ok(String::from_utf8_lossy(&b).into_owned())
    }

    fn align4(&mut self) -> Result<()> {
        let rem = self.p % 4;
        if rem != 0 {
            self.skip(4 - rem)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_bundle(info: &[u8], data: &[u8], info_u: u32) -> Vec<u8> {
        let mut raw = BUNDLE_MAGIC.to_vec();
        raw.extend_from_slice(&6u32.to_be_bytes());
        raw.extend_from_slice(b"2019.4\0rev\0");
        raw.extend_from_slice(&0i64.to_be_bytes());
        raw.extend_from_slice(&(info.len() as u32).to_be_bytes());
        raw.extend_from_slice(&info_u.to_be_bytes());
        raw.extend_from_slice(&0u32.to_be_bytes());
        raw.extend_from_slice(info);
        raw.extend_from_slice(data);
        raw
    }

    #[test]
    fn rejects_malformed_bundle_sizes() {
        let empty_info = [0u8; 8];
        assert!(Bundle::parse(&minimal_bundle(&empty_info, &[], u32::MAX)).is_err());
        let mut info = Vec::new();
        info.extend_from_slice(&1i32.to_be_bytes());
        info.extend_from_slice(&10u32.to_be_bytes());
        info.extend_from_slice(&1u32.to_be_bytes());
        info.extend_from_slice(&0u16.to_be_bytes());
        info.extend_from_slice(&0i32.to_be_bytes());
        assert!(Bundle::parse(&minimal_bundle(&info, b"x", info.len() as u32)).is_err());
    }

    #[test]
    fn rejects_non_bundle() {
        assert!(Bundle::parse(b"PAC VER-1.00").is_err());
    }

    #[test]
    fn reads_scalar_value() {
        let node = TypeNode { type_name: "int".into(), name: "m_Width".into(), meta: 0, children: Vec::new() };
        let v = read_object(&node, &16i32.to_le_bytes()).unwrap();
        assert_eq!(v.as_i64(), Some(16));
    }

    #[test]
    fn reads_struct_with_string() {
        let root = TypeNode {
            type_name: "Texture2D".into(),
            name: "base".into(),
            meta: 0,
            children: vec![TypeNode { type_name: "string".into(), name: "m_Name".into(), meta: 0x4000, children: vec![] }],
        };
        let mut data = 3i32.to_le_bytes().to_vec();
        data.extend_from_slice(b"abc\0\0\0\0\0");
        let v = read_object(&root, &data).unwrap();
        assert_eq!(v.get("m_Name").and_then(Value::as_str), Some("abc"));
    }

    #[test]
    fn format_labels() {
        assert_eq!(format_label(25), "BC7");
        assert_eq!(format_label(999), "#999");
    }

    #[test]
    fn bc1_and_bc3_decode_all_four_pixel_rows() {
        // Red and blue endpoints; each compressed row selects one palette colour.
        let colour = [0x00, 0xF8, 0x1F, 0x00, 0x00, 0x55, 0xAA, 0xFF];
        for format in [10, 12] {
            let mut data = if format == 12 { vec![0xFF, 0, 0, 0, 0, 0, 0, 0] } else { Vec::new() };
            data.extend_from_slice(&colour);
            let tex = Texture { name: "rows".into(), width: 4, height: 4, format, mips: 1, data };
            let rgba = decode_rgba(&tex).unwrap();
            assert_eq!(rgba.len(), 64);
            assert!(rgba.as_chunks::<4>().0.iter().all(|pixel| pixel[3] == 255));
            assert_eq!(&rgba[0..4], &[85, 0, 170, 255]);
            assert_eq!(&rgba[16..20], &[170, 0, 85, 255]);
            assert_eq!(&rgba[32..36], &[0, 0, 255, 255]);
            assert_eq!(&rgba[48..52], &[255, 0, 0, 255]);
        }
    }
}

#[cfg(test)]
mod unity_lzma_tests {
    #[test]
    fn unity_properties_without_size_header_decode_and_validate() {
        let data = b"UnityFS block with repeated repeated repeated bytes";
        let mut encoded = Vec::new();
        lzma_rs::lzma_compress(&mut std::io::Cursor::new(data), &mut encoded).unwrap();
        encoded.drain(5..13);
        assert_eq!(super::lzma_block(&encoded, data.len()).unwrap(), data);
        assert_eq!(super::lzma_prefix(&encoded, data.len(), 9).unwrap(), &data[..9]);
        assert!(super::lzma_block(&encoded[..4], data.len()).is_err());
        assert!(super::lzma_block(&encoded, 257 * 1024 * 1024).is_err());
    }
}

#[cfg(test)]
mod tricolour_schema_tests {
    #[test]
    fn exact_version_schema_is_auditable_and_limited_to_verified_classes() -> anyhow::Result<()> {
        let types: Vec<super::SerType> = serde_json::from_str(include_str!("../data/unity_2019_4_33f1.json"))?;
        let classes: Vec<_> = types.iter().map(|t| t.class_id).collect();
        assert_eq!(classes, [28, 83, 213, 687078895]);
        for class in classes {
            assert!(super::fallback_tree("2019.4.33f1", class).is_some());
            assert!(super::fallback_tree("2019.4.34f1", class).is_none());
        }
        assert!(super::fallback_tree("2019.4.33f1", 114).is_none());
        Ok(())
    }
}
