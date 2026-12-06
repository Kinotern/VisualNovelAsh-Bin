//! Live2D 的包在工作目录里的流程（`l2d export / import / info / flow`），各引擎共用：引擎只管找出包、读字节、回封。
//!
//! ```text
//! model\unpack\<封包>\<成员>\<包里的文件>        原样拆开（JSON、moc3、贴图、声音……）
//! model\txt\<封包>\<成员>\<包里的文件>.toml      moc3、JSON 的 TOML 原稿（重新导出覆盖）
//! model\wk\<封包>\<成员>\<包里的文件>.toml       工作稿：编回读这里（没有的从 txt 复制，已有的不覆盖）
//! model\out\<封包>\<成员>                        编回的包（未封包；引擎另外回封到 archive\out）
//! model\flow\<封包>\<成员>.toml                  信息流（只供查看）
//! ```
//! 贴图走图片的修图流程（`pic\png` → `pic\fix_finish` → `pic convert` → `pic\new`）；编回以 `pic\new` 里的包为底
//! （有的话），所以先换贴图、再改 moc3 / JSON 也都在。

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use vnab_core::log::{Pairs, Table, count, size};
use vnab_core::workplace::{self, Text};
use vnab_core::{Task, tr, trf};

use super::flow;
use super::json_toml::{self, Kind};
use super::moc3::Moc3;
use super::package::{self, ByteBuf, FileKind, Package};
use super::raw;

/// 一个包：所在封包在工作目录里的名字（引擎给的，同 `pic\png\<封包>`），成员名。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub archive: String,
    pub name: String,
}

impl Member {
    pub fn new(archive: impl Into<String>, name: impl Into<String>) -> Self {
        Self { archive: archive.into(), name: name.into() }
    }

    /// 相对各目录的 `<封包>\<成员>`。
    pub fn sub(&self) -> Result<PathBuf> {
        workplace::join_member(&workplace::join_member(Path::new(""), &self.archive)?, &self.name)
    }

    pub fn unpack(&self, work: &Path) -> Result<PathBuf> {
        workplace::join_rel(&workplace::MODEL_UNPACK.under(work), self.sub()?)
    }

    pub fn txt(&self, work: &Path) -> Result<PathBuf> {
        workplace::join_rel(&Text::Model.txt().under(work), self.sub()?)
    }

    pub fn wk(&self, work: &Path) -> Result<PathBuf> {
        workplace::join_rel(&Text::Model.wk().under(work), self.sub()?)
    }

    pub fn out(&self, work: &Path) -> Result<PathBuf> {
        workplace::join_rel(&workplace::MODEL_OUT.under(work), self.sub()?)
    }

    pub fn flow(&self, work: &Path) -> Result<PathBuf> {
        let sub = self.sub()?;
        let name = format!("{}.toml", sub.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
        workplace::join_rel(&workplace::MODEL_FLOW.under(work), sub.with_file_name(name))
    }

    /// 导出过（`model\txt` 或 `model\wk` 里有它）。
    pub fn exported(&self, work: &Path) -> Result<bool> {
        Ok(self.txt(work)?.is_dir() || self.wk(work)?.is_dir())
    }
}

/// 包里的名字 → 目录下的路径。
fn under(dir: &Path, name: &str) -> Result<PathBuf> {
    workplace::join_member(dir, name)
}

/// 导出一个包的结果。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Exported {
    /// 拆开的文件、导出成 TOML 的文件。
    pub files: usize,
    pub texts: usize,
}

/// 导出：先在内存中全部验证并生成拆包、TOML 原稿与信息流，全部成功后再批量写盘。
pub fn export(work: &Path, m: &Member, bytes: Vec<u8>) -> Result<Exported> {
    let p = Package::open(bytes)?;
    let (unpack, txt, flow_path) = (m.unpack(work)?, m.txt(work)?, m.flow(work)?);
    let mut pending: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut out = Exported::default();
    for name in p.names() {
        let b = p.read(name)?;
        let unpack_path = under(&unpack, name)?;
        if let Some(text) = package::to_text(name, &b)? {
            let txt_path = under(&txt, &package::text_name(name))?;
            pending.push((txt_path, text.into_bytes()));
            out.texts += 1;
        }
        pending.push((unpack_path, b));
        out.files += 1;
    }
    let f = flow::of_package(&p)?;
    pending.push((flow_path, f.to_toml().into_bytes()));
    for (path, data) in pending {
        vnab_core::fsx::write(&path, &data)?;
    }
    Ok(out)
}

