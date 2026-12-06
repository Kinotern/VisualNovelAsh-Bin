//! 图片的修图流程（各引擎一样，路径见 [`vnab_core::workplace`]）：
//!
//! ```text
//! pic\png\<封包>\<成员>.png          ① 导出的 PNG（多张一组的图：pic\png\<封包>\<成员>\ 目录）
//! pic\fix_pre、pic\fix_do            ②③ 用户自己的（工具只建目录，不读不写）
//! pic\fix_finish\<封包>\<成员>.png   ④ 修好的 PNG（用户放；多张一组的放 <成员>\ 目录）
//! pic\new\<封包>\<成员>              ⑤ `pic convert` 按原成员的格式转回；`pic import` 读这里回封到 archive\out
//! ```
//!
//! [`finished`] 把 fix_finish 里的文件归到成员（不匹配任何成员的报错），[`convert`] 全部转好才写进 pic\new，
//! [`new_files`] 列出 pic\new 给回封用。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use rayon::prelude::*;
use vnab_core::Task;
use vnab_core::log::{Cat, Line, count};
use vnab_core::workplace::{self, PIC_FIX_FINISH, PIC_NEW};
use vnab_core::{tr, trf};

/// 一个图成员在 png / fix_finish 里的样子。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// 一张：`<成员>.png`。
    Single,
    /// 多张一组（动画帧、包里的图层）：`<成员>\` 目录，里面的文件由引擎自己读。
    Folder,
}

/// fix_finish 里归到一个成员的东西。
#[derive(Debug, Clone)]
pub struct Job {
    /// 封包（`pic\fix_finish` 下第一层目录名）。
    pub archive: String,
    /// 成员名（引擎给的写法，`/` 分隔）。
    pub member: String,
    pub shape: Shape,
    /// [`Shape::Single`]：那张 PNG（可选同级 `<成员>.meta.toml`）；[`Shape::Folder`]：`<成员>\` 目录或 `<成员>.psd`。
    pub path: PathBuf,
}

impl Job {
    /// `封包/成员`。
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.archive, self.member)
    }
}

/// 列出几项（最多 15 行）。
fn listed(items: &[String]) -> String {
    let mut s: String = items.iter().take(15).map(|l| format!("\n  {l}")).collect();
    if items.len() > 15 {
        s.push_str(&trf!("\n  …… 共 {} 项", "\n  … {} in total", items.len()));
    }
    s
}

