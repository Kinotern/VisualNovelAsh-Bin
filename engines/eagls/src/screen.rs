//! 引擎的画面状态：平面、层、子层、背景。脚本沙箱（[`crate::vm`]）执行画图命令时更新它，并且跨调用保留——
//! 和引擎一样，一个例程这次没重新装载的图（比如只换表情时的身体）还在原来的平面里。
//!
//! 这里只记“哪张图放在哪”，不处理像素。各命令参数含义：
//!
//! | 命令 | 参数 | 这里做什么 |
//! |---|---|---|
//! | `0` | 图名, 平面 | 平面装进这张图（大小 = 图的大小）；图名是 `0` 或不是图时清空平面（大小 = 屏幕） |
//! | `2` / `9` | 目标平面, x, y, 宽, 高, 源平面, 源 x, 源 y, … | 把源平面的内容放进目标平面（方式是清除、只拷透明度的不算） |
//! | `6` | 平面, →有图, "名字变量", →宽, →高 | 由 [`crate::vm`] 处理：问这里平面的信息 |
//! | `12` | 平面, 提交 | 把整个画面（背景和各层）合成进这个平面 |
//! | `14` | 层 A, 层 B | 交换两个层 |
//! | `15` | 层, 状态, 提交 | 层的状态（0 关） |
//! | `16` | 层, 子层 | 关掉这个子层 |
//! | `17` | 层, 子层, 平面, x, y, 宽, 高, 源 x, 源 y | 设子层；`\`：宽高 = 子层平面的宽高，x / y = 屏幕宽高的一半 − 层自己平面宽高的一半，源 x / y = 屏幕的一半 − 子层平面的一半 |
//! | `18` | 层 | 清空层 |
//! | `19` | 层, 状态, 平面, x, y, 宽, 高, 源 x, 源 y, 源宽, 源高, … | 设层；`\`：x / y = 屏幕居中，宽高 = 平面的宽高 |
//! | `20` | 平面, x, y, 宽, 高, 源 x, 源 y, 源宽, 源高, … | 设背景 |
//! | `21` / `22` | 平面, 宽, 高 / 平面 | 新建空平面 / 删掉平面 |
//!
//! 层有子层时，层自己的平面是合成目标（引擎先清空它），显示的是各子层按槽号从小到大叠起来；没有子层的层显示它自己的平面。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

/// 图片资源：装载图片时问它是不是图、多大。
pub trait Assets {
    /// 图名 → (规范的名字, 宽, 高)；不是图就 `None`。
    fn image(&self, name: &str) -> Option<(String, u32, u32)>;
}

/// 平面里的一张图和它的位置（左上角）。
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Piece {
    pub image: String,
    pub x: i32,
    pub y: i32,
}

/// 一个平面：放了哪些图（从下到上）、多大、最后装载的文件名（命令 6 问的就是它）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plane {
    pub pieces: Vec<Piece>,
    pub width: u32,
    pub height: u32,
    pub file: Option<String>,
}

/// 层上的一个子层：显示哪个平面的哪一块、放在哪。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Child {
    pub plane: i64,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub src_x: i32,
    pub src_y: i32,
}

/// 一个显示层。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Layer {
    /// 0 关，1 普通，2 不带透明度的层。
    pub state: i64,
    pub plane: i64,
    /// 在屏幕上的位置。
    pub x: i32,
    pub y: i32,
    /// 显示平面里的哪一块。
    pub src_x: i32,
    pub src_y: i32,
    pub src_width: u32,
    pub src_height: u32,
    /// 在屏幕上的宽高。
    pub width: u32,
    pub height: u32,
    pub children: BTreeMap<i64, Child>,
}

/// 一张画出来的图：各层图从下到上（坐标相对画布左上角）+ 画布大小。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Shot {
    pub pieces: Vec<Piece>,
    pub width: u32,
    pub height: u32,
    /// 来自状态 2 的层（不看透明度：字节不是 0 才盖上去）。
    pub keyed: bool,
}