/// 独立 `.moc3` 字节 → TOML 文本（含无损往返校验）。
pub fn export_moc3_toml(bytes: &[u8]) -> Result<String> {
    let raw = raw::Raw::parse(bytes)?;
    let text = super::moc3_toml::to_toml(&raw)?;
    let again = super::moc3_toml::from_toml(&text).and_then(|r| r.write())?;
    ensure!(again == bytes, "moc3: written back from the text it differs from the file");
    Ok(text)
}

/// 独立 `.moc3` TOML 文本 → `.moc3` 字节（含 Core 结构一致性校验）。
pub fn import_moc3_toml(toml_text: &str) -> Result<Vec<u8>> {
    let raw = super::moc3_toml::from_toml(toml_text)?;
    Moc3::from_raw(&raw)?;
    raw.write()
}

/// 编回一个包的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Built {
    /// 和原来的包一样。
    Same,
    /// 新的包、换了的文件、要提醒的地方（计数和内容不一致……）。
    Changed { bytes: Vec<u8>, files: Vec<String>, notes: Vec<String> },
}

fn is_audio_asset(name: &str) -> bool {
    let low = name.to_ascii_lowercase();
    [".wav", ".ogg", ".mp3", ".m4a", ".opus", ".flac", ".aac"].iter().any(|ext| low.ends_with(ext))
}

fn validate_raw_entry(name: &str, kind: FileKind, bytes: &[u8], in_package: bool, notes: &mut Vec<String>) -> Result<()> {
    match kind {
        FileKind::Moc3 => {
            Moc3::parse(bytes).with_context(|| name.to_owned())?;
        }
        FileKind::Json(k) => {
            json_toml::read(k, bytes).with_context(|| name.to_owned())?;
            for (key, said, actual) in json_toml::meta_problems(k, bytes)? {
                notes.push(trf!("{name}：Meta.{key} 是 {said}，内容里是 {actual}", "{name}: Meta.{key} is {said}, the content has {actual}"));
            }
        }
        FileKind::Texture => {
            ensure!(
                crate::texture::is_ktx(bytes)
                    || bytes.starts_with(b"\x89PNG\r\n\x1a\n")
                    || bytes.starts_with(&[0xFF, 0xD8, 0xFF])
                    || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
                    || bytes.starts_with(b"BM"),
                "{}",
                trf!(
                    "{name}：不是受支持的贴图格式（需为有效 KTX / PNG / JPEG / WebP / BMP 文件头）",
                    "{name}: not a supported texture format (invalid image/KTX header)"
                )
            );
        }
        FileKind::Other => {
            ensure!(in_package || is_audio_asset(name), "{}", trf!("{name}：工作稿里存在未识别的文件", "{name}: unrecognized file in the model working copy"));
        }
    }
    Ok(())
}

