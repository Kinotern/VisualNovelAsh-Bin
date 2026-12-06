//! 图片的修图流程（工作目录的结构见 [`vnab_core::workplace`]、[`vnab_kit::pic`]）：
//!
//! ```text
//! pic\png\<封包>\<成员>.png          导出的 PNG（全部）；动画是 <成员>\ 目录，每帧一张 <名字>_0000.png
//! pic\fix_finish\<封包>\<成员>.png   修好的 PNG（用户放；动画放 <成员>\ 目录，按文件名排序是各帧）
//! pic\new\<封包>\<成员>              `pic convert` 按原成员转回的原格式文件；`pic import` 读这里回封到 archive\out
//! ```
//!
//! 转回只依据游戏封包里的原成员和 PNG。不匹配任何成员的 PNG、有一张转不了，都报错，pic\new 不动。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use vnab_core::workplace;
use vnab_kit::pic::{Job, Shape};

use super::png::{self as pngio, Level};
use super::{Kind, decode};
use crate::link::{Archive, PackOptions};

fn stem_path(rel: &str) -> String {
    match rel.rfind('.') {
        Some(i) if !rel[i..].contains('/') => rel[..i].to_owned(),
        _ => rel.to_owned(),
    }
}

fn file_stem(rel: &str) -> String {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    stem_path(name)
}