/// 画面。
#[derive(Debug, Clone, Default)]
pub struct Screen {
    pub width: u32,
    pub height: u32,
    pub planes: HashMap<i64, Plane>,
    pub layers: BTreeMap<i64, Layer>,
    /// 背景：(平面, 源 x, 源 y)。
    pub background: Option<(i64, i32, i32)>,
    /// 上次 [`Screen::begin`] 以来改过的层。
    pub touched_layers: BTreeSet<i64>,
    /// 这次装过图（命令 0、2）的平面。
    pub loaded_planes: Vec<i64>,
    /// 这次装载的图。
    pub loaded_images: HashSet<String>,
    /// 这次背景改过没有。
    pub touched_background: bool,
    /// 这次设过（命令 17）的子层：(层, 子层号)。
    pub set_children: BTreeSet<(i64, i64)>,
}

/// 参数：`\`（默认值）是 `None`。
pub type Arg = Option<i64>;

fn get(args: &[Arg], n: usize) -> i64 {
    args.get(n).copied().flatten().unwrap_or(0)
}

fn half(v: u32) -> i32 {
    (v / 2) as i32
}

/// 一个平面最多记这么多块：再多的是一直往上叠的（截屏、平面来回拷），最底下的早被盖住了。
const MAX_PIECES: usize = 64;

/// 平面的内容往上叠过以后整理：同一张图在同一位置画了几遍的只留最上面那次（底下的被盖住了），
/// 太多时丢掉最底下的。不整理的话两个平面来回拷，块数每拷一次翻一倍。
fn tidy(pieces: &mut Vec<Piece>) {
    let mut seen = HashSet::new();
    let mut keep: Vec<bool> = pieces.iter().rev().map(|p| seen.insert(p.clone())).collect();
    keep.reverse();
    let mut k = keep.into_iter();
    pieces.retain(|_| k.next().unwrap_or(true));
    if pieces.len() > MAX_PIECES {
        pieces.drain(..pieces.len() - MAX_PIECES);
    }
}

impl Screen {
    pub fn new(width: u32, height: u32) -> Self {
        Screen { width, height, ..Default::default() }
    }

    /// 开始记一次调用改了什么。
    pub fn begin(&mut self) {
        self.touched_layers.clear();
        self.loaded_planes.clear();
        self.loaded_images.clear();
        self.touched_background = false;
        self.set_children.clear();
    }

    fn plane_size(&self, plane: i64) -> (u32, u32) {
        self.planes.get(&plane).map_or((self.width, self.height), |p| (p.width, p.height))
    }

    fn blank(&self) -> Plane {
        Plane { pieces: Vec::new(), width: self.width, height: self.height, file: None }
    }

    /// 命令 0：装载图片。`image` 是 [`Assets::image`] 的结果（不是图就是 `None`）。
    ///
    /// - 装载成功：平面的宽高 = 图的宽高，记下脚本里写的图名；
    /// - 图名是 `0`：清空平面（宽高不变，没装过的平面是屏幕大小），图名清掉；
    /// - 装载失败（没有这张图）：平面里原来的东西不变，但图名照样改成新的（引擎就是这样）。
    pub fn load(&mut self, plane: i64, name: &str, image: Option<(String, u32, u32)>) {
        let blank = self.blank();
        let p = self.planes.entry(plane).or_insert(blank);
        match image {
            Some((image, width, height)) => {
                self.loaded_images.insert(image.clone());
                *p = Plane { pieces: vec![Piece { image, x: 0, y: 0 }], width, height, file: Some(name.to_owned()) };
            }
            None if name.is_empty() || name == "0" => {
                p.pieces.clear();
                p.file = None;
            }
            None => p.file = Some(name.to_owned()),
        }
        self.loaded_planes.push(plane);
    }

    /// 命令 6：平面的信息（有没有图、文件名、宽、高）。
    pub fn info(&self, plane: i64) -> (bool, String, u32, u32) {
        match self.planes.get(&plane) {
            Some(p) if p.file.is_some() => (true, p.file.clone().unwrap_or_default(), p.width, p.height),
            _ => (false, String::new(), 0, 0),
        }
    }

    /// 一个层现在显示的东西（坐标相对层显示的那一块的左上角）。
    pub fn layer_pieces(&self, l: &Layer) -> Vec<Piece> {
        self.pieces_of(l, None)
    }