/// 编回：`model\wk` 里的 TOML（首次尚未建工作稿时从 `model\txt` 复制）与合法原始资产文件编成 moc3 / JSON / 资产，
/// 通过增量操作（替换 / 新增 / 删除）写入 `base`（`pic\new` 里的包，没有就是原来的）。
/// 和 `original` 一样的给 [`Built::Same`]，不一样的写到 `model\out` 并给新的包。
/// 工作稿里存在未识别的杂项文件或重复条目时报错。
pub fn import(work: &Path, m: &Member, original: &[u8], base: Vec<u8>, task: &Task) -> Result<Built> {
    let wk_target = m.wk(work)?;
    let wk =
        if wk_target.is_dir() && !workplace::files_under(&wk_target)?.is_empty() { wk_target } else { workplace::wk_dir(work, Text::Model, &m.sub()?, task)? };
    let p = Package::open(base)?;
    let mut replace = BTreeMap::new();
    let mut add = BTreeMap::new();
    let mut remove = BTreeSet::new();
    let mut seen_entries = BTreeSet::new();
    let mut changed_files = Vec::new();
    let mut notes = Vec::new();

    for rel in workplace::files_under(&wk)? {
        let shown = rel.to_string_lossy().replace('\\', "/");
        if let Some(file) = package::file_of_text(&shown) {
            let kind = FileKind::of(file).with_context(|| shown.clone())?;
            ensure!(kind.is_text(), "{}", trf!("{shown}：{file} 不是 moc3 或 Live2D JSON", "{shown}: {file} is neither moc3 nor Live2D JSON"));
            let text = vnab_core::fsx::read_text(&wk.join(&rel))?;
            let new = package::from_text(file, &text).with_context(|| shown.clone())?;
            if let FileKind::Json(k) = kind {
                for (key, said, actual) in json_toml::meta_problems(k, &new)? {
                    notes.push(trf!("{file}：Meta.{key} 是 {said}，内容里是 {actual}", "{file}: Meta.{key} is {said}, the content has {actual}"));
                }
            }
            if let Some(existing) = p.names().find(|n| n.eq_ignore_ascii_case(file)).map(str::to_owned) {
                ensure!(
                    seen_entries.insert(existing.to_lowercase()),
                    "{}",
                    trf!("{shown}：工作稿里重复提供了 {existing}", "{shown}: duplicate entry for {existing} in working copy")
                );
                if new != p.read(&existing)? {
                    changed_files.push(existing.clone());
                    replace.insert(existing, new);
                }
            } else {
                ensure!(
                    seen_entries.insert(file.to_lowercase()),
                    "{}",
                    trf!("{shown}：工作稿里重复提供了 {file}", "{shown}: duplicate entry for {file} in working copy")
                );
                changed_files.push(file.to_owned());
                add.insert(file.to_owned(), new);
            }
        } else {
            let kind = FileKind::of(&shown).with_context(|| shown.clone())?;
            let raw_bytes = vnab_core::fsx::read(&wk.join(&rel))?;
            let existing = p.names().find(|n| n.eq_ignore_ascii_case(&shown)).map(str::to_owned);
            validate_raw_entry(&shown, kind, &raw_bytes, existing.is_some(), &mut notes)?;
            if let Some(existing) = existing {
                ensure!(
                    seen_entries.insert(existing.to_lowercase()),
                    "{}",
                    trf!("{shown}：工作稿里重复提供了 {existing}", "{shown}: duplicate entry for {existing} in working copy")
                );
                if raw_bytes != p.read(&existing)? {
                    changed_files.push(existing.clone());
                    replace.insert(existing, raw_bytes);
                }
            } else {
                ensure!(
                    seen_entries.insert(shown.to_lowercase()),
                    "{}",
                    trf!("{shown}：工作稿里重复提供了 {shown}", "{shown}: duplicate entry for {shown} in working copy")
                );
                changed_files.push(shown.clone());
                add.insert(shown, raw_bytes);
            }
        }
    }

    for name in p.names() {
        if FileKind::of(name)?.is_text() && !seen_entries.contains(&name.to_lowercase()) {
            remove.insert(name.to_owned());
            changed_files.push(name.to_owned());
        }
    }

    let bytes = p.rebuild_with_ops(&replace, &add, &remove)?;
    if bytes == original {
        return Ok(Built::Same);
    }
    changed_files.sort();
    vnab_core::fsx::write(&m.out(work)?, &bytes)?;
    Ok(Built::Changed { bytes, files: changed_files, notes })
}

