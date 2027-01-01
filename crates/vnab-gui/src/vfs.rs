//! Read-only mounts for the same Loc / Item browser used by disks and game engines.
//! An index is shared by its folders. Only crossing an archive boundary performs I/O.
use crate::model;
use anyhow::{Context as _, Result, bail, ensure};
use std::{
    any::Any,
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};
use vnab_archive::{
    archives::{self, ArchiveSession, KnownPassword},
    stego,
};
use vnab_core::{
    Task,
    browse::{EngineLoc, Item, ItemKind, Loc, Media, Tag},
};

struct Row {
    // Only anonymous attachments need a display alias. Normal members own one path.
    alias: Option<Box<str>>,
    selector: String,
    size: u64,
    kind: Kind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Archive,
    File,
    Dir,
    Locked,
    LockedArchive,
    Special,
}

impl Kind {
    fn is_archive(&self) -> bool {
        matches!(self, Self::Archive | Self::LockedArchive)
    }

    fn is_locked(&self) -> bool {
        matches!(self, Self::Locked | Self::LockedArchive)
    }
}

impl Row {
    fn name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.selector)
    }
}

type Rows = Arc<[Row]>;

#[derive(Default)]
struct Root {
    rows: Rows,
    wrapper: Option<String>,
}

fn members(entries: Vec<archives::Entry>) -> Rows {
    entries
        .into_iter()
        .map(|e| {
            let kind = if e.is_link_or_special() || e.checked_path().is_err() {
                Kind::Special
            } else if e.is_password_protected() {
                if e.is_archive_member() { Kind::LockedArchive } else { Kind::Locked }
            } else if e.is_dir {
                Kind::Dir
            } else if e.can_open_archive() {
                Kind::Archive
            } else {
                Kind::File
            };
            Row { selector: e.path, alias: None, size: e.size, kind }
        })
        .collect()
}

fn media_root(input: &Path, task: &Task) -> Result<Root> {
    if !stego::is_candidate(input) {
        return Ok(Root::default());
    }
    let index = stego::browser_index(input, task)?;
    if let Some((outer, entry)) = index.inner {
        return Ok(Root { rows: members(vec![entry]), wrapper: Some(outer) });
    }
    let rows = index
        .payloads
        .into_iter()
        .enumerate()
        .map(|(i, p)| {
            let selector = p.selector;
            let kind = if archives::has_archive_suffix(&selector) { Kind::Archive } else { Kind::File };
            let alias = (!p.named).then(|| {
                let ext = selector.rsplit_once('.').map_or_else(|| "FILE".to_owned(), |(_, ext)| ext.to_ascii_uppercase());
                let name = if i == 0 { trf!("内嵌 {ext}", "Embedded {ext}") } else { trf!("内嵌 {ext} {}", "Embedded {ext} {}", i + 1) };
                name.into_boxed_str()
            });
            Row { alias, selector, size: p.size, kind }
        })
        .collect();
    Ok(Root { rows, wrapper: None })
}

// A column can request one known password. Noninteractive listing (search,
// address validation, export) must never start a dialog or iterate credentials.
#[derive(Clone)]
pub(crate) struct Unlock {
    pub seq: u64,
    pub source: PathBuf,
    pub name: String,
    pub directory: bool,
    pub reply: mpsc::Sender<KnownPassword>,
    pub task: Task,
}
pub(crate) type Questions = async_channel::Sender<Unlock>;
pub(crate) type Interactive<'a> = Option<(u64, &'a Questions)>;

