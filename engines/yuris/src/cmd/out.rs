//! 回封到 `archive\out\`（[`ARCHIVE_OUT`]），和导出 / 写回目录的核对。
//!
//! 几种写回（解包目录、脚本文本、译文、图片）可以接着做：`<封包>.ypf.toml` 记着上次回封里哪个成员是哪种写回改的，
//! 每次从游戏的原封包重新打，别的写回改的照旧带上，这种写回上次改的按这次的来。两种写回改了同一个成员、内容又不同的报错，不互相盖。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use vnab_core::Task;
use vnab_core::encoding::{self, Codepage};
use vnab_core::log::{Cat, Line, count, items, verb};

use crate::fsx;
use crate::game::{Game, stem};
use crate::ypf::{Archive, Mutation, StagedRepack, normal};
use vnab_core::workplace::ARCHIVE_OUT;

/// 记录文件：成员 → 哪种写回改的，以及通过自由编辑增删的成员列表。
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Record {
    members: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    added: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    deleted: Vec<String>,
}

/// 上次回封记录还原出来的状态。
#[derive(Default)]
struct PrevState {
    /// 原封包成员序号 → (写回类别, 内容)。
    members: BTreeMap<usize, (String, Vec<u8>)>,
    /// 自由编辑新增的成员：(CP932 路径, 内容, 是否压缩)。
    added: Vec<(String, Vec<u8>, bool)>,
    /// 自由编辑删除的原封包成员序号集合。
    deleted: HashSet<usize>,
}

/// 上次回封里改过的成员、增删的成员。
fn previous(arc: &Archive, out: &Path, record: &Path) -> Result<PrevState> {
    if !out.try_exists().with_context(|| out.display().to_string())? {
        return Ok(PrevState::default());
    }
    let old = Archive::open(out)?;
    // 回封的封包总有记录；没有记录的不是这里回封的，哪种写回改的定不下来：报错。
    let text = match std::fs::read_to_string(record) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => bail!(
            "{}",
            trf!(
                "{} 已经有了，但没有 {}：不是 vnab 回封的，先把它删掉或者挪走",
                "{} exists but {} does not: it was not packed by vnab; delete or move it first",
                out.display(),
                record.display()
            )
        ),
        Err(e) => return Err(e).with_context(|| trf!("无法读取 {}", "cannot read {}", record.display())),
    };
    let rec: Record = toml::from_str(&text).with_context(|| record.display().to_string())?;
    let mut deleted = HashSet::new();
    for d in &rec.deleted {
        let i = arc.index.find(d).with_context(|| trf!("{} 里没有已删除记录 {d}", "{} has no deleted member {d}", arc.name()))?;
        deleted.insert(i);
    }
    let mut expected_names: Vec<Vec<u8>> = arc.index.entries.iter().enumerate().filter(|(i, _)| !deleted.contains(i)).map(|(_, e)| e.name.clone()).collect();
    for a in &rec.added {
        expected_names.push(encoding::encode(a, Codepage::Cp932)?);
    }
    let old_names: Vec<Vec<u8>> = old.index.entries.iter().map(|e| e.name.clone()).collect();
    ensure!(
        old_names == expected_names,
        "{}",
        trf!("{} 的成员和游戏的封包不同：先把它删掉或者挪走", "the members of {} differ from the game archive; delete or move it first", out.display())
    );
    let mut members = BTreeMap::new();
    for (name, by) in rec.members {
        let i_old = old.index.find(&name).with_context(|| trf!("{} 里没有 {name}", "{} has no {name}", out.display()))?;
        if let Some(i_orig) = arc.index.find(&name)
            && !deleted.contains(&i_orig)
        {
            members.insert(i_orig, (by, old.read(i_old)?));
        }
    }
    let mut added = Vec::with_capacity(rec.added.len());
    for name in rec.added {
        let i_old = old.index.find(&name).with_context(|| trf!("{} 里没有新增成员 {name}", "{} has no added member {name}", out.display()))?;
        let packed = old.entry(i_old)?.packed;
        added.push((name, old.read(i_old)?, packed));
    }
    Ok(PrevState { members, added, deleted })
}

/// 回封的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Packed {
    /// 写了新的封包。
    pub written: bool,
    /// 这种写回改了几个成员。
    pub changed: usize,
}