/// `--only` 的名字表里有没有它（`\` 和 `/` 一样、不分大小写、可不带扩展名）；表空 = 全要。
pub fn wanted(only: &[String], name: &str) -> bool {
    let n = name.replace('\\', "/").to_lowercase();
    only.is_empty()
        || only.iter().any(|o| {
            let o = o.replace('\\', "/").to_lowercase();
            o == n || o == stem_path(&n)
        })
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ExportStats {
    pub pictures: usize,
    pub frames: usize,
    /// 文件头不是图片的成员（声音、脚本……）。
    pub skipped: usize,
    /// 封包不完整：条目表在这个偏移处被截断，只导出了前面完整的成员。
    pub truncated: Option<usize>,
}

/// 这个条目可能是图片：不压缩的看载荷开头（加密只动像素区，文件头是明文），压缩的要解开才知道。
fn may_be_picture(e: &crate::link::Entry, payload: &[u8], version: u8) -> bool {
    e.is_bmr(version) || e.is_lzss(version) || Kind::detect(payload).is_some()
}

/// 封包名：游戏目录里 `<封包>.arc` 的 `<封包>`（工作目录里按它分）。
pub fn arc_name(arc_path: &Path) -> String {
    arc_path.file_stem().unwrap_or_default().to_string_lossy().into_owned()
}

/// 只读映射一个封包。
fn map(arc_path: &Path) -> Result<crate::link::MappedFile> {
    crate::link::map(arc_path)
}

/// 导出一个封包的图片（看每个成员的文件头）到 `pic\png\<封包>\`：单张写 `<成员>.png`，动画写 `<成员>\` 目录。
/// 返回统计与失败的成员。
pub fn export_archive(
    arc_path: &Path, work: &Path, key: Option<&[u8]>, level: Level, only: &[String], task: &vnab_core::Task,
) -> Result<(ExportStats, Vec<(String, anyhow::Error)>)> {
    let bytes = map(arc_path)?;
    // 被截断的封包：导出前面完整的成员（命令最后算失败）。
    let arc = Archive::parse_partial(&bytes).with_context(|| trf!("解析 {} 失败", "failed to parse {}", arc_path.display()))?;
    let arc_name = arc_name(arc_path);
    // --only：只导出这些成员（空 = 全部），并逐项检查每项都命中。
    if !only.is_empty() {
        let missing: Vec<&str> = only.iter().filter(|o| !arc.entries.iter().any(|e| wanted(std::slice::from_ref(*o), &e.path()))).map(String::as_str).collect();
        if !missing.is_empty() {
            bail!("{}", trf!("{arc_name} 里没有 {}", "{arc_name} has no {}", missing.join(", ")));
        }
    }
    let selected: Vec<usize> = (0..arc.entries.len()).filter(|&i| wanted(only, &arc.entries[i].path())).collect();
    // 先查输出路径冲突（Windows 不分大小写），免得后写的图悄悄覆盖先写的。
    let mut seen: HashMap<String, &str> = HashMap::new();
    for &i in &selected {
        let e = &arc.entries[i];
        let key = e.path().to_lowercase();
        if let Some(first) = seen.insert(key, &e.name) {
            bail!(
                "{}",
                trf!(
                    "{arc_name} 里的条目“{first}”和“{}”会导出到同一个位置（路径只差大小写或完全相同）",
                    "entries \"{first}\" and \"{}\" in {arc_name} would export to the same path (identical or differ only in case)",
                    e.name
                )
            );
        }
    }
    task.set_total(selected.len() as u64);
    let results: Vec<Result<Option<usize>>> = selected
        .par_iter()
        .map(|&i| {
            let e = &arc.entries[i];
            let r = (|| -> Result<Option<usize>> {
                task.check()?;
                let payload = arc.payload(&bytes, e);
                if !may_be_picture(e, payload, arc.version) {
                    return Ok(None);
                }
                let data = e.decode(payload, arc.version, key)?;
                let Some(kind) = Kind::detect(&data) else { return Ok(None) };
                let rel = e.path();
                if kind.animated() {
                    let dir = workplace::pic_png_dir(work, &arc_name, &rel)?;
                    let count = super::anm::export_dir(&data, &dir, &file_stem(&rel), level).with_context(|| format!("{arc_name}/{rel}"))?;
                    Ok(Some(count))
                } else {
                    let d = decode(&data).with_context(|| format!("{arc_name}/{rel}"))?;
                    let out_png = workplace::pic_png(work, &arc_name, &rel)?;
                    crate::fsx::write(&out_png, &pngio::encode(&d.frames[0], level)?)?;
                    if kind.has_offset()
                        && let Some(meta_path) = super::sidecar_meta_path(&out_png)
                    {
                        crate::fsx::write(&meta_path, super::format_static_meta(&d.info)?.as_bytes())?;
                    }
                    Ok(Some(d.frames.len()))
                }
            })();
            task.advance(1);
            r
        })
        .collect();
    task.check()?;
    let mut stats = ExportStats { truncated: arc.truncated, ..Default::default() };
    let mut errors = Vec::new();
    for (&i, r) in selected.iter().zip(results) {
        match r {
            Ok(Some(frames)) => {
                stats.pictures += 1;
                stats.frames += frames;
            }
            Ok(None) => stats.skipped += 1,
            Err(e) => errors.push((arc.entries[i].name.clone(), e)),
        }
    }
    Ok((stats, errors))
}

/// `pic\fix_finish\<封包>` 里的文件可能对应的成员名（小写）：`<成员>.png` 的 `<成员>`，以及每一层上级目录（动画的 `<成员>\`）。
fn candidates(work: &Path, arc: &str) -> Result<std::collections::HashSet<String>> {
    let mut out = std::collections::HashSet::new();
    let dir = workplace::join_member(&workplace::PIC_FIX_FINISH.under(work), arc)?;
    for f in workplace::files_under(&dir)? {
        let rel = f.components().map(|c| c.as_os_str().to_string_lossy().into_owned()).collect::<Vec<_>>().join("/").to_lowercase();
        if let Some(m) = rel.strip_suffix(".png").or_else(|| rel.strip_suffix(".meta.toml")) {
            out.insert(m.to_owned());
        }
        let mut at = rel.as_str();
        while let Some((parent, _)) = at.rsplit_once('/') {
            out.insert(parent.to_owned());
            at = parent;
        }
    }
    Ok(out)
}

/// 预打开的封包（只读映射 + 条目表 + 成员路径小写哈希索引），供 `pic convert` 批处理单次打开并并发复用。
pub struct OpenedArchive {
    path: PathBuf,
    map: crate::link::MappedFile,
    archive: Archive,
    by_path: HashMap<String, usize>,
}

impl OpenedArchive {
    /// 打开并建立成员路径索引。
    pub fn open(arc_path: &Path) -> Result<Self> {
        let map = map(arc_path)?;
        let archive = Archive::parse(&map).with_context(|| trf!("解析 {} 失败", "failed to parse {}", arc_path.display()))?;
        let mut by_path = HashMap::with_capacity(archive.entries.len());
        for (i, e) in archive.entries.iter().enumerate() {
            by_path.entry(e.path().to_lowercase()).or_insert(i);
        }
        Ok(Self { path: arc_path.to_path_buf(), map, archive, by_path })
    }

    /// 找出 `fix_finish` 中可能用到的图成员及其形状（单张 / 动画目录）。
    pub fn members(&self, work: &Path, key: Option<&[u8]>) -> Result<Vec<(String, Shape)>> {
        let wanted = candidates(work, &arc_name(&self.path))?;
        let mut out = Vec::new();
        for e in &self.archive.entries {
            let rel = e.path();
            if !wanted.contains(&rel.to_lowercase()) {
                continue;
            }
            let data = e.decode(self.archive.payload(&self.map, e), self.archive.version, key).with_context(|| e.name.clone())?;
            if let Some(kind) = Kind::detect(&data) {
                out.push((rel, if kind.animated() { Shape::Folder } else { Shape::Single }));
            }
        }
        Ok(out)
    }

    /// 按成员路径（O(1) 哈希查表）解码原文件。
    pub fn original(&self, member: &str, key: Option<&[u8]>) -> Result<Vec<u8>> {
        let m = member.replace('\\', "/").to_lowercase();
        let &idx = self.by_path.get(&m).with_context(|| trf!("{} 里没有 {member}", "{} has no {member}", self.path.display()))?;
        let e = &self.archive.entries[idx];
        e.decode(self.archive.payload(&self.map, e), self.archive.version, key)
    }
}

/// 游戏封包 `arc_path` 里 fix_finish 可能用到的图成员和样子（单张 / 动画目录）。只解开名字匹配的成员。
pub fn members(arc_path: &Path, work: &Path, key: Option<&[u8]>) -> Result<Vec<(String, Shape)>> {
    OpenedArchive::open(arc_path)?.members(work, key)
}

/// 游戏封包里一个成员解开（解密、解压）后的原文件。
pub fn original(arc_path: &Path, member: &str, key: Option<&[u8]>) -> Result<Vec<u8>> {
    OpenedArchive::open(arc_path)?.original(member, key)
}

/// 一项转回：按原成员 `orig` 的格式把 fix_finish 里的 PNG（含可选 `.meta.toml`；动画使用 `frames.toml` + `program.toml` 目录）写回去。
/// 返回 (新文件, 和原图一样)。
pub fn convert_one(orig: &[u8], job: &Job) -> Result<(Vec<u8>, bool)> {
    let out = match job.shape {
        Shape::Single => {
            let frame = pngio::read(&job.path)?;
            let meta = super::sidecar_meta_path(&job.path).map(|p| super::read_static_meta(&p)).transpose()?.flatten();
            super::rebuild_static(orig, &frame, meta.as_ref())?
        }
        Shape::Folder => super::anm::rebuild_from_dir(orig, &job.path)?,
    };
    let same = out == orig;
    Ok((out, same))
}

/// 列出几项（最多 15 行）。
fn listed(items: &[String]) -> String {
    let mut s: String = items.iter().take(15).map(|l| format!("\n  {l}")).collect();
    if items.len() > 15 {
        s.push_str(&trf!("\n  …… 共 {} 项", "\n  … {} in total", items.len()));
    }
    s
}

#[derive(Debug, Default, Clone, Copy)]
pub struct PackStats {
    pub replaced: usize,
    pub entries: usize,
}

/// 同 [`pack_archive`]，但按需通过 `get_key` 取密钥（如 `--no-encrypt` 且没有需解密的未替换加密条目时完全不读密钥）。
pub fn pack_archive_with_key(
    arc_path: &Path, replacements: &[(String, PathBuf)], out: &Path, mut get_key: impl FnMut() -> Result<Option<Vec<u8>>>, opts: PackOptions,
    task: &vnab_core::Task,
) -> Result<PackStats> {
    let bytes = map(arc_path)?;
    let mut arc = Archive::parse(&bytes).with_context(|| trf!("解析 {} 失败", "failed to parse {}", arc_path.display()))?;
    let mut bad = Vec::new();
    let mut lookup: HashMap<String, &PathBuf> = HashMap::new();
    let mut counts: HashMap<String, usize> = HashMap::with_capacity(arc.entries.len());
    for e in &arc.entries {
        *counts.entry(e.name.to_lowercase()).or_default() += 1;
    }
    for (n, p) in replacements {
        let n = n.replace('/', "\\");
        let lower = n.to_lowercase();
        match counts.get(&lower).copied().unwrap_or(0) {
            0 => bad.push(trf!("{}：封包里没有“{n}”", "{}: \"{n}\" is not in the archive", p.display())),
            1 => {}
            k => bad.push(tr!(
                format!("{}：封包里有 {k} 个“{n}”，不知道换哪个", p.display()),
                format!("{}: the archive has {k} {} named \"{n}\"", p.display(), vnab_core::log::noun(k, "members"))
            )),
        }
        if let Some(other) = lookup.insert(lower, p) {
            bad.push(trf!("{} 和 {} 都要换“{n}”", "{} and {} both replace \"{n}\"", other.display(), p.display()));
        }
    }
    if !bad.is_empty() {
        bail!(
            "{}",
            tr!(
                format!("有 {} 个文件打不进去，没有打包：{}", bad.len(), listed(&bad)),
                format!("{} {} cannot be packed; nothing was written: {}", bad.len(), vnab_core::log::noun(bad.len(), "files"), listed(&bad))
            )
        );
    }
    let old = arc.entries.clone();
    for e in &mut arc.entries {
        e.flags = e.flags_with(arc.version, opts);
    }
    let v = arc.version;
    let needs_key = arc
        .entries
        .iter()
        .zip(&old)
        .any(|(e, o)| if lookup.contains_key(&e.name.to_lowercase()) { e.is_keyed(v) } else { e.flags != o.flags && (o.is_keyed(v) || e.is_keyed(v)) });
    let key = if needs_key { get_key()? } else { None };
    let key = key.as_deref();
    let payloads: Vec<Result<(Option<Vec<u8>>, bool)>> = arc
        .entries
        .par_iter()
        .zip(old.par_iter())
        .map(|(e, o)| match lookup.get(&e.name.to_lowercase()) {
            Some(p) => {
                let data = crate::fsx::read(p)?;
                Ok((Some(e.encode(&data, v, key)?), true))
            }
            None if e.flags == o.flags => Ok((None, false)),
            None => {
                let plain = o.decode(arc.payload(&bytes, o), v, key)?;
                Ok((Some(e.encode(&plain, v, key)?), false))
            }
        })
        .collect();
    task.check()?;
    let mut stats = PackStats { entries: arc.entries.len(), ..Default::default() };
    let mut owned = Vec::with_capacity(payloads.len());
    for p in payloads {
        let (data, replaced) = p?;
        stats.replaced += usize::from(replaced);
        owned.push(data);
    }
    vnab_kit::incremental::atomic_write(out, move |tmp| {
        use std::io::Write;
        let refs: Vec<&[u8]> = owned
            .iter()
            .zip(&old)
            .map(|(data, o)| match data.as_deref() {
                Some(buf) => buf,
                None => arc.payload(&bytes, o),
            })
            .collect();
        let file = std::fs::File::create(tmp).with_context(|| trf!("无法写入 {}", "Cannot write {}", tmp.display()))?;
        let mut w = std::io::BufWriter::with_capacity(1 << 20, file);
        arc.write_to(&mut w, &refs)?;
        w.flush().with_context(|| trf!("无法写入 {}", "Cannot write {}", tmp.display()))?;
        Ok(())
    })?;
    Ok(stats)
}

/// 以游戏原封包为模板，把 pic\new 里的图片替换进去（按原 flags 重新加密 / 压缩）。`replacements` 是 (成员名, 文件)。
/// 封包里没有的、重名的替换文件报错，不写输出。`opts` 选择不压缩 / 不加密时，整个封包的条目都改成相应的存法（没替换的条目先解出来再按新 flags 写）。
pub fn pack_archive(
    arc_path: &Path, replacements: &[(String, PathBuf)], out: &Path, key: Option<&[u8]>, opts: PackOptions, task: &vnab_core::Task,
) -> Result<PackStats> {
    pack_archive_with_key(arc_path, replacements, out, || Ok(key.map(<[u8]>::to_vec)), opts, task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::link::{Entry, Timestamp};
    use crate::pic::Frame;
    use vnab_core::Task;
    use vnab_core::workplace::{PIC_FIX_FINISH, PIC_NEW, PIC_PNG};

    struct Dir(PathBuf);

    impl Dir {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("vnab-params-work-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// 1×1 的 24 位 BMP。
    fn bmp(v: u8) -> Vec<u8> {
        let mut b = vec![0u8; 54];
        b[..2].copy_from_slice(b"BM");
        b[10] = 54;
        b[14] = 40;
        b[18] = 1;
        b[22] = 1;
        b[28] = 24;
        b.extend([v, v, v, 0]);
        b
    }

    /// 一个封包：两张图、一个假的声音。导出到工作目录 `w` 的 pic\png。
    fn game(d: &Dir) -> (PathBuf, PathBuf) {
        let mut arc = Archive { version: 6, flags: 0, name_raw: Vec::new(), entries: Vec::new(), trailing: Vec::new(), truncated: None };
        for n in ["a.bmp", "b.bmp", "c.ogg"] {
            let e = Entry { name: n.into(), name_raw: arc.encode_name(n).unwrap(), reserved: [0; 2], flags: 0, time: Timestamp::default(), offset: 0, len: 0 };
            arc.entries.push(e);
        }
        let path = d.0.join("bgm.arc");
        std::fs::write(&path, arc.build(&[&bmp(1), &bmp(2), b"OggS"]).unwrap()).unwrap();
        let work = d.0.join("w");
        let (s, errors) = export_archive(&path, &work, None, Level::Fast, &[], &Task::silent()).unwrap();
        // 封包叫什么不要紧，看成员的文件头。
        assert_eq!((s.pictures, s.skipped, errors.len()), (2, 1, 0));
        assert!(PIC_PNG.under(&work).join("bgm").join("a.bmp.png").is_file());
        (path, work)
    }

    fn finish(work: &Path, name: &str, frame: &Frame) {
        crate::fsx::write(&PIC_FIX_FINISH.under(work).join("bgm").join(name), &pngio::encode(frame, Level::Fast).unwrap()).unwrap();
    }

    fn convert(arc: &Path, work: &Path) -> Result<vnab_kit::pic::Converted> {
        let jobs = vnab_kit::pic::finished(work, &[], |a| (a == "bgm").then(|| members(arc, work, None)).transpose())?;
        vnab_kit::pic::convert(work, &jobs, |j| convert_one(&original(arc, &j.member, None)?, j), &Task::silent())
    }

    /// fix_finish → new：都成功才写 pic\new；有一张转不了、有 PNG 不匹配任何成员都报错，pic\new 不动。
    #[test]
    fn convert_is_all_or_nothing() {
        let d = Dir::new("convert");
        let (arc, work) = game(&d);
        let new = PIC_NEW.under(&work);
        finish(&work, "a.bmp.png", &Frame { width: 1, height: 1, channels: 3, pixels: vec![9, 9, 9] });
        // b 有透明像素：BMP 没有透明度。
        finish(&work, "b.bmp.png", &Frame { width: 1, height: 1, channels: 4, pixels: vec![9, 9, 9, 0] });
        let e = format!("{:#}", convert(&arc, &work).unwrap_err());
        assert!(e.contains("b.bmp"), "{e}");
        assert!(workplace::files_under(&new).unwrap().is_empty());
        finish(&work, "b.bmp.png", &Frame { width: 1, height: 1, channels: 3, pixels: vec![2, 2, 2] });
        finish(&work, "typo.png", &Frame { width: 1, height: 1, channels: 3, pixels: vec![2, 2, 2] });
        assert!(format!("{:#}", convert(&arc, &work).unwrap_err()).contains("typo.png"));
        assert!(workplace::files_under(&new).unwrap().is_empty());
        std::fs::remove_file(PIC_FIX_FINISH.under(&work).join("bgm").join("typo.png")).unwrap();
        let c = convert(&arc, &work).unwrap();
        assert_eq!((c.outputs.len(), c.unchanged), (2, 1));
        assert_eq!(workplace::files_under(&new.join("bgm")).unwrap(), [PathBuf::from("a.bmp"), PathBuf::from("b.bmp")]);
        // 声音成员不是图：写成 PNG 也不匹配。
        finish(&work, "c.ogg.png", &Frame { width: 1, height: 1, channels: 3, pixels: vec![2, 2, 2] });
        assert!(convert(&arc, &work).is_err());
    }

    /// 动画帧目录找不到原图报错。
    #[test]
    fn stray_animation_folder() {
        let d = Dir::new("anim");
        let (arc, work) = game(&d);
        finish(&work, "x.anm/0.png", &Frame { width: 1, height: 1, channels: 3, pixels: vec![9, 9, 9] });
        assert!(format!("{:#}", convert(&arc, &work).unwrap_err()).contains("x.anm"));
    }

    /// 打包：封包里没有的文件、两个文件换同一个成员：报错，不写输出。
    #[test]
    fn pack_needs_matching_members() {
        let d = Dir::new("pack");
        let (arc, _) = game(&d);
        let (file, out) = (d.0.join("new.bmp"), d.0.join("out.arc"));
        std::fs::write(&file, bmp(7)).unwrap();
        let run = |names: &[&str]| {
            let list: Vec<(String, PathBuf)> = names.iter().map(|n| ((*n).to_owned(), file.clone())).collect();
            pack_archive(&arc, &list, &out, None, PackOptions::default(), &Task::silent())
        };
        assert!(run(&["a.bmp", "zz.bmp"]).is_err());
        assert!(run(&["a.bmp", "A.BMP"]).is_err());
        assert!(!out.exists());
        assert_eq!(run(&["A.bmp"]).unwrap().replaced, 1);
    }
}
