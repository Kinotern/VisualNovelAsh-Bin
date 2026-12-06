//! 封包里的虚拟文件夹：成员成千上万的封包不再是一条平铺的长列表。
//!
//! 封包本身没有目录，这里分出来的文件夹只是看法（路径里写着“（虚拟）”），不影响任何操作：
//! 成员还是那个成员，预览、导出、右键菜单、保存并回封都照旧。
//!
//! * **图片**按游戏的图库（[`Plan`]，引擎从游戏的表格和脚本里算出来）分：立绘 / CG → 引擎给的各级标题。
//!   一张图在图库里出现在好几处时（一张表情配好几个身体），放在这些地方共同的上一层，所以每个成员只出现一次。
//! * **其余的成员**（声音、脚本，图库里没有的图）按名字分：取全部名字共同的开头之后的下一段
//!   （一个单词，或数字的下一位），同一段的归一组；一组里还是太多就接着往下分。
//! * 一层里的成员不超过上限（设置里可改，默认 [`LEVEL_MAX`]）就不分——小封包保持平铺。
//!
//! 分组不看游戏用什么命名：只用图库给的结构，和名字本身的公共开头。
//!
//! **只供浏览。** 按名字分用的是公共开头和几个阈值（[`LEVEL_MAX`]、`SMALL`、`MAX_DEPTH`），标题前缀相同就合并，
//! 这些都只是为了列表好看：虚拟文件夹（[`vnab_core::browse::ItemKind::Group`]）不能决定任何输出。
//! 整包导出、回封、移植包一律按封包原来的结构（成员原名里的目录），不按这里的分组；每个成员一定出现在树里，且只出现一次。

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// 一层里最多平铺多少个成员（默认值）。
pub const LEVEL_MAX: usize = 200;
/// 按名字分时，不到这么多个成员的一组不单独成文件夹（留在这一层）。
const SMALL: usize = 3;
/// 按名字最多往下分这么多层。
const MAX_DEPTH: usize = 12;

/// 图库的两页。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Sprites,
    Cg,
}

/// 一个虚拟文件夹（根是整个封包）。
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Node {
    pub title: String,
    /// 图库的页（标题按界面语言现取）。
    pub page: Option<Page>,
    pub folders: Vec<Arc<Node>>,
    /// 直接在这一层的成员（封包里的序号）。
    pub members: Vec<usize>,
}

impl Node {
    /// 显示的名字。
    pub fn label(&self) -> String {
        let page = match self.page {
            Some(Page::Sprites) => vnab_core::tr!("立绘", "Sprites"),
            Some(Page::Cg) => "CG",
            None => return self.title.clone(),
        };
        if self.title.is_empty() { page.to_owned() } else { format!("{page} · {}", self.title) }
    }

    /// 里面一共多少个成员（连子文件夹里的）。
    pub fn count(&self) -> usize {
        self.members.len() + self.folders.iter().map(|f| f.count()).sum::<usize>()
    }

    /// 一次递归统计子树内的成员数与按 `f` 汇总的总大小（零分配、不排序）。
    #[must_use]
    pub fn sum_by<F: Fn(usize) -> u64>(&self, f: &F) -> (usize, u64) {
        let mut count = self.members.len();
        let mut total = 0u64;
        for &m in &self.members {
            total = total.saturating_add(f(m));
        }
        for folder in &self.folders {
            let (c, b) = folder.sum_by(f);
            count += c;
            total = total.saturating_add(b);
        }
        (count, total)
    }

    /// 里面的全部成员（连子文件夹里的），按封包里的顺序。
    pub fn all(&self) -> Vec<usize> {
        fn walk(n: &Node, out: &mut Vec<usize>) {
            out.extend(&n.members);
            for f in &n.folders {
                walk(f, out);
            }
        }
        let mut out = Vec::with_capacity(self.count());
        walk(self, &mut out);
        out.sort_unstable();
        out
    }

    /// 成员 `member` 在哪：一路要进的子文件夹（`folders` 里的位置）；就在这一层是空的，不在里面是 None。
    pub fn path_to(&self, member: usize) -> Option<Vec<usize>> {
        if self.members.contains(&member) {
            return Some(Vec::new());
        }
        self.folders.iter().enumerate().find_map(|(i, f)| {
            let mut rest = f.path_to(member)?;
            rest.insert(0, i);
            Some(rest)
        })
    }
}

