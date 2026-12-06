//! Live2D 的包（ZIP：`model3.json`、moc3、各种 JSON、贴图、声音……）：拆开、导出成可改的 TOML、编回、重新打包。
//!
//! 和引擎无关：引擎只把包的字节交过来。规矩：
//! * moc3、认得的 JSON（[`json_toml::Kind`]）导出成 TOML（`<文件>.toml`），导出时就读回来编一遍、和原文件逐字节比，
//!   不一样就报错；
//! * 别的扩展名是 `.json` 的报错（不认识）；贴图（`.ktx`、`.png`）走图片的修图流程（[`replace_textures`]）；
//!   声音等别的文件原样留着；
//! * 编回只换内容变了的文件，没变的连同 ZIP 的本地头、压缩数据都逐字节照旧（[`crate::zip::rebuild`]）。

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};

use super::json_toml::{self, Kind};
use super::moc3_toml;
use super::raw::Raw;
use crate::texture::{self, Image};
use crate::zip::{self, Zip};

/// 包里一个文件是什么。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileKind {
    Moc3,
    Json(Kind),
    /// 贴图：KTX 或 PNG。
    Texture,
    /// 别的（声音……）：原样。
    Other,
}

fn ends_with_ci(name: &str, suffix: &str) -> bool {
    let (a, b) = (name.as_bytes(), suffix.as_bytes());
    a.len() >= b.len() && a[a.len() - b.len()..].eq_ignore_ascii_case(b)
}

impl FileKind {
    /// 按文件名。扩展名是 `.json` 又不是认得的那几种：报错。
    pub fn of(name: &str) -> Result<Self> {
        if ends_with_ci(name, ".moc3") {
            return Ok(Self::Moc3);
        }
        if let Some(k) = Kind::of(name) {
            return Ok(Self::Json(k));
        }
        ensure!(!ends_with_ci(name, ".json"), "{name}: this kind of Live2D JSON is not understood");
        Ok(if ends_with_ci(name, ".ktx") || ends_with_ci(name, ".png") { Self::Texture } else { Self::Other })
    }

    /// 导出成 TOML 的。
    pub fn is_text(self) -> bool {
        matches!(self, Self::Moc3 | Self::Json(_))
    }
}

/// 文件的 TOML 名：`<文件>.toml`。
pub fn text_name(file: &str) -> String {
    format!("{file}.toml")
}

/// TOML 名 → 文件名。
pub fn file_of_text(name: &str) -> Option<&str> {
    name.strip_suffix(".toml")
}

/// 一个文件导出成 TOML（moc3、认得的 JSON）；不是这两种的给 None。导出时读回来编一遍，和原文件比。
pub fn to_text(name: &str, b: &[u8]) -> Result<Option<String>> {
    Ok(match FileKind::of(name)? {
        FileKind::Moc3 => {
            let raw = Raw::parse(b).with_context(|| name.to_owned())?;
            let text = moc3_toml::to_toml(&raw).with_context(|| name.to_owned())?;
            let again = moc3_toml::from_toml(&text).and_then(|r| r.write()).with_context(|| name.to_owned())?;
            ensure!(again == b, "{name}: written back from the text it differs from the file");
            Some(text)
        }
        FileKind::Json(k) => Some(json_toml::to_toml(k, b).with_context(|| name.to_owned())?),
        FileKind::Texture | FileKind::Other => None,
    })
}

/// TOML 编回文件。moc3 编完再按 Core 的一致性检查核对一遍（下标、范围、关键形个数）。
pub fn from_text(name: &str, text: &str) -> Result<Vec<u8>> {
    match FileKind::of(name)? {
        FileKind::Moc3 => {
            let raw = moc3_toml::from_toml(text).with_context(|| name.to_owned())?;
            super::moc3::Moc3::from_raw(&raw).with_context(|| name.to_owned())?;
            raw.write().with_context(|| name.to_owned())
        }
        FileKind::Json(k) => json_toml::from_toml(k, text).with_context(|| name.to_owned()),
        _ => bail!("{name}: this file is not edited as text"),
    }
}