fn ask(ui: Interactive<'_>, source: &Path, name: &str, directory: bool, task: &Task) -> Result<KnownPassword> {
    task.check()?;
    let (seq, sender) = ui.context(tr!("此归档需要密码，请在浏览器中打开", "Open the protected archive in the browser"))?;
    let (reply, receiver) = mpsc::channel();
    task.stage(tr!("等待归档密码", "Waiting for archive password"), 0);
    sender
        .try_send(Unlock { seq, source: source.into(), name: name.into(), directory, reply, task: task.clone() })
        .map_err(|_| anyhow::anyhow!("archive dialog unavailable"))?;
    loop {
        task.check()?;
        match receiver.recv_timeout(Duration::from_millis(100)) {
            Ok(secret) => return Ok(secret),
            Err(mpsc::RecvTimeoutError::Disconnected) => task.cancel(),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

// Opening a member and listing its directory are distinct operations. Keep
// a successful session even when its inner directory still needs a password.
struct Opened {
    pub session: Option<Arc<ArchiveSession>>,
    pub listing: Result<Rows>,
}

fn open_branch(source: &Path, chain: &[String], parent: Option<&ArchiveSession>, password: Option<&KnownPassword>, task: &Task) -> Result<Opened> {
    task.check()?;
    let (payload, trail) = chain.split_first().context("missing archive selector")?;
    let session = if let Some(parent) = parent {
        parent.open_member(chain.last().context("missing member")?, password, task)?
    } else if password.is_some() {
        stego::open_archive_session(source, payload, trail, password, task)?
    } else {
        return Ok(Opened { session: None, listing: stego::list_archive(source, payload, trail, task).map(members) });
    };
    let listing = session.members(None, task).map(members);
    Ok(Opened { session: Some(Arc::new(session)), listing })
}

const PREVIEW_LIMIT: u64 = 64 << 20;

struct Mount {
    source: PathBuf,
    // None: disk archive. Some([]): media attachments. Otherwise: the payload
    // selector followed by zero or more nested member selectors.
    media: Option<Vec<String>>,
    branch: Vec<String>,
    session: Mutex<Option<Arc<ArchiveSession>>>,
    index: Tree,
    stamp: String,
}

#[derive(Default)]
struct Tree {
    // Container-relative paths only; never join these onto the host filesystem.
    folders: HashMap<String, Vec<usize>>,
    nodes: Vec<Row>,
    bytes: Option<u64>,
    locked: bool,
}

impl Tree {
    fn build(rows: &Rows, task: &Task) -> Result<Self> {
        let mut tree = Tree { bytes: Some(0), ..Tree::default() };
        tree.folders.insert(String::new(), vec![]);
        let mut paths = std::collections::HashSet::new();
        let mut budget = 64usize << 20;
        for row in rows.iter() {
            task.check()?;
            ensure!(row.kind != Kind::Special, "invalid or special archive member: {}", row.selector);
            if row.kind != Kind::Dir {
                tree.bytes = tree.bytes.and_then(|bytes| bytes.checked_add(row.size));
                tree.locked |= row.kind.is_locked();
            }
            let path = row.selector.strip_suffix('/').unwrap_or(&row.selector);
            ensure!(path.len() <= 4096 && path.split('/').count() <= 128, "archive path too deep or long");
            let mut parent = "";
            for (offset, _) in path.match_indices('/').chain(std::iter::once((path.len(), ""))) {
                let prefix = &path[..offset];
                let part = &path[parent.len()..offset];
                ensure!(!matches!(part.trim_start_matches('/'), "" | "." | "..") && !part.contains('\\'), "invalid virtual path");
                let folder = offset != path.len() || row.kind == Kind::Dir;
                if folder && tree.folders.contains_key(prefix) {
                    parent = prefix;
                    continue;
                }
                budget = budget.checked_sub(prefix.len()).context("virtual path budget exceeded")?;
                ensure!(paths.insert(prefix), "ambiguous archive member: {prefix}");
                ensure!(tree.nodes.len() < 500_000, "virtual directory entry limit exceeded");
                let index = tree.nodes.len();
                tree.nodes.push(Row {
                    selector: prefix.to_owned(),
                    alias: if folder { None } else { row.alias.clone() },
                    size: if folder { 0 } else { row.size },
                    kind: if folder { Kind::Dir } else { row.kind },
                });
                tree.folders.get_mut(parent).context("missing virtual parent")?.push(index);
                if folder {
                    tree.folders.insert(prefix.to_owned(), vec![]);
                }
                parent = prefix;
            }
        }
        Ok(tree)
    }
}

struct Node {
    mount: Arc<Mount>,
    index: usize,
}

impl Mount {
    fn root(
        source: &Path, rows: Rows, media: Option<Vec<String>>, session: Option<Arc<ArchiveSession>>, branch: Vec<String>, task: &Task,
    ) -> Result<Vec<Item>> {
        let index = Tree::build(&rows, task)?;
        let mount = Arc::new(Self { source: source.into(), media, session: Mutex::new(session), index, branch, stamp: Loc::Path(source.into()).cache_key() });
        mount.children("", task)
    }

    fn children(self: &Arc<Self>, prefix: &str, task: &Task) -> Result<Vec<Item>> {
        let ids = self.index.folders.get(prefix).context("missing virtual folder")?;
        ids.iter()
            .map(|&index| {
                task.check()?;
                let node = Node { mount: self.clone(), index };
                let row = node.row();
                let name = node.file_name();
                let kind = match row.kind {
                    Kind::Dir => ItemKind::Dir,
                    Kind::Archive | Kind::LockedArchive => ItemKind::Archive,
                    _ => ItemKind::File,
                };
                let media =
                    if kind == ItemKind::File && !row.kind.is_locked() && row.size <= PREVIEW_LIMIT { model::generic_media(&name) } else { Media::Unknown };
                Ok(Item {
                    count: self.index.folders.get(&row.selector).map(Vec::len),
                    size: row.size,
                    time: 0,
                    name,
                    kind,
                    tag: Tag::media(media),
                    loc: Loc::Engine(Arc::new(node)),
                })
            })
            .collect()
    }

    // Range-indexed media is only materialized for a read/export. Siblings
    // share one session; closing the column releases it after active jobs end.
    fn session(&self, task: &Task) -> Result<Arc<ArchiveSession>> {
        task.check()?;
        self.check_source()?;
        let mut slot = self.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        task.check()?;
        if let Some(session) = &*slot {
            return Ok(session.clone());
        }
        let (payload, trail) = self.media.as_deref().and_then(|chain| chain.split_first()).context("missing attachment")?;
        let session = Arc::new(stego::open_archive_session(&self.source, payload, trail, None, task)?);
        *slot = Some(session.clone());
        Ok(session)
    }

    fn check_source(&self) -> Result<()> {
        ensure!(self.stamp == Loc::Path(self.source.clone()).cache_key(), "source changed; reopen the archive");
        Ok(())
    }
}

impl Node {
    fn row(&self) -> &Row {
        &self.mount.index.nodes[self.index]
    }

    fn list(&self, task: &Task, ui: Interactive<'_>) -> Result<Vec<Item>> {
        let m = &self.mount;
        let row = self.row();
        m.check_source()?;
        if row.kind == Kind::Dir {
            return m.children(&row.selector, task);
        }
        ensure!(row.kind.is_archive(), "not a virtual folder");
        ensure!(m.branch.len() <= stego::MAX_NESTED_MEMBERS, "nested archive depth limit reached");
        let password = row.kind.is_locked().then(|| ask(ui, &m.source, &row.selector, false, task)).transpose()?;
        let mut branch = m.branch.clone();
        branch.push(row.selector.clone());
        let mut media = m.media.clone();
        if let Some(chain) = &mut media {
            chain.push(row.selector.clone());
        }
        let parent = m.session.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        let Opened { session, listing } = open_branch(&m.source, media.as_deref().unwrap_or(&branch), parent.as_deref(), password.as_ref(), task)?;
        drop(password);
        let (entries, session) = match listing {
            Ok(entries) => (entries, session),
            Err(_) if ui.is_some() && private_directory(&row.selector) => {
                let secret = ask(ui, &m.source, &row.selector, true, task)?;
                let session = match session {
                    Some(s) => s,
                    None => {
                        let (payload, trail) = media.as_deref().and_then(|c| c.split_first()).context("missing attachment")?;
                        Arc::new(stego::open_archive_session(&m.source, payload, trail, None, task)?)
                    }
                };
                (members(session.members(Some(&secret), task)?), Some(session))
            }
            Err(err) => return Err(err),
        };
        Mount::root(&m.source, entries, media, session, branch, task)
    }

    fn read_task(&self, task: &Task) -> Result<Vec<u8>> {
        let m = &self.mount;
        let row = self.row();
        task.check()?;
        m.check_source()?;
        ensure!(!row.kind.is_locked(), "{}", tr!("加密成员请先解压", "Extract the encrypted member first"));
        ensure!(row.kind != Kind::Dir && row.kind != Kind::Special, "not a regular file");
        ensure!(row.size <= PREVIEW_LIMIT, "{}", tr!("成员超过 64 MiB，请先解压再预览", "Member exceeds 64 MiB; extract before previewing"));
        if m.media.as_ref().is_some_and(Vec::is_empty) {
            return stego::read_payload(&m.source, &row.selector, PREVIEW_LIMIT, task);
        }
        let session = m.session(task)?;
        session.read_member(&row.selector, PREVIEW_LIMIT, task)
    }
}

impl EngineLoc for Node {
    fn key(&self) -> String {
        format!("vfs:{:?}:{:?}:{:?}:{}", self.mount.source, self.mount.branch, self.row().selector, self.index)
    }
    fn cache_key(&self) -> String {
        format!("{}@{}", self.key(), self.mount.stamp)
    }
    fn name(&self) -> String {
        let m = &self.mount;
        format!("{}>{}", m.source.display(), m.branch.iter().map(String::as_str).chain(std::iter::once(self.row().name())).collect::<Vec<_>>().join(">"))
    }
    fn file_name(&self) -> String {
        self.row().name().rsplit('/').next().unwrap_or_default().to_owned()
    }
    fn is_container(&self) -> bool {
        self.row().kind == Kind::Dir || self.row().kind.is_archive()
    }
    fn game_root(&self) -> Option<PathBuf> {
        None
    }
    fn read(&self) -> Result<Vec<u8>> {
        self.read_task(&Task::silent())
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
}

fn private_directory(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("7z") || ext.eq_ignore_ascii_case("rar"))
}

pub(crate) fn read(loc: &Loc, task: &Task) -> Result<Vec<u8>> {
    match loc.engine::<Node>() {
        Some(node) => node.read_task(task),
        None => loc.read(),
    }
}

pub(crate) fn list(loc: &Loc, task: &Task, ui: Interactive<'_>) -> Result<Vec<Item>> {
    if let Some(node) = loc.engine::<Node>() {
        return node.list(task, ui);
    }
    let Loc::Path(path) = loc else { bail!("not a mounted location") };
    if archives::is_candidate(path) {
        let session = Arc::new(ArchiveSession::open_disk(path)?);
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let entries = match archives::list_task(path, task) {
            Ok(entries) => entries,
            Err(_) if ui.is_some() && private_directory(&name) => {
                let password = ask(ui, path, &name, true, task)?;
                session.members(Some(&password), task)?
            }
            Err(e) => return Err(e),
        };
        Mount::root(path, members(entries), None, Some(session), vec![], task)
    } else {
        let items = media_items(path, task)?;
        ensure!(!items.is_empty(), "{}", tr!("此文件没有可浏览的内嵌文件", "No embedded files to browse"));
        Ok(items)
    }
}

pub(crate) fn media_items(path: &Path, task: &Task) -> Result<Vec<Item>> {
    task.check()?;
    let root = media_root(path, task)?;
    if root.rows.is_empty() {
        return Ok(Vec::new());
    }
    Mount::root(path, root.rows, Some(root.wrapper.into_iter().collect()), None, vec![], task)
}

pub(crate) fn locked(loc: &Loc) -> bool {
    loc.engine::<Node>().is_some_and(|node| node.row().kind.is_locked())
}

/// Retains the current archive, not a second navigation stack.
#[derive(Clone)]
pub(crate) struct OpenArchive(Arc<Mount>);

impl OpenArchive {
    pub fn from_column(loc: &Loc, first: &Item) -> Option<Self> {
        let container = loc.engine::<Node>()?;
        let mount = &first.loc.engine::<Node>()?.mount;
        (container.row().kind.is_archive() && !mount.branch.is_empty()).then(|| Self(mount.clone()))
    }

    pub fn source(&self) -> &Path {
        &self.0.source
    }
    pub fn name(&self) -> &str {
        self.0.branch.last().map_or("archive", String::as_str)
    }
    pub fn estimate(&self) -> Option<(u64, usize)> {
        self.0.index.bytes.map(|n| (n, self.0.index.nodes.len()))
    }
    pub fn locked(&self) -> bool {
        self.0.index.locked
    }
    pub fn session(&self, task: &Task) -> Result<Arc<ArchiveSession>> {
        self.0.session(task)
    }
}

pub(crate) fn mounted(loc: &Loc) -> bool {
    loc.engine::<Node>().is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    fn row(name: &str, kind: Kind) -> Row {
        Row { alias: None, selector: name.to_owned(), size: 5, kind }
    }

    #[test]
    fn folders_are_indexed_once_and_same_basenames_have_distinct_keys() -> Result<()> {
        let task = Task::silent();
        let rows: Rows = Arc::from([row("a/data.txt", Kind::File), row("a/", Kind::Dir), row("b/data.txt", Kind::File), row("empty/", Kind::Dir)]);
        let root = Mount::root(Path::new("test.zip"), rows, None, None, vec![], &task)?;
        ensure!(root.len() == 3 && root[0].count == Some(1) && root[2].count == Some(0));
        let a = list(&root[0].loc, &task, None)?;
        let b = list(&root[1].loc, &task, None)?;
        ensure!(a[0].name == b[0].name && a[0].loc.key() != b[0].loc.key());
        ensure!(list(&root[2].loc, &task, None)?.is_empty());
        Ok(())
    }

    #[test]
    fn archive_hints_skip_folders_and_keep_lock_after_overflow() -> Result<()> {
        let task = Task::silent();
        let rows: Rows = Arc::from([row("dir/", Kind::Dir), row("dir/item", Kind::File)]);
        let index = Tree::build(&rows, &task)?;
        ensure!(index.bytes == Some(5) && !index.locked);
        let mut huge = row("huge", Kind::File);
        huge.size = u64::MAX;
        let rows: Rows = Arc::from([huge, row("item", Kind::File), row("locked", Kind::Locked)]);
        let index = Tree::build(&rows, &task)?;
        ensure!(index.bytes.is_none() && index.locked);
        Ok(())
    }

    #[test]
    fn reject_ambiguous_unsafe_and_cancelled_indexes() {
        for paths in [vec!["a", "a/b"], vec!["a/b", "a"], vec!["a", "a"], vec!["../b"], vec!["a//b"], vec!["/b"], vec!["a/./b"]] {
            let rows: Rows = paths.iter().map(|name| row(name, Kind::File)).collect();
            assert!(Tree::build(&rows, &Task::silent()).is_err(), "{paths:?}");
        }
        let cancelled = Task::silent();
        cancelled.cancel();
        assert!(Tree::build(&Arc::<[Row]>::from([row("file", Kind::File)]), &cancelled).is_err());
    }

    #[test]
    #[ignore = "requires VNAB_TEST_GAME, isolated settings and the YU-RIS plugin"]
    fn engine_keeps_its_game_and_own_locations() -> Result<()> {
        let root = PathBuf::from(std::env::var_os("VNAB_TEST_GAME").context("missing game")?);
        vnab_core::plugin::load();
        let task = Task::silent();
        let settings = Settings::default();
        let (game, items) = model::list(&Loc::Path(root.clone()), None, &settings, &task)?;
        let game = game.context("YU-RIS not identified")?;
        ensure!(!items.is_empty());
        for relative in ["pac/cg.ypf", "补丁/步兵补丁/cg.ypf", "补丁/原版备份/cg.ypf"] {
            let path = root.join(relative);
            let (owner, items) = model::list(&Loc::Path(path), Some(game.clone()), &settings, &task)?;
            ensure!(owner.is_some() && !items.is_empty() && items.iter().all(|i| !mounted(&i.loc)), "{relative}: wrong owner or empty index");
            println!("{relative}: {} engine entries", items.len());
            if let Some(folder) = items.iter().find(|it| model::is_container(it)) {
                let (owner, sub) = model::list(&folder.loc, owner, &settings, &task)?;
                ensure!(owner.is_some() && !sub.is_empty());
            }
        }
        Ok(())
    }
}
