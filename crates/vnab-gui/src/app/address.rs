//! 顶栏的地址栏：像 Windows 资源管理器的地址栏，显示最后一栏的位置；点一下（或 Ctrl+L / Alt+D）变成输入框。
//!
//! - 输入文件夹路径回车：从包含它的起始位置（没有就加一个：它所在的游戏的根目录，不在游戏里就是这个文件夹）一栏一栏点进去；
//!   是游戏就和点进去一样识别、打开。
//! - 游戏里的路径照列表里的名字一层层对：虚拟路径开着时是引擎的虚拟路径（KiriKiri 的 `bgimage.xp3>bg01.png`），关着时是磁盘路径
//!   加封包成员（`bgimage.xp3\bg01.png`）；分隔符 `\`、`/`、`>` 都认。对不上的那一层要是有虚拟文件夹（只供浏览的分组），
//!   在它们里面找。定位到文件就选中并预览。
//! - 先在后台把整条路走一遍（[`resolve`]，和界面列出用的是同一个 `model::list`），走通了才跳；走不通在输入框下面写出是哪一段
//!   找不到，不跳。
//! - 目录补全：输入框下面列出当前这一层磁盘目录里名字对得上的（文件夹在前），↑↓ 选、Tab 补全。

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use vnab_core::Task;
use vnab_core::browse::{Item, ItemKind, Loc, Refs};

use crate::model;

/// 路径里的分隔符：磁盘的 `\`、`/`，KiriKiri 存储的 `>`。
pub const SEPS: [char; 3] = ['\\', '/', '>'];

fn same(a: char, b: char, fold: bool) -> bool {
    let n = |c: char| if c == '/' { '\\' } else { c };
    let (a, b) = (n(a), n(b));
    a == b || (fold && a.to_lowercase().eq(b.to_lowercase()))
}

/// `rest` 以名字 `name` 开头（`\` 和 `/` 算一样，`fold` 不分大小写），并且名字之后是分隔符或结尾：给出后面剩下的（去掉开头的分隔符）。
#[must_use]
pub fn after<'a>(rest: &'a str, name: &str, fold: bool) -> Option<&'a str> {
    if name.is_empty() {
        return None;
    }
    let mut it = rest.char_indices();
    for n in name.chars() {
        let (_, r) = it.next()?;
        if !same(r, n, fold) {
            return None;
        }
    }
    let cut = it.next().map_or(rest.len(), |(i, _)| i);
    let tail = &rest[cut..];
    let ends = name.ends_with(SEPS) || tail.is_empty() || tail.starts_with(SEPS);
    ends.then(|| tail.trim_start_matches(SEPS))
}

/// 这一层里对得上 `rest` 开头的那一项（名字最长的；磁盘上的不分大小写）和剩下的路径。
#[must_use]
pub fn best<'a>(items: &[Item], rest: &'a str) -> Option<(usize, &'a str)> {
    items
        .iter()
        .enumerate()
        .filter_map(|(i, it)| after(rest, &it.name, matches!(it.loc, Loc::Path(_))).map(|r| (i, r, it.name.chars().count())))
        .max_by_key(|x| x.2)
        .map(|(i, r, _)| (i, r))
}

/// 地址的第一段：`rest` 里到下一个分隔符为止。
fn head(rest: &str) -> &str {
    rest.split(SEPS).next().unwrap_or(rest)
}

/// 走通的路：从哪个起始位置开始（不在起始位置里就是 `new_root`），之后每一栏选哪一项（位置的键），最后一项是不是文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub root: PathBuf,
    pub new_root: bool,
    pub keys: Vec<String>,
}

/// `path` 以文件夹 `dir` 开头（不分大小写，`\`、`/` 一样）：剩下的部分。
#[must_use]
pub fn under<'a>(path: &'a str, dir: &Path) -> Option<&'a str> {
    let d = dir.display().to_string();
    let d = d.trim_end_matches(['\\', '/']);
    // `G:\` 这样的根：去掉末尾的分隔符后是 `G:`，后面接着分隔符或结尾。
    let r = after(path, d, true)?;
    Some(r)
}

