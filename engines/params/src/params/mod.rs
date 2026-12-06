//! `params.dat`：`文件头 → GameSystem → Pattern → SceneLabel → 文件末尾`。
//!
//! 支持 `[SCR-PARAMS]v02` 到 `v05.8`。模型里的每个字段都和文件
//! 一一对应，写回时只按版本挑选要写的字段，因此未修改的文件能逐字节还原。

mod binary;
pub mod toml_io;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

pub use binary::{LegacyCp, header_version, probe_text, read, read_with_bad, recode_legacy, undecodable, write};

/// 版本号乘 10：v02 = 20，v05 = 50，v05.8 = 58。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u8);

impl Version {
    /// 由文件头文本（如 `[SCR-PARAMS]v05.8`）得出版本。
    pub fn from_header(header: &str) -> Result<Self> {
        let Some(v) = header.strip_prefix("[SCR-PARAMS]v") else {
            bail!("{}", trf!("“{header}”不是 params.dat 文件头", "\"{header}\" is not a params.dat header"))
        };
        let (major, minor) = v.split_once('.').unwrap_or((v, "0"));
        let (Ok(major), Ok(minor)) = (major.parse::<u32>(), minor.parse::<u32>()) else {
            bail!("{}", trf!("params.dat 版本号“{v}”无法识别", "Unrecognized params.dat version \"{v}\""))
        };
        // 宽整数算，越界的版本号统一报“不支持”
        let n = major.saturating_mul(10).saturating_add(minor);
        if minor >= 10 || !(matches!(n, 20 | 30 | 40) || (50..=58).contains(&n)) {
            bail!(
                "{}",
                trf!(
                    "不支持的 params.dat 版本 v{v}（支持 v02、v03、v04、v05～v05.8）",
                    "Unsupported params.dat version v{v} (supported: v02, v03, v04, v05–v05.8)"
                )
            );
        }
        Ok(Self(n as u8))
    }