/// 待提交的一次封包回封计划（全部校验完成、尚未落盘）。
pub struct Plan {
    arc: Arc<Archive>,
    out: PathBuf,
    record: PathBuf,
    mutation: Mutation,
    record_bytes: Vec<u8>,
    changed: usize,
    write: bool,
}

/// 临时记录文件的清理守卫：未提交前出错自动删除 `.tmp`。
struct StagedFile {
    tmp: PathBuf,
    out: PathBuf,
    committed: bool,
}

impl StagedFile {
    fn write(out: &Path, bytes: &[u8]) -> Result<Self> {
        fsx::check_writable(out)?;
        let tmp = PathBuf::from(format!("{}.tmp", out.display()));
        fsx::write(&tmp, bytes)?;
        Ok(Self { tmp, out: out.to_path_buf(), committed: false })
    }

    fn commit(mut self) -> Result<()> {
        fsx::check_writable(&self.out)?;
        std::fs::rename(&self.tmp, &self.out).with_context(|| trf!("无法写入 {}", "cannot write {}", self.out.display()))?;
        self.committed = true;
        Ok(())
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if !self.committed {
            let _ = std::fs::remove_file(&self.tmp);
        }
    }
}

fn finalize_plan(arc: &Arc<Archive>, out: PathBuf, record: PathBuf, all: BTreeMap<usize, (String, Vec<u8>)>, prev: PrevState, changed: usize) -> Result<Plan> {
    if all == prev.members {
        return Ok(Plan { arc: arc.clone(), out, record, mutation: Mutation::default(), record_bytes: Vec::new(), changed, write: false });
    }
    let members = all.iter().map(|(i, (by, _))| Ok((arc.entry(*i)?.path().to_owned(), by.clone()))).collect::<Result<_>>()?;
    let added_names: Vec<String> = prev.added.iter().map(|(n, _, _)| n.clone()).collect();
    let mut deleted_names: Vec<String> = prev.deleted.iter().map(|i| Ok(arc.entry(*i)?.path().to_owned())).collect::<Result<_>>()?;
    deleted_names.sort();
    let record_bytes = toml::to_string(&Record { members, added: added_names, deleted: deleted_names })?.into_bytes();
    let replace: BTreeMap<usize, Vec<u8>> = all.into_iter().map(|(i, (_, b))| (i, b)).collect();
    let add = prev.added.into_iter().map(|(n, b, p)| (n, b, Some(p))).collect();
    let mutation = Mutation { replace, add, delete: prev.deleted };
    fsx::check_writable(&out)?;
    fsx::check_writable(&record)?;
    Ok(Plan { arc: arc.clone(), out, record, mutation, record_bytes, changed, write: true })
}

fn apply_member_change(arc: &Archive, out: &Path, by: &str, all: &mut BTreeMap<usize, (String, Vec<u8>)>, i: usize, new: Vec<u8>) -> Result<()> {
    if let Some((other, b)) = all.get(&i)
        && other != by
    {
        ensure!(
            *b == new,
            "{}",
            trf!(
                "{} 里的 {} 上次由 {other} import 改过，{by} import 又改成了别的：只留一种，或者删掉 {} 重来",
                "{}: {} was changed by {other} import and {by} import changes it differently; keep one of them, or delete {} and start over",
                arc.name(),
                arc.entry(i)?.path(),
                out.display()
            )
        );
        return Ok(());
    }
    all.insert(i, (by.to_owned(), new));
    Ok(())
}

/// 校验并与上次回封记录合并，生成回封计划（不写磁盘）。
pub fn plan(game: &Game, arc: &Arc<Archive>, by: &str, changes: BTreeMap<usize, Vec<u8>>) -> Result<Plan> {
    let out = game.at(ARCHIVE_OUT).join(arc.name());
    let record = game.at(ARCHIVE_OUT).join(format!("{}.toml", arc.name()));
    let prev = previous(arc, &out, &record)?;
    let mut all: BTreeMap<usize, (String, Vec<u8>)> = prev.members.iter().filter(|(_, (o, _))| o != by).map(|(i, v)| (*i, v.clone())).collect();
    let changed = changes.len();
    for (i, new) in changes {
        if prev.deleted.contains(&i) {
            continue;
        }
        apply_member_change(arc, &out, by, &mut all, i, new)?;
    }
    finalize_plan(arc, out, record, all, prev, changed)
}

