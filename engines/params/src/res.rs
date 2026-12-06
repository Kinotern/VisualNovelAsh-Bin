//! 资源引用 → 封包成员，照引擎的找法（Start.exe `0x4107E0` / `0x419000` / `0x4192A0` / `0x4193C0`）。
//!
//! * 有 `:`：第一个 `:` 之前是封包名，跳过 `:\` 之后是成员的完整名字（含目录和扩展名），整个比较。
//! * 没有 `:`：最后一个 `.` 之后是封包名（CStringToSuffix），文件名去掉最后一个 `.` 之后的部分是标题（CStringToTitle），
//!   在这个封包里按标题比较（成员名同样去掉目录和扩展名）。`A0000.scr` 就是 scr.arc 里标题为 `A0000` 的成员。
//!
//! 都不分大小写（`_mbsicmp`），从封包开头按顺序取第一个对上的；没有“去掉扩展名再试一次”。封包名是封包文件名去掉 `.arc`。

use std::collections::HashMap;

/// 拆开的引用。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ref<'a> {
    /// `封包:\成员名`。
    Path { arc: &'a str, path: &'a str },
    /// `标题.封包`。
    Title { arc: &'a str, title: &'a str },
}

impl<'a> Ref<'a> {
    pub fn arc(self) -> &'a str {
        match self {
            Ref::Path { arc, .. } | Ref::Title { arc, .. } => arc,
        }
    }

    fn key(self) -> Key {
        match self {
            Ref::Path { arc, path } => (arc.to_lowercase(), true, path.to_lowercase()),
            Ref::Title { arc, title } => (arc.to_lowercase(), false, title.to_lowercase()),
        }
    }
}

/// (封包名, 按完整名字, 名字)，都是小写。
type Key = (String, bool, String);

/// 最后一个 `.` 处分开；`.` 在末尾的不算（引擎同样）。
fn split_dot(s: &str) -> Option<(&str, &str)> {
    s.rsplit_once('.').filter(|(_, suffix)| !suffix.is_empty())
}

/// 文件名的标题：去掉目录和扩展名；没有扩展名的没有标题。
pub fn title(name: &str) -> Option<&str> {
    let file = name.rsplit_once('\\').map_or(name, |(_, f)| f);
    split_dot(file).map(|(t, _)| t)
}

/// 拆一个引用；两种写法都不是的为 None。
pub fn parse(reference: &str) -> Option<Ref<'_>> {
    match reference.split_once(':') {
        Some((arc, rest)) => rest.strip_prefix('\\').filter(|p| !p.is_empty() && !arc.is_empty()).map(|path| Ref::Path { arc, path }),
        None => {
            let (_, arc) = split_dot(reference)?;
            title(reference).filter(|t| !t.is_empty()).map(|title| Ref::Title { arc, title })
        }
    }
}

/// 各封包的成员表：引用 → (封包下标, 成员下标)。
#[derive(Debug, Default)]
pub struct Index {
    keys: HashMap<Key, (usize, usize)>,
}

impl Index {
    /// 加入第 `a` 个封包（名字不带 `.arc`）的成员，按封包里的顺序；同一个键第一个成员算数。
    pub fn add<'a>(&mut self, a: usize, arc: &str, members: impl IntoIterator<Item = &'a str>) {
        let arc_low = arc.to_lowercase();
        for (i, name) in members.into_iter().enumerate() {
            self.keys.entry((arc_low.clone(), true, name.to_lowercase())).or_insert((a, i));
            // 按标题找的只看封包根上的成员。
            if !name.contains('\\')
                && let Some(t) = title(name)
            {
                self.keys.entry((arc_low.clone(), false, t.to_lowercase())).or_insert((a, i));
            }
        }
    }

    pub fn resolve(&self, reference: &str) -> Option<(usize, usize)> {
        self.keys.get(&parse(reference)?.key()).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_notations() {
        assert_eq!(parse("bgm:\\BGM01.ogg"), Some(Ref::Path { arc: "bgm", path: "BGM01.ogg" }));
        assert_eq!(parse("BGM03.bgm"), Some(Ref::Title { arc: "bgm", title: "BGM03" }));
        assert_eq!(parse("A0000　オープニング.scr"), Some(Ref::Title { arc: "scr", title: "A0000　オープニング" }));
        for bad in ["", "名字", "x.", "bgm:x", "bgm:\\", ":\\x", ".scr"] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    /// 完整名字要整个匹配（扩展名不同就找不到，不换扩展名再试）；标题取封包里第一个；封包不同不算。
    #[test]
    fn resolve_like_the_engine() {
        let mut idx = Index::default();
        idx.add(0, "SP", ["a.bmp", "A.alp", "d\\b.bmp", "noext"]);
        idx.add(1, "cg", ["a.bmp"]);
        assert_eq!(idx.resolve("sp:\\a.ALP"), Some((0, 1)));
        assert_eq!(idx.resolve("sp:\\a.png"), None);
        assert_eq!(idx.resolve("sp:\\a"), None);
        assert_eq!(idx.resolve("a.sp"), Some((0, 0)));
        assert_eq!(idx.resolve("a.bmp"), None, "bmp 不是封包名");
        assert_eq!(idx.resolve("sp:\\d\\b.bmp"), Some((0, 2)));
        assert_eq!(idx.resolve("b.sp"), None);
        assert_eq!(idx.resolve("noext.sp"), None);
        assert_eq!(idx.resolve("a.cg"), Some((1, 0)));
    }
}