/// 最长的、在磁盘上是文件夹的开头（在分隔符处断开）。
fn longest_existing_dir(s: &str) -> Option<PathBuf> {
    let mut cuts: Vec<usize> = s.char_indices().filter(|(_, c)| SEPS.contains(c)).map(|(i, _)| i).collect();
    cuts.push(s.len());
    cuts.into_iter()
        .rev()
        .map(|i| &s[..i])
        .filter(|p| !p.is_empty())
        .map(|p| PathBuf::from(if p.ends_with(':') { format!("{p}\\") } else { p.to_owned() }))
        .find(|p| p.is_dir())
}

/// 把输入的地址走一遍：和界面一样一层层列出（同一个 `model::list`），每层按名字对上一项。走不通的报错写出是哪一段。
pub fn resolve(text: &str, roots: &[PathBuf], settings: &crate::settings::Settings, task: &Task) -> Result<Route> {
    let s = text.trim().trim_matches('"').trim();
    if s.is_empty() {
        bail!("{}", tr!("输入一个路径", "Type a path"));
    }
    // 包含它的起始位置（最长的那个）。
    let known = roots.iter().filter_map(|r| under(s, r).map(|rest| (r, rest))).max_by_key(|(r, _)| r.as_os_str().len());
    let (root, new_root, mut rest) = match known {
        Some((r, rest)) => (r.clone(), false, rest),
        None => {
            let Some(dir) = longest_existing_dir(s) else { bail!("{}", trf!("未找到目录：{s}", "Directory not found: {s}")) };
            // 它所在的游戏（往上找第一个认得出的游戏根目录）；不在游戏里就是这个文件夹本身。
            let mut root = dir.clone();
            for a in dir.ancestors() {
                task.check()?;
                match vnab_core::engine::identify_folder(a, task)? {
                    vnab_core::engine::Folder::Game(id) => {
                        root = id.root;
                        break;
                    }
                    vnab_core::engine::Folder::Games(_) => break,
                    vnab_core::engine::Folder::Unknown => {}
                }
            }
            let rest = under(s, &root).unwrap_or_default();
            (root, true, rest)
        }
    };
    let mut keys = Vec::new();
    let mut loc = Loc::Path(root.clone());
    let mut game = None;
    let mut so_far = root.display().to_string();
    let hide = settings.hide_unreferenced;
    while !rest.is_empty() {
        task.check()?;
        let (g, items) = model::list(&loc, game.clone(), settings, task)?;
        let shown: Vec<Item> = items.into_iter().filter(|i| !(hide && i.tag.refs == Refs::Unused)).collect();
        let (chain, item, tail) = match find(&shown, rest, g.as_ref(), settings, task)? {
            Some(x) => x,
            None => bail!("{}", trf!("{so_far} 中不存在 {}", "{so_far} does not contain {}", head(rest))),
        };
        if !tail.is_empty() && !(model::is_container(&item) || model::is_openable_file(&item) || model::media_path(&item)) {
            bail!("{}", trf!("{} 不是目录，无法定位后续路径 {tail}", "{} is not a folder; cannot locate {tail}", item.name));
        }
        for c in &chain {
            keys.push(c.loc.key());
        }
        keys.push(item.loc.key());
        if !so_far.ends_with(SEPS) {
            so_far.push('\\');
        }
        so_far.push_str(&item.name);
        loc = item.loc;
        game = g;
        rest = tail;
    }
    Ok(Route { root, new_root, keys })
}

/// 列出的虚拟文件夹最多看这么多个（每个都要列一次）。
const GROUPS_MAX: usize = 4096;

type Found<'a> = Option<(Vec<Item>, Item, &'a str)>;