/// 单脚本增量回封时的标签表同步参数。
pub struct YslPatch<'a> {
    pub ysl_idx: Option<usize>,
    pub script_id: u32,
    pub labels: &'a [(String, u32)],
    pub cp: Codepage,
    pub moved: bool,
}

/// 单文件增量回封计划：保留上次回封中同类别与他类别对其余成员的修改，仅更新或恢复 `target`（及按需同步 `ysl.ybn`）。
pub fn plan_patch(game: &Game, arc: &Arc<Archive>, by: &str, target: usize, target_bytes: Option<Vec<u8>>, ysl_update: Option<YslPatch<'_>>) -> Result<Plan> {
    let out = game.at(ARCHIVE_OUT).join(arc.name());
    let record = game.at(ARCHIVE_OUT).join(format!("{}.toml", arc.name()));
    let prev = previous(arc, &out, &record)?;
    let mut all = prev.members.clone();
    if !prev.deleted.contains(&target) {
        match target_bytes {
            Some(new) => apply_member_change(arc, &out, by, &mut all, target, new)?,
            None => {
                if all.get(&target).is_some_and(|(o, _)| o == by) {
                    all.remove(&target);
                }
            }
        }
    }
    if let Some(patch) = ysl_update
        && (patch.moved || patch.ysl_idx.is_some_and(|yi| prev.members.contains_key(&yi)))
    {
        let ysl_idx = patch.ysl_idx.context(tr!("标签移动了，但这个封包里没有 ysl.ybn", "labels moved but this archive has no ysl.ybn"))?;
        if !prev.deleted.contains(&ysl_idx) {
            let orig_ysl = arc.read(ysl_idx)?;
            let base_ysl = all.get(&ysl_idx).map(|(_, b)| b.as_slice()).unwrap_or(&orig_ysl);
            let new_ysl = crate::ops::patch_ysl(base_ysl, patch.script_id, patch.labels, patch.cp)?;
            if new_ysl == orig_ysl {
                if all.get(&ysl_idx).is_some_and(|(o, _)| o == by) {
                    all.remove(&ysl_idx);
                }
            } else {
                apply_member_change(arc, &out, by, &mut all, ysl_idx, new_ysl)?;
            }
        }
    }
    let changed = all.values().filter(|(o, _)| o == by).count();
    finalize_plan(arc, out, record, all, prev, changed)
}

/// 自由编辑增量修改封包（替换成员、新增成员、删除成员），保留其他写回类别记录并同步写入 `.ypf.toml`。
pub fn mutate_archive(
    game: &Game, arc: &Arc<Archive>, by: &str, replace: BTreeMap<usize, Vec<u8>>, add: Vec<(String, Vec<u8>, Option<bool>)>, delete: HashSet<usize>,
    task: &Task,
) -> Result<Packed> {
    let out = game.at(ARCHIVE_OUT).join(arc.name());
    let record = game.at(ARCHIVE_OUT).join(format!("{}.toml", arc.name()));
    let mut prev = previous(arc, &out, &record)?;
    let mut changed = 0usize;
    for i in delete {
        arc.entry(i)?;
        prev.members.remove(&i);
        if prev.deleted.insert(i) {
            changed += 1;
        }
    }
    for (i, new) in replace {
        arc.entry(i)?;
        prev.deleted.remove(&i);
        if prev.members.get(&i).is_none_or(|(_, b)| b != &new) {
            prev.members.insert(i, (by.to_owned(), new));
            changed += 1;
        }
    }
    for (raw_name, raw_bytes, packed_opt) in add {
        let clean = raw_name.replace('/', "\\");
        let clean = clean.trim_matches('\\').to_owned();
        let norm = normal(&clean);
        if let Some(orig_i) = arc.index.find(&clean) {
            prev.deleted.remove(&orig_i);
            prev.members.insert(orig_i, (by.to_owned(), raw_bytes));
            changed += 1;
            continue;
        }
        let packed = packed_opt.unwrap_or(arc.codec.is_some());
        if let Some(slot) = prev.added.iter_mut().find(|(n, _, _)| normal(n) == norm) {
            slot.1 = raw_bytes;
            slot.2 = packed;
        } else {
            prev.added.push((clean, raw_bytes, packed));
        }
        changed += 1;
    }
    if changed == 0 {
        return Ok(Packed { written: false, changed: 0 });
    }
    let members = prev.members.iter().map(|(i, (src_by, _))| Ok((arc.entry(*i)?.path().to_owned(), src_by.clone()))).collect::<Result<_>>()?;
    let added_names: Vec<String> = prev.added.iter().map(|(n, _, _)| n.clone()).collect();
    let mut deleted_names: Vec<String> = prev.deleted.iter().map(|i| Ok(arc.entry(*i)?.path().to_owned())).collect::<Result<_>>()?;
    deleted_names.sort();
    let record_bytes = toml::to_string(&Record { members, added: added_names, deleted: deleted_names })?.into_bytes();
    let rep_map: BTreeMap<usize, Vec<u8>> = prev.members.into_iter().map(|(i, (_, b))| (i, b)).collect();
    let add_vec = prev.added.into_iter().map(|(n, b, p)| (n, b, Some(p))).collect();
    let mutation = Mutation { replace: rep_map, add: add_vec, delete: prev.deleted };
    fsx::check_writable(&out)?;
    fsx::check_writable(&record)?;
    let p = Plan { arc: arc.clone(), out, record, mutation, record_bytes, changed, write: true };
    commit(game, p, task)
}