/// 把 `pic\fix_finish` 里的文件归到成员。`members(封包)`：这个封包里的图成员和样子，游戏里没有这个封包给 None。
/// 不匹配任何成员的文件、游戏里没有的封包都报错（一项都不转）。`only` 非空时只要这些成员（`封包/成员`，不分大小写），
/// 其余的文件不归这次管。fix_finish 不存在或是空的报错。
pub fn finished(work: &Path, only: &[String], members: impl Fn(&str) -> Result<Option<Vec<(String, Shape)>>>) -> Result<Vec<Job>> {
    let root = PIC_FIX_FINISH.under(work);
    let files = workplace::files_under(&root)?;
    if files.is_empty() {
        bail!(
            "{}",
            trf!(
                "{} 里没有修好的 PNG：把改好的图按 pic\\png 里的名字放进去",
                "{} has no finished PNGs: put the edited pictures there under the names they have in pic\\png",
                PIC_FIX_FINISH.note()
            )
        );
    }
    let mut by_archive: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut stray = Vec::new();
    for f in &files {
        let mut parts = f.components().map(|c| c.as_os_str().to_string_lossy().into_owned());
        let archive = parts.next().unwrap_or_default();
        let rest: Vec<String> = parts.collect();
        if rest.is_empty() {
            stray.push(trf!("{}：要放在 <封包>\\ 目录里", "{}: belongs in an <archive>\\ folder", f.display()));
            continue;
        }
        by_archive.entry(archive).or_default().push(rest.join("/"));
    }
    let wanted = |label: &str| only.is_empty() || only.iter().any(|o| o.replace('\\', "/").eq_ignore_ascii_case(label));
    let mut jobs: Vec<Job> = Vec::new();
    for (archive, list) in by_archive {
        let Some(known) = members(&archive)? else {
            stray.push(trf!("{archive}：游戏里没有这个封包", "{archive}: the game has no such archive"));
            continue;
        };
        let lookup: HashMap<String, &(String, Shape)> = known.iter().map(|m| (m.0.replace('\\', "/").to_lowercase(), m)).collect();
        let png_stems: HashSet<String> = list.iter().filter_map(|r| r.to_lowercase().strip_suffix(".png").map(str::to_owned)).collect();
        let mut seen: HashMap<String, usize> = HashMap::new();
        for rel in list {
            let low = rel.to_lowercase();
            // 单张图的可选旁车元数据：`<成员>.meta.toml`，须与 `<成员>.png` 同在。
            if let Some(stem) = low.strip_suffix(".meta.toml")
                && lookup.get(stem).is_some_and(|m| m.1 == Shape::Single)
            {
                if !png_stems.contains(stem) {
                    stray.push(trf!("{archive}/{rel}：缺少对应的 PNG 图片", "{archive}/{rel}: missing matching PNG picture"));
                }
                continue;
            }
            // 一张：`<成员>.png`。
            let single = low.strip_suffix(".png").and_then(|m| lookup.get(m)).filter(|m| m.1 == Shape::Single);
            // 分层 / 多图成员也支持直接放 `<成员>.psd`。
            let psd = low.strip_suffix(".psd").and_then(|m| lookup.get(m)).filter(|m| m.1 == Shape::Folder);
            // 多张一组：在 `<成员>\` 目录下面（任意一层）；沿原串 `rel` 同步切片，避免 Unicode 小写字节长度变化致 UTF-8 panic。
            let folder = || {
                let mut orig = rel.as_str();
                while let Some((parent, _)) = orig.rsplit_once('/') {
                    let key = parent.to_lowercase();
                    if let Some(m) = lookup.get(&key).filter(|m| m.1 == Shape::Folder) {
                        return Some((*m, parent));
                    }
                    orig = parent;
                }
                None
            };
            let (m, path) = match (single, psd, folder()) {
                (Some(m), _, _) | (None, Some(m), _) => (*m, workplace::join_member(&root.join(&archive), &rel)?),
                (None, None, Some((m, parent))) => (m, workplace::join_member(&root.join(&archive), parent)?),
                (None, None, None) => {
                    stray.push(trf!("{archive}/{rel}：不匹配任何成员", "{archive}/{rel}: matches no member"));
                    continue;
                }
            };
            let label = format!("{archive}/{}", m.0);
            if !wanted(&label) {
                continue;
            }
            let key = label.to_lowercase();
            if let Some(&i) = seen.get(&key) {
                // 同一个目录下的几个文件归到同一个成员。
                if jobs[i].path == path {
                    continue;
                }
                stray.push(trf!("{label}：有两份（{} 和 {}）", "{label}: given twice ({} and {})", jobs[i].path.display(), path.display()));
                continue;
            }
            seen.insert(key, jobs.len());
            jobs.push(Job { archive: archive.clone(), member: m.0.clone(), shape: m.1, path });
        }
    }
    if !stray.is_empty() {
        let n = stray.len();
        let msg = if vnab_core::i18n::zh() {
            format!("{} 里有 {} 项不匹配，一张都没有转：{}", PIC_FIX_FINISH.rel(), count(n), listed(&stray))
        } else {
            format!(
                "{} has {} that {} nothing; nothing was converted: {}",
                PIC_FIX_FINISH.rel(),
                vnab_core::log::items(n, "项", "items"),
                vnab_core::log::verb(n, "matches", "match"),
                listed(&stray)
            )
        };
        bail!("{msg}");
    }
    if jobs.is_empty() {
        bail!("{}", trf!("{} 里没有 {} 的图", "{} has no pictures of {}", PIC_FIX_FINISH.rel(), only.join(", ")));
    }
    Ok(jobs)
}