// ---------------------------------------------------------------- 按名字分

/// 成员名去掉扩展名、转小写（分组只看这个）。
pub fn stem(name: &str) -> String {
    let lower = name.to_lowercase();
    match lower.rfind('.') {
        Some(i) if !lower[i..].contains(['\\', '/', ':']) => lower[..i].to_owned(),
        _ => lower,
    }
}

/// 全部名字共同的开头有多长（字节，落在字符边界上）。
fn common_prefix(names: &[&str]) -> usize {
    let Some(first) = names.first() else { return 0 };
    let mut n = first.len();
    for s in &names[1..] {
        n = first.bytes().zip(s.bytes()).take(n).take_while(|(a, b)| a == b).count();
    }
    while !first.is_char_boundary(n) {
        n -= 1;
    }
    n
}

/// 名字从 `from` 往后的“下一段”到哪为止（零分配扫描）：`from` 落在数字或符号上就多取一个字符；
/// 落在字母/汉字上且 `whole` 为真就取到该词段结束（`whole` 为假时也只多取一个字符）。名字不比 `from` 长时就是整个名字。
fn next_cut(name: &str, from: usize, whole: bool) -> usize {
    let Some(tail) = name.get(from..) else { return name.len() };
    let mut chars = tail.char_indices();
    let Some((_, first)) = chars.next() else { return name.len() };
    let one = from + first.len_utf8();
    if !whole || first.is_ascii_digit() || !first.is_alphanumeric() {
        return one;
    }
    for (off, c) in chars {
        if c.is_ascii_digit() || !c.is_alphanumeric() {
            return from + off;
        }
    }
    name.len()
}

/// 按名字把 `items`（成员序号, 小写的名字）分成文件夹；返回 (文件夹, 留在这一层的成员)。
fn split(items: &[(usize, &str)], max: usize, depth: usize) -> (Vec<Arc<Node>>, Vec<usize>) {
    let flat = || (Vec::new(), items.iter().map(|(i, _)| *i).collect());
    if items.len() <= max || depth >= MAX_DEPTH {
        return flat();
    }
    let names: Vec<&str> = items.iter().map(|(_, n)| *n).collect();
    let from = common_prefix(&names);
    // 先按“下一个单词 / 下一位数字”分；这样分不出像样的组（全是零散的）就一个字符一个字符地分。
    for whole in [true, false] {
        let mut buckets: BTreeMap<&str, Vec<(usize, &str)>> = BTreeMap::new();
        for &(i, n) in items {
            buckets.entry(&n[..next_cut(n, from, whole)]).or_default().push((i, n));
        }
        let big = buckets.values().filter(|b| b.len() >= SMALL).count();
        if big == 0 || buckets.len() < 2 {
            continue;
        }
        let (mut folders, mut direct) = (Vec::new(), Vec::new());
        for (key, bucket) in buckets {
            if bucket.len() < SMALL {
                direct.extend(bucket.iter().map(|(i, _)| *i));
                continue;
            }
            let (sub, members) = split(&bucket, max, depth + 1);
            // 这一组的名字都以 key 开头；key 停在一个词 / 一串数字的中间时加上省略号。
            let rest = bucket.iter().find_map(|(_, n)| n[key.len()..].chars().next());
            let middle = match (key.chars().last(), rest) {
                (Some(a), Some(b)) => (a.is_ascii_digit() && b.is_ascii_digit()) || (a.is_alphabetic() && b.is_alphabetic()),
                _ => false,
            };
            let title = if middle { format!("{key}…") } else { key.to_owned() };
            folders.push(Arc::new(Node { title, page: None, folders: sub, members }));
        }
        direct.sort_unstable();
        return (folders, direct);
    }
    flat()
}

// ---------------------------------------------------------------- 按图库分

/// 图库的骨架：只有标题和层级。
#[derive(Debug, Default, Clone)]
pub struct Skel {
    pub title: String,
    pub page: Option<Page>,
    pub children: Vec<Skel>,
}

