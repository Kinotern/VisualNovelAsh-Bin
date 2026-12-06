//! `params.dat` 与 `params.toml` + `params.key.bin` 互相转换。
//!
//! LINK 密钥是几 MB 的二进制数据，单独存成 `.key.bin`，TOML 里只记文件名。
//! 旧版（v02～v04）导出时顶层记下 `encoding` / `name_encoding`，回封默认沿用。
//! 本版本有的字段全写出来（空的也写），回封时缺一个都报错；本版本没有的字段写了内容也报错。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use toml::Value;

use super::{GameSystem, LegacyCp, Params, Pattern, SceneLabel, Version};
use crate::text::Codepage;

#[derive(Serialize)]
struct DocRef<'a> {
    header: &'a str,
    key_file: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    encoding: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name_encoding: Option<&'a str>,
    system: &'a GameSystem,
    pattern: &'a Pattern,
    scene: SceneRef<'a>,
}

#[derive(Serialize)]
struct SceneRef<'a> {
    #[serde(skip_serializing_if = "is_zero")]
    xor_key: u8,
    labels: &'a [SceneLabel],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Doc {
    header: String,
    key_file: String,
    #[serde(default)]
    encoding: Option<String>,
    #[serde(default)]
    name_encoding: Option<String>,
    system: GameSystem,
    pattern: Pattern,
    scene: Scene,
}

/// SceneLabel 表（v02～v04 带 XOR 密钥）。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scene {
    #[serde(default)]
    xor_key: u8,
    labels: Vec<SceneLabel>,
}

/// 只读顶层编码记录，其余字段忽略。
#[cfg(test)]
#[derive(Deserialize)]
struct EncodingDoc {
    encoding: Option<String>,
    name_encoding: Option<String>,
}

fn is_zero(v: &u8) -> bool {
    *v == 0
}

const COMMENT_ZH: &str = "vnab 导出的 params.dat。改完用 `vnab params params import` 回封。
key_file 指向同目录下的 LINK 密钥（二进制，原样保留）。
encoding / name_encoding（仅 v02～v04）是导出时用的编码，回封默认沿用。
pattern.items 的行尾序号就是脚本里引用的资源编号；layer_sets 的序号是图层记录里的 item。";
const COMMENT_EN: &str = "params.dat exported by vnab. Repack with `vnab params params import` after editing.
key_file points to the LINK key in the same directory (binary, kept as is).
encoding / name_encoding (v02–v04 only) are the encodings used on export; repacking uses them by default.
The trailing index of pattern.items is the resource number scripts refer to; the index of layer_sets is the item in layer records.";

/// 密钥文件路径：`xxx.toml` → `xxx.key.bin`。
pub fn key_path(toml_path: &Path) -> PathBuf {
    toml_path.with_extension("key.bin")
}

/// 不记编码（v05+ 或调用方不关心）。
pub fn to_toml(params: &Params, key_file: &str) -> Result<String> {
    to_toml_cp(params, key_file, None)
}

/// 旧版且给出 `cp` 时在顶层记下编码。
pub fn to_toml_cp(params: &Params, key_file: &str, cp: Option<LegacyCp>) -> Result<String> {
    let cp = cp.filter(|_| params.version().is_ok_and(|v| v.legacy()));
    let doc = DocRef {
        header: &params.header,
        key_file,
        encoding: cp.map(|c| c.text.name()),
        name_encoding: cp.map(|c| c.names.name()),
        scene: SceneRef { xor_key: params.label_xor_key, labels: &params.scene_labels },
        system: &params.system,
        pattern: &params.pattern,
    };
    let mut value = Value::try_from(&doc).context(tr!("数据无法表示为 TOML", "data cannot be represented as TOML"))?;
    complete(&mut value, params.version()?)?;
    crate::tomlfmt::to_string(&value, tr!(COMMENT_ZH, COMMENT_EN))
}

/// 字段空着时的写法。
fn empty(field: &str) -> Value {
    match field {
        "copyright" | "nested_name" | "title" | "append_title" | "brand" | "given_name" | "family_name" => Value::String(String::new()),
        "width" | "height" | "name_mode" | "version_marker" | "xor_key" | "name_selection" => Value::Integer(0),
        _ => Value::Array(Vec::new()),
    }
}

fn table<'a>(doc: &'a mut Value, section: &str) -> Result<&'a mut toml::Table> {
    doc.get_mut(section).and_then(Value::as_table_mut).with_context(|| trf!("缺少 [{section}]", "missing [{section}]"))
}

/// 导出：本版本的字段补全（空的写出来），本版本没有的去掉。
fn complete(doc: &mut Value, v: Version) -> Result<()> {
    let fields = GameSystem::fields(v);
    let system = table(doc, "system")?;
    system.retain(|k, _| fields.iter().any(|f| **f == *k) || k.starts_with("setting"));
    for f in fields {
        system.entry(f).or_insert_with(|| empty(f));
    }
    if v.legacy() {
        for section in ["pattern", "scene"] {
            table(doc, section)?.entry("xor_key").or_insert_with(|| empty("xor_key"));
        }
    }
    Ok(())
}