/// 这一层里对上的项；直接对不上时在虚拟文件夹（只供浏览的分组）里找，给出经过的虚拟文件夹。
fn find<'a>(
    items: &[Item], rest: &'a str, game: Option<&std::sync::Arc<dyn vnab_core::engine::Game>>, settings: &crate::settings::Settings, task: &Task,
) -> Result<Found<'a>> {
    if let Some((i, tail)) = best(items, rest) {
        return Ok(items.get(i).cloned().map(|it| (Vec::new(), it, tail)));
    }
    let mut queue: std::collections::VecDeque<(Vec<Item>, Item)> =
        items.iter().filter(|i| i.kind == ItemKind::Group).map(|g| (Vec::new(), g.clone())).collect();
    let mut seen = 0;
    while let Some((chain, g)) = queue.pop_front() {
        task.check()?;
        seen += 1;
        if seen > GROUPS_MAX {
            break;
        }
        let (_, children) = model::list(&g.loc, game.cloned(), settings, task)?;
        let mut chain = chain;
        chain.push(g);
        if let Some((i, tail)) = best(&children, rest) {
            return Ok(children.get(i).cloned().map(|it| (chain, it, tail)));
        }
        for c in children.into_iter().filter(|c| c.kind == ItemKind::Group) {
            queue.push_back((chain.clone(), c));
        }
    }
    Ok(None)
}

/// 地址栏显示的位置：最后一个磁盘上的位置（文件夹、封包文件），再接后面各栏的名字（`>` 结尾的存储名后面不加 `\`）。
#[must_use]
pub fn join(disk: &Path, names: &[&str]) -> String {
    let mut s = disk.display().to_string();
    for n in names {
        if !s.ends_with(SEPS) {
            s.push('\\');
        }
        s.push_str(n);
    }
    s
}

/// 补全的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    pub name: String,
    pub dir: bool,
}

