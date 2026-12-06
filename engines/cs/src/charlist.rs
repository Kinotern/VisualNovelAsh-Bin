//! 立绘配置（`config.int/CharList.set`）：引擎自己的“角色 → 立绘文件 → 预设”表，立绘查看器按它显示命名的服装和表情。
//!
//! ```text
//! 角色（编号）
//!   立绘文件（编号 + 文件名[32]，如 ch03_夢子_08.set）
//!     预设分类（编号）
//!       预设（编号 + 名字[32] + 组[8] + 帧[32]，如 “笑顔” ca03 @136）
//! ```
//!
//! 帧代码每个字符对应一个槽（第 0 个字符是底图，第 n 个是槽 n，与图层文件名里 0 的个数一致）：
//! `@` 这一槽不变，`0` 这一槽不显示，其他字符就是这一槽的选项。例如 `@16c` = 槽 1 选 1、槽 2 选 6、槽 3 选 c，
//! `1@@@@@@@2@@@@@` = 底图 1、槽 8 选 2。组名（`ca03`）就是图层文件名的前缀。
//!
//! 四层的长度是定的（编号 4 字节，第二层另有文件名 32 字节，第四层另有 72 字节），不是这样的报错。
//! 第一层节点是一个人物（文件里只有编号，没有名字）。查看器另给显示用的人物名（名称表里前缀对得上的，或者这里按同一人物
//! 各立绘文件名的共同前缀取的），只供浏览。

use anyhow::{Result, ensure};

use crate::set::{Node, Set};
use crate::text::{self, Codepage};

/// 一个预设：名字、图层组、帧代码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preset {
    pub id: u32,
    pub name: String,
    pub group: String,
    pub frame: String,
}

/// 一类预设（服装、表情……）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Category {
    pub id: u32,
    /// 按编号排序（0 号通常是默认：“通常”“制服”）。
    pub presets: Vec<Preset>,
}

impl Category {
    /// 改不改底图：有预设的帧代码第一个字符不是 `@`，就是服装 / 底图类。只供浏览（分栏用）。
    pub fn sets_base(&self) -> bool {
        self.presets.iter().any(|p| p.frame.chars().next().is_some_and(|c| c != '@'))
    }

    /// 分类名（按界面语言）。
    pub fn title(&self) -> String {
        if self.sets_base() { tr!("服装 / 底图", "Outfit / base").to_owned() } else { tr!("表情", "Expression").to_owned() }
    }
}

/// 一个立绘文件（一个角色的一套立绘）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Character {
    /// 文件名（`ch03_夢子_08.set`）。
    pub file: String,
    /// 所属人物：第一层节点的序号、编号。
    pub owner: usize,
    pub owner_id: u32,
    /// 文件的编号。
    pub id: u32,
    /// 只供浏览：同一人物各立绘文件名的共同前缀（`ch03_夢子`）和余下的部分（`08`）；人物只有一个文件时是整个文件名和空串。
    pub person: String,
    pub variant: String,
    /// 有预设的分类，服装 / 底图类在前。
    pub categories: Vec<Category>,
}

impl Character {
    pub fn title(&self) -> String {
        if self.variant.is_empty() { self.person.clone() } else { format!("{} {}", self.person, self.variant) }
    }

    /// 用到的图层组（第一个出现的在前）。
    pub fn groups(&self) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        for p in self.categories.iter().flat_map(|c| &c.presets) {
            if !p.group.is_empty() && !out.contains(&p.group) {
                out.push(p.group.clone());
            }
        }
        out
    }
}

/// 到第一个 NUL 为止的字符串。
fn field(b: &[u8], cp: Codepage) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    text::decode(&b[..end], cp)
}

/// 节点的编号；内容（不含编号）的长度要正好是 `len`。
fn id_of(n: &Node, level: usize, len: usize) -> Result<u32> {
    let Some(id) = n.data.first_chunk::<4>().filter(|_| n.data.len() == 4 + len) else {
        anyhow::bail!(
            "{}",
            tr!(
                format!("立绘配置第 {level} 层的节点有 {} 字节，应为 {}", n.data.len(), 4 + len),
                format!(
                    "a level-{level} node of the sprite configuration is {} {}, expected {}",
                    n.data.len(),
                    vnab_core::log::noun(n.data.len(), "bytes"),
                    4 + len
                )
            )
        )
    };
    Ok(u32::from_le_bytes(*id))
}

/// 从 CharList.set 读出全部立绘文件（按文件里的顺序）。层数、各层长度不对就报错。
pub fn parse(bytes: &[u8], cp: Codepage) -> Result<Vec<Character>> {
    let set = Set::parse(bytes)?;
    let mut out = Vec::new();
    for (owner, person) in set.nodes.iter().enumerate() {
        let owner_id = id_of(person, 1, 0)?;
        let files: Vec<&Node> = person.children.iter().collect();
        for f in &files {
            id_of(f, 2, 32)?;
        }
        let names: Vec<String> = files.iter().map(|f| field(&f.data[4..], cp)).collect();
        let stems: Vec<&str> = names.iter().map(|n| n.rsplit_once('.').map_or(n.as_str(), |x| x.0)).collect();
        let common = common_prefix(&stems);
        for ((file, name), stem) in files.into_iter().zip(&names).zip(&stems) {
            let (person_name, variant) = if stems.len() > 1 {
                (common.trim_end_matches(|c: char| !c.is_alphanumeric()).to_owned(), stem[common.len()..].to_owned())
            } else {
                ((*stem).to_owned(), String::new())
            };
            let mut categories: Vec<Category> = Vec::new();
            for cat in &file.children {
                let id = id_of(cat, 3, 0)?;
                let mut presets: Vec<Preset> = Vec::new();
                for p in &cat.children {
                    let id = id_of(p, 4, 72)?;
                    ensure!(p.children.is_empty(), "{}", tr!("立绘配置多于四层", "the sprite configuration has more than four levels"));
                    presets.push(Preset { id, name: field(&p.data[4..36], cp), group: field(&p.data[36..44], cp), frame: field(&p.data[44..76], cp) });
                }
                presets.sort_by_key(|p| p.id);
                if !presets.is_empty() {
                    categories.push(Category { id, presets });
                }
            }
            categories.sort_by_key(|c| (!c.sets_base(), c.id));
            out.push(Character { file: name.clone(), owner, owner_id, id: id_of(file, 2, 32)?, person: person_name, variant, categories });
        }
    }
    Ok(out)
}

