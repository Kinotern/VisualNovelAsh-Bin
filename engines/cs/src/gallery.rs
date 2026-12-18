//! 立绘查看器的合成方案：把 image 类别里的分槽图层（[`crate::stand`]）按游戏自己的表格整理成“分组 → 方案”，
//! 与立绘查看器通用的数据结构。
//!
//! **只供浏览**：分组、人物名、尺寸、默认部件是为了人看着方便整理的，不进移植数据包（[`crate::port`] 自己按表格取），也不参与写回。
//! 用哪些表格、表格怎么读有依据：
//!
//! * 用哪些表格，看游戏的系统脚本怎么写（[`crate::tables`]）。没有写的表就不用；写了而读不出的报错。
//! * 名称表：制表符分隔，第一格以数字开头的行才算，第二格名字，第三格图层前缀（引擎原版 cs2.exe `0x4F7E40`）。
//! * 背景表：逗号分隔，第一格是 `○` 的行才算，第二格地点名，后面是图名（0x5B2AF0）。
//!
//! 整理的办法：
//!
//! * 立绘：两级——立绘配置第一层的人物节点 → 服装（改底图的那类预设的名字，如“制服”）。人物名取名称表里图层前缀与图层组
//!   对得上的那一行；没有名称表时用这个人物各立绘文件名的共同前缀。缩略图按立绘文件（配置里的文件名）分节，
//!   每节里是其余各类预设（表情）的组合；同一文件里同名的服装各成一节；尺寸在上面切换。预设没说的槽显示第一个选项。
//!   尺寸：名字以这个图层组开头、槽位和选项与它完全相同的其他图层组（`ca01` 与 `ca01L`），不看后缀长什么样。
//! * CG：鉴赏表的组，一个差分一个方案；少一层都不列（记进 [`Gallery::missing`]）。
//! * 背景：背景表里列的图，以及剧本里显示过这些图的命令显示的其他图。
//! * 其余图层组归“其他素材”，按剧本里引用它的命令分节（命令名原样），查看器默认不显示。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::cglist::CgGroup;
use crate::charlist::{self, Category, Character, Preset};
use crate::stand::{self, Group as Layers};

/// 一个合成方案：要叠的图层（成员名，从下到上）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    /// 缩略图下面的说明：表情名、CG 差分、底图选项。
    pub label: String,
    /// 缩略图分节：立绘的服装名；其余为空。
    pub part: String,
    /// 立绘文件（同一组里切换）；其余为空。
    pub variant: String,
    /// 导出的文件名（不带扩展名）。
    pub name: String,
    /// 图层组（文件名前缀）。
    pub group: String,
    /// 尺寸：图层组名比基本组多出的部分；没有为空。
    pub size: String,
    pub layers: Vec<String>,
}

/// 左栏的一项。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    /// 立绘的人物名（或“其他素材 · 命令”）；CG 是空的。
    pub section: String,
    pub name: String,
    /// 不是人物立绘（排在最后，默认不显示）。
    pub other: bool,
    /// 这一组有的尺寸（没有时是一个空串）。
    pub sizes: Vec<String>,
    /// 这一组的立绘文件：(显示名, 文件名)；没有时是一个空的。
    pub variants: Vec<(String, String)>,
    pub plans: Vec<usize>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Gallery {
    pub plans: Vec<Plan>,
    pub sprites: Vec<Group>,
    pub cg: Vec<Group>,
    /// 背景图（成员名）；游戏没有背景表时为空。
    pub backgrounds: Vec<String>,
    /// 立绘配置 / 鉴赏表里有、图不全而没列出的项（说明缺什么）。
    pub missing: Vec<String>,
}

pub use crate::tables::TablePaths;

// ---------------------------------------------------------------- 二进制存取（查看器的磁盘缓存）

/// 写成二进制：长度都是 u32 小端，字符串是 UTF-8。
#[derive(Default)]
struct Out(Vec<u8>);

impl Out {
    fn n(&mut self, v: usize) {
        self.0.extend((v as u32).to_le_bytes());
    }
    fn s(&mut self, v: &str) {
        self.n(v.len());
        self.0.extend(v.as_bytes());
    }
    fn strs(&mut self, v: &[String]) {
        self.n(v.len());
        v.iter().for_each(|x| self.s(x));
    }
    fn opt(&mut self, v: &Option<String>) {
        match v {
            Some(x) => {
                self.0.push(1);
                self.s(x);
            }
            None => self.0.push(0),
        }
    }
    fn group(&mut self, g: &Group) {
        self.s(&g.section);
        self.s(&g.name);
        self.0.push(u8::from(g.other));
        self.strs(&g.sizes);
        self.n(g.variants.len());
        for (a, b) in &g.variants {
            self.s(a);
            self.s(b);
        }
        self.n(g.plans.len());
        g.plans.iter().for_each(|&p| self.n(p));
    }
}

struct In<'a>(&'a [u8]);

