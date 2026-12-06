//! `EAGLS.INI`：引擎用 Win32 的 `GetPrivateProfileStringA` / `GetPrivateProfileIntA` 读它（各代 exe 的初始化函数，
//! 如 `0x4010C0` / `0x4011D0` 两个包装），这里照这两个函数的规则读：
//!
//! - 节名、键名不分大小写，同名的取第一个；`;` 开头的行是注释（行中间的 `;` 不是注释，字符串值会带着它）；
//! - 字符串值去掉两端空白，整个被一对引号括起来时去掉引号；
//! - 整数值取开头的十进制数字（`800 ; 注释` 是 800），没有数字是 0；
//! - 没有这个键时用引擎代码里写的默认值（见各常量）。
//!
//! 文件是引擎的 ANSI 代码页（cp932）。读不了（不存在以外的错误）就报错；没有这个文件时引擎全用默认值，这里也一样。

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use crate::text::{self, Codepage};

/// 引擎读的配置文件名。
pub const FILE: &str = "EAGLS.INI";

/// 引擎读这些键时代码里写的默认值（`0x41F7D0` 一带：`ScreenXsize` 640、`ScreenYsize` 480；
/// 0x41E... 的 `SystemState`：类名 `SCPACK` / `CGPACK` / `WAVEPACK`，目录 `Script\` / `CG\` / `WAVE\`）。
pub const DEFAULT_SCREEN: (u32, u32) = (640, 480);

/// 读进来的设置：节（小写）→ [(键, 值)]，保持文件里的顺序；同时保留原始字节以便按游戏的实际编码重新解码（如汉化版的 `WindowTitle`）。
#[derive(Debug, Clone, Default)]
pub struct Ini {
    sections: Vec<(String, Vec<(String, String)>)>,
    raw: Vec<u8>,
}

impl Ini {
    /// 读游戏目录里的 `EAGLS.INI`（文件名不分大小写）；没有这个文件是空的设置（引擎全用默认值）。
    pub fn load(root: &Path) -> Result<Self> {
        Self::load_with(root, Codepage::Cp932)
    }

    /// 按指定编码读游戏目录里的 `EAGLS.INI`。
    pub fn load_with(root: &Path, cp: Codepage) -> Result<Self> {
        let rd = std::fs::read_dir(root).with_context(|| trf!("无法读取目录 {}", "cannot read the folder {}", root.display()))?;
        let mut path = None;
        for e in rd {
            let e = e.with_context(|| root.display().to_string())?;
            if e.file_name().to_string_lossy().eq_ignore_ascii_case(FILE) {
                path = Some(e.path());
            }
        }
        let Some(path) = path else { return Ok(Self::default()) };
        let bytes = std::fs::read(&path).with_context(|| trf!("无法读取 {}", "cannot read {}", path.display()))?;
        let mut ini = Self::parse(&text::decode(&bytes, cp));
        ini.raw = bytes;
        Ok(ini)
    }

    /// 用游戏编码重新解码原始 `EAGLS.INI`（从内存文本解析的无原始字节时原样返回）。
    pub fn with_codepage(&self, cp: Codepage) -> Self {
        if self.raw.is_empty() {
            return self.clone();
        }
        let mut ini = Self::parse(&text::decode(&self.raw, cp));
        ini.raw = self.raw.clone();
        ini
    }

    /// 按游戏编码读取 `[WindowState] WindowTitle`。
    pub fn window_title(&self, cp: Codepage) -> String {
        self.with_codepage(cp).string("WindowState", "WindowTitle", "")
    }

    pub fn parse(t: &str) -> Self {
        let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
        for line in t.lines() {
            let l = line.trim();
            if l.is_empty() || l.starts_with(';') {
                continue;
            }
            if let Some(name) = l.strip_prefix('[').and_then(|s| s.split_once(']')).map(|(s, _)| s.trim()) {
                sections.push((name.to_owned(), Vec::new()));
            } else if let Some((k, v)) = l.split_once('=')
                && let Some((_, list)) = sections.last_mut()
            {
                list.push((k.trim().to_owned(), v.trim().to_owned()));
            }
        }
        Self { sections, raw: Vec::new() }
    }