/// 把帧代码套到各槽的选法上：`slots[k]` 是第 k 个槽的槽位号，`picks[k]` 是它的选项（None = 不显示）。
/// `@` 不变，`0` 不显示（底图不会被清掉），其他字符是选项；要显示的槽这一组没有时报错（给出缺的那一槽）。
pub fn apply(frame: &str, slots: &[usize], picks: &mut [Option<char>]) -> Result<(), String> {
    for (pos, c) in frame.chars().enumerate() {
        match (c, slots.iter().position(|&s| s == pos)) {
            ('@', _) | ('0', None) => {}
            (c, None) => {
                return Err(trf!(
                    "帧代码 {frame} 要槽 {pos} 的 {c}，这一组没有这个槽",
                    "frame code {frame} needs {c} in slot {pos}, which the group does not have"
                ));
            }
            ('0', Some(k)) if pos != 0 => picks[k] = None,
            (c, Some(k)) => picks[k] = Some(c.to_ascii_lowercase()),
        }
    }
    Ok(())
}

/// 几个名字的共同前缀，退到最后一个不是字母数字的字符之后（`ch04_詩子_01`、`ch04_詩子_02` → `ch04_詩子_`），
/// 免得把编号切开；没有这样的分隔时是逐字符的共同前缀去掉末尾的数字。
fn common_prefix(names: &[&str]) -> String {
    let Some(first) = names.first() else { return String::new() };
    let mut len = first.len();
    for s in &names[1..] {
        len = first.char_indices().zip(s.chars()).take_while(|((i, a), b)| *i < len && a == b).last().map_or(0, |((i, a), _)| i + a.len_utf8());
    }
    let p = &first[..len];
    let len = match p.char_indices().rfind(|(_, c)| !c.is_alphanumeric()) {
        Some((i, c)) => i + c.len_utf8(),
        None => p.trim_end_matches(|c: char| c.is_ascii_digit()).len(),
    };
    first[..len].to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn person_names() {
        assert_eq!(common_prefix(&["ch04_a_01", "ch04_a_02", "ch04_a_10"]), "ch04_a_");
        assert_eq!(common_prefix(&["ab01", "ab02"]), "ab");
        assert_eq!(common_prefix(&["x"]), "x");
    }

    #[test]
    fn frame_codes() {
        // 底图 + 槽 1、2、3、8。
        let slots = [0, 1, 2, 3, 8];
        let mut picks = vec![Some('1'), Some('1'), Some('1'), Some('1'), Some('1')];
        apply("@16c", &slots, &mut picks).unwrap();
        assert_eq!(picks, [Some('1'), Some('1'), Some('6'), Some('c'), Some('1')]);
        apply("7@@@@@@@0@@@@@", &slots, &mut picks).unwrap();
        assert_eq!(picks, [Some('7'), Some('1'), Some('6'), Some('c'), None]);
        // 要的槽没有：报错。
        assert!(apply("@@@@1", &slots, &mut picks).is_err());
    }

    /// 层数、各层长度不对：报错，不跳过。
    #[test]
    fn levels_are_fixed() {
        let node = |len: usize, children: Vec<Node>| Node { data: vec![0; len], padding: Vec::new(), children };
        let build = |lens: [usize; 4]| {
            let n = node(lens[0], vec![node(lens[1], vec![node(lens[2], vec![node(lens[3], Vec::new())])])]);
            Set { nodes: vec![n] }.build().unwrap()
        };
        assert_eq!(parse(&build([4, 36, 4, 76]), Codepage::Cp932).unwrap().len(), 1);
        for bad in [[8, 36, 4, 76], [4, 32, 4, 76], [4, 36, 0, 76], [4, 36, 4, 72]] {
            assert!(parse(&build(bad), Codepage::Cp932).is_err(), "{bad:?}");
        }
    }

    /// 样本游戏 `CharList.set` 解析测试。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_charlist() {
        let (_, bytes) = crate::samples::members("config.int").into_iter().find(|(n, _)| n.eq_ignore_ascii_case("CharList.set")).unwrap();
        let chars = parse(&bytes, Codepage::Cp932).unwrap();
        assert_eq!(chars.len(), 86);
        let c = chars.iter().find(|c| c.file == "ch03_夢子_08.set").unwrap();
        assert_eq!((c.person.as_str(), c.variant.as_str()), ("ch03_夢子", "08"));
        assert_eq!(c.categories[0].presets.len(), 3);
        assert!(c.categories[0].sets_base());
        assert_eq!(c.categories[1].presets.len(), 14);
        assert_eq!(c.categories[1].presets[0].name, "通常");
        assert_eq!(c.groups(), ["ce02"]);
    }
}
