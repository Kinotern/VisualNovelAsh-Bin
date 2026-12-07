//! 哈希命名、name-only XOR、资源清单 —— 与安卓版
//! `Downloader/Crypto/HashUtility.cs`、`ResourceCryptoUtility.cs` 完全一致。

use base64::{Engine as _, engine::general_purpose::STANDARD};
use md5::{Digest as _, Md5};
use sha2::Sha512;
use std::path::{Path, PathBuf};

pub const SALT_RESOURCE: &str = "daee";
pub const DIR_FILES: &str = "kfOi"; // Hash4("Files")
pub const DIR_BUNDLES: &str = "YU-L"; // Hash4("AssetBundles")

pub const CATALOG_FILE: &str = "file_catalog.json";
pub const CATALOG_BUNDLE: &str = "assetbundle_catalog.json";

/// 解密成功的判据（顺序即优先级）
pub const MAGICS: &[&[u8]] =
    &[b"UnityFS", b"DDS ", b"@UTF", b"AFS2", b"CRID", b"SQLite format 3", b"\x89PNG", b"OggS", b"RIFF", b"\x1f\x8b", b"PK\x03\x04", b"version https://"];

/// Base64url(MD5(key+salt)).rstrip('=')，22 字符
pub fn hash_name(key: &str, salt: &str) -> String {
    let mut h = Md5::new();
    h.update(key.as_bytes());
    h.update(salt.as_bytes());
    let d = h.finalize();
    STANDARD.encode(d).trim_end_matches('=').replace('+', "-").replace('/', "_")
}

/// 目录名：哈希前 4 字符
pub fn hash_dir(key: &str) -> String {
    hash_name(key, "").chars().take(4).collect()
}

/// key = SHA512(name) ‖ SHA512(SHA512(name))，128 字节
pub fn key128(name: &str) -> [u8; 128] {
    let h1 = Sha512::digest(name.as_bytes());
    let h2 = Sha512::digest(h1);
    let mut key = [0u8; 128];
    key[..64].copy_from_slice(&h1);
    key[64..].copy_from_slice(&h2);
    key
}

/// 按绝对偏移循环 XOR
pub fn xor_in_place(buf: &mut [u8], name: &str) {
    let key = key128(name);
    for (i, b) in buf.iter_mut().enumerate() {
        *b ^= key[i % 128];
    }
}

pub fn magic_of(head: &[u8]) -> Option<&'static str> {
    for m in MAGICS {
        if head.len() >= m.len() && &head[..m.len()] == *m {
            return Some(match *m {
                b"UnityFS" => "UnityFS",
                b"DDS " => "DDS",
                b"@UTF" => "@UTF",
                b"AFS2" => "AFS2",
                b"CRID" => "CRID",
                b"SQLite format 3" => "SQLite",
                b"\x89PNG" => "PNG",
                b"OggS" => "OggS",
                b"RIFF" => "RIFF",
                b"\x1f\x8b" => "GZip",
                b"PK\x03\x04" => "ZIP",
                _ => "LFS指针",
            });
        }
    }
    None
}

/// 原始逻辑名 → 磁盘路径
pub fn local_path(res_dir: &Path, name: &str, is_bundle: bool) -> PathBuf {
    let mut p = res_dir.join(if is_bundle { DIR_BUNDLES } else { DIR_FILES });
    for seg in name.split('/') {
        p.push(hash_name(seg, SALT_RESOURCE));
    }
    p
}

/// 严格解析 catalog 的 list；保留 JSON 转义后的真实名字。
fn parse_names(text: &str) -> Result<Vec<String>, String> {
    #[derive(serde::Deserialize)]
    struct Catalog {
        list: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        name: String,
    }
    let parsed: Catalog = serde_json::from_str(text).map_err(|e| format!("catalog JSON 无效: {e}"))?;
    if parsed.list.is_empty() {
        return Err("catalog 里没解析出任何 name".into());
    }
    Ok(parsed.list.into_iter().map(|e| e.name).collect())
}

/// 读取并解密 catalog（它自己也用 name-only XOR）
pub fn load_catalog(res_dir: &Path, name: &str) -> Result<Vec<String>, String> {
    let p = res_dir.join(hash_name(name, SALT_RESOURCE));
    let raw = std::fs::read(&p).map_err(|e| format!("读不到 {}: {e}", p.display()))?;
    let text = if raw.starts_with(b"{\"list\"") {
        String::from_utf8(raw).map_err(|e| format!("catalog UTF-8 无效: {e}"))?
    } else {
        let mut buf = raw;
        xor_in_place(&mut buf, name);
        if !buf.starts_with(b"{\"list\"") {
            return Err(format!("{} 解密后不是预期 JSON", p.display()));
        }
        String::from_utf8(buf).map_err(|e| format!("catalog UTF-8 无效: {e}"))?
    };
    parse_names(&text)
}

pub fn ext_of(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    match base.rsplit_once('.') {
        Some((_, e)) => format!(".{}", e.to_ascii_lowercase()),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn constants_match_report() {
        assert_eq!(hash_dir("Files"), "kfOi");
        assert_eq!(hash_dir("AssetBundles"), "YU-L");
        assert_eq!(hash_name("PC", "daee"), "8po0lNMWtoX66bvd8ViBOw");
        assert_eq!(hash_name("file_catalog.json", "daee"), "28YjPqJGMh_8hRM42ELzOw");
        assert_eq!(hash_name("assetbundle_catalog.json", "daee"), "E69yZWch_9xdcdvshi3Gdw");
        assert_eq!(key128("x").len(), 128);
    }
}