/// 把一批已校验的回封计划统一先写入 `.tmp` 暂存，全部成功后再原子替换到 `archive\out\`；任一失败则清理全部临时文件。
pub fn commit_all(game: &Game, plans: Vec<Plan>, task: &Task) -> Result<Vec<Packed>> {
    struct Ready {
        name: String,
        out: PathBuf,
        replace: usize,
        add: usize,
        delete: usize,
        total: usize,
        changed: usize,
        staged: Option<(StagedRepack, StagedFile)>,
    }
    let mut ready = Vec::with_capacity(plans.len());
    for p in plans {
        task.check()?;
        let (replace, add, delete) = (p.mutation.replace.len(), p.mutation.add.len(), p.mutation.delete.len());
        let total = p.arc.index.entries.len();
        let staged = if p.write {
            let arc_tmp = p.arc.stage_mutate(&p.mutation, &p.out)?;
            let rec_tmp = StagedFile::write(&p.record, &p.record_bytes)?;
            Some((arc_tmp, rec_tmp))
        } else {
            None
        };
        ready.push(Ready { name: p.arc.name(), out: p.out, replace, add, delete, total, changed: p.changed, staged });
    }
    let mut out = Vec::with_capacity(ready.len());
    for item in ready {
        match item.staged {
            Some((arc_tmp, rec_tmp)) => {
                arc_tmp.commit()?;
                rec_tmp.commit()?;
                let value = if item.add == 0 && item.delete == 0 {
                    trf!("替换 {} / {}", "replaced {} / {}", count(item.replace), count(item.total))
                } else {
                    let mut parts = Vec::new();
                    if item.replace > 0 {
                        parts.push(trf!("替换 {}", "replaced {}", count(item.replace)));
                    }
                    if item.add > 0 {
                        parts.push(trf!("新增 {}", "added {}", count(item.add)));
                    }
                    if item.delete > 0 {
                        parts.push(trf!("删除 {}", "deleted {}", count(item.delete)));
                    }
                    parts.join(" · ")
                };
                task.end(Line::ok(Cat::Pack, item.name).to(&item.out, &super::bases(game)).value(value));
                out.push(Packed { written: true, changed: item.changed });
            }
            None => {
                task.end_quiet();
                task.put(Line::info(Cat::Skip, item.name).value(tr!("无改动，跳过", "Unchanged, skipped")));
                out.push(Packed { written: false, changed: item.changed });
            }
        }
    }
    Ok(out)
}

/// 提交单个已校验的回封计划。
pub fn commit(game: &Game, plan: Plan, task: &Task) -> Result<Packed> {
    let mut list = commit_all(game, vec![plan], task)?;
    Ok(list.pop().unwrap_or(Packed { written: false, changed: 0 }))
}

/// 把这种写回（`by`）改的 `changes`（和原成员不同的）打进封包，写到 `archive\out\`；和上次的一样就不写。
pub fn repack(game: &Game, arc: &Arc<Archive>, by: &str, changes: BTreeMap<usize, Vec<u8>>, task: &Task) -> Result<Packed> {
    commit(game, plan(game, arc, by, changes)?, task)
}

/// 比较路径用：不分大小写。
fn key(p: &Path) -> String {
    p.to_string_lossy().replace('/', "\\").to_lowercase()
}