    /// 原样的值（已去两端空白、引号）。
    pub fn get(&self, section: &str, key: &str) -> Option<String> {
        let (_, list) = self.sections.iter().find(|(s, _)| s.eq_ignore_ascii_case(section))?;
        let v = &list.iter().find(|(k, _)| k.eq_ignore_ascii_case(key))?.1;
        let unquoted = v.strip_prefix('"').and_then(|s| s.strip_suffix('"')).or_else(|| v.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')));
        Some(unquoted.unwrap_or(v).to_owned())
    }

    /// 字符串值；没有就是 `default`。
    pub fn string(&self, section: &str, key: &str, default: &str) -> String {
        self.get(section, key).unwrap_or_else(|| default.to_owned())
    }

    /// 整数值（`GetPrivateProfileIntA`：开头的十进制数字，可带负号）；没有这个键是 `default`。
    pub fn int(&self, section: &str, key: &str, default: i64) -> i64 {
        let Some(v) = self.get(section, key) else { return default };
        let (neg, digits) = v.strip_prefix('-').map_or((false, v.as_str()), |d| (true, d));
        let n: String = digits.chars().take_while(char::is_ascii_digit).collect();
        let n: i64 = n.parse().unwrap_or(0);
        if neg { -n } else { n }
    }

    /// 画面大小（`[WindowState] ScreenXsize` / `ScreenYsize`）。值不是正数时报错（引擎会建出空画面）。
    pub fn screen(&self) -> Result<(u32, u32)> {
        let get = |key: &str, d: u32| -> Result<u32> {
            let v = self.int("WindowState", key, i64::from(d));
            u32::try_from(v).ok().filter(|v| *v > 0).with_context(|| trf!("{FILE} 的 {key} = {v} 不是画面大小", "{key} = {v} in {FILE} is not a screen size"))
        };
        Ok((get("ScreenXsize", DEFAULT_SCREEN.0)?, get("ScreenYsize", DEFAULT_SCREEN.1)?))
    }

    /// 原样的设置树（移植包的 `ext/eagls/ini.toml`）。
    pub fn tree(&self) -> BTreeMap<String, BTreeMap<String, String>> {
        let mut out: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
        for (s, list) in &self.sections {
            let t = out.entry(s.clone()).or_default();
            for (k, v) in list {
                t.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        out
    }
}

/// 引擎的三类封包（`[SystemState]` 的类名 + 硬盘上的目录）：脚本、图片、声音。引擎只按这三个路径打开封包
/// （逆向笔记 A9：`目录 + 类名 + ".idx"`），所以一个封包是哪一类由这里定，不看内容。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Script,
    Cg,
    Wave,
}

impl Category {
    pub const ALL: [Category; 3] = [Category::Script, Category::Cg, Category::Wave];

    /// (目录键, 默认目录, 类名键, 默认类名)。
    fn keys(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Category::Script => ("HD_ScriptFolderName", "Script\\", "ScriptClassName", "SCPACK"),
            Category::Cg => ("HD_CGFolderName", "CG\\", "CGClassName", "CGPACK"),
            Category::Wave => ("HD_WaveFolderName", "WAVE\\", "WaveClassName", "WAVEPACK"),
        }
    }

    /// 这一类的封包 `.idx` 相对游戏目录的路径（`/` 分隔）和散文件目录。
    pub fn paths(self, ini: &Ini) -> (String, String) {
        let (dk, dd, ck, cd) = self.keys();
        let dir = ini.string("SystemState", dk, dd).replace('\\', "/");
        let dir = dir.trim_matches('/').to_owned();
        let class = ini.string("SystemState", ck, cd);
        let idx = if dir.is_empty() { format!("{class}.idx") } else { format!("{dir}/{class}.idx") };
        (idx, dir)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_rules() {
        let i = Ini::parse("; c\n[WindowState]\nWindowTitle = \"A;B\" \nScreenXsize=800 ; w\nscreenxsize=1\n[systemstate]\nHD_CGFolderName=Data\\Pic\\\n");
        assert_eq!(i.get("windowstate", "WINDOWTITLE").as_deref(), Some("A;B"));
        assert_eq!(i.int("WindowState", "ScreenXsize", 0), 800);
        assert_eq!(i.screen().unwrap(), (800, 480));
        assert_eq!(Category::Cg.paths(&i), ("Data/Pic/CGPACK.idx".to_owned(), "Data/Pic".to_owned()));
        assert_eq!(Category::Script.paths(&i).0, "Script/SCPACK.idx");
        assert!(Ini::parse("[WindowState]\nScreenYsize=0\n").screen().is_err());
        assert_eq!(Ini::default().screen().unwrap(), DEFAULT_SCREEN);
        // 支持按游戏编码解码 WindowTitle（如汉化版 GBK）。
        let tmp = crate::samples::TempDir::new("ini-gbk");
        let mut raw = b"[WindowState]\r\nWindowTitle=".to_vec();
        raw.extend_from_slice(&text::encode("中文标题", Codepage::Gbk).unwrap());
        raw.extend_from_slice(b"\r\n");
        crate::fsx::write(&tmp.0.join(FILE), &raw).unwrap();
        let loaded = Ini::load(&tmp.0).unwrap();
        assert_eq!(loaded.window_title(Codepage::Gbk), "中文标题");
    }
}
