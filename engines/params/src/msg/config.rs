//! message.dat 汉化配置（`message_config.ini`）。
//!
//! 全局项（`MsgLengthSet= 29` 之类）写在任何 `■[编号][名字]` 段之前；`ConfigurationID` 选一个段，
//! 段里是占位符（`[FirstName] = F040`，异或解密后的原始字节）及其显示宽度（`[FirstName]_Len = 2`），
//! 还可以覆盖读写编码与加密设置。写错的值、不认识的项、选了不存在的段都报错（带行号），不当成默认。

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::text::{Codepage, Placeholders};
use vnab_core::workplace::Text;

/// 内置的默认配置。
pub const DEFAULT_INI: &str = include_str!("../../ini/message_config.ini");

/// 配置文件的名字：导出（写出默认）在 `cfg\txt`，读 `cfg\wk`。
pub const FILE: &str = "message_config.ini";

/// 引擎展开的人名控制码（cp932 版）：`F0 40` = 名、`F0 41` = 姓。引擎显示正文前用 `_mbsstr` 逐个找这两个字节串换成
/// env.ini 里的名、姓（Start.exe `0x4C8510` / `0x4CA030`；顺序就是 `[名, 姓]`）。下标就是移植包里 `{player:N}` 的 N。
pub const PLAYER_CODES: [&[u8]; 2] = [&[0xF0, 0x40], &[0xF0, 0x41]];

#[derive(Debug, Clone)]
pub struct Config {
    pub profile: String,
    /// 配置段的名字（■[编号][名字] 里的名字）。
    pub profile_name: String,
    pub placeholders: Placeholders,
    /// 占位符在画面上算几个字（行宽检查用；没写的占位符不知道宽度）。
    pub widths: HashMap<String, usize>,
    pub read_encoding: Option<Codepage>,
    pub write_encoding: Option<Codepage>,
    pub encrypt: Option<bool>,
    pub key: Option<u8>,
    pub gbk_check: bool,
    pub adjust_branches: bool,
    pub adjust_msg_id: usize,
    pub adjust_details: bool,
    pub length_check: bool,
    pub placeholder_check: bool,
    /// 每行最多几个字。
    pub line_width: Option<usize>,
    /// 每条最多几行。
    pub max_lines: Option<usize>,
}

fn boolean(key: &str, v: &str) -> Result<bool> {
    match v.to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => bail!("{}", trf!("{key} 的值“{v}”无法识别（用 True / False）", "Unrecognized {key} value \"{v}\" (use True / False)")),
    }
}

fn number(key: &str, v: &str) -> Result<usize> {
    match v.parse() {
        Ok(n) if n > 0 => Ok(n),
        _ => bail!("{}", trf!("{key} 的值“{v}”不是正整数", "{key} value \"{v}\" is not a positive integer")),
    }
}

/// `■[编号][名字]` → (编号, 名字)。
fn section(line: &str) -> Option<(&str, &str)> {
    let (id, name) = line.strip_prefix("■[")?.split_once("][")?;
    Some((id, name.strip_suffix(']')?))
}

impl Config {
    pub fn load(path: &Path) -> Result<Self> {
        Self::parse(&crate::fsx::read_text(path)?).map_err(|e| e.context(trf!("配置 {} 有误", "Invalid config {}", path.display())))
    }