/// 转回的结果。
#[derive(Debug, Default, Clone)]
pub struct Converted {
    /// 写进 pic\new 的：(封包, 成员, 路径)。
    pub outputs: Vec<(String, String, PathBuf)>,
    /// 其中和原图一样的张数（`convert` 给的第二项）。
    pub unchanged: usize,
}

/// 每项调用 `one(job) -> (转回的字节, 和原图一样)`；全部成功才写进 `pic\new\<封包>\<成员>`（先写 `.part` 再换名），
/// 有一项失败报错，pic\new 不动。
pub fn convert(work: &Path, jobs: &[Job], one: impl Fn(&Job) -> Result<(Vec<u8>, bool)> + Sync, task: &Task) -> Result<Converted> {
    task.stage(tr!("转回引擎格式", "Converting back"), jobs.len() as u64);
    let part = |p: &Path| {
        let mut s = p.as_os_str().to_os_string();
        s.push(".part");
        PathBuf::from(s)
    };
    let results: Vec<Result<(PathBuf, bool)>> = jobs
        .par_iter()
        .map(|j| {
            let r = (|| -> Result<(PathBuf, bool)> {
                task.check()?;
                let out = workplace::pic_new(work, &j.archive, &j.member)?;
                let (bytes, same) = one(j)?;
                let p = part(&out);
                if let Err(e) = vnab_core::fsx::write(&p, &bytes) {
                    let _ = std::fs::remove_file(&p);
                    return Err(e);
                }
                Ok((out, same))
            })();
            task.advance(1);
            r.with_context(|| j.label())
        })
        .collect();
    let mut errors = Vec::new();
    let mut done = Vec::new();
    for r in results {
        match r {
            Ok(x) => done.push(x),
            Err(e) => errors.push(format!("{e:#}")),
        }
    }
    if task.check().is_err() || !errors.is_empty() {
        for (out, _) in &done {
            let _ = std::fs::remove_file(part(out));
        }
        task.end_quiet();
        task.check()?;
        let n = errors.len();
        bail!(
            "{}",
            trf!("{}转换失败，pic\\new 没有动：{}", "{} failed, pic\\new was left alone: {}", vnab_core::log::items(n, "张图", "pictures"), listed(&errors))
        );
    }
    let mut c = Converted::default();
    for (idx, (j, (out, same))) in jobs.iter().zip(done.iter()).enumerate() {
        if let Err(e) = std::fs::rename(part(out), out) {
            for (rem, _) in &done[idx..] {
                let _ = std::fs::remove_file(part(rem));
            }
            task.end_quiet();
            return Err(anyhow::Error::from(e).context(trf!("无法写入 {}", "cannot write {}", out.display())));
        }
        c.unchanged += usize::from(*same);
        c.outputs.push((j.archive.clone(), j.member.clone(), out.clone()));
    }
    task.end(
        Line::ok(Cat::Import, trf!("fix_finish → new，其中 {} 张和原图一样", "fix_finish → new, {} of them identical to the original", count(c.unchanged)))
            .to(&PIC_NEW.under(work), &[work])
            .value(vnab_core::log::items(c.outputs.len(), "张图", "pictures")),
    );
    Ok(c)
}