/// 概览：键值块（模型、moc3 的各项个数、引用的文件）和文件表。
pub fn info<B: ByteBuf>(p: &Package<B>, title: &str) -> Result<(Pairs, Table)> {
    let model3 = p.model3()?;
    let m = json_toml::read(Kind::Model, &p.read(model3)?)?;
    let refs = m.get("FileReferences").context("model3.json: FileReferences")?;
    let moc_name = refs.get("Moc").and_then(super::json::Json::as_str).context("model3.json: Moc")?;
    let raw = raw::Raw::parse(&p.file(moc_name)?).with_context(|| moc_name.to_owned())?;
    let moc = Moc3::from_raw(&raw)?;
    let c = raw.counts()?;
    let mut kv = Pairs::new(title);
    kv.add(tr!("模型", "Model"), model3);
    kv.add("moc3", trf!("{moc_name} — Cubism {}，文件版本 {}", "{moc_name} — Cubism {}, file version {}", raw::version_name(raw.version), raw.version));
    let cv = &raw.canvas;
    kv.add(tr!("画布", "Canvas"), trf!("{} × {}，每单位 {} 像素", "{} × {}, {} pixels per unit", cv.size[0], cv.size[1], cv.pixels_per_unit));
    let blend = moc.parameters.kind.iter().filter(|k| **k == 1).count();
    kv.add(tr!("参数", "Parameters"), trf!("{}，其中融合形状 {}", "{}, {} of them blend shapes", count(c[5]), count(blend)));
    kv.add(tr!("部件", "Parts"), count(c[0]));
    kv.add(tr!("变形器", "Deformers"), trf!("{}：弯曲 {}，旋转 {}", "{}: warp {}, rotation {}", count(c[1]), count(c[2]), count(c[3])));
    kv.add(tr!("网格", "Art meshes"), trf!("{}，顶点 {}", "{}, {} vertices", count(c[4]), count(c[15] / 2)));
    kv.add(tr!("关键形", "Keyforms"), count(c[6] + c[7] + c[8] + c[9]));
    kv.add(tr!("胶合", "Glues"), count(c[20]));
    kv.add(tr!("绘制次序组", "Draw order groups"), count(c[18]));
    let list = |k: &str| refs.get(k).map(super::json::Json::as_arr).unwrap_or_default().len();
    let motions: usize = match refs.get("Motions") {
        Some(super::json::Json::Obj(g)) => g.iter().map(|(_, v)| v.as_arr().len()).sum(),
        _ => 0,
    };
    kv.add(tr!("贴图", "Textures"), count(list("Textures")));
    kv.add(tr!("动作", "Motions"), count(motions));
    kv.add(tr!("表情", "Expressions"), count(list("Expressions")));
    for (k, label) in [
        ("Physics", tr!("物理", "Physics")),
        ("Pose", tr!("姿势", "Pose")),
        ("UserData", tr!("用户数据", "User data")),
        ("DisplayInfo", tr!("显示信息", "Display info")),
    ] {
        if let Some(f) = refs.get(k).and_then(super::json::Json::as_str) {
            kv.add(label, f);
        }
    }
    let mut t = Table::new(&[tr!("文件", "File"), tr!("种类", "Kind"), tr!("大小>", "Size>")]);
    for e in &p.zip.entries {
        let kind = match FileKind::of(&e.name)? {
            FileKind::Moc3 => "moc3".to_owned(),
            FileKind::Json(k) => k.suffix().trim_start_matches('.').to_owned(),
            FileKind::Texture => tr!("贴图", "texture").to_owned(),
            FileKind::Other => tr!("其他", "other").to_owned(),
        };
        t.row([e.name.clone(), kind, size(e.size)]);
    }
    Ok((kv, t))
}

/// 信息流的表：每个参数直接 / 经由变形器驱动多少对象，谁写它。`param` 给了就只看这个参数，列出对象的名字。
pub fn flow_table(f: &flow::Flow, param: Option<&str>) -> Result<Table> {
    let n = |v: &[String]| count(v.len());
    if let Some(id) = param {
        let p = f.parameters.iter().find(|p| p.id == id).with_context(|| trf!("模型里没有参数 {id}", "the model has no parameter {id}"))?;
        let mut t = Table::new(&[tr!("关系", "Relation"), tr!("个数>", "Count>"), tr!("对象", "Objects")]);
        for (label, v) in [
            (tr!("部件", "Parts"), &p.parts),
            (tr!("变形器", "Deformers"), &p.deformers),
            (tr!("网格", "Art meshes"), &p.art_meshes),
            (tr!("经由变形器的网格", "Art meshes through deformers"), &p.art_meshes_through),
            (tr!("胶合", "Glues"), &p.glues),
            (tr!("融合形状：弯曲变形器", "Blend shapes: warp deformers"), &p.blend_warps),
            (tr!("融合形状：网格", "Blend shapes: art meshes"), &p.blend_meshes),
            (tr!("融合形状：约束", "Blend shapes: constraints"), &p.blend_constraints),
            (tr!("物理的输入", "Physics inputs"), &p.physics_in),
            (tr!("物理的输出", "Physics outputs"), &p.physics_out),
            (tr!("动作", "Motions"), &p.motions),
            (tr!("表情", "Expressions"), &p.expressions),
            (tr!("参数组", "Groups"), &p.groups),
        ] {
            if !v.is_empty() {
                t.row([label.to_owned(), n(v), v.join(tr!("，", ", "))]);
            }
        }
        return Ok(t);
    }
    let mut t = Table::new(&[
        tr!("参数", "Parameter"),
        tr!("部件>", "Parts>"),
        tr!("变形器>", "Deformers>"),
        tr!("网格>", "Meshes>"),
        tr!("经由变形器>", "Through deformers>"),
        tr!("物理输入>", "Physics in>"),
        tr!("物理输出>", "Physics out>"),
        tr!("动作>", "Motions>"),
    ]);
    for p in &f.parameters {
        t.row([p.id.clone(), n(&p.parts), n(&p.deformers), n(&p.art_meshes), n(&p.art_meshes_through), n(&p.physics_in), n(&p.physics_out), n(&p.motions)]);
    }
    Ok(t)
}