    /// 同上；`only_new` 给了层号时，只算这次调用设过的子层和这次装过图的平面（别的例程先前叠上去的不算）。
    fn pieces_of(&self, l: &Layer, only_new: Option<i64>) -> Vec<Piece> {
        let mut out = Vec::new();
        for (slot, c) in &l.children {
            if let Some(n) = only_new
                && !self.set_children.contains(&(n, *slot))
                && !self.loaded_planes.contains(&c.plane)
            {
                continue;
            }
            for p in self.planes.get(&c.plane).map(|p| p.pieces.as_slice()).unwrap_or_default() {
                out.push(Piece { image: p.image.clone(), x: c.x - c.src_x + p.x, y: c.y - c.src_y + p.y });
            }
        }
        if out.is_empty() {
            out = self.planes.get(&l.plane).map(|p| p.pieces.clone()).unwrap_or_default();
        }
        out.into_iter().map(|p| Piece { x: p.x - l.src_x, y: p.y - l.src_y, ..p }).collect()
    }

    /// 整个画面（背景 + 开着的层，按层号从下到上），坐标是屏幕坐标。
    pub fn scene(&self) -> Vec<Piece> {
        let mut out = Vec::new();
        if let Some((plane, sx, sy)) = self.background {
            for p in self.planes.get(&plane).map(|p| p.pieces.as_slice()).unwrap_or_default() {
                out.push(Piece { image: p.image.clone(), x: p.x - sx, y: p.y - sy });
            }
        }
        for l in self.layers.values().filter(|l| l.state != 0) {
            out.extend(self.layer_pieces(l).into_iter().map(|p| Piece { x: p.x + l.x, y: p.y + l.y, ..p }));
        }
        out
    }

    /// 这次调用画出来的东西，一个层一张：改过的、开着的、而且用上了这次新装载的图的层。
    /// 内容是这次设过的子层和这次装过图的平面（别的例程先前叠在这个层上的东西不算），画布 = 层显示的那一块。
    /// 只是挪动、重新显示已有的图（震动、移动之类）不算画了新东西。
    /// 没有这样的层时：背景换了新图就是背景；否则是这次装进平面的图。
    pub fn shots(&self) -> Vec<Shot> {
        let fresh = |pieces: &[Piece]| pieces.iter().any(|p| self.loaded_images.contains(&p.image));
        let mut out: Vec<Shot> = Vec::new();
        for (n, l) in self.touched_layers.iter().filter_map(|n| Some((*n, self.layers.get(n)?))).filter(|(_, l)| l.state != 0) {
            let pieces = self.pieces_of(l, Some(n));
            if !fresh(&pieces) {
                continue;
            }
            let (pw, ph) = self.plane_size(l.plane);
            let (w, h) = (if l.src_width > 0 { l.src_width } else { pw }, if l.src_height > 0 { l.src_height } else { ph });
            out.push(Shot { pieces, width: w, height: h, keyed: l.state == 2 });
        }
        // 背景换了新图：它也是一张（同一次调用里层上可能还画了别的，比如日期牌）。
        let mut background = false;
        if self.touched_background
            && let Some((plane, sx, sy)) = self.background
            && let Some(p) = self.planes.get(&plane)
            && fresh(&p.pieces)
        {
            out.insert(
                0,
                Shot {
                    pieces: p.pieces.iter().map(|q| Piece { x: q.x - sx, y: q.y - sy, ..q.clone() }).collect(),
                    width: self.width,
                    height: self.height,
                    keyed: false,
                },
            );
            background = true;
        }
        if out.is_empty() && !background {
            for p in self.loaded_planes.iter().filter_map(|n| self.planes.get(n)).filter(|p| fresh(&p.pieces)) {
                out.push(Shot { pieces: p.pieces.clone(), width: p.width, height: p.height, keyed: false });
            }
        }
        // 同一张图在同一个位置重复的只留一份。
        for s in &mut out {
            let mut seen = HashSet::new();
            s.pieces.retain(|p| seen.insert(p.clone()));
        }
        out
    }