/// `pic\new` 里的文件：封包 → [(成员，`/` 分隔, 路径)]。pic\new 不存在时是空的。
pub fn new_files(work: &Path) -> Result<BTreeMap<String, Vec<(String, PathBuf)>>> {
    let root = PIC_NEW.under(work);
    let mut out: BTreeMap<String, Vec<(String, PathBuf)>> = BTreeMap::new();
    for f in workplace::files_under(&root)? {
        let mut parts = f.components().map(|c| c.as_os_str().to_string_lossy().into_owned());
        let archive = parts.next().unwrap_or_default();
        let member: Vec<String> = parts.collect();
        if member.is_empty() {
            bail!("{}", trf!("{}：要放在 <封包>\\ 目录里", "{}: belongs in an <archive>\\ folder", root.join(&f).display()));
        }
        if member.last().is_some_and(|n| n.ends_with(".part")) {
            continue;
        }
        out.entry(archive).or_default().push((member.join("/"), root.join(&f)));
    }
    Ok(out)
}

/// pic\new 是空的时的报错。
#[must_use]
pub fn nothing_new() -> String {
    trf!(
        "{} 是空的：先把修好的 PNG 放进 {}，再运行 pic convert",
        "{} is empty: put the finished PNGs into {}, then run pic convert",
        PIC_NEW.rel(),
        PIC_FIX_FINISH.rel()
    )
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

    fn tmp(tag: &str) -> Tmp {
        let p = std::env::temp_dir().join(format!("vnab-kit-pic-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Tmp(p)
    }

    fn members(a: &str) -> Result<Option<Vec<(String, Shape)>>> {
        Ok((a == "bg").then(|| vec![("x/a.tlg".to_owned(), Shape::Single), ("b.anm".to_owned(), Shape::Folder), ("c.bmp".to_owned(), Shape::Single)]))
    }

    /// fix_finish → new：按成员名归好、转回、写进 pic\new；不匹配的、没有的封包报错，pic\new 不动。
    #[test]
    fn finish_to_new() {
        let t = tmp("convert");
        let w = &t.0;
        assert!(finished(w, &[], members).is_err(), "fix_finish 不存在");
        let fin = PIC_FIX_FINISH.under(w);
        vnab_core::fsx::write(&fin.join("bg").join("x").join("a.tlg.png"), b"A").unwrap();
        vnab_core::fsx::write(&fin.join("bg").join("b.anm").join("0.png"), b"0").unwrap();
        vnab_core::fsx::write(&fin.join("bg").join("b.anm").join("1.png"), b"1").unwrap();
        let jobs = finished(w, &[], members).unwrap();
        assert_eq!(
            jobs.iter().map(|j| (j.label(), j.shape)).collect::<Vec<_>>(),
            [("bg/b.anm".to_owned(), Shape::Folder), ("bg/x/a.tlg".to_owned(), Shape::Single)]
        );
        assert_eq!(jobs[0].path, fin.join("bg").join("b.anm"));
        // 只要一个。
        assert_eq!(finished(w, &["BG/b.anm".into()], members).unwrap().len(), 1);
        // 转：有一张失败，pic\new 不动。
        let bad = convert(w, &jobs, |j| if j.shape == Shape::Folder { bail!("broken") } else { Ok((b"T".to_vec(), false)) }, &Task::silent());
        assert!(format!("{:#}", bad.unwrap_err()).contains("bg/b.anm"));
        assert!(new_files(w).unwrap().is_empty());
        let c = convert(w, &jobs, |j| Ok((j.member.as_bytes().to_vec(), j.shape == Shape::Single)), &Task::silent()).unwrap();
        assert_eq!((c.outputs.len(), c.unchanged), (2, 1));
        assert_eq!(std::fs::read(PIC_NEW.under(w).join("bg").join("x").join("a.tlg")).unwrap(), b"x/a.tlg");
        let new = new_files(w).unwrap();
        assert_eq!(new["bg"].iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["b.anm", "x/a.tlg"]);
        // 不匹配任何成员、游戏里没有的封包：报错。
        vnab_core::fsx::write(&fin.join("bg").join("typo.png"), b"?").unwrap();
        vnab_core::fsx::write(&fin.join("zz").join("a.png"), b"?").unwrap();
        let e = format!("{:#}", finished(w, &[], members).unwrap_err());
        assert!(e.contains("bg/typo.png") && e.contains("zz"), "{e}");
        // 名字对上了但样子不对（单张写成了目录）也不算。
        std::fs::remove_file(fin.join("bg").join("typo.png")).unwrap();
        std::fs::remove_dir_all(fin.join("zz")).unwrap();
        vnab_core::fsx::write(&fin.join("bg").join("c.bmp").join("0.png"), b"?").unwrap();
        assert!(finished(w, &[], members).is_err());
    }

    #[test]
    fn unicode_expanding_lowercase_and_cancel_cleanup() {
        let t = tmp("unicode_cancel");
        let w = &t.0;
        let fin = PIC_FIX_FINISH.under(w);
        // U+0130（'İ'，2 字节）经 `to_lowercase()` 会展开为 "i\u{307}"（3 字节）。
        vnab_core::fsx::write(&fin.join("bg").join("İ.tlg.png"), b"X").unwrap();
        let m = |a: &str| -> Result<Option<Vec<(String, Shape)>>> { Ok((a == "bg").then(|| vec![("İ.tlg".to_owned(), Shape::Single)])) };
        let jobs = finished(w, &[], m).unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].member, "İ.tlg");
        // 转换被取消时静默结束当前阶段且不遗留 `.part` 临时文件。
        let task = Task::silent();
        task.cancel();
        let err = convert(w, &jobs, |_| Ok((b"data".to_vec(), false)), &task).unwrap_err();
        assert!(vnab_core::task::is_cancelled(&err));
        assert!(new_files(w).unwrap().is_empty());
    }

    #[test]
    fn meta_toml_sidecar_and_folder_psd() {
        let t = tmp("meta_psd");
        let w = &t.0;
        let fin = PIC_FIX_FINISH.under(w);
        // 与 `<member>.png` 并列的可选 `<member>.meta.toml` 应正常接受且不重复生成任务。
        vnab_core::fsx::write(&fin.join("bg").join("x").join("a.tlg.meta.toml"), b"ox = 10\noy = 20\n").unwrap();
        vnab_core::fsx::write(&fin.join("bg").join("x").join("a.tlg.png"), b"PNG").unwrap();
        // `<member>.psd` 直接匹配 `Shape::Folder` 类型成员。
        vnab_core::fsx::write(&fin.join("bg").join("b.anm.psd"), b"8BPS").unwrap();

        let jobs = finished(w, &[], members).unwrap();
        assert_eq!(
            jobs.iter().map(|j| (j.label(), j.shape, j.path.clone())).collect::<Vec<_>>(),
            vec![
                ("bg/b.anm".to_owned(), Shape::Folder, fin.join("bg").join("b.anm.psd")),
                ("bg/x/a.tlg".to_owned(), Shape::Single, fin.join("bg").join("x").join("a.tlg.png")),
            ]
        );

        // 同时提供 `<member>.psd` 与 `<member>\0.png` 时按重复输入拒绝。
        vnab_core::fsx::write(&fin.join("bg").join("b.anm").join("0.png"), b"0").unwrap();
        assert!(finished(w, &[], members).is_err());
        std::fs::remove_dir_all(fin.join("bg").join("b.anm")).unwrap();

        // 为 `Shape::Single` 成员提供 `.psd` 应按多余文件拒绝。
        vnab_core::fsx::write(&fin.join("bg").join("c.bmp.psd"), b"8BPS").unwrap();
        assert!(finished(w, &[], members).is_err());
        std::fs::remove_file(fin.join("bg").join("c.bmp.psd")).unwrap();

        // 缺少对应 `.png` 的孤立 `<member>.meta.toml` 应被拒绝。
        vnab_core::fsx::write(&fin.join("bg").join("c.bmp.meta.toml"), b"ox = 0\n").unwrap();
        assert!(finished(w, &[], members).is_err());
    }
}