/// 包里贴图在 `pic\png\<封包>\<成员>\` 里的名字：包里的路径去掉扩展名（和 `pic export` 一样）。
pub fn texture_keys<B: ByteBuf>(p: &Package<B>) -> Vec<String> {
    p.names().filter(|n| FileKind::of(n).is_ok_and(|k| k == FileKind::Texture)).map(|n| n.rsplit_once('.').map_or(n, |x| x.0).to_owned()).collect()
}

/// `pic convert`：`dir`（`pic\fix_finish\<封包>\<成员>\`）里改过的 PNG 换进包里的贴图（KTX 照原格式编，PNG 由引擎照原样编）。
/// 目录里不匹配任何贴图的文件报错。返回新的包；一张都没变的给 None。
pub fn convert_textures(bytes: Vec<u8>, dir: &Path, decode_png: &package::DecodePng<'_>, encode_png: &package::EncodePng<'_>) -> Result<Option<Vec<u8>>> {
    let p = Package::open(bytes)?;
    let keys = texture_keys(&p);
    let mut pictures = Vec::new();
    let mut stray = Vec::new();
    fn strip_png(s: &str) -> Option<&str> {
        let n = s.len().checked_sub(4)?;
        s.get(n..)?.eq_ignore_ascii_case(".png").then_some(&s[..n])
    }
    for rel in workplace::files_under(dir)? {
        let shown = rel.to_string_lossy().replace('\\', "/");
        let Some(key) = strip_png(&shown).filter(|k| keys.iter().any(|x| x.eq_ignore_ascii_case(k))) else {
            stray.push(shown);
            continue;
        };
        let img = decode_png(&vnab_core::fsx::read(&dir.join(&rel))?).with_context(|| shown.clone())?;
        pictures.push((key.to_owned(), img));
    }
    if !stray.is_empty() {
        bail!("{}", trf!("这些文件不匹配包里的任何贴图：{}", "these files match no texture in the package: {}", stray.join(tr!("，", ", "))));
    }
    let changes = package::replace_textures(&p, &pictures, decode_png, encode_png)?;
    if changes.is_empty() {
        return Ok(None);
    }
    Ok(Some(p.rebuild(&changes)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn export_edit_import() {
        let t = Tmp(std::env::temp_dir().join(format!("vnab-l2d-work-{}", std::process::id())));
        let w = &t.0;
        let b = package::tests::sample();
        let m = Member::new("data", "live2d/a.l2d");
        let e = export(w, &m, b.clone()).unwrap();
        assert_eq!((e.files, e.texts), (6, 5));
        assert!(m.unpack(w).unwrap().join("t").join("0.ktx").is_file());
        assert!(m.txt(w).unwrap().join("a.moc3.toml").is_file());
        assert!(m.flow(w).unwrap().ends_with(Path::new("live2d").join("a.l2d.toml")) && m.flow(w).unwrap().is_file());
        // 不改：一样。
        let task = Task::silent();
        assert_eq!(import(w, &m, &b, b.clone(), &task).unwrap(), Built::Same);
        // 改工作稿：只换改过的文件，写 model\out。
        let wk = m.wk(w).unwrap().join("m").join("x.motion3.json.toml");
        let text = std::fs::read_to_string(&wk).unwrap().replace("[0, 1, 1]", "[0, 1, 0.5]").replace("CurveCount = 1", "CurveCount = 2");
        std::fs::write(&wk, text).unwrap();
        let Built::Changed { bytes, files, notes } = import(w, &m, &b, b.clone(), &task).unwrap() else { panic!("not changed") };
        assert_eq!(files, ["m/x.motion3.json"]);
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(std::fs::read(m.out(w).unwrap()).unwrap(), bytes);
        // 工作稿里多出不认识的文件：报错。
        std::fs::write(m.wk(w).unwrap().join("x.txt"), b"?").unwrap();
        assert!(import(w, &m, &b, b.clone(), &task).is_err());
        let p = Package::open(b).unwrap();
        let (kv, files) = info(&p, "a").unwrap();
        assert!(!kv.is_empty() && files.rows.len() == 6);
        let f = flow::of_package(&p).unwrap();
        assert_eq!(flow_table(&f, None).unwrap().rows.len(), 1);
        assert!(flow_table(&f, Some("Param")).is_ok() && flow_table(&f, Some("Nope")).is_err());
        assert_eq!(texture_keys(&p), ["t/0"]);
        // convert_textures 大小写不敏感剥离 .PNG。
        let tex_dir = w.join("fix_upper");
        std::fs::create_dir_all(tex_dir.join("t")).unwrap();
        std::fs::write(tex_dir.join("t").join("0.PNG"), b"fake-png").unwrap();
        let blue = crate::texture::Image { width: 4, height: 4, rgba: [0, 0, 255, 255].repeat(16) };
        let dec = |_: &[u8]| Ok(blue.clone());
        let enc = |_: &crate::texture::Image, _: &[u8]| bail!("unused");
        assert!(convert_textures(p.bytes.clone(), &tex_dir, &dec, &enc).unwrap().is_some());
        // export 遇到坏包时全部在内存中失败，不留下半成品目录。
        let bad_m = Member::new("data", "live2d/bad.l2d");
        let bad_zip = crate::zip::tests::build(&[("a.model3.json", b"{", false)]);
        assert!(export(w, &bad_m, bad_zip).is_err());
        assert!(!bad_m.unpack(w).unwrap().exists());
        assert!(!bad_m.txt(w).unwrap().exists());
        assert!(!bad_m.flow(w).unwrap().exists());
    }

    #[test]
    fn standalone_moc3_toml_and_free_add_delete_import() {
        // 独立 `.moc3` 的 TOML 往返与编辑验证。
        let moc_bytes = super::super::moc3::tests::sample();
        let toml_text = export_moc3_toml(&moc_bytes).unwrap();
        assert_eq!(import_moc3_toml(&toml_text).unwrap(), moc_bytes);
        let edited_toml = toml_text.replacen("max = 1.0", "max = 2.5", 1);
        let edited_moc = import_moc3_toml(&edited_toml).unwrap();
        assert_eq!(Moc3::parse(&edited_moc).unwrap().parameters.max[0], 2.5);
        assert!(import_moc3_toml("not valid toml = [").is_err());

        // 在 `model\wk` 中自由增删：删除已有动作 TOML，新增表情 TOML、原始 JSON 表情及 WAV 音频。
        let t = Tmp(std::env::temp_dir().join(format!("vnab-l2d-free-{}", std::process::id())));
        let w = &t.0;
        let b = package::tests::sample();
        let m = Member::new("data", "live2d/a.l2d");
        export(w, &m, b.clone()).unwrap();
        let task = Task::silent();
        assert_eq!(import(w, &m, &b, b.clone(), &task).unwrap(), Built::Same);

        let wk_root = m.wk(w).unwrap();
        std::fs::remove_file(wk_root.join("m").join("x.motion3.json.toml")).unwrap();
        vnab_core::fsx::write(
            &wk_root.join("e").join("smile.exp3.json.toml"),
            b"[json]\nbom = false\nnewline = \"lf\"\nfinal_newline = false\n\n[data]\nType = \"Live2D Expression\"\nParameters = []\n",
        )
        .unwrap();
        vnab_core::fsx::write(&wk_root.join("e").join("wink.exp3.json"), br#"{"Type":"Live2D Expression","Parameters":[{"Id":"Param","Value":0.5}]}"#).unwrap();
        vnab_core::fsx::write(&wk_root.join("se").join("voice.wav"), b"RIFFdemo").unwrap();

        let Built::Changed { bytes, files, .. } = import(w, &m, &b, b.clone(), &task).unwrap() else { panic!("expected Changed") };
        assert_eq!(files, vec!["e/smile.exp3.json", "e/wink.exp3.json", "m/x.motion3.json", "se/voice.wav"]);

        let rebuilt = Package::open(bytes).unwrap();
        assert!(rebuilt.zip.find("m/x.motion3.json").is_none());
        assert!(rebuilt.zip.find("e/smile.exp3.json").is_some());
        assert!(rebuilt.zip.find("e/wink.exp3.json").is_some());
        assert_eq!(rebuilt.read("se/voice.wav").unwrap(), b"RIFFdemo");
        assert!(rebuilt.zip.find("t/0.ktx").is_some());

        // `model\wk` 中出现无效原始 JSON 时必须报错。
        vnab_core::fsx::write(&wk_root.join("e").join("bad.exp3.json"), b"{}").unwrap();
        assert!(import(w, &m, &b, b.clone(), &task).is_err());
    }
}