impl Skel {
    /// 名字是 `title` 的子节点（没有就加一个），返回它的位置。
    pub fn child(&mut self, title: &str) -> usize {
        if let Some(i) = self.children.iter().position(|c| c.title == title) {
            return i;
        }
        self.children.push(Skel { title: title.to_owned(), ..Default::default() });
        self.children.len() - 1
    }
}

/// 一个游戏的图库分类：骨架，和每张图放在骨架的哪（一路的子节点位置）。
#[derive(Debug, Default)]
pub struct Plan {
    pub skel: Skel,
    /// 图名 → 位置。
    at: HashMap<String, Vec<usize>>,
}

impl Plan {
    /// 一张图（`image` 是 [`tree`] 的 `key` 给出的名字）放在 `path`；出现在好几处的留共同的那一段路（放在它们共同的上一层）。
    pub fn place(&mut self, image: String, path: &[usize]) {
        self.at.entry(image).and_modify(|old| old.truncate(old.iter().zip(path).take_while(|(a, b)| a == b).count())).or_insert_with(|| path.to_vec());
    }
}

/// 放成员用的临时树（形状和骨架一样）。
struct Tmp<'a> {
    skel: &'a Skel,
    children: Vec<Option<Tmp<'a>>>,
    members: Vec<usize>,
}

impl<'a> Tmp<'a> {
    fn new(skel: &'a Skel) -> Self {
        Tmp { skel, children: skel.children.iter().map(|_| None).collect(), members: Vec::new() }
    }

    fn put(&mut self, path: &[usize], member: usize) {
        match path.split_first() {
            None => self.members.push(member),
            Some((&i, rest)) => {
                let skel = self.skel;
                match (self.children.get_mut(i), skel.children.get(i)) {
                    (Some(slot), Some(sk)) => slot.get_or_insert_with(|| Tmp::new(sk)).put(rest, member),
                    // 位置不在骨架里（引擎给的路不对）：放在这一层，成员不能从列表里消失。
                    _ => self.members.push(member),
                }
            }
        }
    }

    /// 定稿：没有成员的文件夹去掉；只有一个子文件夹、自己没有成员的和它并成一层；这一层成员太多的再按名字分。
    fn finish(self, names: &[String], max: usize) -> Option<Node> {
        let mut folders: Vec<Node> = self.children.into_iter().flatten().filter_map(|c| c.finish(names, max)).collect();
        if folders.is_empty() && self.members.is_empty() {
            return None;
        }
        let (title, page) = (self.skel.title.clone(), self.skel.page);
        if self.members.is_empty() && folders.len() == 1 {
            let only = folders.remove(0);
            let merged = if title.is_empty() || only.title == title || only.title.starts_with(&title) {
                only.title
            } else if only.title.is_empty() {
                title
            } else {
                format!("{title} · {}", only.title)
            };
            return Some(Node { title: merged, page: page.or(only.page), ..only });
        }
        let (extra, members) = by_name(&self.members, names, max);
        let folders = dedupe(folders.into_iter().map(Arc::new).chain(extra).collect());
        Some(Node { title, page, folders, members })
    }
}

/// 同一层里重名的文件夹后面的加上序号：`名字 (2)`，用已占用集合彻底避免与已有 `名字 (2)` 碰撞。
fn dedupe(folders: Vec<Arc<Node>>) -> Vec<Arc<Node>> {
    let mut taken: HashSet<String> = HashSet::with_capacity(folders.len());
    let mut counts: HashMap<String, usize> = HashMap::new();
    folders
        .into_iter()
        .map(|f| {
            let base = f.label();
            if taken.insert(base.clone()) {
                counts.insert(base, 1);
                return f;
            }
            let n = counts.entry(base).or_insert(1);
            loop {
                *n += 1;
                let cand = Node { title: format!("{} ({})", f.title, *n), ..(*f).clone() };
                if taken.insert(cand.label()) {
                    return Arc::new(cand);
                }
            }
        })
        .collect()
}

/// 一批成员按名字分（见 [`split`]）。
fn by_name(members: &[usize], names: &[String], max: usize) -> (Vec<Arc<Node>>, Vec<usize>) {
    let stems: Vec<(usize, String)> = members.iter().map(|&i| (i, stem(names.get(i).map_or("", String::as_str)))).collect();
    let items: Vec<(usize, &str)> = stems.iter().map(|(i, s)| (*i, s.as_str())).collect();
    split(&items, max, 0)
}