    /// 工作目录里的配置（只读，不复制）：`cfg\wk` 里的，没有就 `cfg\txt` 里的，都没有是内置默认。
    /// 命令（`msg …`）用的配置先按 txt / wk 规则准备好（见 `cmd::msg`）。
    pub fn of_work(work: &Path) -> Result<Self> {
        for t in [Text::Cfg.wk(), Text::Cfg.txt()] {
            let path = t.under(work).join(FILE);
            match path.try_exists() {
                Ok(true) => return Self::load(&path),
                Ok(false) => {}
                Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", path.display()))),
            }
        }
        Self::parse(DEFAULT_INI)
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = text.strip_prefix('\u{FEFF}').unwrap_or(text);
        let lines: Vec<(usize, &str)> =
            text.lines().enumerate().map(|(i, l)| (i + 1, l.trim())).filter(|(_, l)| !l.is_empty() && !l.starts_with(';')).collect();
        let at = |n: usize, line: &str| trf!("第 {n} 行“{line}”", "line {n} \"{line}\"");
        fn pair(l: &str) -> Option<(&str, &str)> {
            l.split_once('=').map(|(k, v)| (k.trim(), v.trim())).filter(|(k, _)| !k.is_empty())
        }
        let global = lines.iter().take_while(|(_, l)| !l.starts_with('■'));
        let wanted = global.clone().filter_map(|(_, l)| pair(l)).find(|(k, _)| k.eq_ignore_ascii_case("ConfigurationID")).map_or("", |(_, v)| v);
        let profile = if wanted.is_empty() { "0" } else { wanted };
        let Some((_, profile_name)) = lines.iter().filter_map(|(_, l)| section(l)).find(|(id, _)| *id == profile) else {
            bail!("{}", trf!("ConfigurationID 选的段 ■[{profile}] 不存在", "the section ■[{profile}] chosen by ConfigurationID does not exist"));
        };
        let mut c = Self {
            profile: profile.to_owned(),
            profile_name: profile_name.to_owned(),
            placeholders: Placeholders::default(),
            widths: HashMap::new(),
            read_encoding: None,
            write_encoding: None,
            encrypt: None,
            key: None,
            gbk_check: true,
            adjust_branches: false,
            adjust_msg_id: 1,
            adjust_details: false,
            length_check: false,
            placeholder_check: false,
            line_width: None,
            max_lines: None,
        };
        let mut current: Option<bool> = None; // None = 全局；Some(是否当前配置段)
        for (n, line) in lines {
            (|| -> Result<()> {
                if line.starts_with('■') {
                    let (id, _) = section(line).context(tr!("段要写成 ■[编号][名字]", "a section is written ■[number][name]"))?;
                    current = Some(id == profile);
                    return Ok(());
                }
                let (key, value) = pair(line).context(tr!("应写成 名字 = 值", "should be name = value"))?;
                match current {
                    None => c.global(key, value),
                    Some(false) => Ok(()),
                    Some(true) => c.item(key, value),
                }
            })()
            .with_context(|| at(n, line))?;
        }
        if let Some(k) = c.widths.keys().find(|k| !c.placeholders.items.iter().any(|(n, _)| n == *k)) {
            bail!("{}", trf!("{k}_Len 没有对应的占位符 {k}", "{k}_Len has no placeholder {k}"));
        }
        if c.length_check && c.line_width.is_none() && c.max_lines.is_none() {
            bail!(
                "{}",
                tr!(
                    "MsgLengthCheck 打开了，但没写 MsgLengthSet（每行几个字）或 MsgLineSet（几行）",
                    "MsgLengthCheck is on but neither MsgLengthSet (characters per line) nor MsgLineSet (lines) is given"
                )
            );
        }
        // 长的占位符优先匹配。
        c.placeholders.items.sort_by(|a, b| b.0.len().cmp(&a.0.len()).then_with(|| a.0.cmp(&b.0)));
        Ok(c)
    }

    /// 全局项；值留空 = 不指定。
    fn global(&mut self, key: &str, value: &str) -> Result<()> {
        let lower = key.to_ascii_lowercase();
        let known = [
            "configurationid",
            "adjustbranchmessages",
            "adjustmsgid",
            "adjustmsgdetails",
            "gbkcheck",
            "msglengthcheck",
            "msgplaceholdercheck",
            "msglengthset",
            "msglineset",
        ];
        if !known.contains(&lower.as_str()) {
            bail!("{}", trf!("未知项 {key}", "unknown item {key}"));
        }
        if value.is_empty() {
            return Ok(());
        }
        match lower.as_str() {
            "adjustbranchmessages" => self.adjust_branches = boolean(key, value)?,
            "adjustmsgid" => self.adjust_msg_id = number(key, value)?,
            "adjustmsgdetails" => self.adjust_details = boolean(key, value)?,
            "gbkcheck" => self.gbk_check = boolean(key, value)?,
            "msglengthcheck" => self.length_check = boolean(key, value)?,
            "msgplaceholdercheck" => self.placeholder_check = boolean(key, value)?,
            "msglengthset" => self.line_width = Some(number(key, value)?),
            "msglineset" => self.max_lines = Some(number(key, value)?),
            _ => {}
        }
        Ok(())
    }

