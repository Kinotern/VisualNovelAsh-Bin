//! 存档与系统数据（游戏目录 Save / Save_chs 里的 `*.ini` / `*.dat`）。
//!
//! 这些 `.ini` 其实是二进制：小端整数、以 NUL 结尾的字符串、`u32 个数 + 元素` 的数组，
//! 没有文件头，布局由游戏（Start.exe 的编译配置）和它的 params.dat 决定。
//! env / global / secret / unread 写入时不截断旧文件，末尾可能残留旧字节，这里一律原样保留。
//!
//! 导出的 TOML 都有 `[file] kind = "…"`，写回时按它识别种类。

pub mod data;
pub mod env;
pub mod finfo;
pub mod global;
pub mod secret;
pub mod unread;

use anyhow::{Context, Result, bail};

use crate::io::Reader;
use crate::text::{self, Codepage};

/// params 密钥第 `index` 字节：越界取模，0 当作 0xFF（Start.exe 47CB00）。
pub fn key_byte(key: &[u8], index: usize) -> u8 {
    match key[index % key.len()] {
        0 => 0xFF,
        b => b,
    }
}

/// TOML 字符串 / 键的引号写法。
pub fn quote(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

pub use crate::io::hex;

/// 以 NUL 结尾的字符串（返回不含 NUL 的原始字节）。
pub fn cstr(r: &mut Reader<'_>) -> Result<Vec<u8>> {
    let rest = r.rest();
    let Some(n) = rest.iter().position(|&b| b == 0) else {
        let at = r.pos();
        bail!("{}", trf!("0x{at:X} 处的字符串没有结尾", "string at 0x{at:X} has no terminator"))
    };
    let s = rest[..n].to_vec();
    r.take(n + 1)?;
    Ok(s)
}

pub fn u64(r: &mut Reader<'_>) -> Result<u64> {
    let b = r.take(8)?;
    Ok(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
}

/// 存档里的字符串（exe 当时的代码页：原版 cp932，汉化版 gbk）→ 可读文本，不能表示的字节写成转义。
pub fn show(bytes: &[u8], cp: Codepage) -> String {
    text::decode(bytes, cp)
}

/// 读 TOML 的辅助：按 “节.键” 取值，缺了就报出完整位置。
pub struct Doc {
    pub root: toml::Table,
}

impl Doc {
    pub fn parse(text: &str) -> Result<Self> {
        Ok(Self { root: text.parse().context(tr!("TOML 格式不对", "invalid TOML"))? })
    }

    pub fn value(&self, section: &str, key: &str) -> Result<&toml::Value> {
        let table = if section.is_empty() {
            &self.root
        } else {
            self.root.get(section).and_then(|v| v.as_table()).with_context(|| trf!("缺少 [{section}]", "missing [{section}]"))?
        };
        table.get(key).with_context(|| trf!("缺少 [{section}] {key}", "missing [{section}] {key}"))
    }

    pub fn int(&self, section: &str, key: &str) -> Result<i64> {
        int(self.value(section, key)?, &format!("[{section}] {key}"))
    }

    pub fn string(&self, section: &str, key: &str) -> Result<&str> {
        self.value(section, key)?.as_str().with_context(|| trf!("[{section}] {key} 应为字符串", "[{section}] {key} should be a string"))
    }

    /// `[file]` 里可有可无的字符串；写了但不是字符串报错。
    pub fn opt_string(&self, key: &str) -> Result<Option<&str>> {
        let file = self.root.get("file").and_then(|v| v.as_table()).context(tr!("缺少 [file]", "missing [file]"))?;
        file.get(key).map(|v| v.as_str().with_context(|| trf!("[file] {key} 应为字符串", "[file] {key} should be a string"))).transpose()
    }

    /// `[file]` 里的十六进制字节（没有就是空的：正常文件没有这些多余的字节，导出时不写）。
    pub fn hex(&self, key: &str) -> Result<Vec<u8>> {
        match self.opt_string(key)? {
            Some(h) => crate::io::unhex(h).with_context(|| trf!("[file] {key} 不是十六进制", "[file] {key} is not hexadecimal")),
            None => Ok(Vec::new()),
        }
    }

    /// `[file] tail`：文件末尾多出的字节。
    pub fn tail(&self) -> Result<Vec<u8>> {
        self.hex("tail")
    }

    /// `[file]` 里记的编码（没有时为 None，写了但认不出报错）。
    pub fn opt_encoding(&self, key: &str) -> Result<Option<Codepage>> {
        self.opt_string(key)?.map(Codepage::parse).transpose()
    }

    /// `[file]` 里记的编码（导出时写的；缺了报错，也可以用 save import --encoding 指定）。
    pub fn encoding(&self, key: &str) -> Result<Codepage> {
        match self.opt_encoding(key)? {
            Some(e) => Ok(e),
            None => bail!("{}", trf!("缺少 [file] {key}（用 --encoding 指定写入编码）", "missing [file] {key} (give the output encoding with --encoding)")),
        }
    }

    /// 检查顶层没有不在 `allowed` 里的节或键。
    pub fn check_sections(&self, allowed: &[&str]) -> Result<()> {
        for k in self.root.keys() {
            if !allowed.contains(&k.as_str()) {
                bail!("{}", trf!("未知的节或键 [{k}]", "unknown section or key [{k}]"));
            }
        }
        Ok(())
    }

    /// 检查 `[section]`（如果存在）里没有不在 `allowed` 里的键。
    pub fn check_keys(&self, section: &str, allowed: &[&str]) -> Result<()> {
        let Some(v) = self.root.get(section) else { return Ok(()) };
        let t = v.as_table().with_context(|| trf!("[{section}] 应为表", "[{section}] should be a table"))?;
        check_table_keys(t, allowed, &format!("[{section}]"))
    }
}

/// 检查表里没有不在 `allowed` 里的键。
pub fn check_table_keys(table: &toml::Table, allowed: &[&str], at: &str) -> Result<()> {
    for k in table.keys() {
        if !allowed.contains(&k.as_str()) {
            bail!("{}", trf!("{at} 包含未知键 {k}", "{at} has unknown key {k}"));
        }
    }
    Ok(())
}

/// 把 TOML 字符串按 `to` 编码；跨编码（`from != Some(to)`）时先经 [`text::recode`] 转码。
/// `cstr` 为 true 时拒绝内嵌 NUL 字节（0x00）。
pub fn encode_str(s: &str, from: Option<Codepage>, to: Codepage, cstr: bool, at: &str) -> Result<Vec<u8>> {
    let recoded;
    let text = match from {
        Some(f) if f != to => {
            recoded = text::recode(s, f, to).with_context(|| at.to_owned())?;
            recoded.as_str()
        }
        _ => s,
    };
    let bytes = text::encode(text, to).with_context(|| {
        let c = to.name();
        trf!("{at} 无法用 {c} 表示", "{at} cannot be represented in {c}")
    })?;
    if cstr && bytes.contains(&0) {
        bail!(
            "{}",
            trf!(
                "{at} 含有 NUL 字节（0x00），不能写进以 NUL 结尾的字符串",
                "{at} contains a NUL byte (0x00) and cannot be written into a NUL-terminated string"
            )
        );
    }
    Ok(bytes)
}

/// TOML 整数（含 0x 写法，toml 已解析成整数）。
pub fn int(v: &toml::Value, at: &str) -> Result<i64> {
    v.as_integer().with_context(|| trf!("{at} 应为整数，实际是 {v}", "{at} should be an integer, got {v}"))
}

pub fn ranged<T: TryFrom<i64>>(v: i64, at: &str) -> Result<T> {
    T::try_from(v).map_err(|_| anyhow::anyhow!("{}", trf!("{at} = {v} 超出范围", "{at} = {v} is out of range")))
}

/// Unix 秒 → “2024-08-30 13:45:00 UTC”。
pub fn utc(secs: i64) -> String {
    format!("{} UTC", vnab_kit::preview::utc_datetime(secs))
}

/// `[file]` 节里通用的尾部行。
pub fn tail_line(tail: &[u8]) -> String {
    if tail.is_empty() {
        String::new()
    } else {
        let note = tr!("文件末尾残留的旧字节（游戏不读），原样保留", "leftover old bytes at the end of the file (not read by the game), kept as is");
        format!("tail = {}  # {note}\n", quote(&hex(tail)))
    }
}

/// 写进 TOML 注释的文字：去掉控制字符（注释里不允许）。
pub fn comment(s: &str) -> String {
    s.chars().map(|c| if c.is_control() && c != '\t' { ' ' } else { c }).collect()
}

/// TOML 键：只含字母数字、`_`、`-` 时不加引号。
pub fn key(s: &str) -> String {
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') { s.to_owned() } else { quote(s) }
}

#[cfg(test)]
mod tests {
    use crate::text::Codepage;

    #[test]
    fn encode_str_recodes_and_rejects_nul() {
        // 跨编码：CP932 重码 {\xFA40}（ⅰ）转成 UTF-8。
        assert_eq!(super::encode_str("{\\xFA40}", Some(Codepage::Cp932), Codepage::Utf8, true, "t").unwrap(), "ⅰ".as_bytes());
        // 跨编码遇到非法字节报错，同编码还原原字节。
        assert!(super::encode_str("{\\x81}", Some(Codepage::Cp932), Codepage::Gbk, true, "t").is_err());
        assert_eq!(super::encode_str("{\\x81}", Some(Codepage::Cp932), Codepage::Cp932, true, "t").unwrap(), b"\x81");
        // C 字符串拒绝内嵌 NUL。
        assert!(super::encode_str("a\0b", None, Codepage::Utf8, true, "t").is_err());
        assert!(super::encode_str("a{\\x00}b", None, Codepage::Cp932, true, "t").is_err());
        assert_eq!(super::encode_str("a\0b", None, Codepage::Utf8, false, "t").unwrap(), b"a\0b");
    }

    #[test]
    fn utc() {
        assert_eq!(super::utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(super::utc(1_725_025_500), "2024-08-30 13:45:00 UTC");
    }
}