/// 一个封包的成员在工作目录里的文件：成员序号 → 路径。两个成员撞到一个文件就报错（Windows 不分大小写）。
pub struct Files {
    pub dir: PathBuf,
    map: BTreeMap<usize, PathBuf>,
}

impl Files {
    /// `base`：工作目录里放各封包的目录（`archive\unpack`、`scr\wk`……），这个封包的在 `<base>\<封包>`；`path`：成员 → 路径。
    pub fn new(base: &Path, arc: &Archive, members: impl IntoIterator<Item = usize>, path: impl Fn(&Path, &str) -> Result<PathBuf>) -> Result<Self> {
        let dir = base.join(stem(&arc.path));
        let mut seen: HashMap<String, String> = HashMap::new();
        let mut map = BTreeMap::new();
        for i in members {
            let name = arc.entry(i)?.path();
            let p = path(&dir, name)?;
            if let Some(other) = seen.insert(key(&p), name.to_owned()) {
                bail!("{}", trf!("{} 里的 {other} 和 {name} 写到了同一个文件 {}", "{}: {other} and {name} would be the same file {}", arc.name(), p.display()));
            }
            map.insert(i, p);
        }
        Ok(Self { dir, map })
    }

    pub fn path(&self, i: usize) -> Result<&Path> {
        self.map.get(&i).map(PathBuf::as_path).context(tr!("成员序号越界", "member index out of range"))
    }