    /// 配置段里的项；值留空 = 不指定。
    fn item(&mut self, key: &str, value: &str) -> Result<()> {
        let lower = key.to_ascii_lowercase();
        match lower.as_str() {
            "readingencoding" if !value.is_empty() => self.read_encoding = crate::text::codepage(value)?,
            "writingencoding" if !value.is_empty() => self.write_encoding = crate::text::codepage(value)?,
            "encryptenabled" if !value.is_empty() => self.encrypt = Some(boolean(key, value)?),
            "encryptkey" if !value.is_empty() => match u8::from_str_radix(value.trim_start_matches("0x").trim_start_matches("0X"), 16) {
                Ok(k) => self.key = Some(k),
                Err(_) => bail!("{}", trf!("EncryptKey 的值“{value}”不是十六进制字节", "EncryptKey value \"{value}\" is not hex bytes")),
            },
            "gbkcheck" if !value.is_empty() => self.gbk_check = boolean(key, value)?,
            "readingencoding" | "writingencoding" | "encryptenabled" | "encryptkey" | "gbkcheck" => {}
            _ if lower.ends_with("_len") && value.is_empty() => {}
            _ if lower.ends_with("_len") => {
                self.widths.insert(key[..key.len() - 4].to_owned(), number(key, value)?);
            }
            // 占位符要写成 [名字]：别的写法是拼错的设置项。
            _ if !(key.starts_with('[') && key.ends_with(']')) => {
                bail!("{}", trf!("未知项 {key}（占位符写作 [名称]）", "unknown item {key} (placeholders are written [name])"))
            }
            _ => {
                let Ok(bytes) = crate::io::unhex(value) else {
                    bail!("{}", trf!("占位符 {key} 的值“{value}”不是十六进制字节", "Placeholder {key} value \"{value}\" is not hex bytes"))
                };
                if bytes.is_empty() {
                    bail!("{}", trf!("占位符 {key} 没有字节", "Placeholder {key} has no bytes"));
                }
                if self.placeholders.items.iter().any(|(n, b)| n == key || *b == bytes) {
                    bail!("{}", trf!("占位符 {key}（{value}）重复", "Placeholder {key} ({value}) is repeated"));
                }
                self.placeholders.items.push((key.to_owned(), bytes));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::Config;

    fn with(global: &str, section: &str) -> anyhow::Result<Config> {
        Config::parse(&format!("ConfigurationID=1\n{global}\n■[0][y]\n■[1][x]\n{section}\n"))
    }

    /// 内置配置：只有引擎写死的两个人名控制码；加密、编码、行宽都不指定（照原文件 / 命令行）。
    #[test]
    fn builtin_config_assumes_nothing() {
        let c = Config::parse(super::DEFAULT_INI).unwrap();
        let codes: Vec<&[u8]> = c.placeholders.items.iter().map(|(_, b)| b.as_slice()).collect();
        assert!(codes.len() == 2 && super::PLAYER_CODES.iter().all(|p| codes.contains(p)));
        assert!(c.encrypt.is_none() && c.key.is_none() && c.read_encoding.is_none() && c.write_encoding.is_none());
        assert!(c.line_width.is_none() && c.max_lines.is_none() && !c.length_check);
    }

    #[test]
    fn encrypt_values() {
        assert_eq!(with("", "EncryptKey= 0x1f").unwrap().key, Some(0x1F));
        assert_eq!(with("", "EncryptEnabled= False").unwrap().encrypt, Some(false));
        assert!(with("", "EncryptKey=").unwrap().key.is_none());
        assert!(with("", "EncryptKey= GG").is_err());
        assert!(with("", "EncryptEnabled= maybe").is_err());
    }

    /// 写错的布尔 / 数值、不认识的项、坏行、不存在的段、没有占位符的 _Len：都报错，带行号。
    #[test]
    fn mistakes_are_errors() {
        for (global, section) in [
            ("MsgPlaceholderCheck=Flase", ""),
            ("MsgLengthSet=abc", ""),
            ("MsgLengthSet=0", ""),
            ("MsgLenghtSet=29", ""),
            ("坏行", ""),
            ("MsgLengthCheck=True", ""),
            ("", "ReadingEncodng= gbk"),
            ("", "ReadingEncoding= no-such"),
            ("", "[A] = F0\n[A]_Len = x"),
            ("", "[B]_Len = 2"),
            ("", "[A] = F0\n[A] = F1"),
            ("", "[A] ="),
        ] {
            assert!(with(global, section).is_err(), "{global} / {section}");
        }
        let e = format!("{:#}", with("MsgLengthSet=abc", "").unwrap_err());
        assert!(e.contains('2') && e.contains("MsgLengthSet"), "{e}");
        assert!(Config::parse("ConfigurationID= 7\n■[0][x]\n").is_err());
        assert!(Config::parse("ConfigurationID=\n■[0][x]\n").is_ok());
        assert!(Config::parse("").is_err());
        let c = with("MsgLengthCheck=True\nMsgLengthSet=29\nMsgLineSet=3", "[A] = F0\n[A]_Len = 2").unwrap();
        assert_eq!((c.line_width, c.max_lines, c.widths["[A]"]), (Some(29), Some(3), 2));
        // 去掉了的项（以前的自动断行）不再认。
        assert!(with("MsgLengthFix= True", "").is_err());
    }
}