/// 一个封包的虚拟文件夹树。`names` 是各成员的名字；`plan` 是所属游戏的图库分类（没有就全按名字分）。`key` 把成员名换成图库里的图名。
/// 成员不超过 `max` 个的封包不分（返回 None）；分完其实只有一层（没分出文件夹）时也是 None。
pub fn tree(names: &[String], plan: Option<&Plan>, max: usize, key: impl Fn(&str) -> String) -> Option<Node> {
    if names.len() <= max {
        return None;
    }
    let empty = Skel::default();
    let mut root = Tmp::new(plan.map_or(&empty, |p| &p.skel));
    for (i, name) in names.iter().enumerate() {
        // 图库里没有的（不是图，或图库没算到）留在根上，后面按名字分。
        let path = plan.and_then(|p| p.at.get(&key(name))).map_or(&[][..], Vec::as_slice);
        root.put(path, i);
    }
    // 根不和唯一的子文件夹合并（那样封包名下面直接就是它的内容）。
    let mut folders: Vec<Arc<Node>> = root.children.into_iter().flatten().filter_map(|c| c.finish(names, max)).map(Arc::new).collect();
    if root.members.is_empty() && folders.len() == 1 && folders[0].members.is_empty() {
        let only = folders.remove(0);
        folders = only.folders.clone();
    }
    let (extra, members) = by_name(&root.members, names, max);
    folders.extend(extra);
    let folders = dedupe(folders);
    (!folders.is_empty()).then_some(Node { title: String::new(), page: None, folders, members })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_member_outside_the_skeleton_stays_listed() {
        let mut plan = Plan::default();
        let a = plan.skel.child("A");
        plan.skel.children[a].child("B");
        plan.place("good".into(), &[0, 0]);
        // 骨架里没有的位置。
        plan.place("lost".into(), &[0, 7]);
        plan.place("gone".into(), &[3]);
        let names: Vec<String> = ["good", "lost", "gone", "x1", "x2", "x3"].iter().map(|s| (*s).to_owned()).collect();
        let t = tree(&names, Some(&plan), 1, str::to_owned).unwrap();
        assert_eq!(t.all(), [0, 1, 2, 3, 4, 5]);
        for m in 0..names.len() {
            assert!(t.path_to(m).is_some(), "{m}");
        }
    }

    #[test]
    fn dedupe_avoids_existing_numbered_collision() {
        let mk = |title: &str| Arc::new(Node { title: title.into(), page: None, folders: Vec::new(), members: Vec::new() });
        let out = dedupe(vec![mk("a"), mk("a (2)"), mk("a"), mk("a")]);
        let titles: Vec<&str> = out.iter().map(|n| n.title.as_str()).collect();
        assert_eq!(titles, ["a", "a (2)", "a (3)", "a (4)"]);
        assert_eq!(next_cut("ev_01_a", 0, true), 2);
        assert_eq!(next_cut("ev_01_a", 0, false), 1);
        assert_eq!(next_cut("ev_01_a", 2, true), 3);
        assert_eq!(next_cut("ev_01_a", 3, true), 4);
        assert_eq!(next_cut("ev_01_a", 6, true), 7);
    }

    #[test]
    fn sum_by_matches_count_and_all_without_allocation() {
        let empty = Node::default();
        let sizes = [10u64, 20, 30, 40, 50];
        let lookup = |i: usize| sizes.get(i).copied().unwrap_or(0);
        assert_eq!(empty.sum_by(&lookup), (0, 0));

        let nested = Node {
            title: "root".into(),
            page: None,
            members: vec![0, 4],
            folders: vec![
                Arc::new(Node {
                    title: "a".into(),
                    page: Some(Page::Sprites),
                    members: vec![1],
                    folders: vec![Arc::new(Node { title: "a1".into(), page: None, members: vec![2, 3], folders: Vec::new() })],
                }),
                Arc::new(Node { title: "empty".into(), page: None, members: Vec::new(), folders: Vec::new() }),
            ],
        };
        let expected_sum: u64 = nested.all().into_iter().map(lookup).sum();
        assert_eq!(nested.sum_by(&lookup), (nested.count(), expected_sum));
        assert_eq!(nested.sum_by(&lookup), (5, 150));
    }
}