    /// 目录里有的：(成员, 文件)。目录里有不匹配任何成员的文件就报错；没有目录的是 None。
    pub fn present(&self) -> Result<Option<Vec<(usize, PathBuf)>>> {
        match std::fs::metadata(&self.dir) {
            Ok(m) if m.is_dir() => {}
            Ok(_) => bail!("{}", trf!("{} 不是目录", "{} is not a directory", self.dir.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(anyhow::Error::from(e).context(trf!("无法读取 {}", "cannot read {}", self.dir.display()))),
        }
        let mut found: HashMap<String, PathBuf> = HashMap::new();
        let mut todo = vec![self.dir.clone()];
        while let Some(d) = todo.pop() {
            let bad = || trf!("无法读取 {}", "cannot read {}", d.display());
            for e in std::fs::read_dir(&d).with_context(bad)? {
                let e = e.with_context(bad)?;
                match e.file_type().with_context(bad)?.is_dir() {
                    true => todo.push(e.path()),
                    false => {
                        found.insert(key(&e.path()), e.path());
                    }
                }
            }
        }
        let out: Vec<(usize, PathBuf)> = self.map.iter().filter_map(|(i, p)| Some((*i, found.remove(&key(p))?))).collect();
        let mut extra: Vec<String> = found.into_values().map(|p| p.display().to_string()).collect();
        extra.sort();
        ensure!(
            extra.is_empty(),
            "{}",
            if vnab_core::i18n::zh() {
                format!(
                    "有 {}不匹配封包里的成员（名字改过或放错了地方），先挪走：{}",
                    items(extra.len(), "文件", ""),
                    extra.iter().take(5).map(String::as_str).collect::<Vec<_>>().join("，")
                )
            } else {
                format!(
                    "{} {} no member of the archive (renamed or misplaced); move {} away: {}",
                    items(extra.len(), "", "files"),
                    verb(extra.len(), "matches", "match"),
                    verb(extra.len(), "it", "them"),
                    extra.iter().take(5).map(String::as_str).collect::<Vec<_>>().join(", ")
                )
            }
        );
        Ok(Some(out))
    }
}

/// 有失败的就停下，不写输出文件：结束这一段进度，写“N 项失败，什么都没写”（`cat` 是这条命令的类别：回封 / 导入），
/// 再由 [`Task::summary`] 列出各项。
pub fn stop_on_failures(failed: usize, cat: Cat, task: &Task) -> Result<()> {
    if failed == 0 {
        return Ok(());
    }
    task.end_quiet();
    task.error(cat, vnab_kit::cli::nothing_written(failed));
    task.summary()?;
    bail!("{}", trf!("{} 项失败", "{} failed", count(failed)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::game::tests::make;

    /// 几种写回接着做；撞上的、来历不明的报错。
    #[test]
    fn imports_add_up() {
        let t = make("out");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let arc = g.archive(0).unwrap().clone();
        let task = Task::silent();
        let pack = |by: &str, list: &[(usize, &str)]| repack(&g, &arc, by, list.iter().map(|(i, s)| (*i, s.as_bytes().to_vec())).collect(), &task);
        let read = |i: usize| Archive::open(&g.at(ARCHIVE_OUT).join(arc.name())).unwrap().read(i).unwrap();
        assert_eq!(pack("msg", &[]).unwrap(), Packed { written: false, changed: 0 });
        assert!(pack("msg", &[(5, "a")]).unwrap().written && pack("pak", &[(6, "b")]).unwrap().written);
        assert_eq!((read(5), read(6)), (b"a".to_vec(), b"b".to_vec()));
        // 一样的不重写；同一种写回再来按这次的（没改的恢复原样）。
        assert!(!pack("pak", &[(6, "b")]).unwrap().written);
        assert!(pack("msg", &[(4, "c")]).unwrap().written);
        assert_eq!((read(4), read(5), read(6)), (b"c".to_vec(), arc.read(5).unwrap(), b"b".to_vec()));
        // 两种写回改成不同的：报错，不写。
        assert!(pack("scr", &[(6, "d")]).is_err());
        assert_eq!(read(6), b"b");
        assert!(pack("scr", &[(6, "b")]).is_ok());
        // 来历不明的、成员不同的。
        let record = g.at(ARCHIVE_OUT).join(format!("{}.toml", arc.name()));
        std::fs::remove_file(&record).unwrap();
        assert!(pack("msg", &[(5, "x")]).is_err());
        // 没有记录：和原封包一样也报错（不是这里回封的）。
        std::fs::copy(&arc.path, g.at(ARCHIVE_OUT).join(arc.name())).unwrap();
        assert!(pack("msg", &[(5, "x")]).is_err() && !record.is_file());
        std::fs::write(&record, "[members]\n").unwrap();
        assert!(pack("msg", &[(5, "x")]).unwrap().written);
        std::fs::copy(&g.archive(1).unwrap().path, g.at(ARCHIVE_OUT).join(arc.name())).unwrap();
        assert!(pack("msg", &[(5, "x")]).is_err());
        drop((g, arc));
    }

    #[test]
    fn stray_files_are_reported() {
        let t = make("files");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let arc = g.archive(0).unwrap().clone();
        let f = Files::new(&t.0.join("x"), &arc, 0..2, super::super::member_path).unwrap();
        assert!(f.present().unwrap().is_none());
        std::fs::create_dir_all(f.path(1).unwrap().parent().unwrap()).unwrap();
        std::fs::write(f.path(1).unwrap(), b"1").unwrap();
        assert_eq!(f.present().unwrap().unwrap().len(), 1);
        std::fs::write(f.dir.join("other.txt"), b"1").unwrap();
        assert!(f.present().is_err());
        assert!(Files::new(&t.0.join("x"), &arc, 0..2, |d, _| Ok(d.join("same"))).is_err());
        drop((g, arc));
    }

    #[test]
    fn mutate_add_delete_accumulates_with_imports() {
        let t = make("out-mutate");
        let g = Game::open(Some(t.0.clone()), None).unwrap();
        let arc = g.archive(0).unwrap().clone();
        let task = Task::silent();
        let out_path = g.at(ARCHIVE_OUT).join(arc.name());
        // 先新增一个成员并删除一个成员，再做一次普通 repack：增删记录均被完整保留。
        let del_idx = arc.index.find("note.txt").unwrap();
        let p = mutate_archive(&g, &arc, "edit", BTreeMap::new(), vec![("cg\\extra.png".into(), b"NEWPNG".to_vec(), None)], HashSet::from([del_idx]), &task)
            .unwrap();
        assert!(p.written && p.changed == 2);
        let p2 = repack(&g, &arc, "pic", BTreeMap::from([(0, b"PIC0".to_vec())]), &task).unwrap();
        assert!(p2.written);
        let final_arc = Archive::open(&out_path).unwrap();
        assert_eq!(final_arc.read(final_arc.index.find("cg\\extra.png").unwrap()).unwrap(), b"NEWPNG");
        assert_eq!(final_arc.read(final_arc.index.find("cg\\bg\\room.png").unwrap()).unwrap(), b"PIC0");
        assert!(final_arc.index.find("note.txt").is_none());
        drop((final_arc, g, arc));
    }
}