/// 包底层字节缓冲抽象（支持 `Vec<u8>`、`Arc<Vec<u8>>`、`Arc<[u8]>`、`Box<[u8]>`、`&[u8]`）。
pub trait ByteBuf {
    fn as_slice(&self) -> &[u8];
}

impl ByteBuf for Vec<u8> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        self.as_slice()
    }
}

impl ByteBuf for Arc<Vec<u8>> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        self.as_ref().as_slice()
    }
}

impl ByteBuf for Arc<[u8]> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        self.as_ref()
    }
}

impl ByteBuf for Box<[u8]> {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        self.as_ref()
    }
}

impl ByteBuf for &[u8] {
    #[inline]
    fn as_slice(&self) -> &[u8] {
        self
    }
}

/// 打开的包；默认持有 `Vec<u8>`，也可通过 [`Package::open_shared`] 共享 `Arc<Vec<u8>>` 或通过 [`Package::open_bytes`] 零拷贝借用 `&[u8]`。
#[derive(Debug, Clone)]
pub struct Package<B = Vec<u8>> {
    pub bytes: B,
    pub zip: Zip,
    model3_hits: Vec<usize>,
}

/// 共享字节缓冲的 Live2D 包别名（零整包克隆）。
pub type SharedPackage = Package<Arc<Vec<u8>>>;

impl Package<Vec<u8>> {
    pub fn open(bytes: Vec<u8>) -> Result<Self> {
        Self::open_bytes(bytes)
    }
}

impl Package<Arc<Vec<u8>>> {
    /// 零拷贝打开共享字节缓冲的 Live2D 包（单趟 O(E) 建立中央目录哈希索引并缓存 `model3.json` 位置）。
    pub fn open_shared(bytes: Arc<Vec<u8>>) -> Result<Self> {
        Self::open_bytes(bytes)
    }
}

impl<B: ByteBuf> Package<B> {
    /// 从任意实现 [`ByteBuf`] 的字节缓冲（`Vec<u8>`、`Arc<Vec<u8>>`、`&[u8]` 等）单趟 O(E) 打开 Live2D 包。
    pub fn open_bytes(bytes: B) -> Result<Self> {
        let zip = Zip::parse(bytes.as_slice())?;
        let mut model3_hits = Vec::new();
        for (i, e) in zip.entries.iter().enumerate() {
            if FileKind::of(&e.name)? == FileKind::Json(Kind::Model) {
                model3_hits.push(i);
            }
        }
        Ok(Self { bytes, zip, model3_hits })
    }

    /// 原始包字节切片。
    pub fn as_bytes(&self) -> &[u8] {
        self.bytes.as_slice()
    }