/// 补全：输入到最后一个 `\` / `/` 为止的磁盘目录里，名字以后面那段开头（不分大小写）的项，文件夹在前，最多 `max` 个。
/// 给出那个目录的写法（输入里原样的前半段）和各项。
#[must_use]
pub fn suggest(text: &str, max: usize) -> (String, Vec<Suggestion>) {
    let trimmed = text.trim();
    let s = if trimmed.starts_with('"') || trimmed.ends_with('"') { trimmed.trim_matches('"') } else { text };
    let Some(cut) = s.rfind(['\\', '/']) else { return (String::new(), Vec::new()) };
    let (base, prefix) = (&s[..=cut], &s[cut + 1..]);
    let Ok(rd) = std::fs::read_dir(Path::new(base)) else { return (base.to_owned(), Vec::new()) };
    let low = prefix.to_lowercase();
    let mut v: Vec<Suggestion> = rd
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.to_lowercase().starts_with(&low).then(|| Suggestion { dir: e.file_type().is_ok_and(|t| t.is_dir()), name })
        })
        .collect();
    v.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v.truncate(max);
    (base.to_owned(), v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use vnab_core::browse::{EngineLoc, Tag};

    struct E(String);
    impl EngineLoc for E {
        fn key(&self) -> String {
            format!("e:{}", self.0)
        }
        fn name(&self) -> String {
            self.0.clone()
        }
        fn file_name(&self) -> String {
            self.0.clone()
        }
        fn is_container(&self) -> bool {
            true
        }
        fn game_root(&self) -> Option<PathBuf> {
            None
        }
        fn read(&self) -> anyhow::Result<Vec<u8>> {
            Ok(Vec::new())
        }
        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn engine(name: &str, kind: ItemKind) -> Item {
        Item { name: name.into(), kind, size: 0, count: None, time: 0, loc: Loc::Engine(Arc::new(E(name.into()))), tag: Tag::default() }
    }

    /// 名字之后要是分隔符或结尾；`\` 和 `/` 一样；`>` 结尾的存储名后面直接接成员。
    #[test]
    fn names_match_at_separators() {
        assert_eq!(after(r"image\bg.png", "image", false), Some("bg.png"));
        assert_eq!(after("image/bg.png", "image", false), Some("bg.png"));
        assert_eq!(after("images/bg.png", "image", false), None);
        assert_eq!(after("bgimage.xp3>bg12d.png", "bgimage.xp3>", false), Some("bg12d.png"));
        assert_eq!(after("bgimage.xp3>bg12d.png", "bgimage.xp3", false), Some("bg12d.png"));
        assert_eq!(after(r"a/b\c", r"a\b", false), Some("c"));
        assert_eq!(after("Image", "image", false), None);
        assert_eq!(after("Image", "image", true), Some(""));
    }

    /// 同一层有前缀相同的几项（`scn` 和 `scn/sub` 并成一项的）：取名字最长的那个。
    #[test]
    fn longest_name_wins() {
        let items = vec![engine("scn", ItemKind::Dir), engine("scn/sub", ItemKind::Dir), engine("x.ks", ItemKind::File)];
        assert_eq!(best(&items, "scn/sub/a.ks"), Some((1, "a.ks")));
        assert_eq!(best(&items, "scn/other"), Some((0, "other")));
        assert_eq!(best(&items, "x.ks"), Some((2, "")));
        assert_eq!(best(&items, "y.ks"), None);
    }

    #[test]
    fn address_joins_columns() {
        let g = Path::new(r"D:\Games\Demo\05");
        assert_eq!(join(g, &["bgimage.pak>", "image", "bg.png"]), r"D:\Games\Demo\05\bgimage.pak>image\bg.png");
        assert_eq!(join(Path::new(r"D:\"), &["Games"]), r"D:\Games");
        assert_eq!(under(r"d:\games\demo\05\data", Path::new(r"D:\Games\Demo")), Some(r"05\data"));
        assert_eq!(under(r"D:\Games\Demo0", Path::new(r"D:\Games\Demo")), None);
        assert_eq!(under(r"D:\Games", Path::new(r"D:\")), Some("Games"));
    }

    /// 磁盘上一路点进去：从起始位置走到文件，键是各栏要选的项；不分大小写；找不到的写出是哪一段，不给路。
    #[test]
    fn resolves_folders_and_files_on_disk() {
        let base = std::env::temp_dir().join(format!("vnab-address-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("a").join("b")).unwrap();
        std::fs::write(base.join("a").join("b").join("c.txt"), "x").unwrap();
        let settings = crate::settings::Settings::default();
        let task = Task::silent();
        let roots = vec![base.clone()];
        let typed = format!(r"{}\A\b/c.txt", base.display());
        let r = resolve(&typed, &roots, &settings, &task).unwrap();
        assert!(!r.new_root);
        assert_eq!(r.root, base);
        let want: Vec<String> =
            [base.join("a"), base.join("a").join("b"), base.join("a").join("b").join("c.txt")].iter().map(|p| p.display().to_string()).collect();
        assert_eq!(r.keys, want);
        let e = resolve(&format!(r"{}\a\nope\c.txt", base.display()), &roots, &settings, &task).unwrap_err().to_string();
        assert!(e.contains("nope"), "{e}");
        let e = resolve(&format!(r"{}\a\b\c.txt\more", base.display()), &roots, &settings, &task).unwrap_err().to_string();
        assert!(e.contains("more"), "{e}");
        // 不在起始位置里：加一个（不是游戏：这个文件夹本身）。
        let r = resolve(&format!(r"{}\a\b", base.display()), &[], &settings, &task).unwrap();
        assert!(r.new_root);
        assert_eq!(r.root, base.join("a").join("b"));
        assert!(r.keys.is_empty());
        // 补全：文件夹在前。
        std::fs::write(base.join("a").join("bz.txt"), "x").unwrap();
        let (dir, s) = suggest(&format!(r"{}\a\B", base.display()), 10);
        assert!(dir.ends_with(r"a\"));
        assert_eq!(s, vec![Suggestion { name: "b".into(), dir: true }, Suggestion { name: "bz.txt".into(), dir: false }]);
        // 带首尾引号的粘贴路径同样能补全。
        let (dir_q, s_q) = suggest(&format!("\"{}\\a\\B\"", base.display()), 10);
        assert_eq!(dir_q, dir);
        assert_eq!(s_q, s);
        let _ = std::fs::remove_dir_all(&base);
    }
}