    /// 执行一条画图命令（0、6 以外）。不是画图命令就什么也不做。
    pub fn command(&mut self, num: u32, args: &[Arg]) {
        let a = |n: usize| get(args, n);
        match num {
            // 平面到平面的拷贝；方式是负数（清除）或只动透明度（0x20 / 0x40）的不拷图。
            2 | 9 => {
                let (dst, src) = (a(0), a(5));
                let mode = if num == 2 { a(8) } else { 0 };
                if dst == src || mode < 0 || mode & 0x60 != 0 {
                    return;
                }
                let (dx, dy) = ((a(1) - a(6)) as i32, (a(2) - a(7)) as i32);
                let Some(content) = self.planes.get(&src).map(|p| p.pieces.clone()) else { return };
                let blank = self.blank();
                let target = self.planes.entry(dst).or_insert(blank);
                target.pieces.extend(content.into_iter().map(|p| Piece { x: p.x + dx, y: p.y + dy, ..p }));
                tidy(&mut target.pieces);
                self.loaded_planes.push(dst);
            }
            12 => {
                let mut pieces = self.scene();
                tidy(&mut pieces);
                self.planes.insert(a(0), Plane { pieces, width: self.width, height: self.height, file: None });
            }
            14 => {
                let (x, y) = (self.layers.remove(&a(0)), self.layers.remove(&a(1)));
                if let Some(l) = x {
                    self.layers.insert(a(1), l);
                }
                if let Some(l) = y {
                    self.layers.insert(a(0), l);
                }
                self.touched_layers.extend([a(0), a(1)]);
            }
            15 => {
                self.layers.entry(a(0)).or_default().state = a(1);
                self.touched_layers.insert(a(0));
            }
            16 => {
                if let Some(l) = self.layers.get_mut(&a(0)) {
                    l.children.remove(&a(1));
                }
                self.touched_layers.insert(a(0));
            }
            17 => {
                let layer = a(0);
                let plane = a(2);
                let own = self.layers.get(&layer).map_or((self.width, self.height), |l| self.plane_size(l.plane));
                let (cw, ch) = self.plane_size(plane);
                let or = |n: usize, d: i32| args.get(n).copied().flatten().map_or(d, |v| v as i32);
                let size = |n: usize, d: u32| args.get(n).copied().flatten().map_or(d, |v| v.max(0) as u32);
                let child = Child {
                    plane,
                    x: or(3, half(self.width) - half(own.0)),
                    y: or(4, half(self.height) - half(own.1)),
                    width: size(5, cw),
                    height: size(6, ch),
                    src_x: or(7, half(self.width) - half(cw)),
                    src_y: or(8, half(self.height) - half(ch)),
                };
                self.layers.entry(layer).or_default().children.insert(a(1), child);
                self.set_children.insert((layer, a(1)));
                self.touched_layers.insert(layer);
            }
            18 => {
                self.layers.remove(&a(0));
                self.touched_layers.insert(a(0));
            }
            19 => {
                let plane = a(2);
                let (pw, ph) = self.plane_size(plane);
                let or = |n: usize, d: i32| args.get(n).copied().flatten().map_or(d, |v| v as i32);
                let size = |n: usize, d: u32| args.get(n).copied().flatten().map_or(d, |v| v.max(0) as u32);
                let (sw, sh) = (self.width, self.height);
                let l = self.layers.entry(a(0)).or_default();
                // `\` 的位置按这条命令之前层里原有的目标宽高算（刚清空的层是 0，就是屏幕中心）。
                let (old_w, old_h) = (l.width, l.height);
                l.state = a(1);
                l.plane = plane;
                l.x = or(3, half(sw) - half(old_w));
                l.y = or(4, half(sh) - half(old_h));
                l.width = size(5, pw);
                l.height = size(6, ph);
                // 源 x / y 没有默认值，写 `\` 就是 0。
                l.src_x = or(7, 0);
                l.src_y = or(8, 0);
                l.src_width = size(9, pw);
                l.src_height = size(10, ph);
                self.touched_layers.insert(a(0));
            }
            20 => {
                self.background = Some((a(0), a(5) as i32, a(6) as i32));
                self.touched_background = true;
            }
            21 => {
                let (w, h) = (a(1).max(0) as u32, a(2).max(0) as u32);
                self.planes.insert(a(0), Plane { pieces: Vec::new(), width: w, height: h, file: None });
            }
            22 => {
                self.planes.remove(&a(0));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(v: i64) -> Arg {
        Some(v)
    }

    /// 换表情时只装表情：身体还在原来的平面里，画出来的仍是身体 + 表情。
    #[test]
    fn keeps_state_between_calls() {
        let mut s = Screen::new(800, 600);
        s.load(11, "body", Some(("body".into(), 300, 500)));
        s.load(12, "face1", Some(("face1".into(), 100, 100)));
        s.command(19, &[n(10), n(1), n(10), n(250), n(50), n(300), n(500), n(0), n(0), n(300), n(500)]);
        s.command(17, &[n(10), n(0), n(11), n(0), n(0), None, None, n(0), n(0)]);
        s.command(17, &[n(10), n(1), n(12), n(100), n(40), None, None, n(0), n(0)]);
        let first = s.shots().remove(0);
        assert_eq!((first.width, first.height), (300, 500));
        assert_eq!(first.pieces, [Piece { image: "body".into(), x: 0, y: 0 }, Piece { image: "face1".into(), x: 100, y: 40 }]);
        // 第二次调用：只换表情，子层照样都设一遍。
        s.begin();
        s.load(12, "face2", Some(("face2".into(), 100, 100)));
        s.command(17, &[n(10), n(0), n(11), n(0), n(0), None, None, n(0), n(0)]);
        s.command(17, &[n(10), n(1), n(12), n(100), n(40), None, None, n(0), n(0)]);
        let second = s.shots().remove(0);
        assert_eq!(second.pieces[0].image, "body");
        assert_eq!(second.pieces[1].image, "face2");
        // 别的例程在这个层上叠了一个东西：只算它自己的那一块。
        s.begin();
        s.load(13, "mark", Some(("mark".into(), 20, 20)));
        s.command(17, &[n(10), n(4), n(13), n(5), n(5), None, None, n(0), n(0)]);
        let mark = s.shots().remove(0);
        assert_eq!(mark.pieces, [Piece { image: "mark".into(), x: 5, y: 5 }]);
        // 只是挪动：没画新东西。
        s.begin();
        s.command(19, &[n(10), n(1), n(10), n(260), n(50), n(300), n(500), n(0), n(0), n(300), n(500)]);
        assert!(s.shots().is_empty());
        // 关掉层：这次调用什么也没画。
        s.begin();
        s.command(15, &[n(10), n(0), n(1)]);
        assert!(s.shots().is_empty());
        // 平面信息。
        assert_eq!(s.info(11), (true, "body".into(), 300, 500));
        assert!(!s.info(99).0);
    }

    /// `\` 的默认值：子层的宽高 = 子层平面，位置 = 屏幕的一半 − 层平面的一半，源 = 屏幕的一半 − 子层平面的一半。
    #[test]
    fn defaults() {
        let mut s = Screen::new(800, 600);
        s.load(1, "a", Some(("a".into(), 800, 600)));
        s.load(2, "b", Some(("b".into(), 200, 100)));
        s.command(19, &[n(5), n(1), n(1), None, None, None, None, n(0), n(0), None, None]);
        s.command(17, &[n(5), n(0), n(2), None, None, None, None, None, None]);
        let c = &s.layers[&5].children[&0];
        assert_eq!((c.x, c.y, c.width, c.height, c.src_x, c.src_y), (0, 0, 200, 100, 300, 250));
        let l = &s.layers[&5];
        // 层的 `\` 位置按这条命令之前层原有的宽高算：新层是 0，所以是屏幕中心；再设一次就是居中。
        assert_eq!((l.x, l.y, l.width, l.height, l.src_width, l.src_height), (400, 300, 800, 600, 800, 600));
        s.command(19, &[n(5), n(1), n(1), None, None, None, None, n(0), n(0), None, None]);
        let l = &s.layers[&5];
        assert_eq!((l.x, l.y), (0, 0));
        // 装载失败：平面不变，图名换成新的；图名 0：清空。
        s.load(2, "missing", None);
        assert_eq!(s.info(2), (true, "missing".into(), 200, 100));
        assert_eq!(s.planes[&2].pieces.len(), 1);
        s.load(2, "0", None);
        assert!(!s.info(2).0 && s.planes[&2].pieces.is_empty());
    }
}