    /// 各文件的名字（包里的次序）。
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.zip.entries.iter().map(|e| e.name.as_str())
    }

    /// 包里是否存在指定条目（不分大小写、统一 `/`），O(1) 哈希查找。
    pub fn has(&self, name: &str) -> bool {
        self.zip.has(name)
    }

    /// 相对 `model3.json` 的路径在包里是否存在（O(1) 查找，不解压条目）。
    pub fn has_file(&self, rel: &str) -> Result<bool> {
        Ok(self.has(&self.path_of(rel)?))
    }

    pub fn read(&self, name: &str) -> Result<Vec<u8>> {
        let e = self.zip.find(name).with_context(|| format!("{name} is not in the package"))?;
        self.zip.read(self.bytes.as_slice(), e)
    }

    /// `model3.json`：只能有一个。
    pub fn model3(&self) -> Result<&str> {
        match self.model3_hits.as_slice() {
            [one] => Ok(self.zip.entries[*one].name.as_str()),
            [] => bail!("no model3.json in the package"),
            many => {
                let names: Vec<&str> = many.iter().map(|&i| self.zip.entries[i].name.as_str()).collect();
                bail!("the package has several model3.json: {}", names.join(", "))
            }
        }
    }

    /// 相对 `model3.json` 的文件名 → 包里的名字（规范化 `./` 与合法 `../`，越出包根报错）。
    pub fn path_of(&self, rel: &str) -> Result<String> {
        let mut parts: Vec<&str> = match self.model3()?.rsplit_once('/') {
            Some((dir, _)) => dir.split('/').filter(|s| !s.is_empty()).collect(),
            None => Vec::new(),
        };
        let owned;
        let norm = if rel.contains('\\') {
            owned = rel.replace('\\', "/");
            owned.as_str()
        } else {
            rel
        };
        ensure!(!norm.starts_with('/'), "Live2D: path {rel:?} must be relative");
        for seg in norm.split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    ensure!(parts.pop().is_some(), "Live2D: path {rel:?} escapes package root");
                }
                s => parts.push(s),
            }
        }
        ensure!(!parts.is_empty(), "Live2D: empty relative path {rel:?}");
        Ok(parts.join("/"))
    }

    /// 相对 `model3.json` 读一个文件；包里没有的报错。
    pub fn file(&self, rel: &str) -> Result<Vec<u8>> {
        self.read(&self.path_of(rel)?)
    }

    /// 按 `model3.json` 贴图条目读取贴图字节：优先读取清单原名，若不存在且存在唯一同名 `.ktx`
    /// （部分移动/移植版 Live2D 资源将贴图转为 KTX 压缩存储但保留清单内原扩展名）则读取 `.ktx`；
    /// 两者同时存在时显式报错不猜测。
    pub fn read_texture(&self, rel: &str) -> Result<Vec<u8>> {
        let has_direct = self.has_file(rel)?;
        let alt_name = if rel.to_ascii_lowercase().ends_with(".ktx") {
            None
        } else {
            let stem = rel.rsplit_once('.').map_or(rel, |x| x.0);
            Some(format!("{stem}.ktx"))
        };
        let has_alt = match alt_name.as_deref() {
            Some(n) => self.has_file(n)?,
            None => false,
        };
        if has_direct && has_alt {
            bail!("both {rel} and its .ktx sibling exist in the Live2D package");
        }
        if has_direct {
            self.file(rel)
        } else if let Some(n) = alt_name.filter(|_| has_alt) {
            self.file(&n)
        } else {
            self.file(rel)
        }
    }

    /// 换掉几个文件（名字是包里的），别的逐字节照旧。
    pub fn rebuild(&self, changes: &BTreeMap<String, Vec<u8>>) -> Result<Vec<u8>> {
        zip::rebuild(self.bytes.as_slice(), changes)
    }

    /// 替换 / 新增 / 删除包内文件，其余未改动条目逐字节照旧。
    pub fn rebuild_with_ops(&self, replace: &BTreeMap<String, Vec<u8>>, add: &BTreeMap<String, Vec<u8>>, remove: &BTreeSet<String>) -> Result<Vec<u8>> {
        zip::rebuild_with_ops(self.bytes.as_slice(), replace, add, remove)
    }
}

/// 解 PNG（引擎给）。
pub type DecodePng<'a> = dyn Fn(&[u8]) -> Result<Image> + 'a;
/// 照原来的 PNG（颜色类型、位深、附加块）编改过的图（引擎给）。
pub type EncodePng<'a> = dyn Fn(&Image, &[u8]) -> Result<Vec<u8>> + 'a;