impl In<'_> {
    fn n(&mut self) -> Option<usize> {
        let (b, rest) = self.0.split_first_chunk::<4>()?;
        self.0 = rest;
        Some(u32::from_le_bytes(*b) as usize)
    }
    fn byte(&mut self) -> Option<u8> {
        let (&b, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(b)
    }
    fn s(&mut self) -> Option<String> {
        let n = self.n()?;
        let b = self.0.get(..n)?;
        self.0 = &self.0[n..];
        String::from_utf8(b.to_vec()).ok()
    }
    /// 个数（不超过剩下的字节数，坏数据不会申请一大块内存）。
    fn count(&mut self) -> Option<usize> {
        self.n().filter(|&n| n <= self.0.len())
    }
    fn strs(&mut self) -> Option<Vec<String>> {
        (0..self.count()?).map(|_| self.s()).collect()
    }
    fn opt(&mut self) -> Option<Option<String>> {
        match self.byte()? {
            0 => Some(None),
            _ => self.s().map(Some),
        }
    }
    fn group(&mut self) -> Option<Group> {
        Some(Group {
            section: self.s()?,
            name: self.s()?,
            other: self.byte()? != 0,
            sizes: self.strs()?,
            variants: (0..self.count()?).map(|_| Some((self.s()?, self.s()?))).collect::<Option<_>>()?,
            plans: (0..self.count()?).map(|_| self.n()).collect::<Option<_>>()?,
        })
    }
}

impl Gallery {
    /// 连同表格位置写成二进制（不含文件头，调用方加自己的魔数和版本）。
    pub fn to_bytes(&self, paths: &TablePaths) -> Vec<u8> {
        let mut o = Out::default();
        for p in [&paths.charlist, &paths.bglist, &paths.cglist, &paths.nametable] {
            o.opt(p);
        }
        o.strs(&paths.cglist_extra);
        o.n(self.plans.len());
        for p in &self.plans {
            for s in [&p.label, &p.part, &p.variant, &p.name, &p.group, &p.size] {
                o.s(s);
            }
            o.strs(&p.layers);
        }
        for list in [&self.sprites, &self.cg] {
            o.n(list.len());
            list.iter().for_each(|g| o.group(g));
        }
        o.strs(&self.backgrounds);
        o.strs(&self.missing);
        o.0
    }

    /// [`Gallery::to_bytes`] 的反操作；数据不完整、方案编号越界时返回 None。
    pub fn from_bytes(b: &[u8]) -> Option<(Self, TablePaths)> {
        let mut i = In(b);
        let paths = TablePaths { charlist: i.opt()?, bglist: i.opt()?, cglist: i.opt()?, nametable: i.opt()?, cglist_extra: i.strs()? };
        let plans = (0..i.count()?)
            .map(|_| Some(Plan { label: i.s()?, part: i.s()?, variant: i.s()?, name: i.s()?, group: i.s()?, size: i.s()?, layers: i.strs()? }))
            .collect::<Option<Vec<_>>>()?;
        let sprites = (0..i.count()?).map(|_| i.group()).collect::<Option<Vec<_>>>()?;
        let cg = (0..i.count()?).map(|_| i.group()).collect::<Option<Vec<_>>>()?;
        let g = Self { plans, sprites, cg, backgrounds: i.strs()?, missing: i.strs()? };
        let ok = i.0.is_empty() && g.sprites.iter().chain(&g.cg).flat_map(|x| &x.plans).all(|&p| p < g.plans.len());
        ok.then_some((g, paths))
    }
}

/// 名称表的一行：编号、名字、图层前缀、格式串。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameRow {
    pub id: String,
    pub name: String,
    pub prefix: String,
    pub format: String,
}

/// 名称表（原文）：照引擎的读法，制表符分隔，第一格以数字开头的行才算。
pub fn parse_name_table(text: &str) -> Vec<NameRow> {
    text.lines()
        .map(|l| crate::csv::split(l, '\t'))
        .filter(|c| c[0].starts_with(|d: char| d.is_ascii_digit()) && c.len() > 1)
        .map(|c| {
            let at = |i: usize| c.get(i).cloned().unwrap_or_default();
            NameRow { id: at(0), name: at(1), prefix: at(2), format: at(3) }
        })
        .collect()
}

/// 背景表（原文）里的图名：照引擎的读法，逗号分隔，第一格是 `○` 的行才算；第二格是地点名，后面是图名。
pub fn parse_backgrounds_with_encoding(bytes: &[u8], preferred: crate::text::Codepage) -> anyhow::Result<Vec<String>> {
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    let mut candidates = vec![preferred];
    candidates.extend(crate::text::CANDIDATES.into_iter().filter(|c| *c != preferred));
    let mut matches = Vec::new();
    for cp in candidates {
        if !vnab_core::encoding::clean(bytes, cp) {
            continue;
        }
        let images = parse_backgrounds(&crate::text::decode(bytes, cp));
        if !images.is_empty() {
            matches.push(images);
        }
    }
    if let Some(first) = matches.first() {
        anyhow::ensure!(matches.iter().all(|images| images == first), "background table encodings disagree");
        return Ok(first.clone());
    }
    // Empty or disabled tables are valid; do not manufacture image references.
    Ok(Vec::new())
}

pub fn parse_backgrounds(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| crate::csv::split(l, ','))
        .filter(|c| c[0] == "○")
        .flat_map(|c| c.into_iter().skip(2))
        .map(|c| c.trim().to_owned())
        .filter(|c| !c.is_empty())
        .collect()
}

/// `if (条件) 命令 参数…` 去掉前面的条件，只留命令（条件里的括号可以嵌套）。
pub fn strip_condition(t: &str) -> &str {
    let s = t.trim_start();
    let Some(rest) = s.strip_prefix("if").filter(|r| r.trim_start().starts_with('(')) else { return s };
    let mut depth = 0;
    for (i, c) in rest.char_indices() {
        match c {
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return &rest[i + 1..];
                }
            }
            _ => {}
        }
    }
    s
}

