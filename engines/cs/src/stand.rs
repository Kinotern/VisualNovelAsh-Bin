//! 立绘 / CG 的分槽合成（CatSystem2 的命名规则）。
//!
//! 文件名 `<名字>_<后缀>.hg3`：后缀是“若干个 0 + 一个字符”，0 的个数就是槽位号，最后那个字符是这一槽的选项。
//! 例如 `ca01LL_1.hg3`（槽 0 = 底图 1）、`ca01LL_02.hg3`（槽 1 选项 2）、`ca01LL_000000001.hg3`（槽 8 选项 1）。
//! 合成时每槽最多选一个，按槽位从小到大叠到同一张画布上（各帧自带在画布里的位置）。槽 0 必须有，其余可以不选。

use std::collections::BTreeMap;

/// 一组可以合成的图：同一个名字前缀。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    /// 按槽位号排序。
    pub slots: Vec<Slot>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Slot {
    pub index: usize,
    /// (选项字符, 成员名)，按字符排序。
    pub choices: Vec<(char, String)>,
}

/// 拆文件名：(名字前缀, 槽位, 选项)。不是这种命名的返回 None。
pub fn layer_name(name: &str) -> Option<(&str, usize, char)> {
    let (stem, ext) = name.rsplit_once('.')?;
    if !ext.eq_ignore_ascii_case("hg3") && !ext.eq_ignore_ascii_case("hg2") {
        return None;
    }
    let (prefix, suffix) = stem.rsplit_once('_')?;
    let (&last, zeros) = suffix.as_bytes().split_last()?;
    (!prefix.is_empty() && last.is_ascii_alphanumeric() && zeros.iter().all(|&b| b == b'0'))
        .then(|| (prefix, zeros.len(), char::from(last).to_ascii_lowercase()))
}

/// 按名字前缀分组；只留有底图（槽 0）的组。
pub fn groups<'a>(names: impl IntoIterator<Item = &'a str>) -> Vec<Group> {
    // 引擎找图不分大小写（`cl01S_…` 和 `cl01s_…` 是同一套图）：按小写前缀归并，显示第一次见到的写法。
    type Slots = BTreeMap<usize, BTreeMap<char, String>>;
    let mut map: BTreeMap<String, (String, Slots)> = BTreeMap::new();
    for name in names {
        if let Some((prefix, slot, choice)) = layer_name(name) {
            let e = map.entry(prefix.to_lowercase()).or_insert_with(|| (prefix.to_owned(), BTreeMap::new()));
            e.1.entry(slot).or_default().entry(choice).or_insert_with(|| name.to_owned());
        }
    }
    map.into_values()
        .filter(|(_, slots)| slots.contains_key(&0))
        .map(|(name, slots)| Group { name, slots: slots.into_iter().map(|(index, c)| Slot { index, choices: c.into_iter().collect() }).collect() })
        .collect()
}

impl Group {
    /// 默认选法：每槽取第一个（立绘的眉、眼、口分在不同槽里，少一槽脸就不完整）。只供浏览：引擎的初始状态由脚本定。
    pub fn defaults(&self) -> Vec<Option<char>> {
        self.slots.iter().map(|s| s.choices.first().map(|c| c.0)).collect()
    }

    /// 按选法（与 `slots` 一一对应）列出要叠的成员，从底到顶；选项没有对应的成员时报错（给出缺的那一层）。
    pub fn members(&self, picks: &[Option<char>]) -> Result<Vec<&str>, String> {
        let mut out = Vec::new();
        for (s, p) in self.slots.iter().zip(picks) {
            let Some(c) = p else { continue };
            let found = s.choices.iter().find(|x| x.0 == *c);
            out.push(found.ok_or_else(|| format!("{}_{}{c}", self.name, "0".repeat(s.index)))?.1.as_str());
        }
        Ok(out)
    }

    /// 选法写成一行：`ca01LL 1 - 2 …`（`-` = 这一槽不选）。
    pub fn recipe(&self, picks: &[Option<char>]) -> String {
        std::iter::once(self.name.clone()).chain(picks.iter().map(|p| p.map_or_else(|| "-".to_owned(), |c| c.to_string()))).collect::<Vec<_>>().join(" ")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slots_from_names() {
        assert_eq!(layer_name("ca01LL_000000001.hg3"), Some(("ca01LL", 8, '1')));
        assert_eq!(layer_name("ca01LL_d.hg3"), Some(("ca01LL", 0, 'd')));
        assert_eq!(layer_name("bg01a_111.hg3"), None);
        let names = ["ca01LL_1.hg3", "ca01LL_7.hg3", "ca01LL_02.hg3", "ca01LL_001.hg3", "x_01.hg3"];
        let g = groups(names.iter().copied());
        assert_eq!(g.len(), 1, "x 没有底图");
        let g = &g[0];
        assert_eq!(g.slots.iter().map(|s| s.index).collect::<Vec<_>>(), [0, 1, 2]);
        let picks = vec![Some('7'), None, Some('1')];
        assert_eq!(g.members(&picks).unwrap(), ["ca01LL_7.hg3", "ca01LL_001.hg3"]);
        assert_eq!(g.members(&[Some('7'), Some('9'), None]).unwrap_err(), "ca01LL_09");
        assert_eq!(g.recipe(&picks), "ca01LL 7 - 1");
        assert_eq!(g.defaults(), vec![Some('1'), Some('2'), Some('1')]);
        // 大小写不同的前缀是同一套图。
        let g = groups(["cl01S_1.hg3", "cl01s_02.hg3", "cl01S_03.hg3"]);
        assert_eq!((g.len(), g[0].name.as_str(), g[0].slots.len()), (1, "cl01S", 2));
    }
}