/// 回封前：本版本的字段一个都不能缺；本版本没有的字段不能有内容。
fn check(doc: &Value, v: Version) -> Result<()> {
    let fields = GameSystem::fields(v);
    let system = doc.get("system").and_then(Value::as_table).with_context(|| trf!("缺少 [system]", "missing [system]"))?;
    let missing = |section: &str, f: &str| {
        trf!(
            "[{section}] 缺少 {f}（重新导出一份，或确实是空的就补上 {f} = {}）",
            "[{section}] is missing {f} (export again, or add {f} = {} if it really is empty)",
            empty(f)
        )
    };
    for f in &fields {
        if !system.contains_key(*f) {
            bail!("{}", missing("system", f));
        }
    }
    for (k, value) in system {
        let setting = k.starts_with("setting") && v.0 >= 52;
        // 导出只写本版本的项（`setting*` 照它自己的写法）：别的项一律报错。
        let other_setting = k.starts_with("setting") && !setting && *value == empty(k);
        if !fields.contains(&k.as_str()) && !setting && !other_setting {
            bail!("{}", trf!("[system] {k}：这个版本的 params.dat 没有这一项", "[system] {k}: this params.dat version has no such item"));
        }
    }
    for section in ["pattern", "scene"] {
        let t = doc.get(section).and_then(Value::as_table).with_context(|| trf!("缺少 [{section}]", "missing [{section}]"))?;
        if v.legacy() && !t.contains_key("xor_key") {
            bail!("{}", missing(section, "xor_key"));
        }
        if !v.legacy() && t.get("xor_key").is_some_and(|k| *k != empty("xor_key")) {
            bail!("{}", trf!("[{section}] xor_key：这个版本的 params.dat 没有这一项", "[{section}] xor_key: this params.dat version has no such item"));
        }
    }
    Ok(())
}

pub fn export(params: &Params, toml_path: &Path, cp: LegacyCp) -> Result<()> {
    let key = key_path(toml_path);
    let key_name = key.file_name().and_then(|n| n.to_str()).context(tr!("密钥文件名无效", "Invalid key file name"))?;
    crate::fsx::write(toml_path, to_toml_cp(params, key_name, Some(cp))?.as_bytes())?;
    crate::fsx::write(&key, &params.system.key)
}

/// TOML 里记下的编码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    pub text: Option<Codepage>,
    pub names: Option<Codepage>,
}

#[cfg(test)]
pub fn recorded_encoding(text: &str) -> Result<Recorded> {
    let doc: EncodingDoc = toml::from_str(text).map_err(|e| anyhow::anyhow!("{}", trf!("TOML 格式错误：{e}", "TOML syntax error: {e}")))?;
    let get = |s: Option<String>| s.as_deref().map(Codepage::parse).transpose();
    Ok(Recorded { text: get(doc.encoding)?, names: get(doc.name_encoding)? })
}

fn syntax(e: toml::de::Error) -> anyhow::Error {
    anyhow::anyhow!("{}", trf!("TOML 格式错误：{e}", "TOML syntax error: {e}"))
}

/// 解析并核对：按现行的导出格式，缺项、多项都报错。
fn parse(text: &str) -> Result<Doc> {
    let value: Value = toml::from_str(text).map_err(syntax)?;
    let header = value.get("header").and_then(Value::as_str).context(tr!("缺少 header", "missing header"))?.to_owned();
    check(&value, Version::from_header(&header)?)?;
    value.try_into().map_err(|e: toml::de::Error| anyhow::anyhow!("{}", trf!("TOML 有误：{e}", "bad TOML: {e}")))
}

fn assemble(doc: Doc, key: Vec<u8>) -> Params {
    let mut system = doc.system;
    system.key = key;
    Params { header: doc.header, system, pattern: doc.pattern, label_xor_key: doc.scene.xor_key, scene_labels: doc.scene.labels }
}

/// 一次解析完成的 `params.toml`：同时取出 `key_file`、顶层记录的编码和完整结构体，避免重复解析。
pub struct Parsed {
    pub key_file: String,
    pub recorded: Recorded,
    doc: Doc,
}

impl Parsed {
    pub fn into_params(self, dir: &Path) -> Result<Params> {
        let key_path = dir.join(&self.key_file);
        let key = std::fs::read(&key_path).with_context(|| trf!("无法读取密钥文件 {}", "Cannot read key file {}", key_path.display()))?;
        Ok(assemble(self.doc, key))
    }

    pub fn into_params_with_key(self, key: Vec<u8>) -> Params {
        assemble(self.doc, key)
    }
}

/// 一次解析并核对整个 `params.toml`。
pub fn parse_doc(text: &str) -> Result<Parsed> {
    let doc = parse(text)?;
    let get = |s: Option<&str>| s.map(Codepage::parse).transpose();
    let recorded = Recorded { text: get(doc.encoding.as_deref())?, names: get(doc.name_encoding.as_deref())? };
    Ok(Parsed { key_file: doc.key_file.clone(), recorded, doc })
}