/// 剧本命令里的名字：每条命令的参数（逗号前那段，小写）→ 用到它的命令名。只供浏览：不认命令的意思，参数里的词都算。
pub fn scene_refs<'a>(scenes: impl IntoIterator<Item = &'a crate::cst::Scene>) -> HashMap<String, BTreeSet<String>> {
    let mut out: HashMap<String, BTreeSet<String>> = HashMap::new();
    for s in scenes {
        for r in &s.records {
            let crate::cst::Record::Command(t) = r else { continue };
            let mut w = strip_condition(t).split_whitespace();
            let Some(cmd) = w.next() else { continue };
            for arg in w {
                let name = arg.split(',').next().unwrap_or_default();
                if !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || c == '_') {
                    out.entry(name.to_lowercase()).or_default().insert(cmd.to_owned());
                }
            }
        }
    }
    out
}

/// 整理方案用到的全部输入。
#[derive(Debug, Clone, Default)]
pub struct Tables {
    pub chars: Vec<Character>,
    pub cg: Vec<CgGroup>,
    /// 背景表里的图名；没有背景表时为 None。
    pub bg_list: Option<Vec<String>>,
    /// Recovered roster entries must not expand to every bg-command argument.
    pub bg_explicit_only: bool,
    pub names: Vec<NameRow>,
    pub refs: HashMap<String, BTreeSet<String>>,
    /// image 类别的缺省扩展名（表里的图名补它）。
    pub ext: String,
}

/// “其他素材”这一节的名字：按剧本里引用它的命令。
fn other_section(cmds: Option<&BTreeSet<String>>) -> String {
    match cmds {
        Some(c) if !c.is_empty() => trf!("剧本命令 {}", "scene command {}", c.iter().cloned().collect::<Vec<_>>().join(" / ")),
        _ => tr!("未在剧本直接引用", "not referenced by scenes").to_owned(),
    }
}

fn stem(name: &str) -> &str {
    name.rsplit_once('.').map_or(name, |x| x.0)
}

fn is_image(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, e)| e.eq_ignore_ascii_case("hg3") || e.eq_ignore_ascii_case("hg2"))
}

const PRODUCT_CAP: usize = 4096;

/// 各类预设的全部组合（每类取一个）；没有类时是一个空组合。设置上限防止异常配置引起组合爆炸。
fn product<'a>(cats: &[&'a Category]) -> Vec<Vec<&'a Preset>> {
    let mut cap = 1usize;
    for c in cats {
        cap = cap.saturating_mul(c.presets.len()).min(PRODUCT_CAP);
    }
    if cap == 0 {
        return Vec::new();
    }
    let mut acc: Vec<Vec<&'a Preset>> = Vec::with_capacity(cap);
    acc.push(Vec::with_capacity(cats.len()));
    for c in cats {
        let next_cap = acc.len().saturating_mul(c.presets.len()).min(PRODUCT_CAP);
        let mut next: Vec<Vec<&'a Preset>> = Vec::with_capacity(next_cap);
        'outer: for pre in &acc {
            for p in &c.presets {
                if next.len() >= PRODUCT_CAP {
                    break 'outer;
                }
                let mut row = Vec::with_capacity(cats.len());
                row.extend_from_slice(pre);
                row.push(p);
                next.push(row);
            }
        }
        acc = next;
    }
    acc
}

fn names(presets: &[&Preset]) -> String {
    presets.iter().map(|p| p.name.as_str()).collect::<Vec<_>>().join(" · ")
}

/// 各组合的名字；同名的（同一类里两个预设名字一样）从第二个起加序号 `(2)`。
fn labels(combos: &[Vec<&Preset>]) -> Vec<String> {
    let mut seen: HashMap<String, usize> = HashMap::new();
    combos
        .iter()
        .map(|c| {
            let n = names(c);
            let k = seen.entry(n.clone()).or_default();
            *k += 1;
            if *k == 1 { n } else { format!("{n} ({k})") }
        })
        .collect()
}

fn none() -> Vec<(String, String)> {
    vec![(String::new(), String::new())]
}

/// 导出文件名：去掉 Windows 不允许的字符，空格和逗号换成下划线。
fn file_name(s: &str) -> String {
    s.chars().map(|c| if "\\/:*?\"<>|, ".contains(c) { '_' } else { c }).collect::<String>().replace("_·_", "_")
}

/// 槽位与选项完全相同。
fn same_shape(a: &Layers, b: &Layers) -> bool {
    a.slots.len() == b.slots.len()
        && a.slots.iter().zip(&b.slots).all(|(x, y)| x.index == y.index && x.choices.iter().map(|c| c.0).eq(y.choices.iter().map(|c| c.0)))
}