/// 贴图换成改过的图：`pictures` 是（包里的名字去掉扩展名，图）。原来是 KTX 的编成同样的 KTX（格式、级数一样），
/// 原来是 PNG 的由 `encode_png` 照原来的样子编；和原图像素一样的不换。名字不匹配包里任何贴图的报错。返回换了的文件。
pub fn replace_textures<B: ByteBuf>(
    p: &Package<B>, pictures: &[(String, Image)], decode_png: &DecodePng<'_>, encode_png: &EncodePng<'_>,
) -> Result<BTreeMap<String, Vec<u8>>> {
    let textures: Vec<&str> = p.names().filter(|n| FileKind::of(n).is_ok_and(|k| k == FileKind::Texture)).collect();
    let mut out = BTreeMap::new();
    for (key, img) in pictures {
        let hits: Vec<&&str> = textures.iter().filter(|n| n.rsplit_once('.').is_some_and(|(s, _)| s.eq_ignore_ascii_case(key))).collect();
        let name = match hits.as_slice() {
            [one] => **one,
            [] => bail!("{key}: no texture of this name in the package"),
            _ => bail!("{key}: several textures of this name in the package"),
        };
        let old = p.read(name)?;
        let was = if texture::is_ktx(&old) { texture::decode_ktx(&old)? } else { decode_png(&old)? };
        if was == *img {
            continue;
        }
        let new = if texture::is_ktx(&old) { texture::encode_ktx_like(img, &old)? } else { encode_png(img, &old)? };
        out.insert(name.to_owned(), new);
    }
    Ok(out)
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// 一个小包：model3、moc3、动作、userdata、cdi、贴图（KTX）。
    pub fn sample() -> Vec<u8> {
        let moc = super::super::moc3::tests::sample();
        let tex = crate::texture::tests::ktx(&Image { width: 4, height: 4, rgba: [255, 0, 0, 255].repeat(16) });
        let model3 = br#"{"Version":3,"FileReferences":{"Moc":"a.moc3","Textures":["t/0.png"],"UserData":"a.userdata3.json","DisplayInfo":"a.cdi3.json","Motions":{"":[{"File":"m/x.motion3.json"}]}},"Groups":[{"Target":"Parameter","Name":"EyeBlink","Ids":[]}],"HitAreas":[]}"#;
        let motion = br#"{"Version":3,"Meta":{"Duration":1.0,"Fps":30.0,"Loop":true,"AreBeziersRestricted":false,"CurveCount":1,"TotalSegmentCount":1,"TotalPointCount":2,"UserDataCount":0,"TotalUserDataSize":0},"Curves":[{"Target":"Parameter","Id":"Param","Segments":[0,-1,0,1,1]}]}"#;
        let user = br#"{"Version":3,"Meta":{"UserDataCount":1,"TotalUserDataSize":6},"UserData":[{"Target":"ArtMesh","Id":"Mesh","Value":"mosaic"}]}"#;
        let cdi = r#"{"Version":3,"Parameters":[{"Id":"Param","GroupId":"","Name":"P"}],"Parts":[{"Id":"Part","Name":"体"}]}"#.as_bytes();
        let cubism = |b: &[u8]| {
            let (v, _) = super::super::json::parse(b).unwrap();
            super::super::json::write(&v, super::super::json::Style::default()).unwrap()
        };
        let files = [
            ("a.model3.json", cubism(model3)),
            ("a.moc3", moc),
            ("m/x.motion3.json", cubism(motion)),
            ("a.userdata3.json", cubism(user)),
            ("a.cdi3.json", cubism(cdi)),
            ("t/0.ktx", tex),
        ];
        let list: Vec<(&str, &[u8], bool)> = files.iter().map(|(n, b)| (*n, b.as_slice(), !n.ends_with(".ktx"))).collect();
        crate::zip::tests::build(&list)
    }

    #[test]
    fn export_edit_build() {
        let b = sample();
        let p = Package::open(b.clone()).unwrap();
        assert_eq!(p.model3().unwrap(), "a.model3.json");
        let mut texts = BTreeMap::new();
        for n in p.names() {
            if let Some(t) = to_text(n, &p.read(n).unwrap()).unwrap() {
                texts.insert(n.to_owned(), t);
            }
        }
        assert_eq!(texts.len(), 5);
        // 不改：编回来每个文件都一样，包逐字节一样。
        let mut changes = BTreeMap::new();
        for (n, t) in &texts {
            let back = from_text(n, t).unwrap();
            if back != p.read(n).unwrap() {
                changes.insert(n.clone(), back);
            }
        }
        assert!(changes.is_empty());
        assert_eq!(p.rebuild(&changes).unwrap(), b);
        // 改参数的范围、动作的一段：只换这两个文件。
        let moc = texts["a.moc3"].replacen("max = 1.0", "max = 3.0", 1);
        changes.insert("a.moc3".into(), from_text("a.moc3", &moc).unwrap());
        let mo = texts["m/x.motion3.json"].replace("[0, 1, 1]", "[0, 1, 0.5]");
        changes.insert("m/x.motion3.json".into(), from_text("m/x.motion3.json", &mo).unwrap());
        let out = Package::open(p.rebuild(&changes).unwrap()).unwrap();
        let m = super::super::moc3::Moc3::parse(&out.read("a.moc3").unwrap()).unwrap();
        assert_eq!(m.parameters.max[0], 3.0);
        assert!(String::from_utf8(out.read("m/x.motion3.json").unwrap()).unwrap().contains("0.5"));
        assert_eq!(out.read("t/0.ktx").unwrap(), p.read("t/0.ktx").unwrap());
        // 编坏了的 moc3（下标越界）：编回时报错。
        let bad = texts["a.moc3"].replacen("parent_part = -1", "parent_part = 7", 1);
        assert!(from_text("a.moc3", &bad).is_err());
        // 贴图：换一张改过的图（KTX 照原格式编），一样的不换，名字不匹配的报错。
        let png = |_: &[u8]| -> Result<Image> { bail!("png") };
        let enc = |_: &Image, _: &[u8]| -> Result<Vec<u8>> { bail!("png") };
        let blue = Image { width: 4, height: 4, rgba: [0, 0, 255, 255].repeat(16) };
        let red = Image { width: 4, height: 4, rgba: [255, 0, 0, 255].repeat(16) };
        let ch = replace_textures(&p, &[("t/0".into(), blue.clone())], &png, &enc).unwrap();
        assert_eq!(crate::texture::decode_ktx(&ch["t/0.ktx"]).unwrap(), blue);
        assert!(replace_textures(&p, &[("t/0".into(), red)], &png, &enc).unwrap().is_empty());
        assert!(replace_textures(&p, &[("t/9".into(), blue)], &png, &enc).is_err());
        assert!(FileKind::of("x.physics4.json").is_err());
        // path_of 规范化 ./ 与合法 ../，拒绝越出包根。
        let nested_zip = crate::zip::tests::build(&[("dir/sub/a.model3.json", b"{}", false)]);
        let nested = Package::open(nested_zip).unwrap();
        assert_eq!(nested.path_of("./m/x.motion3.json").unwrap(), "dir/sub/m/x.motion3.json");
        assert_eq!(nested.path_of("../shared/0.ktx").unwrap(), "dir/shared/0.ktx");
        assert_eq!(nested.path_of("../../top.moc3").unwrap(), "top.moc3");
        assert!(nested.path_of("../../../escape.moc3").is_err());
        assert!(nested.path_of("/abs.moc3").is_err());
        // open_shared 共享同一份 Arc 缓冲，has / has_file 按 O(1) 索引查询。
        let shared = Arc::new(b);
        let ps = Package::open_shared(Arc::clone(&shared)).unwrap();
        assert!(Arc::ptr_eq(&ps.bytes, &shared));
        assert!(ps.has("T\\0.KTX") && !ps.has("missing.ktx"));
        assert!(ps.has_file("m/x.motion3.json").unwrap() && !ps.has_file("m/none.motion3.json").unwrap());
    }
}
