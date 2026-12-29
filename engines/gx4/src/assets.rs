//! Unity `resources.assets` 中无类型树的 Texture2D 索引。
//! 文件和 `.resS` 只映射内存，预览时才读取并解码选中的贴图。

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;

use anyhow::{Context, Result, bail};
use memmap2::Mmap;
use vnab_core::browse::Frame;

use crate::unity::{self, ObjectInfo, Serialized, Texture};

pub struct Assets {
    data: Mmap,
    stream: Mmap,
    serialized: Serialized,
    textures: HashMap<String, ObjectInfo>,
}

fn u32_at(data: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(data.get(at..at.checked_add(4)?)?.try_into().ok()?))
}

fn u64_at(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(data.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

fn name_and_fields(bytes: &[u8]) -> Option<(&str, usize)> {
    let len = u32_at(bytes, 0)? as usize;
    let name = std::str::from_utf8(bytes.get(4..4usize.checked_add(len)?)?).ok()?;
    let at = 4usize.checked_add(len)?.checked_add(3)? & !3;
    bytes.get(at..at.checked_add(100)?)?;
    Some((name, at))
}

fn image_key(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or(name).trim_end_matches(".png").to_ascii_lowercase()
}

impl Assets {
    pub fn open(root: &Path) -> Result<Self> {
        let base = root.join("Aonatsu_Line_Data");
        let path = base.join("resources.assets");
        let stream_path = base.join("resources.assets.resS");
        // SAFETY: only read through the mappings, and the files remain open in the OS mapping.
        let data = unsafe { Mmap::map(&File::open(&path).with_context(|| path.display().to_string())?)? };
        // SAFETY: only read through the mapping.
        let stream = unsafe { Mmap::map(&File::open(&stream_path).with_context(|| stream_path.display().to_string())?)? };
        let serialized = Serialized::parse(&data)?;
        let mut textures = HashMap::new();
        for o in &serialized.objects {
            if !serialized.type_of(o).is_some_and(|t| t.class_id == unity::class_id::TEXTURE2D) {
                continue;
            }
            if let Ok(bytes) = serialized.object_bytes(&data, o)
                && let Some((name, _)) = name_and_fields(bytes)
            {
                textures.insert(image_key(name), *o);
            }
        }
        Ok(Self { data, stream, serialized, textures })
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.textures.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.textures.is_empty()
    }

    #[must_use]
    pub fn has(&self, name: &str) -> bool {
        self.textures.contains_key(&image_key(name))
    }

    pub fn frame(&self, name: &str) -> Result<Frame> {
        let o = self.textures.get(&image_key(name)).with_context(|| trf!("resources.assets 无贴图 {name}", "texture {name} not found in resources.assets"))?;
        let bytes = self.serialized.object_bytes(&self.data, o)?;
        let (actual_name, at) = name_and_fields(bytes).context(tr!("Texture2D 名字或头损坏", "Texture2D name or header is corrupt"))?;
        let width = u32_at(bytes, at + 8).context(tr!("Texture2D 缺宽度", "Texture2D width missing"))?;
        let height = u32_at(bytes, at + 12).context(tr!("Texture2D 缺高度", "Texture2D height missing"))?;
        let complete = u32_at(bytes, at + 16).context(tr!("Texture2D 缺像素长度", "Texture2D pixel length missing"))? as usize;
        let format = u32_at(bytes, at + 24).context(tr!("Texture2D 缺格式", "Texture2D format missing"))? as i32;
        let offset = u64_at(bytes, at + 88).context(tr!("Texture2D 缺流偏移", "Texture2D stream offset missing"))?;
        let stream_size = u32_at(bytes, at + 96).context(tr!("Texture2D 缺流长度", "Texture2D stream length missing"))? as usize;
        if width == 0 || height == 0 || width > 16384 || height > 16384 || complete == 0 {
            bail!("{}", trf!("Texture2D {actual_name} 尺寸或像素长度无效", "Texture2D {actual_name} has invalid dimensions or pixel length"));
        }
        let pixels = if stream_size != 0 {
            let start = usize::try_from(offset).context(tr!("Texture2D 流偏移过大", "Texture2D stream offset too large"))?;
            self.stream
                .get(start..start.checked_add(stream_size).context(tr!("Texture2D 流长度溢出", "Texture2D stream length overflow"))?)
                .with_context(|| trf!("Texture2D {actual_name} 流数据越界", "Texture2D {actual_name} stream data out of bounds"))?
        } else {
            let start = bytes.len().checked_sub(complete).context(tr!("Texture2D 内联像素长度越界", "Texture2D inline pixel length out of bounds"))?;
            bytes.get(start..).context(tr!("Texture2D 内联像素越界", "Texture2D inline pixels out of bounds"))?
        };
        let texture = Texture { name: actual_name.to_owned(), width, height, format, mips: 1, data: pixels.to_vec() };
        Ok(Frame { width, height, channels: 4, pixels: unity::decode_rgba(&texture)?, delay_ms: 0 })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_strips_png_extension() {
        assert_eq!(image_key("ui/Backlog.png"), "backlog");
    }
}