/// 解析 TOML，密钥从 `dir` 下 `key_file` 指定的文件读取。
pub fn from_toml(text: &str, dir: &Path) -> Result<Params> {
    parse_doc(text)?.into_params(dir)
}

/// TOML 里写的密钥文件（相对 TOML 所在目录）。
pub fn key_file(text: &str) -> Result<String> {
    let value: Value = toml::from_str(text).map_err(syntax)?;
    Ok(value.get("key_file").and_then(Value::as_str).context(tr!("缺少 key_file", "missing key_file"))?.to_owned())
}

/// 解析 TOML，密钥直接给出（测试用）。
#[cfg(test)]
pub fn from_toml_with_key(text: &str, key: Vec<u8>) -> Result<Params> {
    Ok(assemble(parse(text)?, key))
}

pub fn import(toml_path: &Path) -> Result<Params> {
    let text = crate::fsx::read_text(toml_path)?;
    from_toml(&text, toml_path.parent().unwrap_or(Path::new("."))).with_context(|| trf!("解析 {} 失败", "Failed to parse {}", toml_path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recorded() {
        assert_eq!(recorded_encoding("header = \"x\"").unwrap(), Recorded { text: None, names: None });
        let cp = recorded_encoding("encoding = \"gbk\"\n[system]\nwidth = 1").unwrap();
        assert_eq!((cp.text, cp.names), (Some(Codepage::Gbk), None));
        assert!(recorded_encoding("encoding = \"xx\"").is_err());
    }

    fn sample(header: &str) -> Params {
        let mut system = GameSystem { width: 800, height: 600, key: vec![1; 32], ..Default::default() };
        let v = Version::from_header(header).unwrap();
        system.slots = vec![
            0;
            if v.0 == 20 {
                0
            } else if v.0 <= 51 {
                3
            } else {
                4
            }
        ];
        if v.0 >= 52 {
            system.settings_present = Some([true, false, false]);
            system.setting1 = Some(super::super::SettingTag { name: "x".into(), ..Default::default() });
        }
        Params { header: header.to_owned(), system, pattern: Pattern::default(), label_xor_key: 0, scene_labels: Vec::new() }
    }

    /// 各版本：空的字段也写出来，读回、写二进制都一致；本版本的字段删掉任何一个都报错。
    #[test]
    fn every_field_is_required() {
        for header in ["v02", "v03", "v04", "v05", "v05.1", "v05.2", "v05.3", "v05.4", "v05.5", "v05.8"].map(|v| format!("[SCR-PARAMS]{v}")) {
            let p = sample(&header);
            let cp = LegacyCp::from(Codepage::Cp932);
            let text = to_toml_cp(&p, "k.bin", Some(cp)).unwrap();
            let back = from_toml_with_key(&text, p.system.key.clone()).unwrap();
            assert_eq!(back, p, "{header}");
            assert_eq!(super::super::write(&back, cp).unwrap(), super::super::write(&p, cp).unwrap());
            let doc: toml::Table = toml::from_str(&text).unwrap();
            for section in ["system", "pattern", "scene"] {
                for key in doc[section].as_table().unwrap().keys() {
                    let mut cut = doc.clone();
                    cut[section].as_table_mut().unwrap().remove(key);
                    let text = toml::to_string(&cut).unwrap();
                    let r = from_toml_with_key(&text, p.system.key.clone()).and_then(|p| super::super::write(&p, cp));
                    assert!(r.is_err(), "{header} {section}.{key}");
                }
                let mut cut = doc.clone();
                cut.remove(section);
                assert!(from_toml_with_key(&toml::to_string(&cut).unwrap(), Vec::new()).is_err());
            }
        }
    }

    /// 本版本没有的字段报错（空值也不收）。
    #[test]
    fn fields_of_other_versions() {
        let p = sample("[SCR-PARAMS]v05.4");
        let text = to_toml(&p, "k.bin").unwrap();
        let with = |v: i64| text.replacen("[system]\n", &format!("[system]\nname_selection = {v}\n"), 1);
        assert!(from_toml_with_key(&text, Vec::new()).is_ok());
        assert!(from_toml_with_key(&with(0), Vec::new()).is_err());
        assert!(from_toml_with_key(&with(1), Vec::new()).is_err());
    }

    /// 语音组缺 flag 报错，不当 0。
    #[test]
    fn voice_flag_is_required() {
        let mut p = sample("[SCR-PARAMS]v05.1");
        p.system.voices = vec![super::super::SoundSet { flag: None, name: "a".into(), primary: vec![], secondary: vec![] }];
        assert!(super::super::write(&p, Codepage::Cp932).is_err());
        p.system.voices[0].flag = Some(1);
        assert!(super::super::write(&p, Codepage::Cp932).is_ok());
    }
}
