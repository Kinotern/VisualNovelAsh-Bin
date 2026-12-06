//! 封包索引磁盘缓存与文件修改戳。
//!
//! 磁盘读写、原子替换、源路径信封与容量淘汰全部委托给 `vnab_core::cache`（作用域 `engine/params/index`）。
//! 只存放可随时重算的 LINK 封包成员表；按显式格式版本号与源封包路径、大小、修改时间核对，不一致即重算。

use std::path::Path;

use vnab_core::cache::{Scope, Stamp, kind};

use crate::link::{Archive, Entry, Timestamp};

const SCOPE: Scope<'static> = Scope::engine("params", kind::INDEX);
const ARC_MAGIC: &[u8] = b"VNAB_PRMARC1\0\0\0\0";

/// 显式缓存格式版本号：只有缓存结构或解析逻辑变更时手动递增，避免 DLL 重编导致有效缓存全部失效。
pub const FORMAT_VERSION: u32 = 2;

/// 文件的大小和修改时间（纳秒），供进程内缓存判断源文件是否变动。
pub fn stamp(path: &Path) -> Option<(u64, u64)> {
    let m = std::fs::metadata(path).ok()?;
    let t = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some((m.len(), u64::try_from(t.as_nanos()).unwrap_or(u64::MAX)))
}

fn arc_key(path: &Path) -> Option<String> {
    let mut s = Stamp::for_scope(SCOPE, FORMAT_VERSION);
    s.str("link-arc");
    if !s.file(path) {
        return None;
    }
    Some(s.finish_hex())
}

/// 读取 LINK 封包完整成员表缓存；文件变更、校验失败或任意条目超出 `map_len` 时返回 `None`。
pub fn load_archive(path: &Path, map_len: usize) -> Option<Archive> {
    let key = arc_key(path)?;
    let raw = vnab_core::cache::read_bytes(SCOPE, &key, ARC_MAGIC)?;
    decode_archive(&raw, map_len)
}

/// 写入 LINK 封包完整成员表缓存并绑定源封包路径（便于对应游戏删除时自动回收）。失败静默忽略。
pub fn store_archive(path: &Path, arc: &Archive) {
    let Some(key) = arc_key(path) else { return };
    let encoded = encode_archive(arc);
    let _ = vnab_core::cache::write_bytes_for(SCOPE, &key, ARC_MAGIC, &encoded, path);
}

fn encode_archive(arc: &Archive) -> Vec<u8> {
    let mut o = Out::default();
    o.u8(arc.version);
    o.u64(u64::from(arc.flags));
    o.bytes(&arc.name_raw);
    o.bytes(&arc.trailing);
    o.u64(arc.truncated.map_or(u64::MAX, |t| t as u64));
    o.u64(arc.entries.len() as u64);
    for e in &arc.entries {
        o.str(&e.name);
        o.bytes(&e.name_raw);
        o.u8(e.reserved[0]);
        o.u8(e.reserved[1]);
        o.u64(u64::from(e.flags));
        o.u64(u64::from(e.time.year));
        o.u8(e.time.month);
        o.u8(e.time.day);
        o.u8(e.time.hour);
        o.u8(e.time.minute);
        o.u8(e.time.second);
        o.u64(e.offset as u64);
        o.u64(e.len as u64);
    }
    o.0
}

fn decode_archive(raw: &[u8], map_len: usize) -> Option<Archive> {
    let mut i = In(raw);
    let version = i.u8()?;
    let flags = u16::try_from(i.u64()?).ok()?;
    let name_raw = i.bytes()?.to_vec();
    let trailing = i.bytes()?.to_vec();
    let trunc = i.u64()?;
    let truncated = if trunc == u64::MAX { None } else { Some(usize::try_from(trunc).ok()?) };
    let count = usize::try_from(i.u64()?).ok()?;
    let mut entries = Vec::with_capacity(count.min(1 << 20));
    for _ in 0..count {
        let name = i.str()?.to_owned();
        let ename_raw = i.bytes()?.to_vec();
        let reserved = [i.u8()?, i.u8()?];
        let eflags = u16::try_from(i.u64()?).ok()?;
        let time = Timestamp { year: u16::try_from(i.u64()?).ok()?, month: i.u8()?, day: i.u8()?, hour: i.u8()?, minute: i.u8()?, second: i.u8()? };
        let offset = usize::try_from(i.u64()?).ok()?;
        let len = usize::try_from(i.u64()?).ok()?;
        if offset.checked_add(len).is_none_or(|end| end > map_len) {
            return None;
        }
        entries.push(Entry { name, name_raw: ename_raw, reserved, flags: eflags, time, offset, len });
    }
    i.0.is_empty().then_some(Archive { version, flags, name_raw, entries, trailing, truncated })
}

#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u64(&mut self, v: u64) {
        self.0.extend(v.to_le_bytes());
    }
    fn bytes(&mut self, b: &[u8]) {
        self.u64(b.len() as u64);
        self.0.extend(b);
    }
    fn str(&mut self, s: &str) {
        self.bytes(s.as_bytes());
    }
}

struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn u8(&mut self) -> Option<u8> {
        let (&v, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(v)
    }
    fn u64(&mut self) -> Option<u64> {
        let (head, rest) = self.0.split_first_chunk::<8>()?;
        self.0 = rest;
        Some(u64::from_le_bytes(*head))
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = usize::try_from(self.u64()?).ok()?;
        if n > self.0.len() {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }
    fn str(&mut self) -> Option<&'a str> {
        std::str::from_utf8(self.bytes()?).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn archive_codec_roundtrip_and_bounds() {
        let arc = Archive {
            version: 6,
            flags: 3,
            name_raw: b"LINK6".to_vec(),
            entries: vec![Entry {
                name: "cg01.bmp".into(),
                name_raw: b"cg01.bmp".to_vec(),
                reserved: [1, 2],
                flags: 4,
                time: Timestamp { year: 2025, month: 5, day: 6, hour: 7, minute: 8, second: 9 },
                offset: 32,
                len: 64,
            }],
            trailing: vec![0xAA, 0xBB],
            truncated: Some(128),
        };
        let buf = encode_archive(&arc);
        let decoded = decode_archive(&buf, 256).unwrap();
        assert_eq!(decoded.version, 6);
        assert_eq!(decoded.flags, 3);
        assert_eq!(decoded.name_raw, b"LINK6");
        assert_eq!(decoded.trailing, vec![0xAA, 0xBB]);
        assert_eq!(decoded.truncated, Some(128));
        assert_eq!(decoded.entries.len(), 1);
        assert_eq!(decoded.entries[0].name, "cg01.bmp");
        assert_eq!(decoded.entries[0].reserved, [1, 2]);
        assert_eq!(decoded.entries[0].offset, 32);
        assert_eq!(decoded.entries[0].len, 64);
        assert!(decode_archive(&buf, 95).is_none());
    }
}