/// 在按小写名排好序的图层组表里二分查找所有以 `lower_prefix` 开头的图层组。
fn prefix_matches<'a>(sorted: &'a [(String, &'a Layers)], lower_prefix: &str) -> &'a [(String, &'a Layers)] {
    let start = sorted.partition_point(|(name, _)| name.as_str() < lower_prefix);
    let mut end = start;
    while end < sorted.len() && sorted[end].0.starts_with(lower_prefix) {
        end += 1;
    }
    &sorted[start..end]
}

/// 同一套图层的其他尺寸：名字以它开头、形状完全相同的图层组。返回 (尺寸, 组)，基本组在前。
fn sizes_of<'a>(sorted_layers: &'a [(String, &'a Layers)], base: &'a Layers) -> Vec<(String, &'a Layers)> {
    let lower = base.name.to_lowercase();
    let mut v: Vec<(String, &Layers)> = prefix_matches(sorted_layers, &lower)
        .iter()
        .filter(|(_, g)| g.name.len() > base.name.len() && same_shape(g, base))
        .map(|(_, g)| (g.name[base.name.len()..].to_owned(), *g))
        .collect();
    v.sort_by_key(|(s, _)| (s.len(), s.to_lowercase()));
    std::iter::once((String::new(), base)).chain(v).collect()
}

/// 每个底图选项一个方案（其他槽取默认）。
fn by_base(g: &Layers, out: &mut Gallery) -> Vec<usize> {
    let mut list = Vec::new();
    for (c, _) in &g.slots[0].choices {
        let mut picks = g.defaults();
        picks[0] = Some(*c);
        let layers = match g.members(&picks) {
            Ok(l) => l.into_iter().map(str::to_owned).collect(),
            Err(e) => {
                out.missing.push(e);
                continue;
            }
        };
        list.push(out.plans.len());
        out.plans.push(Plan {
            label: trf!("底图 {c}", "Base {c}"),
            part: String::new(),
            variant: String::new(),
            name: file_name(&g.recipe(&picks)),
            group: g.name.clone(),
            size: String::new(),
            layers,
        });
    }
    list
}

/// 整理全部方案。`members` 是 image 类别里的成员名。
pub fn build(members: &[String], t: &Tables) -> Gallery {
    let layers = stand::groups(members.iter().map(String::as_str));
    let mut sorted_layers: Vec<(String, &Layers)> = layers.iter().map(|g| (g.name.to_lowercase(), g)).collect();
    sorted_layers.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
    let by_name: HashMap<String, &Layers> = sorted_layers.iter().map(|(k, g)| (k.clone(), *g)).collect();
    let ext_suffix = format!(".{}", t.ext).to_lowercase();
    // image.lst 会给封包成员加 `evimage\` 之类的虚拟目录，CG 表却只写短名。
    // 同名短名若对应多张图，就要求表里写完整虚拟路径，不擅自挑一张。
    let mut image_by_stem: HashMap<String, Vec<&String>> = HashMap::new();
    for member in members {
        let lower = member.replace('/', "\\").to_lowercase();
        let Some(stem) = lower.strip_suffix(&ext_suffix) else { continue };
        image_by_stem.entry(stem.to_owned()).or_default().push(member);
        if let Some((_, leaf)) = stem.rsplit_once('\\') {
            image_by_stem.entry(leaf.to_owned()).or_default().push(member);
        }
    }
    let resolve_image = |stem: &str| -> Option<&String> {
        let key = stem.replace('/', "\\").to_lowercase();
        match image_by_stem.get(&key)?.as_slice() {
            [member] => Some(*member),
            _ => None,
        }
    };
    let mut used: HashSet<String> = HashSet::new();
    let mut out = Gallery::default();

    // 立绘：人物（立绘配置的人物节点）→ 服装（改底图的那类预设的名字）。缩略图按立绘文件分节，每节是各个表情。
    let mut owners: Vec<usize> = Vec::new();
    for c in &t.chars {
        if !owners.contains(&c.owner) {
            owners.push(c.owner);
        }
    }
    for owner in owners {
        let mut files: Vec<&Character> = t.chars.iter().filter(|c| c.owner == owner).collect();
        files.sort_by(|a, b| a.variant.cmp(&b.variant).then_with(|| a.file.cmp(&b.file)));
        let mut groups: Vec<Group> = Vec::new();
        let mut group_idx: HashMap<String, usize> = HashMap::new();
        let mut first_base: Option<String> = None;
        for c in &files {
            let Some(base) = c.groups().into_iter().next().map(|b| b.to_lowercase()) else {
                out.missing.push(trf!("{}：没有图层组", "{}: no layer group", c.file));
                continue;
            };
            let Some(&base_group) = by_name.get(&base) else {
                out.missing.push(trf!("{}：没有图层组 {base} 的图", "{}: no images for layer group {base}", c.file));
                continue;
            };
            first_base.get_or_insert(base);
            let sizes = sizes_of(&sorted_layers, base_group);
            let (outfit_cats, face_cats): (Vec<&Category>, Vec<&Category>) = c.categories.iter().partition(|k| k.sets_base());
            let (outfits, faces) = (product(&outfit_cats), product(&face_cats));
            let face_names = labels(&faces);
            // 同一个立绘文件里同名的服装（如左右手不同的两种）各成一节：`文件名 (2)`。
            let mut seen: HashMap<String, usize> = HashMap::new();
            for outfit in &outfits {
                let outfit_name = if outfit.is_empty() { tr!("默认", "Default").to_owned() } else { names(outfit) };
                let k = seen.entry(outfit_name.clone()).or_default();
                *k += 1;
                let part = if *k == 1 { stem(&c.file).to_owned() } else { format!("{} ({k})", stem(&c.file)) };
                let gi = *group_idx.entry(outfit_name.clone()).or_insert_with(|| {
                    let i = groups.len();
                    groups.push(Group {
                        section: String::new(),
                        name: outfit_name.clone(),
                        other: false,
                        sizes: Vec::new(),
                        variants: none(),
                        plans: Vec::new(),
                    });
                    i
                });
                for (size, g) in &sizes {
                    used.insert(g.name.to_lowercase());
                    let slots: Vec<usize> = g.slots.iter().map(|s| s.index).collect();
                    if !groups[gi].sizes.contains(size) {
                        groups[gi].sizes.push(size.clone());
                    }
                    for (face, label) in faces.iter().zip(&face_names) {
                        let mut picks = g.defaults();
                        let label = if label.is_empty() { tr!("默认", "Default").to_owned() } else { label.clone() };
                        let done: Result<(), String> = outfit.iter().chain(face).try_for_each(|p| {
                            if !p.group.is_empty() && !p.group.eq_ignore_ascii_case(&base_group.name) {
                                return Err(trf!("预设 {} 用的是图层组 {}", "preset {} uses layer group {}", p.name, p.group));
                            }
                            charlist::apply(&p.frame, &slots, &mut picks)
                        });
                        // 缺层的不合成（合出来的不是游戏里的样子），记下来。
                        let layers: Vec<String> = match done.and_then(|()| g.members(&picks)) {
                            Ok(l) => l.into_iter().map(str::to_owned).collect(),
                            Err(e) => {
                                out.missing.push(format!("{part} · {outfit_name} · {label} · {} — {e}", g.name));
                                continue;
                            }
                        };
                        groups[gi].plans.push(out.plans.len());
                        out.plans.push(Plan {
                            name: file_name(&[part.as_str(), &outfit_name, &label, &g.name].join("_")),
                            label,
                            part: part.clone(),
                            variant: String::new(),
                            group: g.name.clone(),
                            size: size.clone(),
                            layers,
                        });
                    }
                }
            }
        }
        groups.retain(|g| !g.plans.is_empty());
        // 人物名：名称表里前缀与图层组对得上的行（最长的前缀、靠前的行）；没有就用文件名的共同前缀。
        let Some(base) = first_base else { continue };
        let mut person: Option<(usize, &String)> = None;
        for r in &t.names {
            let l = r.prefix.len();
            if l > 0 && base.starts_with(&r.prefix.to_lowercase()) && person.is_none_or(|(b, _)| l > b) {
                person = Some((l, &r.name));
            }
        }
        let person = person.map_or_else(|| files[0].person.clone(), |(_, n)| n.clone());
        for mut g in groups {
            g.section = person.clone();
            g.sizes.sort_by_key(|s| (s.len(), s.to_lowercase()));
            out.sprites.push(g);
        }
    }

    // CG：鉴赏表的组，一个差分一个方案。
    for g in &t.cg {
        let mut plans = Vec::new();
        let mut sizes: Vec<String> = Vec::new();
        for v in &g.variants {
            let base = v.base.clone();
            // 其他尺寸：名字以它开头、这个差分要的层全都有的图层组（按内容判断，不看后缀）。
            let lower = base.to_lowercase();
            let mut versions: Vec<(String, String)> = vec![(String::new(), base.clone())];
            let mut more: Vec<&Layers> = prefix_matches(&sorted_layers, &lower)
                .iter()
                .filter(|(_, g)| g.name.len() > base.len() && v.files_with(&g.name).iter().all(|f| resolve_image(f).is_some()))
                .map(|(_, g)| *g)
                .collect();
            more.sort_by_key(|g| (g.name.len(), g.name.to_lowercase()));
            versions.extend(more.into_iter().map(|g| (g.name[base.len()..].to_owned(), g.name.clone())));
            for (size, name) in versions {
                let need = v.files_with(&name);
                let lost: Vec<String> = need.iter().filter(|f| resolve_image(f).is_none()).cloned().collect();
                if need.is_empty() || !lost.is_empty() {
                    out.missing.push(format!("CG {} · {}: {}", g.name, v.text, lost.join(", ")));
                    continue;
                }
                used.insert(name.to_lowercase());
                if !sizes.contains(&size) {
                    sizes.push(size.clone());
                }
                plans.push(out.plans.len());
                out.plans.push(Plan {
                    label: v.text.clone(),
                    part: String::new(),
                    variant: String::new(),
                    name: file_name(&format!("{}_{}{size}", g.name, v.text)),
                    group: name,
                    size,
                    layers: need.iter().filter_map(|f| resolve_image(f).cloned()).collect(),
                });
            }
        }
        if !plans.is_empty() {
            sizes.sort_by_key(|s| (s.len(), s.to_lowercase()));
            out.cg.push(Group { section: String::new(), name: g.name.clone(), other: false, sizes, variants: none(), plans });
        }
    }

    // 背景：背景表里的图，以及显示过它们的命令显示的其他图（不是分槽图层组的）。
    if let Some(cells) = &t.bg_list {
        let listed: HashSet<String> = cells.iter().map(|c| c.to_lowercase()).collect();
        let cg_members: HashSet<String> =
            out.cg.iter().flat_map(|g| g.plans.iter()).flat_map(|i| out.plans[*i].layers.iter()).map(|s| s.to_lowercase()).collect();
        let cmds: BTreeSet<&String> = listed.iter().filter_map(|n| t.refs.get(n)).flatten().collect();
        out.backgrounds = members
            .iter()
            .filter(|m| is_image(m))
            .filter(|m| {
                let s = stem(m).rsplit(['/', '\\']).next().unwrap_or_default().to_lowercase();
                if t.bg_explicit_only {
                    listed.contains(&s) && !cg_members.contains(&m.to_lowercase()) && !by_name.contains_key(&s)
                } else {
                    listed.contains(&s)
                        || (!cg_members.contains(&m.to_lowercase())
                            && !by_name.contains_key(&s)
                            && t.refs.get(&s).is_some_and(|c| c.iter().any(|c| cmds.contains(c))))
                }
            })
            .cloned()
            .collect();
        out.backgrounds.sort_by_key(|m| m.to_lowercase());
    }

    // 其余图层组：其他素材，按剧本里引用它的命令分节。
    for g in &layers {
        let lower = g.name.to_lowercase();
        if used.contains(&lower) {
            continue;
        }
        let plans = by_base(g, &mut out);
        if plans.is_empty() {
            continue;
        }
        out.sprites.push(Group {
            section: other_section(t.refs.get(&lower)),
            name: g.name.clone(),
            other: true,
            sizes: vec![String::new()],
            variants: none(),
            plans,
        });
    }
    // 单张 HG 不符合分槽命名，也可能没有出现在鉴赏表或剧本引用中。
    // 只补入尚未被任何方案使用的成员，保留 image.lst 给出的虚拟目录供定位。
    let covered: HashSet<String> = out.plans.iter().flat_map(|p| &p.layers).map(|name| name.replace('/', "\\").to_lowercase()).collect();
    let mut loose: BTreeMap<String, Vec<&String>> = BTreeMap::new();
    for member in members.iter().filter(|m| {
        is_image(m) || m.rsplit_once('.').is_some_and(|(_, ext)| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp"))
    }) {
        if covered.contains(&member.replace('/', "\\").to_lowercase()) {
            continue;
        }
        let dir = member.rsplit_once(['/', '\\']).map_or("", |(dir, _)| dir);
        loose.entry(dir.to_owned()).or_default().push(member);
    }
    for (dir, files) in loose {
        let mut plans = Vec::with_capacity(files.len());
        for member in files {
            plans.push(out.plans.len());
            out.plans.push(Plan {
                label: member.rsplit(['/', '\\']).next().unwrap_or(member).to_owned(),
                part: String::new(),
                variant: String::new(),
                name: file_name(stem(member)),
                group: dir.clone(),
                size: String::new(),
                layers: vec![(*member).clone()],
            });
        }
        out.sprites.push(Group {
            section: tr!("未列入鉴赏表", "Outside gallery tables").to_owned(),
            name: if dir.is_empty() { tr!("封包根目录", "Archive root").to_owned() } else { dir },
            other: true,
            sizes: vec![String::new()],
            variants: none(),
            plans,
        });
    }
    // 人物按名字（同一人物里服装按出现的顺序）；其他素材在最后。
    out.sprites.sort_by(|a, b| (a.other, &a.section).cmp(&(b.other, &b.section)));
    out
}

impl Group {
    /// 选的尺寸：没选（空串，而这一组没有空串尺寸）用第一个；选了这一组没有的是 None。
    pub fn size_or_first(&self, size: &str) -> Option<String> {
        if self.sizes.iter().any(|s| s == size) { Some(size.to_owned()) } else { size.is_empty().then(|| self.sizes.first().cloned().unwrap_or_default()) }
    }

    /// 同上，立绘文件。
    pub fn variant_or_first(&self, variant: &str) -> Option<String> {
        if self.variants.iter().any(|v| v.0 == variant) {
            Some(variant.to_owned())
        } else {
            variant.is_empty().then(|| self.variants.first().map(|v| v.0.clone()).unwrap_or_default())
        }
    }

    /// 这一组在某个尺寸、某个立绘文件下的方案（没选的用第一个；选了没有的就没有方案）。
    pub fn plans_of<'a>(&'a self, plans: &'a [Plan], size: &str, variant: &str) -> impl Iterator<Item = usize> + 'a {
        let pick = self.size_or_first(size).zip(self.variant_or_first(variant));
        self.plans.iter().copied().filter(move |&i| pick.as_ref().is_some_and(|(s, v)| plans[i].size == *s && plans[i].variant == *v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_tables_can_use_a_different_encoding_from_dialogue() {
        use crate::text::{Codepage, encode_plain};
        let csv = "○,校門,bg01a,bg01b\r\n";
        for cp in [Codepage::Cp932, Codepage::Gbk, Codepage::Utf8] {
            let bytes = encode_plain(csv, cp).unwrap();
            assert_eq!(parse_backgrounds_with_encoding(&bytes, Codepage::Utf8).unwrap(), ["bg01a", "bg01b"]);
        }
        assert_eq!(parse_backgrounds_with_encoding("\u{feff}○,gate,bg01a\n".as_bytes(), Codepage::Cp932).unwrap(), ["bg01a"]);
        assert!(parse_backgrounds_with_encoding(b"// disabled\n", Codepage::Gbk).unwrap().is_empty());
    }

    fn preset(name: &str, frame: &str) -> Preset {
        Preset { id: 0, name: name.into(), group: "zq01".into(), frame: frame.into() }
    }

    fn cg(variants: &[&str]) -> Vec<CgGroup> {
        crate::cglist::CgList {
            unknown: [0; 2],
            groups: vec![crate::cglist::Group { name: b"g1".to_vec(), variants: variants.iter().map(|v| v.as_bytes().to_vec()).collect() }],
            padding: 0,
        }
        .groups(crate::text::Codepage::Cp932)
    }

    /// image.lst 的虚拟目录和 CG 表里的短名必须对应到同一张 HG；单图条目无需分槽。
    #[test]
    fn static_cg_resolves_virtual_image_path() {
        let members = vec!["evimage\\CG3_01a.hg3".to_owned(), "CG3_02a.hg3".to_owned()];
        let data = build(&members, &Tables { cg: cg(&["CG3_01a", "CG3_02a"]), ext: "hg3".into(), ..Tables::default() });
        assert_eq!(data.cg.len(), 1);
        assert_eq!(data.cg[0].plans.len(), 2);
        assert_eq!(data.plans[data.cg[0].plans[0]].layers, ["evimage\\CG3_01a.hg3"]);
        assert_eq!(data.plans[data.cg[0].plans[1]].layers, ["CG3_02a.hg3"]);
        assert!(data.missing.is_empty());
    }

    #[test]
    fn ambiguous_short_image_name_is_not_guessed() {
        let members = vec!["evimage\\same.hg3".to_owned(), "system\\same.hg3".to_owned()];
        let data = build(&members, &Tables { cg: cg(&["same"]), ext: "hg3".into(), ..Tables::default() });
        assert!(data.cg.is_empty());
        assert_eq!(data.missing.len(), 1);
    }

    #[test]
    fn uncatalogued_images_keep_virtual_directories_without_repeating_cg() {
        let members = vec!["evimage\\CG3_01a.hg3".to_owned(), "bgimage\\room.hg3".to_owned(), "sysimage\\icon.hg3".to_owned()];
        let data = build(&members, &Tables { cg: cg(&["CG3_01a"]), ext: "hg3".into(), ..Tables::default() });
        let other: Vec<&Plan> = data.sprites.iter().filter(|g| g.other).flat_map(|g| g.plans.iter().map(|&i| &data.plans[i])).collect();
        assert_eq!(other.len(), 2);
        assert!(other.iter().any(|p| p.layers == ["bgimage\\room.hg3"]));
        assert!(other.iter().any(|p| p.layers == ["sysimage\\icon.hg3"]));
        assert!(!other.iter().any(|p| p.layers == ["evimage\\CG3_01a.hg3"]));
    }

    /// 名字都是随便起的（不像任何一个游戏），分类只靠表格和剧本。
    #[test]
    fn classify_by_tables() {
        let _ui = crate::UI_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let members: Vec<String> = [
            "zq01_1.hg3",
            "zq01_2.hg3",
            "zq01_01.hg3",
            "zq01_02.hg3", // 立绘基本组
            "zq01big_1.hg3",
            "zq01big_2.hg3",
            "zq01big_01.hg3",
            "zq01big_02.hg3", // 同形状：尺寸
            "zq01x_1.hg3",    // 形状不同：不是尺寸
            "room1.hg3",
            "room2.hg3",
            "pic9.hg3", // 背景表里有 room1；room2 被同一命令显示；pic9 没有
            "mm7_1.hg3",
            "mm7_01.hg3", // CG
            "yy_1.hg3",   // 其他
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        let file = |v: &str, outfits: Vec<Preset>| Character {
            file: format!("p_{v}.set"),
            owner: 0,
            owner_id: 0,
            id: 0,
            person: "p".into(),
            variant: v.into(),
            categories: vec![Category { id: 0, presets: outfits }, Category { id: 1, presets: vec![preset("A", "@1"), preset("B", "@2")] }],
        };
        let chars = vec![file("2", vec![preset("甲", "2"), preset("甲", "1")]), file("1", vec![preset("乙", "1"), preset("甲", "2")])];
        let mut refs: HashMap<String, BTreeSet<String>> = HashMap::new();
        for (n, c) in [("room1", "show"), ("room2", "show"), ("pic9", "other"), ("yy", "put")] {
            refs.entry(n.into()).or_default().insert(c.into());
        }
        let t = Tables {
            chars,
            cg: cg(&["mm7,1,1", "zz,1"]),
            bg_list: Some(vec!["room1".into(), "说明".into()]),
            bg_explicit_only: false,
            names: vec![NameRow { id: "0".into(), name: "人物甲".into(), prefix: "zq".into(), format: String::new() }],
            refs,
            ext: "hg3".into(),
        };
        let g = build(&members, &t);
        let groups: Vec<(&str, &str, bool)> = g.sprites.iter().map(|s| (s.section.as_str(), s.name.as_str(), s.other)).collect();
        let none_ref = other_section(None);
        let put = other_section(Some(&BTreeSet::from(["put".to_owned()])));
        // 两级：人物 → 服装（预设名），缩略图按立绘文件分节；同一文件里同名的服装各成一节。
        assert_eq!(&groups[..2], [("人物甲", "乙", false), ("人物甲", "甲", false)]);
        assert!(groups.contains(&(none_ref.as_str(), "zq01x", true)));
        assert!(groups.contains(&(put.as_str(), "yy", true)));
        let uncatalogued = g.sprites.iter().find(|s| s.other && s.name == tr!("封包根目录", "Archive root")).unwrap();
        assert_eq!(uncatalogued.plans.len(), 3);
        let (yi, jia) = (&g.sprites[0], &g.sprites[1]);
        assert_eq!(jia.sizes, ["", "big"]);
        let shown = |s: &Group, size: &str| s.plans_of(&g.plans, size, "").map(|i| format!("{}/{}", g.plans[i].part, g.plans[i].label)).collect::<Vec<_>>();
        assert_eq!(shown(yi, "big"), ["p_1/A", "p_1/B"]);
        assert_eq!(shown(jia, ""), ["p_1/A", "p_1/B", "p_2/A", "p_2/B", "p_2 (2)/A", "p_2 (2)/B"]);
        let p = &g.plans[yi.plans_of(&g.plans, "big", "").nth(1).unwrap()];
        assert_eq!(p.layers, ["zq01big_1.hg3", "zq01big_02.hg3"]);
        // CG：mm7 本身有图；zz 的层没有，不列，记下来。
        assert_eq!(g.cg.len(), 1);
        assert_eq!(g.plans[g.cg[0].plans[0]].layers, ["mm7_1.hg3", "mm7_01.hg3"]);
        assert_eq!(g.missing.len(), 1);
        assert!(g.missing[0].contains("zz_1"), "{:?}", g.missing);
        // 选了这一组没有的尺寸：没有方案，不换成别的。
        assert_eq!(shown(jia, "nope"), Vec::<String>::new());
        // 背景：表里的 room1 + 同一命令显示的 room2；pic9 不是。
        assert_eq!(g.backgrounds, ["room1.hg3", "room2.hg3"]);
        // 二进制存取（查看器的磁盘缓存）：原样读回；截断、越界的不认。
        let paths = TablePaths { charlist: Some("config.int/CharList.set".into()), nametable: None, ..TablePaths::default() };
        let bytes = g.to_bytes(&paths);
        assert_eq!(Gallery::from_bytes(&bytes), Some((g.clone(), paths)));
        assert!(Gallery::from_bytes(&bytes[..bytes.len() - 1]).is_none());
        let strict = Tables { bg_explicit_only: true, ..t };
        let exact = build(&members, &strict);
        assert_eq!(exact.backgrounds, ["room1.hg3"]);
    }

    /// 缺一层的 CG、预设要的层没有的立绘都不列，记进 missing；底图名不拿别的组顶替。
    #[test]
    fn incomplete_pictures_are_listed_as_missing() {
        let members: Vec<String> = ["mm7w_1.hg3", "mm7w_01.hg3", "mm8_1.hg3", "zq01_1.hg3", "zq01_01.hg3"].iter().map(|s| (*s).to_owned()).collect();
        let c = Character {
            file: "p.set".into(),
            owner: 0,
            owner_id: 1,
            id: 2,
            person: "p".into(),
            variant: String::new(),
            categories: vec![Category { id: 0, presets: vec![preset("ok", "@1"), preset("bad", "@9"), preset("slot", "@@@1")] }],
        };
        let g = build(&members, &Tables { chars: vec![c], cg: cg(&["mm7,1,1", "mm8,1,1"]), ext: "hg3".into(), ..Tables::default() });
        // mm7 自己没有图：记进 missing；图全的 mm7w 只作为另一种尺寸列出，不冒充 mm7。
        assert_eq!(g.cg.iter().map(|c| c.sizes.clone()).collect::<Vec<_>>(), [["w"]]);
        let people: Vec<&Group> = g.sprites.iter().filter(|s| !s.other).collect();
        assert_eq!((people.len(), people[0].plans.len()), (1, 1));
        assert_eq!(g.missing.len(), 4, "{:?}", g.missing);
    }

    #[test]
    fn tables_are_read_like_the_engine() {
        let names = parse_name_table("0\t甲\tqa\t%f%nS\nx\t不算\tqq\n30\t乙\tdummy\t%f%nS\r\n\n");
        let got: Vec<(&str, &str, &str)> = names.iter().map(|r| (r.name.as_str(), r.prefix.as_str(), r.format.as_str())).collect();
        assert_eq!(got, [("甲", "qa", "%f%nS"), ("乙", "dummy", "%f%nS")]);
        assert_eq!(parse_backgrounds("○,校門,bg1,bg2,\n,x,bg3\n○,,bg4,,\n//○,c,bg5\n"), ["bg1", "bg2", "bg4"]);
        assert_eq!(strip_condition("if ( #209 == (1+2) ) eg 1 x"), " eg 1 x");
        assert_eq!(strip_condition("eg 1 x"), "eg 1 x");
    }

    /// 样本：整个流程（脚本找表 → 分类）跑一遍，看个数。
    #[test]
    #[ignore = "需要样本游戏（VNAB_CS_SAMPLES）"]
    fn sample_gallery() {
        let root = crate::samples::dir();
        let (t, paths) = crate::viewer::raw_tables(&root, crate::text::ENGINE, &vnab_core::Task::silent()).unwrap();
        eprintln!("{paths:?}");
        let members = crate::samples::names("image.int");
        let g = build(&members, &t);
        let people: BTreeSet<&str> = g.sprites.iter().filter(|s| !s.other).map(|s| s.section.as_str()).collect();
        let others: BTreeSet<&str> = g.sprites.iter().filter(|s| s.other).map(|s| s.section.as_str()).collect();
        eprintln!("人物 {people:?}");
        eprintln!(
            "服装 {}、其他 {}（{others:?}）、CG {} 组、方案 {}、背景 {}、缺 {:?}",
            g.sprites.iter().filter(|s| !s.other).count(),
            g.sprites.iter().filter(|s| s.other).count(),
            g.cg.len(),
            g.plans.len(),
            g.backgrounds.len(),
            g.missing
        );
        for sec in &others {
            eprintln!("{sec}: {:?}", g.sprites.iter().filter(|s| s.section == *sec).map(|s| s.name.as_str()).take(40).collect::<Vec<_>>());
        }
        for s in g.sprites.iter().filter(|s| !s.other).take(6) {
            eprintln!("  {} | {} | sizes {:?} | files {}", s.section, s.name, s.sizes, s.variants.len());
        }
        assert!(t.names.iter().any(|r| r.format.contains('%')));
        assert!(paths.charlist.is_some() && paths.cglist.is_some() && paths.bglist.is_some() && paths.nametable.is_some());
        assert!(people.len() > 3 && !g.cg.is_empty() && !g.backgrounds.is_empty());
    }
}