    /// v02～v04：短 ANSI 字符串加对象内 XOR 密钥。
    pub fn legacy(self) -> bool {
        self.0 < 50
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Params {
    /// 完整文件头，如 `[SCR-PARAMS]v05.8`。
    pub header: String,
    pub system: GameSystem,
    pub pattern: Pattern,
    /// v02～v04：SceneLabel 字符串的 XOR 密钥。
    #[serde(default)]
    #[serde(skip_serializing_if = "is_zero")]
    pub label_xor_key: u8,
    pub scene_labels: Vec<SceneLabel>,
}

/// 每个版本有哪些字段见 [`GameSystem::fields`]；TOML 里本版本的字段缺一个都报错（空的也写出来），不按 0 / 空补。
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GameSystem {
    /// v03+ 的布局标记（v02 没有）。
    pub version_marker: u16,
    pub width: u32,
    pub height: u32,
    /// 启动配置字节。
    pub startup: Vec<u8>,
    pub title: String,
    pub append_title: String,
    pub brand: String,
    /// 仅 v02：版权字符串。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub copyright: String,
    /// 0 不可改名，1 可改名，2 可改姓，3 姓名都可改。
    pub name_mode: u8,
    pub given_name: String,
    pub family_name: String,
    pub install: Vec<Install>,
    /// 文本资源槽计数：v03～v05.1 三个，v05.2+ 四个（第 4 个是第一组音效数，第 2 个是第二组）。
    pub slots: Vec<u32>,
    /// v05.5+：姓名选择模式。
    pub name_selection: u8,
    /// v02～v04：GameSystem 中段字符串的 XOR 密钥。
    #[serde(skip_serializing_if = "is_zero")]
    pub xor_key: u8,
    /// v02～v05.1：语音、字节组、音效组。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub voices: Vec<SoundSet>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub byte_groups: Vec<ByteGroup>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub sound_groups: Vec<SoundSet>,
    /// v05.2+：三棵设置树各有没有（文件里的“存在”标记），要和下面三项匹配。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settings_present: Option<[bool; 3]>,
    /// v05.2+：三棵设置树（不存在时省略）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting1: Option<SettingTag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting2: Option<SettingTag>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub setting3: Option<SettingTag>,
    /// v05.3+：三元组表。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub triples: Vec<[u32; 3]>,
    /// LINK flag 4 的 XOR 密钥（导出时另存为二进制文件）。
    #[serde(skip)]
    pub key: Vec<u8>,
    /// v05.2+：开场/结尾演示。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub demos: Vec<Demo>,
    /// v05.1+：字符串表与地点表。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub strings: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub places: Vec<Place>,
    /// v05.4+：嵌套列表。
    #[serde(skip_serializing_if = "String::is_empty")]
    pub nested_name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nested: Vec<Vec<String>>,
    /// v05.3+：鉴赏画面。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub thumbnails: Vec<Thumbnail>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scene_names: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub regist_cg: Vec<CgGroup>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub regist_scene: Vec<SceneGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Install {
    pub file: String,
    pub media: String,
}

/// 旧式 `_voice` / `_sound` 组：名字、第一组字符串、第二组字符串。`flag` 只有语音组有（必须有）。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SoundSet {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub flag: Option<u8>,
    pub name: String,
    pub primary: Vec<String>,
    pub secondary: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ByteGroup {
    pub name: String,
    pub values: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingTag {
    pub name: String,
    /// 键值对，按文件顺序（键可能重复，所以不用表）。
    pub pairs: Vec<[String; 2]>,
    pub children: Vec<SettingTag>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Demo {
    pub name: String,
    pub commands: Vec<DemoCommand>,
}

/// `[Demo3.0]` 命令。文本字段是 `u8 字节数 + UTF-16LE`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum DemoCommand {
    End,
    /// 让一帧过去。
    Next,
    Wait {
        mode: u8,
        ticks: i32,
    },
    /// mode：0 音乐、1 语音、2 音效；名字为空表示停止。
    Sound {
        mode: u8,
        arg: u8,
        name: String,
    },
    Load {
        slot: u8,
        name: String,
    },
    Transit {
        effect: String,
        step: i32,
        mask: String,
    },
    /// slot 为负（0xFF）表示全部精灵。
    Disp {
        slot: u8,
        visible: u8,
    },
    Update,
    Move {
        slot: u8,
        duration: i32,
        from: [i32; 2],
        to: [i32; 2],
    },
    Pos {
        slot: u8,
        at: [i32; 2],
    },
    /// 无法结构化的命令，按原始字节保留。
    Raw {
        kind: u8,
        hex: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Place {
    pub name: String,
    pub value: u32,
}

/// 缩略图：8 个字符串（第 1 个是名字，第 2 个是缩略图文件）和 3 个整数。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Thumbnail {
    pub strings: [String; 8],
    pub ints: [u32; 3],
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CgGroup {
    pub name: String,
    pub items: Vec<CgItem>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CgItem {
    pub name: String,
    pub x: u32,
    pub y: u32,
    pub value: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneGroup {
    pub name: String,
    pub items: Vec<SceneItem>,
}

/// v05.3～v05.7：`scene` + `name` 两个字符串；v05.8：名字加若干场景名。
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneItem {
    pub name: String,
    pub scenes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pattern {
    /// v02～v04：Pattern 字符串的 XOR 密钥（这些版本必须写）。
    #[serde(default, skip_serializing_if = "is_zero")]
    pub xor_key: u8,
    /// 资源表：脚本里的音乐/音效编号、图层组里的资源编号都指向这里。
    pub items: Vec<PatternItem>,
    /// 图层资源组：`.scr` 图层记录的 item 指向这里，组里的值再指向 `items`。
    pub layer_sets: Vec<Vec<u32>>,
    /// 两张命名分组表（CG 鉴赏等），值指向 `items`。
    pub groups: Vec<NamedGroup>,
    pub groups2: Vec<NamedGroup>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PatternItem {
    pub name: String,
    /// 文件名列表（v04～v05.6 的 FileNames，v05.7+ 的 kind 1）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<Vec<String>>,
    /// v05.7+ kind 2：带位置的名字。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position: Option<PositionRef>,
    /// v05.7+ kind 3：带转换 flags 的名字。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub convert: Option<ConvertRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PositionRef {
    pub name: String,
    pub x: u32,
    pub y: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvertRef {
    pub name: String,
    pub flags: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NamedGroup {
    pub name: String,
    pub items: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SceneLabel {
    pub name: String,
    /// 倾向于“脚本编号 + 脚本内位置”。
    pub script: u32,
    pub entry: u32,
}

impl GameSystem {
    /// 本版本文件里有的字段（密钥另存成文件，三棵设置树由 `settings_present` 说明有没有）。
    pub fn fields(v: Version) -> Vec<&'static str> {
        let v = v.0;
        let mut f = vec!["width", "height", "startup", "title", "append_title", "brand", "name_mode", "given_name", "family_name", "install"];
        let mut add = |on: bool, names: &[&'static str]| {
            if on {
                f.extend(names);
            }
        };
        add(v == 20, &["copyright"]);
        add(v != 20, &["version_marker", "slots"]);
        add(v < 50, &["xor_key"]);
        add(v <= 51, &["voices", "byte_groups", "sound_groups"]);
        add(v >= 51, &["strings", "places"]);
        add(v >= 52, &["settings_present", "demos"]);
        add(v >= 53, &["triples", "thumbnails", "scene_names", "regist_cg", "regist_scene"]);
        add(v >= 54, &["nested_name", "nested"]);
        add(v >= 55, &["name_selection"]);
        f
    }
}

impl Params {
    pub fn version(&self) -> Result<Version> {
        Version::from_header(&self.header)
    }

    /// 解码后的 LINK 密钥（可能经 BMR 压缩），长度必须是 32 的倍数。
    pub fn link_key(&self) -> Result<Vec<u8>> {
        let raw = &self.system.key;
        let key = if crate::compress::bmr::has_magic(raw) {
            crate::compress::bmr::decode(raw).context(tr!("params 密钥 BMR 解压失败", "Failed to BMR-decompress the params key"))?
        } else {
            raw.clone()
        };
        if key.is_empty() || key.len() % 32 != 0 {
            bail!("{}", trf!("params 密钥长度 {} 不是 32 的正整数倍", "params key length {} is not a positive multiple of 32", key.len()));
        }
        Ok(key)
    }

    /// 文本 / 选单指令里两组音效的长度。v05.2 起 params.dat 有四个槽，第 4 个是第一组、第 2 个是第二组
    /// （BB 01～18，v05.4～v05.8 的全部脚本按此解析通过）；更早的版本没有核实过是哪几个，报错。
    pub fn text_sounds(&self) -> Result<crate::scr::SoundLayout> {
        match (self.version()?, self.system.slots.as_slice()) {
            (Version(52..), &[_, second, _, first]) => Ok(crate::scr::SoundLayout { first: first as usize, second: second as usize }),
            (v, slots) => bail!(
                "{}",
                trf!(
                    "{}：text / menu 指令的音效个数在哪里没有核实过（v05.2 以前；槽 {slots:?}，版本 {}），脚本解析不了",
                    "{}: where the text / menu sound counts are stored has not been verified (before v05.2; slots {slots:?}, version {}); scripts cannot be parsed",
                    self.header,
                    v.0
                )
            ),
        }
    }

    /// 读取游戏目录或文件。
    pub fn load(path: &std::path::Path) -> Result<Self> {
        let path = if path.is_dir() { path.join("params.dat") } else { path.to_path_buf() };
        let bytes = std::fs::read(&path).with_context(|| trf!("无法读取 {}", "Cannot read {}", path.display()))?;
        read(&bytes, crate::text::Codepage::Cp932).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", path.display()))
    }
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

#[cfg(test)]
mod tests {
    use super::Version;

    #[test]
    fn version_header() {
        assert_eq!(Version::from_header("[SCR-PARAMS]v05.8").unwrap(), Version(58));
        assert_eq!(Version::from_header("[SCR-PARAMS]v02").unwrap(), Version(20));
        for bad in ["[SCR-PARAMS]v26", "[SCR-PARAMS]v255.255", "[SCR-PARAMS]v04.12", "[SCR-PARAMS]v4294967295"] {
            assert!(Version::from_header(bad).is_err(), "{bad}");
        }
    }
}
