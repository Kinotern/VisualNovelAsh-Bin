//! GUI 对话框（`GuiControl::…Dialog`、设置画面各页……）的控件：描述符、组表、控件工厂。
//!
//! 引擎的对话框构造函数用两种办法建控件：
//! - 组表：每组 12 字节 `{种类, 个数, 描述符数组}`，对每组的每一项调控件工厂 `工厂(输出, 父, 种类, 下标, 描述符数组)`；
//! - 直接调某种控件的创建函数 `创建(输出, 父, 描述符)`。
//!
//! 控件工厂：按“种类”跳转表分派的函数，每个分支把 `描述符数组 + 下标 × 大小` 交给一个创建函数
//! （BB03 507EA0：0→505D30、大小 0x24；1→505E80、0x2C；2→506110、0x48；3→506330、0x6C）。
//! 创建函数建的是哪种控件看它（或它直接调用的函数）写的 `nonarray_ref_object<控件类>` 虚表和控件类自己的虚表
//! （`0x5045C0` 的 8 种：Static、Button、CheckBox、Slider、MultiCheckButton、MultiHotkeyButton、RadioButton、Panel）。
//! 描述符的格式按控件类定（字段语义由引擎反编译核对，大小必须与工厂里的步长一致）。
//!
//! 哪些描述符被用到、组有几项，靠 [`super::exec`] 按路径执行每个调用工厂 / 创建函数的函数得到：
//! 组表的循环按代码自己的条件展开，参数是具体值的调用就是一个控件。

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use anyhow::{Context, Result, bail};
use iced_x86::{FlowControl, Mnemonic, OpKind, Register};
use serde::Serialize;

use super::exec::{Call, Exec, V};
use super::image::Image;
use crate::text::{self, Codepage};

/// 描述符的格式。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    /// 0x24：事件号、7 个图片名、位置指针（Static、Panel）
    Static,
    /// 0x2C：Static + 命中图槽号、子控件号（Button、RadioButton）
    Button,
    /// 0x2C：Static + 命中图槽号、快捷键表指针（MultiHotkeyButton）
    Hotkey,
    /// 0x48：事件号、未选 7 图、选中 7 图、位置指针、命中图槽号、子控件号（CheckBox）
    CheckBox,
    /// 0x4C：事件号、未选 7 图、位置指针、选中 7 图、选中时的位置指针、命中图槽号、子控件号（动态配置代际 CheckBox，含选中态位置）
    CheckBoxMoved,
    /// 0x44：事件号、7 ×（图片名、命中图槽号）、位置指针、子控件号（MultiCheckButton）
    MultiCheck,
    /// 0x6C：事件号、滑块 7 图、滑轨 7 图、位置指针、命中图槽号、方向、反向、可点范围、移动范围（Slider）
    Slider,
    /// 0x28：Static + +24 的一个整数（HTP 工厂 472920 的种类 6，创建后交给虚函数 +98h）
    StaticEx,
    /// 0x14：事件号、子控件组数、子控件组表（每组 12 字节 {种类, 个数, 描述符数组}）、位置指针、按键表（{方式, 个数, 键对数组}）（HTP 的 RadioPanel；创建 4735F0 读 +0、+4、+8、+0C、+10）
    RadioPanel,
    /// 0x38：事件号、滑块（Button 描述符）指针、滑轨（Static 描述符）指针、位置指针、两个整数、可点范围、移动范围（HTP 的 SliderPanel；创建 473960 读 +0～+28）
    SliderPanel,
}

impl Layout {
    pub fn size(self) -> u32 {
        match self {
            Layout::Static => 0x24,
            Layout::Button | Layout::Hotkey => 0x2C,
            Layout::CheckBox => 0x48,
            Layout::CheckBoxMoved => 0x4C,
            Layout::MultiCheck => 0x44,
            Layout::Slider => 0x6C,
            Layout::StaticEx => 0x28,
            Layout::RadioPanel => 0x14,
            Layout::SliderPanel => 0x38,
        }
    }

    /// 控件类（RTTI 名去掉 `@GuiControl`）和工厂里的步长（直接调用的创建函数没有步长，取这一代的通常大小）→ 格式。
    pub fn of(class: &str, size: Option<u32>, runtime_config: bool) -> Option<Layout> {
        Some(match (class, size) {
            ("Static", Some(0x28)) if runtime_config => Layout::StaticEx,
            ("CheckBox" | "RadioButton", Some(0x4C)) if runtime_config => Layout::CheckBoxMoved,
            ("CheckBox", None) if runtime_config => Layout::CheckBoxMoved,
            ("RadioPanel", Some(0x14)) if runtime_config => Layout::RadioPanel,
            ("SliderPanel", Some(0x38)) if runtime_config => Layout::SliderPanel,
            (c, s) => {
                let l = Self::plain(c)?;
                if s.is_some_and(|s| s != l.size()) {
                    return None;
                }
                l
            }
        })
    }

    fn plain(class: &str) -> Option<Layout> {
        Some(match class {
            "Static" | "Panel" | "SynchroStatic" => Layout::Static,
            "Button" | "RadioButton" => Layout::Button,
            "MultiHotkeyButton" => Layout::Hotkey,
            "CheckBox" => Layout::CheckBox,
            "MultiCheckButton" => Layout::MultiCheck,
            "Slider" => Layout::Slider,
            _ => return None,
        })
    }
}

/// 一个创建函数：建哪种控件、描述符多大。
#[derive(Clone, Debug)]
pub struct Creator {
    pub at: u32,
    pub class: String,
    pub layout: Layout,
    /// 是 `(输出, 父, 描述符)` 的创建函数（不是工厂分支里就地 new 之后调的初始化）
    pub callable: bool,
    /// 组合控件（RadioPanel）里子控件组用的工厂种类
    pub nested: Vec<Creator>,
}

/// 控件工厂：种类号 → 创建函数。
#[derive(Clone, Debug)]
pub struct Factory {
    pub at: u32,
    /// 内联在对话框构造函数里的分派（不是可调用的函数；只用来认创建函数）
    pub inline: bool,
    pub kinds: Vec<Creator>,
}

/// 一个控件的描述符（字段按格式有无）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Control {
    /// 控件类（Static、Button、CheckBox……）
    pub control: String,
    /// +00 事件号（点击等事件的编号）
    pub event: i32,
    /// +04 7 种状态的图片名（下标 = 状态号，空串 = 空指针）；MultiCheckButton 是每种状态的图片名
    pub images: Vec<String>,
    /// CheckBox：+20 选中时的 7 图；Slider：+20 滑轨的 7 图
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub images2: Vec<String>,
    /// 位置（位置指针指向的 POINT；空指针 = 不移动，用图片自己的原点）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos: Option<[i32; 2]>,
    /// 位置指针指向的 POINT 是运行时算的（可写节里没有初值、执行到这里是未知；HTP 名字登记框按画面大小居中，46244B 一带）
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub pos_runtime: bool,
    /// HTP 的 CheckBox：选中时的位置
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos2: Option<[i32; 2]>,
    /// HTP 的 0x28 Static：+24 的整数（原值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<i32>,
    /// RadioPanel：子控件组
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub children: Vec<Group>,
    /// RadioPanel：按键表（方式、键对）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_mode: Option<i32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<[i32; 2]>,
    /// SliderPanel：滑块、滑轨的描述符、两个整数（+10、+14 原值）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thumb: Option<Box<Control>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bar: Option<Box<Control>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub values: Option<[i32; 2]>,
    /// 命中判定用第几张图（-1 = 不按图判定）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit: Option<i32>,
    /// MultiCheckButton：每种状态命中判定用的图槽号
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hits: Vec<i32>,
    /// 子控件号（Button、CheckBox、MultiCheckButton）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub child: Option<i32>,
    /// MultiHotkeyButton：快捷键表
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hotkeys: Option<Vec<i32>>,
    /// Slider：方向、反向
    #[serde(skip_serializing_if = "Option::is_none")]
    pub orientation: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reverse: Option<i32>,
    /// Slider：可点范围 [左, 上, 右, 下]、移动范围
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rect: Option<[i32; 4]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub travel: Option<[i32; 4]>,
}

/// 一组控件（组表的一条记录，或一次直接创建）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Group {
    /// 工厂的种类号（直接调用创建函数的没有）
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<u32>,
    /// 描述符是运行时拼出来的（模板 + 按下标改的字段），不是文件里现成的表
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub built: bool,
    /// 下标取运行时的值（脚本变量等）、代码没有界限：表的范围按引用边界定（从表头到代码引用的下一个数据地址）
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub by_refs: bool,
    pub items: Vec<Control>,
}

/// 一个对话框（一个构造函数）里建的控件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Dialog {
    /// 类名（RTTI，`命名空间::类`）
    pub class: String,
    /// 构造函数的参数（调用处传的具体值；对话框按参数建不同的控件，如确认框的种类）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<i32>,
    pub groups: Vec<Group>,
    /// 换图（不是新控件）：调名字加载函数而之后不分配控件，把 7 个图片名交给已建的控件（BB05 MapSelect 的事件图）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub swaps: Vec<Vec<String>>,
    /// 不经描述符、这个类的代码里直接用名字加载的资源（文本窗样张、回想的文章框、好感度图标、地图底图……）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<Resource>,
    /// 这个类的代码按下标读的结构数组
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<StructTable>,
}

/// 找到的位置（只供核对）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DialogFound {
    pub class: String,
    pub function: String,
    /// 组表（`地址:组数`）或直接用到的描述符数组
    pub tables: Vec<String>,
}

/// RTTI 名 `B@A@NS` → `NS::A::B`。
pub fn class_path(rtti: &str) -> String {
    rtti.split('@').rev().collect::<Vec<_>>().join("::")
}

/// 一段直线代码里的线性式：常数 + Σ 系数 × 原子（原子是这段开头时的寄存器值、栈上的变量 `[ebp+d]` / `[esp+d]`）；
/// 碰到别的东西就是 None。
#[derive(Clone, Default, PartialEq, Eq, Debug)]
struct Lin {
    k: i64,
    terms: BTreeMap<Atom, i64>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Atom {
    Reg(Register),
    Slot(Register, i32),
}

impl Lin {
    fn atom(a: Atom) -> Lin {
        Lin { k: 0, terms: [(a, 1)].into() }
    }
    fn add(mut self, o: &Lin) -> Lin {
        self.k += o.k;
        for (a, c) in &o.terms {
            *self.terms.entry(*a).or_default() += c;
        }
        self.terms.retain(|_, c| *c != 0);
        self
    }
    fn mul(mut self, m: i64) -> Lin {
        self.k *= m;
        for c in self.terms.values_mut() {
            *c *= m;
        }
        self.terms.retain(|_, c| *c != 0);
        self
    }
    /// `数组 + 下标 × 大小`：两个原子，一个系数 1、一个系数 > 1；返回（大小, 数组原子, 下标原子）。
    fn indexed(&self) -> Option<(u32, Atom, Atom)> {
        if self.k != 0 || self.terms.len() != 2 {
            return None;
        }
        let v: Vec<(&Atom, &i64)> = self.terms.iter().collect();
        match (v[0], v[1]) {
            ((a, 1), (x, &n)) | ((x, &n), (a, 1)) if n > 1 && n < 0x1000 => Some((n as u32, *a, *x)),
            _ => None,
        }
    }
}

/// 文件里的描述符组：(调用处, 种类, 描述符数组) → (种类, 下标集合, 创建函数)
type TableGroups<'a> = BTreeMap<(u32, u32, u32), (Option<u32>, BTreeSet<u32>, Creator, &'a Call)>;
/// 运行时拼出的描述符：调用处 → (种类, 创建函数, 各次调用和描述符地址)
type BuiltGroups<'a> = BTreeMap<u32, (Option<u32>, Creator, Vec<(&'a Call, V)>)>;

/// 一个跳转表分支：从 `at` 起到第一条直接 call，压栈的值里有 `数组 + 下标 × 大小` 的那个；
/// 返回（大小, 创建函数, 是不是用的函数参数 `[ebp+18h] + [ebp+14h] × 大小`——独立的控件工厂）。
fn factory_case(img: &Image, at: u32) -> Option<(u32, u32, bool, Option<String>)> {
    let start = img.index(at)?;
    let mut regs: HashMap<Register, Option<Lin>> = HashMap::new();
    let mut pushed: Option<(u32, Atom, Atom)> = None;
    // 分支里就地 new 出来的控件（HTP 工厂 472920 的种类 4：new RadioButton 再调初始化）：写进去的控件类虚表
    let mut inline: Option<String> = None;
    let mut k = start;
    for _ in 0..128 {
        let i = img.ins.get(k)?;
        k += 1;
        let get = |regs: &HashMap<Register, Option<Lin>>, r: Register| -> Option<Lin> {
            let r = r.full_register32();
            match regs.get(&r) {
                Some(v) => v.clone(),
                None => Some(Lin::atom(Atom::Reg(r))),
            }
        };
        let src = |regs: &HashMap<Register, Option<Lin>>, n: u32| -> Option<Lin> {
            match i.op_kind(n) {
                OpKind::Register => get(regs, i.op_register(n)),
                OpKind::Memory if matches!(i.memory_base(), Register::EBP | Register::ESP) && i.memory_index() == Register::None => {
                    Some(Lin::atom(Atom::Slot(i.memory_base(), i.memory_displacement32() as i32)))
                }
                OpKind::Immediate8to32 | OpKind::Immediate32 | OpKind::Immediate8 => Some(Lin { k: i64::from(i.immediate32() as i32), ..Lin::default() }),
                _ => None,
            }
        };
        match i.flow_control() {
            FlowControl::Call if i.op0_kind() == OpKind::NearBranch32 => {
                // 前面没压“数组 + 下标 × 大小”的调用（分配、构造）跳过；它写的寄存器作废
                let Some((size, arr, idx)) = pushed else {
                    for r in [Register::EAX, Register::ECX, Register::EDX] {
                        regs.insert(r, None);
                    }
                    continue;
                };
                let args = arr == Atom::Slot(Register::EBP, 0x18) && idx == Atom::Slot(Register::EBP, 0x14);
                return Some((size, i.near_branch32(), args, inline));
            }
            FlowControl::Next => {}
            // 分支里的判空：顺着往下看；往前的短跳照跳过去
            FlowControl::ConditionalBranch => continue,
            FlowControl::UnconditionalBranch if i.op0_kind() == OpKind::NearBranch32 && i.near_branch32() > i.ip32() && i.near_branch32() - i.ip32() < 0x80 => {
                k = img.index(i.near_branch32())?;
                continue;
            }
            _ => return None,
        }
        if i.mnemonic() == Mnemonic::Mov
            && i.op0_kind() == OpKind::Memory
            && i.op1_kind() == OpKind::Immediate32
            && i.memory_displacement32() == 0
            && let Some(c) = img.vtable_class(i.immediate32())
            && img.vtable_bases(i.immediate32()).iter().any(|b| b == "Control@GuiControl" || b == "GUIBase@GuiControl")
        {
            inline = Some(c.trim_end_matches("@GuiControl").to_owned());
        }
        let r0 = if i.op_count() > 0 && i.op0_kind() == OpKind::Register { Some(i.op0_register().full_register32()) } else { None };
        match (i.mnemonic(), r0) {
            (Mnemonic::Mov, Some(r)) => {
                let v = src(&regs, 1);
                regs.insert(r, v);
            }
            (Mnemonic::Lea, Some(r)) => {
                let mut l = Some(Lin { k: i64::from(i.memory_displacement32() as i32), ..Lin::default() });
                if i.memory_base() != Register::None {
                    l = l.and_then(|l| get(&regs, i.memory_base()).map(|b| l.add(&b)));
                }
                if i.memory_index() != Register::None {
                    l = l.and_then(|l| get(&regs, i.memory_index()).map(|x| l.add(&x.mul(i64::from(i.memory_index_scale())))));
                }
                regs.insert(r, l);
            }
            (Mnemonic::Add, Some(r)) => {
                let v = get(&regs, r).zip(src(&regs, 1)).map(|(a, b)| a.add(&b));
                regs.insert(r, v);
            }
            (Mnemonic::Sub, Some(r)) => {
                let v = get(&regs, r).zip(src(&regs, 1)).map(|(a, b)| a.add(&b.mul(-1)));
                regs.insert(r, v);
            }
            (Mnemonic::Imul, Some(r)) if i.op_count() == 3 => {
                let v = src(&regs, 1).map(|a| a.mul(i64::from(i.immediate32() as i32)));
                regs.insert(r, v);
            }
            (Mnemonic::Imul, Some(r)) if i.op_count() == 2 => {
                let v = match (get(&regs, r), src(&regs, 1)) {
                    (Some(a), Some(b)) if b.terms.is_empty() => Some(a.mul(b.k)),
                    (Some(a), Some(b)) if a.terms.is_empty() => Some(b.mul(a.k)),
                    _ => None,
                };
                regs.insert(r, v);
            }
            (Mnemonic::Shl, Some(r)) if i.op1_kind() == OpKind::Immediate8 => {
                let v = get(&regs, r).map(|a| a.mul(1 << i.immediate8()));
                regs.insert(r, v);
            }
            (Mnemonic::Push, _) => {
                if let Some(p) = src(&regs, 0).and_then(|l| l.indexed()) {
                    pushed = Some(p);
                }
            }
            (_, Some(r)) => {
                regs.insert(r, None);
            }
            _ => {}
        }
    }
    None
}

/// 创建函数建的控件类：它和它直接调用的函数写的虚表里，基类含 `Control@GuiControl` 的类中最派生的那个
/// （其余的都是它的基类；RTTI 的类层次）。
fn creator_class(img: &Image, f: u32) -> Result<String> {
    let mut written: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let f = thunk(img, f);
    let mut todo = vec![f];
    if let Some(r) = img.function_at(f) {
        for k in r {
            let i = &img.ins[k];
            if i.flow_control() == FlowControl::Call && i.op0_kind() == OpKind::NearBranch32 {
                todo.push(thunk(img, i.near_branch32()));
            }
        }
    }
    for g in todo {
        let Some(r) = img.function_at(g) else { continue };
        for k in r {
            let i = &img.ins[k];
            if i.mnemonic() == Mnemonic::Mov
                && i.op0_kind() == OpKind::Memory
                && i.op1_kind() == OpKind::Immediate32
                && let Some(n) = img.vtable_class(i.immediate32())
            {
                let bases = img.vtable_bases(i.immediate32());
                if bases.iter().any(|b| b == "Control@GuiControl" || b == "GUIBase@GuiControl") {
                    written.insert(n.to_owned(), bases);
                }
            }
        }
    }
    let found: Vec<&String> = written.iter().filter(|(_, b)| written.keys().all(|o| b.contains(o))).map(|(n, _)| n).collect();
    // 组合控件（HTP 的 SliderPanel 里再建 SliderBar、SliderThumb）：互不为基类的几个里，创建函数自己最先写虚表的那个是外层
    let outer = || -> Option<String> {
        let r = img.function_at(f)?;
        let leaves: Vec<&String> =
            written.iter().filter(|(n, _)| !written.values().any(|b| b.contains(n) && !b.is_empty() && b[0] != **n)).map(|(n, _)| n).collect();
        img.ins[r].iter().find_map(|i| {
            let n = (i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Memory && i.op1_kind() == OpKind::Immediate32)
                .then(|| img.vtable_class(i.immediate32()))
                .flatten()?;
            leaves.iter().any(|l| l.as_str() == n).then(|| n.to_owned())
        })
    };
    let one = match found.as_slice() {
        [one] => Some((*one).clone()),
        [] => outer(),
        _ => None,
    };
    match one {
        Some(one) if one.ends_with("@GuiControl") => Ok(one.trim_end_matches("@GuiControl").to_owned()),
        _ => {
            let classes = written.keys().map(String::as_str).collect::<Vec<_>>().join(", ");
            bail!("{}", trf!("无法确定创建函数 {:08X} 构造的控件类（{classes}）", "cannot tell which control class creator {:08X} builds ({classes})", f));
        }
    }
}

/// 全部控件工厂：跳转表的每个分支都是“数组 + 下标 × 大小 → 创建函数”的函数。
#[cfg(test)]
pub fn factories(img: &Image) -> Result<Vec<Factory>> {
    let analysis = super::Analysis::new(img);
    factories_with(img, &analysis)
}

/// 同 [`factories`]，复用已预计算的 [`super::Analysis`] 并记忆化 `ret_bytes` 与 `creator_class`。
pub fn factories_with(img: &Image, analysis: &super::Analysis) -> Result<Vec<Factory>> {
    // 动态配置代际（没有 `MesWin::CMesWin::config_type1`）的 CheckBox 描述符带选中态位置
    let runtime_config = img.class_vtables(super::kinds::GENERATION_CLASS).is_empty();
    let mut creator_cache: HashMap<u32, std::result::Result<String, String>> = HashMap::new();
    let mut ret_cache: HashMap<u32, Option<u32>> = HashMap::new();
    let mut creator_class_memo = |f: u32| -> Result<String> {
        let resolved = analysis.thunk_of(img, f);
        let res = creator_cache.entry(resolved).or_insert_with(|| creator_class(img, resolved).map_err(|e| format!("{e:#}")));
        res.clone().map_err(anyhow::Error::msg)
    };
    let mut ret_bytes_memo = |f: u32| -> Option<u32> { *ret_cache.entry(f).or_insert_with(|| ret_bytes(img, f)) };
    let mut out: Vec<Factory> = Vec::new();
    for (k, i) in img.ins.iter().enumerate() {
        if i.flow_control() != FlowControl::IndirectBranch || i.op0_kind() != OpKind::Memory || i.memory_index_scale() != 4 || i.memory_base() != Register::None
        {
            continue;
        }
        let r = i.memory_index().full_register32();
        let Some(n) = (k.saturating_sub(4)..k).rev().find_map(|j| {
            let c = &img.ins[j];
            (c.mnemonic() == Mnemonic::Cmp
                && matches!(c.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32)
                && (c.op0_kind() == OpKind::Register && c.op0_register().full_register32() == r || c.op0_kind() == OpKind::Memory))
                .then(|| c.immediate32())
        }) else {
            continue;
        };
        if n > 64 {
            continue;
        }
        let t = i.memory_displacement32();
        let mut cases = Vec::new();
        for x in 0..=n {
            match img.u32(t + 4 * x).and_then(|a| factory_case(img, a)) {
                Some(c) => cases.push(c),
                None => break,
            }
        }
        if cases.len() != n as usize + 1 {
            continue;
        }
        let Some(f) = img.function(i.ip32()) else { continue };
        let at = img.ins[f.start].ip32();
        // 分支用的是函数参数 → 独立的控件工厂；用的是局部变量 → 对话框构造函数里内联的分派，
        // 它的每个分支都调控件的创建函数才算（别的 switch 不是）。
        let inline = !cases.iter().all(|c| c.2);
        if inline && !cases.iter().all(|c| creator_class_memo(c.1).is_ok_and(|x| Layout::of(&x, Some(c.0), runtime_config).is_some())) {
            continue;
        }
        let mut kinds = Vec::new();
        for (x, (size, creator, _, here)) in cases.into_iter().enumerate() {
            let by_creator = creator_class_memo(creator);
            let callable = by_creator.is_ok();
            let class = match (by_creator, here) {
                (Ok(c), _) => c,
                (Err(_), Some(c)) => c,
                (Err(e), None) => return Err(e).with_context(|| trf!("控件工厂 {:08X} 的种类 {}", "control factory {:08X} kind {}", at, x)),
            };
            let layout = Layout::of(&class, Some(size), runtime_config).with_context(|| {
                trf!("控件工厂 {:08X} 的种类 {}：未知控件类或步长 {}", "control factory {:08X} kind {}: unknown control class or stride {}", at, x, class)
            })?;
            if layout.size() != size {
                bail!(
                    "{}",
                    trf!(
                        "控件工厂 {:08X} 的种类 {}（{}）步长 {:#X}，与描述符大小 {:#X} 不符",
                        "control factory {:08X} kind {} ({}) has stride {:#X}, descriptor size is {:#X}",
                        at,
                        x,
                        class,
                        size,
                        layout.size()
                    )
                );
            }
            kinds.push(Creator { at: creator, class, layout, callable, nested: Vec::new() });
        }
        // 组合控件的子控件组用同一个工厂
        let plain = kinds.clone();
        for k in &mut kinds {
            if k.layout == Layout::RadioPanel {
                k.nested = plain.clone();
            }
        }
        out.push(Factory { at, inline, kinds });
    }
    // 不经工厂、直接调用的创建函数（HTP 那样没有工厂的构建，或工厂之外另有调用）：`ret 0Ch`（输出、父、描述符三个参数）、
    // 建的是认得的控件类、描述符格式已知的函数（经增量链接转跳调用的也算，转跳地址照调用处记）。
    let known: BTreeSet<u32> = out.iter().flat_map(|f| f.kinds.iter().map(|c| analysis.thunk_of(img, c.at))).collect();
    let mut direct: BTreeMap<u32, Creator> = BTreeMap::new();
    for (&t, callers) in &analysis.direct_callers_of {
        if known.contains(&t) || callers.iter().all(|c| known.contains(c)) {
            continue;
        }
        let resolved = analysis.thunk_of(img, t);
        if ret_bytes_memo(resolved) != Some(12) {
            continue;
        }
        if let Ok(class) = creator_class_memo(resolved)
            && let Some(layout) = Layout::of(&class, None, runtime_config)
            && reads_descriptor(img, resolved)
        {
            direct.insert(t, Creator { at: t, class, layout, callable: true, nested: Vec::new() });
        }
    }
    // 只在别的创建函数里被调的（控件自己的构造之类）不算；基于预建反向调用图 O(|direct|) 过滤。
    let creators: HashSet<u32> = known.iter().copied().chain(direct.keys().map(|&t| analysis.thunk_of(img, t))).collect();
    direct.retain(|&t, _| analysis.direct_callers_of.get(&t).is_some_and(|cs| cs.iter().any(|c| !creators.contains(c))));
    if !direct.is_empty() {
        out.push(Factory { at: 0, inline: true, kinds: direct.into_values().collect() });
    }
    Ok(out)
}

/// 函数的 `ret N` 的 N（几处不一样就是 None）。
fn ret_bytes(img: &Image, f: u32) -> Option<u32> {
    let r = img.function_at(f)?;
    let mut n = None;
    for k in r {
        let i = &img.ins[k];
        if i.flow_control() == FlowControl::Return {
            let v = if i.op_count() > 0 { u32::from(i.immediate16()) } else { 0 };
            if n.is_some_and(|m| m != v) {
                return None;
            }
            n = Some(v);
        }
    }
    n
}

/// 函数把第三个栈参数（`[ebp+10h]`，或无栈帧时入口的 `[esp+0Ch]`）当指针用：取它的 +4（7 个图片名）。
fn reads_descriptor(img: &Image, f: u32) -> bool {
    let Some(r) = img.function_at(f) else { return false };
    img.ins[r].iter().any(|i| {
        (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory)
            && i.memory_index() == Register::None
            && ((i.memory_base() == Register::EBP && i.memory_displacement32() == 0x10)
                || (i.memory_base() == Register::ESP && matches!(i.memory_displacement32(), 0x0C..=0x20)))
    })
}

/// 位置指针指向的东西。
enum Pos {
    None,
    At([i32; 2]),
    Runtime,
}

/// 描述符从哪里读：文件里的地址，或运行时在栈 / 堆上拼出来的（执行到那次调用时的内存，描述符的地址）。
#[derive(Clone, Copy)]
pub enum Src<'a> {
    File(u32, &'a Call),
    Built(&'a Call, V),
}

impl Src<'_> {
    fn at(&self) -> u32 {
        match self {
            Src::File(a, _) => *a,
            Src::Built(..) => 0,
        }
    }
    fn value(&self, img: &Image, o: u32) -> Result<V> {
        match self {
            Src::File(a, _) => img.u32(a + o).map(V::K).with_context(|| trf!("{:08X} 不在文件里", "{:08X} is not in the file", a + o)),
            Src::Built(c, p) => Ok(c.deref(*p, o as i32)),
        }
    }
    fn dword(&self, img: &Image, o: u32) -> Result<u32> {
        match self.value(img, o)? {
            V::K(x) => Ok(x),
            _ => bail!("{}", trf!("运行时拼出的描述符 +{:X} 的值无法求值", "value at +{:X} of a descriptor built at run time is unknown", o)),
        }
    }
    /// 位置指针指向的 POINT：文件里的，或运行时拼出的（栈 / 堆上）。
    fn point(&self, img: &Image, o: u32) -> Result<Pos> {
        let at = self.at();
        match self.value(img, o)? {
            V::K(0) => Ok(Pos::None),
            V::K(p) => {
                // 这条路上写过的全局 POINT（HTP 的名字登记框在构造时才写位置）
                let c = match self {
                    Src::File(_, c) | Src::Built(c, _) => c,
                };
                if let (V::K(x), V::K(y)) = (c.deref(V::K(p), 0), c.deref(V::K(p), 4)) {
                    return Ok(Pos::At([x as i32, y as i32]));
                }
                // 可写节里没有初值的 POINT，执行到这里也没写成具体值：运行时算的
                if !img.is_data(p) && img.writable(p) {
                    return Ok(Pos::Runtime);
                }
                if !img.is_data(p) {
                    bail!(
                        "{}",
                        trf!(
                            "描述符 {:08X}+{:X} 的位置指针 {:08X} 不在数据节",
                            "position pointer {:08X} at descriptor {:08X}+{:X} is not in a data section",
                            p,
                            at,
                            o
                        )
                    );
                }
                Ok(Pos::At([
                    img.i32(p).with_context(|| trf!("无法读取位置 X 坐标 {:08X}", "cannot read position X at {:08X}", p))?,
                    img.i32(p + 4).with_context(|| trf!("无法读取位置 Y 坐标 {:08X}", "cannot read position Y at {:08X}", p + 4))?,
                ]))
            }
            p => match self {
                Src::Built(c, _) => match (c.deref(p, 0), c.deref(p, 4)) {
                    (V::K(x), V::K(y)) => Ok(Pos::At([x as i32, y as i32])),
                    _ => bail!("{}", tr!("运行时拼出的位置无法求值", "position built at run time is unknown")),
                },
                Src::File(..) => {
                    bail!("{}", trf!("描述符 {:08X}+{:X} 的位置指针不是静态常量", "descriptor {:08X}+{:X} position pointer is not a static constant", at, o))
                }
            },
        }
    }
}

/// 读描述符。
pub fn control(img: &Image, c: &Creator, src: Src) -> Result<Control> {
    let at = src.at();
    let d = |o: u32| src.dword(img, o).map(|v| v as i32);
    let names = |o: u32, step: u32| -> Result<Vec<String>> {
        (0..7)
            .map(|s| {
                let p = src.dword(img, o + s * step)?;
                if p == 0 { Ok(String::new()) } else { name(img, p, at) }
            })
            .collect()
    };
    let runtime = std::cell::Cell::new(false);
    let point = |o: u32| -> Result<Option<[i32; 2]>> {
        Ok(match src.point(img, o)? {
            Pos::None => None,
            Pos::At(p) => Some(p),
            Pos::Runtime => {
                runtime.set(true);
                None
            }
        })
    };
    let mut out = Control {
        control: c.class.clone(),
        event: d(0)?,
        images: Vec::new(),
        images2: Vec::new(),
        pos: None,
        pos_runtime: false,
        pos2: None,
        extra: None,
        children: Vec::new(),
        key_mode: None,
        keys: Vec::new(),
        thumb: None,
        bar: None,
        values: None,
        hit: None,
        hits: Vec::new(),
        child: None,
        hotkeys: None,
        orientation: None,
        reverse: None,
        rect: None,
        travel: None,
    };
    match c.layout {
        Layout::Static => {
            out.images = names(4, 4)?;
            out.pos = point(0x20)?;
        }
        Layout::StaticEx => {
            out.images = names(4, 4)?;
            out.pos = point(0x20)?;
            out.extra = Some(d(0x24)?);
        }
        Layout::RadioPanel => {
            out.pos = point(0x0C)?;
            let (n, table) = (d(4)? as u32, d(8)? as u32);
            for g in 0..n {
                let at = table + 12 * g;
                let (kind, cnt, arr) = (
                    img.u32(at).with_context(|| trf!("无法读取子控件组种类 {:08X}", "cannot read child group kind at {:08X}", at))?,
                    img.u32(at + 4).with_context(|| trf!("无法读取子控件组数量 {:08X}", "cannot read child group count at {:08X}", at + 4))?,
                    img.u32(at + 8).with_context(|| trf!("无法读取子控件组数组指针 {:08X}", "cannot read child group array pointer at {:08X}", at + 8))?,
                );
                let cr = c.nested.get(kind as usize).with_context(|| {
                    trf!("RadioPanel {:08X} 的子控件组 {} 种类 {} 不在工厂里", "RadioPanel {:08X} child group {} kind {} not in the factory", table, g, kind)
                })?;
                let items = (0..cnt).map(|x| control(img, cr, Src::File(arr + x * cr.layout.size(), call_of(&src)))).collect::<Result<Vec<_>>>()?;
                out.children.push(Group { kind: Some(kind), built: false, by_refs: false, items });
            }
            let keys = d(0x10)? as u32;
            if keys != 0 {
                let (mode, cnt, pairs) = (
                    img.i32(keys).with_context(|| trf!("无法读取按键表模式 {:08X}", "cannot read key table mode at {:08X}", keys))?,
                    img.u32(keys + 4).with_context(|| trf!("无法读取按键表数量 {:08X}", "cannot read key table count at {:08X}", keys + 4))?,
                    img.u32(keys + 8).with_context(|| trf!("无法读取按键表指针 {:08X}", "cannot read key table pointer at {:08X}", keys + 8))?,
                );
                out.key_mode = Some(mode);
                out.keys = (0..cnt)
                    .map(|x| {
                        Ok([
                            img.i32(pairs + 8 * x).with_context(|| trf!("无法读取按键项 {:08X}", "cannot read key pair at {:08X}", pairs + 8 * x))?,
                            img.i32(pairs + 8 * x + 4).with_context(|| trf!("无法读取按键项 {:08X}", "cannot read key pair at {:08X}", pairs + 8 * x + 4))?,
                        ])
                    })
                    .collect::<Result<_>>()?;
            }
        }
        Layout::SliderPanel => {
            let part = |o: u32, layout: Layout, class: &str| -> Result<Option<Box<Control>>> {
                let p = d(o)? as u32;
                if p == 0 {
                    return Ok(None);
                }
                let cr = Creator { at: 0, class: class.into(), layout, callable: false, nested: Vec::new() };
                Ok(Some(Box::new(control(img, &cr, Src::File(p, call_of(&src)))?)))
            };
            out.thumb = part(4, Layout::Button, "SliderThumb")?;
            out.bar = part(8, Layout::Static, "SliderBar")?;
            out.pos = point(0x0C)?;
            out.values = Some([d(0x10)?, d(0x14)?]);
            out.rect = Some([d(0x18)?, d(0x1C)?, d(0x20)?, d(0x24)?]);
            out.travel = Some([d(0x28)?, d(0x2C)?, d(0x30)?, d(0x34)?]);
        }
        Layout::Button | Layout::Hotkey => {
            out.images = names(4, 4)?;
            out.pos = point(0x20)?;
            out.hit = Some(d(0x24)?);
            if c.layout == Layout::Button {
                out.child = Some(d(0x28)?);
            } else {
                out.hotkeys = Some(hotkeys(img, d(0x28)? as u32, at)?);
            }
        }
        Layout::CheckBox => {
            out.images = names(4, 4)?;
            out.images2 = names(0x20, 4)?;
            out.pos = point(0x3C)?;
            out.hit = Some(d(0x40)?);
            out.child = Some(d(0x44)?);
        }
        Layout::CheckBoxMoved => {
            out.images = names(4, 4)?;
            out.pos = point(0x20)?;
            out.images2 = names(0x24, 4)?;
            out.pos2 = point(0x40)?;
            out.hit = Some(d(0x44)?);
            out.child = Some(d(0x48)?);
        }
        Layout::MultiCheck => {
            out.images = names(4, 8)?;
            out.hits = (0..7).map(|s| d(8 + s * 8)).collect::<Result<_>>()?;
            out.pos = point(0x3C)?;
            out.child = Some(d(0x40)?);
        }
        Layout::Slider => {
            out.images = names(4, 4)?;
            out.images2 = names(0x20, 4)?;
            out.pos = point(0x3C)?;
            out.hit = Some(d(0x40)?);
            out.orientation = Some(d(0x44)?);
            out.reverse = Some(d(0x48)?);
            out.rect = Some([d(0x4C)?, d(0x50)?, d(0x54)?, d(0x58)?]);
            out.travel = Some([d(0x5C)?, d(0x60)?, d(0x64)?, d(0x68)?]);
        }
    }
    out.pos_runtime = runtime.get();
    Ok(out)
}

/// 快捷键表：0 结尾的 int 数组（空指针 = 没有）。
fn hotkeys(img: &Image, p: u32, at: u32) -> Result<Vec<i32>> {
    if p == 0 {
        return Ok(Vec::new());
    }
    let mut v = Vec::new();
    for n in 0..64 {
        let x = img
            .i32(p + 4 * n)
            .with_context(|| trf!("描述符 {:08X} 的快捷键表 {:08X} 不在文件里", "hotkey list {:08X} of descriptor {:08X} is not in the file", p, at))?;
        if x == 0 {
            return Ok(v);
        }
        v.push(x);
    }
    bail!("{}", trf!("描述符 {:08X} 的快捷键表 {:08X} 没有结尾", "hotkey list {:08X} of descriptor {:08X} has no terminator", p, at))
}

/// 描述符里指向的名字：数据节里的 CP932 字符串（空字符串照写，空指针在外面处理）。
fn name(img: &Image, p: u32, at: u32) -> Result<String> {
    let b = img.c_string(p).with_context(|| {
        trf!("描述符 {:08X} 里的 {:08X} 不指向数据节里的字符串", "{:08X} in descriptor {:08X} does not point to a string in a data section", p, at)
    })?;
    if text::undecodable(b, Codepage::Cp932) != 0 {
        bail!("{}", trf!("描述符 {:08X} 里的 {:08X} 不是 CP932", "{:08X} in descriptor {:08X} is not CP932", p, at));
    }
    Ok(text::decode(b, Codepage::Cp932))
}

/// 调用控件工厂或创建函数的函数：执行它们，得到每个对话框的控件。
pub struct Collected {
    pub dialogs: Vec<Dialog>,
    /// GUI 以外的类（标题、启动、各场景）的代码里直接用名字的资源
    pub scenes: Vec<Scene>,
    pub found: Vec<DialogFound>,
    /// 有描述符算不出的调用的对话框
    pub unresolved: Vec<Unresolved>,
    /// 调试用：算不出的调用（函数, 调用处, 参数）
    pub calls: Vec<(u32, u32, String)>,
}

/// 对话框里描述符取决于运行时的值、代码里定不出的控件创建（不猜，列出来）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Unresolved {
    pub class: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<i32>,
    /// 有几处调用（创建函数 / 工厂）的描述符算不出
    pub sites: usize,
    pub reason: String,
}

/// 调用 `f` 的地方传的参数：每个位置所有调用都传具体的数就列出各种组合，否则那个位置是未知。
/// 没有直接调用（只经虚表调用）就是一种全未知的组合。
fn caller_args(analysis: &super::Analysis, exec: &Exec, f: u32, n: u32, memo: &mut HashMap<(u32, u32, u32), Vec<Vec<V>>>) -> Result<Vec<Vec<V>>> {
    caller_args_at(analysis, exec, f, n, 0, memo)
}

/// 调用者自己也带参数、而传给 f 的值是未知的，就再往上找调用者的调用者（最多 3 层）。
fn caller_args_at(
    analysis: &super::Analysis, exec: &Exec, f: u32, n: u32, depth: u32, memo: &mut HashMap<(u32, u32, u32), Vec<Vec<V>>>,
) -> Result<Vec<Vec<V>>> {
    if let Some(cached) = memo.get(&(f, n, depth)) {
        return Ok(cached.clone());
    }
    // 直接调用 f 或经增量链接转跳调用 f 的地方（查预建转跳与反向调用图，不再全扫指令）
    let mut entries: BTreeSet<u32> = BTreeSet::new();
    entries.insert(f);
    if let Some(ts) = analysis.thunks_to.get(&f) {
        entries.extend(ts.iter().copied());
    }
    let mut callers: BTreeSet<u32> = BTreeSet::new();
    for &e in &entries {
        if let Some(cs) = analysis.direct_callers_of.get(&e) {
            callers.extend(cs.iter().copied().filter(|&c| c != 0));
        }
    }
    callers.remove(&f);
    let watch: HashMap<u32, usize> = entries.iter().map(|&e| (e, n as usize)).collect();
    let mut tuples: BTreeSet<Vec<V>> = BTreeSet::new();
    for c in callers {
        let cn = exec.arg_count(c).unwrap_or(0);
        let variants = if cn > 0 && depth < 3 { caller_args_at(analysis, exec, c, cn, depth + 1, memo)? } else { vec![Vec::new()] };
        for v in variants {
            let run = exec.run_args(c, &watch, &v).with_context(|| trf!("执行调用者 {:08X}", "running caller {:08X}", c))?;
            tuples.extend(run.calls.into_iter().filter(|x| entries.contains(&x.target)).map(|x| x.args));
        }
    }
    let result = if tuples.is_empty() {
        vec![vec![V::U; n as usize]]
    } else {
        let constant: Vec<bool> = (0..n as usize).map(|p| tuples.iter().all(|t| matches!(t[p], V::K(_)))).collect();
        let out: BTreeSet<Vec<V>> = tuples.into_iter().map(|t| t.into_iter().zip(&constant).map(|(v, &c)| if c { v } else { V::U }).collect()).collect();
        out.into_iter().collect()
    };
    memo.insert((f, n, depth), result.clone());
    Ok(result)
}

#[cfg(test)]
pub fn collect(img: &Image, facs: &[Factory]) -> Result<Collected> {
    let analysis = super::Analysis::new(img);
    collect_with(img, facs, &analysis)
}

pub fn collect_with(img: &Image, facs: &[Factory], analysis: &super::Analysis) -> Result<Collected> {
    let exec = Exec::new_with(img, analysis);
    let mut watch: HashMap<u32, usize> = HashMap::new();
    let mut creators: HashMap<u32, Creator> = HashMap::new();
    for f in facs {
        if !f.inline {
            watch.insert(f.at, 5);
        }
        for c in &f.kinds {
            if c.callable {
                creators.insert(c.at, c.clone());
            }
        }
    }
    for &c in creators.keys() {
        watch.entry(c).or_insert(3);
    }
    // 名字加载函数：不经创建函数就地建的控件（如 FixRadioButtons `0x4C4260`、设置第 3 页 `0x4E8590`）也调它
    let runtime_config = img.class_vtables(super::kinds::GENERATION_CLASS).is_empty();
    let loader = name_loader(img, &creators.keys().copied().collect::<Vec<_>>());
    let allocs = &analysis.allocators;
    if let Some(l) = loader {
        watch.entry(l).or_insert(2);
    }
    let fac_of: HashMap<u32, &Factory> = facs.iter().filter(|f| !f.inline).map(|f| (f.at, f)).collect();
    let creator_resolved: HashSet<u32> = creators.keys().map(|&c| analysis.thunk_of(img, c)).collect();
    // 直接调用它们的函数（工厂与创建函数自己除外；查预建反向调用图）
    let mut users: BTreeSet<u32> = BTreeSet::new();
    for &target in watch.keys() {
        if let Some(cs) = analysis.direct_callers_of.get(&target) {
            for &f in cs {
                if f != 0 && !fac_of.contains_key(&f) && !creator_resolved.contains(&f) {
                    users.insert(f);
                }
            }
        }
    }
    // 被引用的全部数据地址：代码里的操作数和数据节里存的指针（表的引用边界用）
    let refs = &analysis.data_refs;
    let targets = &analysis.targets;
    let mut caller_memo: HashMap<(u32, u32, u32), Vec<Vec<V>>> = HashMap::new();
    let mut out = Collected { dialogs: Vec::new(), scenes: Vec::new(), found: Vec::new(), unresolved: Vec::new(), calls: Vec::new() };
    for f in users {
        let n = exec.arg_count(f).unwrap_or(0);
        let variants = if n > 0 { caller_args(analysis, &exec, f, n, &mut caller_memo)? } else { vec![Vec::new()] };
        for args in variants {
            let run = exec.run_args(f, &watch, &args).with_context(|| trf!("执行 {:08X}", "running {:08X}", f))?;
            let class = owner(img, f, &run.this_vtables)?;
            // 文件里的描述符：(调用处, 种类, 描述符数组) → (种类, 下标集合, 创建函数)
            let mut groups: TableGroups = BTreeMap::new();
            let mut sites: BTreeSet<u32> = BTreeSet::new();
            // 运行时拼出的描述符：调用处 → (种类, 创建函数, 各次的内容)
            let mut built: BuiltGroups = BTreeMap::new();
            // 换图：(调用处, 7 个图片名的地址)
            let mut swaps: BTreeSet<(u32, u32)> = BTreeSet::new();
            for c in &run.calls {
                // 名字加载函数的调用：之后建了控件才算（别处按名字加载图的不算）
                // 同一控件的第二组名字（CheckBox +20h：上一次加载的名字指针 + 1Ch）不是新控件
                if Some(c.target) == loader
                    && let Some(V::K(p)) = c.args.get(1).copied()
                    && run.calls.iter().any(|o| o.target == c.target && o.at < c.at && c.at - o.at < 0x40 && o.args.get(1) == Some(&V::K(p.wrapping_sub(0x1C))))
                {
                    continue;
                }
                let inline = if Some(c.target) == loader {
                    match inline_class(img, c.at, c.target, allocs).and_then(|cl| Layout::of(&cl, None, runtime_config).map(|l| (cl, l))) {
                        Some((class, layout)) => Some(Creator { at: c.target, class, layout, callable: false, nested: Vec::new() }),
                        // 之后没有分配：不建新控件，是给已有控件换图（BB05 MapSelect 4F6240 把 55E300 交给 4DF730）
                        None if alloc_after(img, c.at, c.target, allocs).is_none() => {
                            match c.args.get(1).copied() {
                                Some(V::K(p)) => {
                                    swaps.insert((c.at, p));
                                }
                                _ => {
                                    sites.insert(c.at);
                                }
                            }
                            continue;
                        }
                        None => continue,
                    }
                } else {
                    None
                };
                match resolve(c, &fac_of, &creators, inline.as_ref()) {
                    Some(Desc::Table { kind, arr, idx, creator }) => {
                        groups.entry((c.at, kind.unwrap_or(u32::MAX), arr)).or_insert((kind, BTreeSet::new(), creator, c)).1.insert(idx);
                    }
                    Some(Desc::Built { kind, creator, at }) => built.entry(c.at).or_insert((kind, creator, Vec::new())).2.push((c, at)),
                    Some(Desc::Null) => {}
                    None => {
                        sites.insert(c.at);
                        out.calls.push((f, c.at, format!("{args:?} → {:?} ecx {:?}", c.args, c.ecx)));
                    }
                }
            }
            // 同一处调用有算出来的（完整的组），未知的那条路不算
            sites.retain(|s| !groups.keys().any(|k| k.0 == *s) && !built.contains_key(s));
            let consts: Vec<i32> = args.iter().filter_map(|a| a.k()).map(|v| v as i32).collect();
            // 下标取运行时的值、代码没有界限的：按表的引用边界列全
            let mut by_refs: Vec<(u32, Group)> = Vec::new();
            if !sites.is_empty() {
                let site_calls: Vec<&Call> = run.calls.iter().filter(|c| sites.contains(&c.at)).collect();
                by_refs = tables_by_refs(img, refs, targets, f, &site_calls, &fac_of, &creators)
                    .with_context(|| trf!("{:08X}（{}）按引用边界列表", "{:08X} ({}): listing tables by reference boundary", f, class))?;
                if !by_refs.is_empty() {
                    sites.clear();
                }
            }
            if !sites.is_empty() {
                out.unresolved.push(Unresolved {
                    class: class.clone(),
                    args: consts.clone(),
                    sites: sites.len(),
                    reason: tr!(
                        "执行到这些调用时描述符（或组表的下标）是未知：取决于运行时的值而代码没有给界限，或执行器没跟住循环计数；不猜",
                        "the descriptor (or group-table index) is unknown at these calls: it depends on a run-time value the code does not bound, or the executor lost the loop counter; not guessed"
                    )
                    .into(),
                });
            }
            if groups.is_empty() && built.is_empty() && by_refs.is_empty() && swaps.is_empty() {
                continue;
            }
            let mut list = Vec::new();
            let mut tables = Vec::new();
            for (t, g) in by_refs {
                tables.push(format!("refs@{t:08X}:{}", g.items.len()));
                list.push(((0, t), g));
            }
            let args_text = args
                .iter()
                .map(|a| match a {
                    V::K(x) => format!("0x{x:X}"),
                    _ => "?".to_owned(),
                })
                .collect::<Vec<_>>()
                .join(", ");
            for ((at, _, arr), (kind, idx, cr, call)) in groups {
                let n = idx.len() as u32;
                if idx.iter().copied().ne(0..n) {
                    let indices = idx.iter().map(u32::to_string).collect::<Vec<_>>().join(", ");
                    bail!(
                        "{}",
                        trf!(
                            "{:08X}：描述符数组 {:08X} 用到的下标不连续（{indices}）",
                            "{:08X}: indices into descriptor array {:08X} are not contiguous ({indices})",
                            f,
                            arr
                        )
                    );
                }
                let items = (0..n).map(|x| control(img, &cr, Src::File(arr + x * cr.layout.size(), call))).collect::<Result<Vec<_>>>().with_context(|| {
                    trf!(
                        "{:08X}（{}，参数 {args_text}）在 {:08X} 使用的描述符数组 {:08X}",
                        "{:08X} ({}, args {args_text}) at {:08X}: descriptor array {:08X}",
                        f,
                        class,
                        at,
                        arr
                    )
                })?;
                let key = group_key(img, kind, n, arr, at);
                tables.push(match key.0 {
                    0 => format!("{:08X}={arr:08X}:{n}", key.1),
                    _ => format!("{arr:08X}:{n}"),
                });
                list.push((key, Group { kind, built: false, by_refs: false, items }));
            }
            for (at, (kind, cr, all)) in built {
                let items = all.iter().map(|&(c, p)| control(img, &cr, Src::Built(c, p))).collect::<Result<Vec<_>>>().with_context(|| {
                    trf!(
                        "{:08X}（{}，参数 {args_text}）在 {:08X} 运行时拼出的描述符",
                        "{:08X} ({}, args {args_text}) descriptor built at run time at {:08X}",
                        f,
                        class,
                        at
                    )
                })?;
                tables.push(format!("built@{at:08X}:{}", items.len()));
                list.push(((1, at), Group { kind, built: true, by_refs: false, items }));
            }
            list.sort_by_key(|(k, _)| *k);
            tables.sort();
            out.found.push(DialogFound { class: class.clone(), function: format!("{f:08X}"), tables });
            let mut swap_list: Vec<Vec<String>> = Vec::new();
            for &(at, p) in &swaps {
                let names = (0..7)
                    .map(|s| {
                        let q = img
                            .u32(p + 4 * s)
                            .with_context(|| trf!("无法读取换图名称指针 {:08X}", "cannot read image swap name pointer at {:08X}", p + 4 * s))?;
                        if q == 0 { Ok(String::new()) } else { name(img, q, at) }
                    })
                    .collect::<Result<Vec<_>>>()
                    .with_context(|| trf!("{:08X} 换图的名字 {:08X}", "{:08X}: image swap names {:08X}", at, p))?;
                if !swap_list.contains(&names) {
                    swap_list.push(names);
                }
            }
            out.dialogs.push(Dialog {
                class,
                args: consts,
                groups: list.into_iter().map(|(_, g)| g).collect(),
                swaps: swap_list,
                resources: Vec::new(),
                tables: Vec::new(),
            });
        }
    }
    // 代码里直接用名字的资源：挂到同类的对话框上；没有描述符的类另起一项
    let (res, tabs) = class_resources_with(img, analysis);
    for d in &mut out.dialogs {
        if let Some(r) = res.get(&d.class) {
            d.resources = r.clone();
        }
        if let Some(t) = tabs.get(&d.class) {
            d.tables = t.clone();
        }
    }
    for (class, r) in res {
        if !class.starts_with("GuiControl::") {
            let tables = tabs.get(&class).cloned().unwrap_or_default();
            out.scenes.push(Scene { class, resources: r, tables });
            continue;
        }
        if !out.dialogs.iter().any(|d| d.class == class) {
            out.found.push(DialogFound { class: class.clone(), function: String::new(), tables: Vec::new() });
            let tables = tabs.get(&class).cloned().unwrap_or_default();
            out.dialogs.push(Dialog { class, args: Vec::new(), groups: Vec::new(), swaps: Vec::new(), resources: r, tables });
        }
    }
    Ok(out)
}

/// 组的次序：组表里 `{种类, 个数, 数组}` 正好是这三个值的那条记录的地址（只能有一条）；
/// 直接创建的（没有组表记录）排在后面，按调用处的地址。
fn group_key(img: &Image, kind: Option<u32>, n: u32, arr: u32, at: u32) -> (u32, u32) {
    if let Some(k) = kind
        && let [one] = img.find_dwords(&[k, n, arr]).as_slice()
    {
        return (0, *one);
    }
    // 内联分派（BB17）没有种类号：组表里 `{个数, 数组}` 唯一的那条
    if kind.is_none()
        && let [one] = img.find_dwords(&[n, arr]).as_slice()
    {
        return (0, one - 4);
    }
    (1, at)
}

/// 一次调用用到的描述符。
enum Desc {
    /// 文件里描述符数组的第 idx 项
    Table { kind: Option<u32>, arr: u32, idx: u32, creator: Creator },
    /// 运行时在栈 / 堆上拼出的（描述符的地址）
    Built { kind: Option<u32>, creator: Creator, at: V },
    /// 描述符是空指针：只在分配失败的路径上（`new` 返回 0 时照样往下走的代码），不是控件
    Null,
}

fn resolve(c: &Call, facs: &HashMap<u32, &Factory>, creators: &HashMap<u32, Creator>, inline: Option<&Creator>) -> Option<Desc> {
    if let Some(cr) = inline {
        // 就地建的：名字加载函数的第二个参数是“描述符 + 4”
        return match *c.args.get(1)? {
            V::K(a) if a > 4 => Some(Desc::Table { kind: None, arr: a - 4, idx: 0, creator: cr.clone() }),
            p if p.place().is_some() => Some(Desc::Built { kind: None, creator: cr.clone(), at: p.add_k(u32::MAX - 3) }),
            _ => None,
        };
    }
    let (kind, idx, arg, creator) = if let Some(f) = facs.get(&c.target) {
        let kind = c.args.get(2)?.k()?;
        let idx = c.args.get(3)?.k()?;
        (Some(kind), idx, 4, f.kinds.get(kind as usize)?.clone())
    } else {
        (None, 0, 2, creators.get(&c.target)?.clone())
    };
    match *c.args.get(arg)? {
        V::K(0) => Some(Desc::Null),
        V::K(arr) => Some(Desc::Table { kind, arr, idx, creator }),
        p if p.place().is_some() => {
            let at = p.add_k(idx * creator.layout.size());
            Some(Desc::Built { kind, creator, at })
        }
        _ => None,
    }
}

/// 函数属于哪个类：写进 `[this]` 的虚表（构造函数；取地址最大的那条，派生类的在基类之后），
/// 没有就看它是哪个类虚表里的方法。
fn owner(img: &Image, f: u32, this_vt: &BTreeSet<(u32, u32)>) -> Result<String> {
    if let Some(&(_, vt)) = this_vt.iter().max() {
        let name = img.vtable_class(vt).with_context(|| trf!("虚表 {:08X} 没有 RTTI 类名", "vtable {:08X} has no RTTI class name", vt))?;
        return Ok(class_path(name));
    }
    bail!("{}", trf!("{:08X} 不是构造函数，定不出它属于哪个对话框", "{:08X} is not a constructor; cannot tell which dialog it belongs to", f))
}

/// 增量链接的转跳（函数起点只有一条 `jmp rel32`）指向的函数；不是转跳就是它自己。
pub fn thunk(img: &Image, f: u32) -> u32 {
    match img.index(f).map(|k| &img.ins[k]) {
        Some(i) if i.mnemonic() == Mnemonic::Jmp && i.op0_kind() == OpKind::NearBranch32 => i.near_branch32(),
        _ => f,
    }
}

/// 下标没有界限的调用：在函数里找“表 + 步长 × 未知”的下标访问（组表步长 12 或它的倍数（一行几组），描述符数组步长 = 创建函数的描述符大小），
/// 表的范围 = 从表头到代码里引用的下一个数据地址（引用边界）；范围里每一项都必须是合法的组 / 描述符，不合就报错。
fn tables_by_refs(
    img: &Image, refs: &BTreeSet<u32>, targets: &std::collections::HashSet<u32>, f: u32, calls: &[&Call], facs: &HashMap<u32, &Factory>,
    creators: &HashMap<u32, Creator>,
) -> Result<Vec<(u32, Group)>> {
    let Some(range) = img.function(f) else { return Ok(Vec::new()) };
    // 函数里的下标访问：(表地址, 步长)
    let mut access: BTreeSet<(u32, u32)> = BTreeSet::new();
    for k in range.clone() {
        for v in super::image::operands(&img.ins[k]) {
            if img.is_data(v)
                && let Some(ix) = super::table::resolve_with(img, targets, &range, k, v, true)
            {
                for (s, _) in &ix.dims {
                    access.insert((ix.base, *s));
                }
            }
        }
    }
    let next_ref = |t: u32, own: u32| refs.range(t + own..).next().copied();
    let mut out = Vec::new();
    let mut done: BTreeSet<u32> = BTreeSet::new();
    // 描述符指针表：描述符参数是从“表 + 下标”读出的指针（BB04 MapSelectDialog 57B7A8：[行×16 + 变量×4 + 表]）。
    // 顺着调用前的压栈找到描述符参数那一条 `push r`，再往前找写 r 的 `mov r,[… + 表]`；其余压的立即数必须和执行器算出的参数一致。
    let pointer_table = |cr: &Creator, c: &Call, arg: usize, done: &mut BTreeSet<u32>, out: &mut Vec<(u32, Group)>| -> Result<()> {
        let Some(k) = desc_load(img, &range, c, arg) else { return Ok(()) };
        let t = img.ins[k].memory_displacement32();
        let Some(ix) = super::table::resolve(img, targets, &range, k, t) else { return Ok(()) };
        if ix.dims.last().map(|d| d.0) != Some(4) || !done.insert(t) {
            return Ok(());
        }
        // 每一维的项数：有界限用界限；最里面那维（步长 4）没界限时，是结构里的一段指针，到这一行结构的末尾
        // （行首 = 同一行步长访问到的、往下不到一行的最小字段）；最外面没界限时按引用边界
        let mut counts: Vec<u32> = Vec::new();
        for (n, &(s, b)) in ix.dims.iter().enumerate() {
            let m = match b {
                Some(b) => b,
                None if s == 4 && n > 0 => {
                    let row = ix.dims[n - 1].0;
                    let head = access.iter().filter(|a| a.1 == row && a.0 <= t && a.0 + row > t).map(|a| a.0).min().unwrap_or(t);
                    (row - (t - head)) / 4
                }
                None if n == 0 => {
                    let end =
                        next_ref(t, 1).with_context(|| trf!("无法确定指针表 {:08X} 的结束边界", "cannot find end boundary of pointer table {:08X}", t))?;
                    (end - t) / s
                }
                None => bail!("{}", trf!("指针表 {:08X} 的中间一维没有界限", "pointer table {:08X}: a middle dimension has no bound", t)),
            };
            counts.push(m);
        }
        let total: u32 = counts.iter().product();
        if total == 0 || total > 4096 {
            bail!("{}", tr!(format!("指针表 {t:08X} 有 {total} 项"), format!("pointer table {t:08X} has {total} {}", vnab_core::log::noun(total, "entries"))));
        }
        let mut items = Vec::new();
        for x in 0..total {
            let (mut rest, mut at) = (x, t);
            for (n, &(s, _)) in ix.dims.iter().enumerate().rev() {
                at += (rest % counts[n]) * s;
                rest /= counts[n];
            }
            let p = img.u32(at).with_context(|| trf!("无法读取指针表 {:08X} 条目 {:08X}", "cannot read pointer table {:08X} entry {:08X}", t, at))?;
            // 空指针：这一格没有控件
            if p != 0 {
                items.push(control(img, cr, Src::File(p, c)).with_context(|| trf!("指针表 {:08X} 的 {:08X}", "pointer table {:08X} entry {:08X}", t, at))?);
            }
        }
        out.push((t, Group { kind: None, built: false, by_refs: true, items }));
        Ok(())
    };
    for c in calls {
        // 工厂调用种类已知、描述符数组未知：描述符来自指针表
        if let Some(fac) = facs.get(&c.target)
            && let Some(V::K(kind)) = c.args.get(2).copied()
            && !matches!(c.args.get(4), Some(V::K(_)))
            && let Some(cr) = fac.kinds.get(kind as usize)
        {
            pointer_table(cr, c, 4, &mut done, &mut out)?;
            continue;
        }
        if let Some(cr) = creators.get(&c.target)
            && !matches!(c.args.get(2), Some(V::K(_)))
        {
            pointer_table(cr, c, 2, &mut done, &mut out)?;
        }
        if let Some(fac) = facs.get(&c.target) {
            // 组表：步长 12（或一行几组，12 的倍数）的访问是某张表的 +0 / +4 / +8 字段；表头 = 往下 8 字节以内被访问的最小字段
            // （任何步长都算：下标先存进局部变量再取的字段看不出步长；BB08 CharaSelectDialog 57BA18 只有 cmp 的 +4 能看出步长 12）。
            // 只看得到一个字段（先算出行指针再 [p-4] / [p] / [p+4] 取，BB11 MapSelectCharacterDialog 56AB7C）：表头在 -8 / -4 / 0 里试，
            // 整张表每条都是合法的组的只能有一个，否则报错。
            let fields: BTreeSet<u32> = access.iter().map(|a| a.0).collect();
            let head = |mut b: u32| {
                while let Some(&o) = fields.range(b.saturating_sub(8)..b).next() {
                    b = o;
                }
                b
            };
            let mut bases: BTreeMap<u32, (u32, bool)> = BTreeMap::new();
            for &(b, row) in access.iter().filter(|a| a.1 % 12 == 0 && a.1 <= 12 * 64) {
                let h = head(b);
                let lone = h == b && fields.range(b + 1..b + 9).next().is_none();
                bases.entry(h).or_insert((row, lone));
            }
            for (&b, &(row, lone)) in &bases {
                if done.contains(&b) {
                    continue;
                }
                let read = |h: u32| -> Result<Vec<(u32, Group)>> {
                    let end = next_ref(h, 9).with_context(|| trf!("无法确定组表 {:08X} 的结束边界", "cannot find end boundary of group table {:08X}", h))?;
                    let n = (end - h) / row * row / 12;
                    // 不满一行的尾巴必须全是 0（对齐 / 零初值空隙）
                    if !(h + n * 12..end).all(|a| img.read(a, 1) == Some(0)) {
                        bail!(
                            "{}",
                            trf!(
                                "组表 {:08X} 的末尾 {:08X}～{:08X} 不满一行也不是 0",
                                "group table {:08X}: tail {:08X}..{:08X} is not a whole row nor zero",
                                h,
                                h + n * 12,
                                end
                            )
                        );
                    }
                    let mut list = Vec::new();
                    for r in 0..n {
                        let at = h + 12 * r;
                        let (kind, cnt, arr) = (
                            img.u32(at).with_context(|| trf!("无法读取组表 {:08X} 种类 {:08X}", "cannot read group table {:08X} kind at {:08X}", h, at))?,
                            img.u32(at + 4)
                                .with_context(|| trf!("无法读取组表 {:08X} 数量 {:08X}", "cannot read group table {:08X} count at {:08X}", h, at + 4))?,
                            img.u32(at + 8).with_context(|| {
                                trf!("无法读取组表 {:08X} 数组指针 {:08X}", "cannot read group table {:08X} array pointer at {:08X}", h, at + 8)
                            })?,
                        );
                        let cr = fac.kinds.get(kind as usize).with_context(|| {
                            trf!("组表 {:08X} 的记录 {} 种类 {} 不在工厂里", "group table {:08X} record {} kind {} not in factory", h, r, kind)
                        })?;
                        if cnt == 0 || cnt > 256 || !img.is_data(arr) {
                            bail!(
                                "{}",
                                trf!("组表 {:08X} 的记录 {} 不是组（{}, {:08X}）", "group table {:08X} record {} is not a group ({}, {:08X})", h, r, cnt, arr)
                            );
                        }
                        let items = (0..cnt).map(|x| control(img, cr, Src::File(arr + x * cr.layout.size(), c))).collect::<Result<Vec<_>>>()?;
                        list.push((at, Group { kind: Some(kind), built: false, by_refs: true, items }));
                    }
                    Ok(list)
                };
                let list = if lone {
                    let ok: Vec<(u32, Vec<(u32, Group)>)> =
                        [b.wrapping_sub(8), b.wrapping_sub(4), b].into_iter().filter_map(|h| read(h).ok().map(|l| (h, l))).collect();
                    // 步长大于 12 的单字段访问也可能是描述符数组（Static 0x24 = 3 × 12）：三个表头都不是组表就不是组表，跳过
                    // （这处调用仍算不出时照样进 unresolved）
                    if ok.is_empty() && row > 12 {
                        continue;
                    }
                    if ok.len() != 1 {
                        bail!(
                            "{}",
                            trf!(
                                "组表 {:08X}（只看到一个字段）：表头试 -8 / -4 / 0 合法的有 {} 个",
                                "group table {:08X} (one field seen): {} of the -8 / -4 / 0 head candidates are valid",
                                b,
                                ok.len()
                            )
                        );
                    }
                    let (h, l) = ok.into_iter().next().with_context(|| trf!("无法定位组表 {:08X} 表头", "cannot locate head of group table {:08X}", b))?;
                    done.insert(h);
                    l
                } else {
                    read(b)?
                };
                done.insert(b);
                out.extend(list);
            }
        } else if let Some(cr) = creators.get(&c.target) {
            let size = cr.layout.size();
            for &(b, s) in access.iter().filter(|a| a.1 == size) {
                if !done.insert(b) {
                    continue;
                }
                let end =
                    next_ref(b, 1).with_context(|| trf!("无法确定描述符表 {:08X} 的结束边界", "cannot find end boundary of descriptor table {:08X}", b))?;
                let n = (end - b) / size;
                let items = (0..n).map(|x| control(img, cr, Src::File(b + x * s, c))).collect::<Result<Vec<_>>>()?;
                out.push((b, Group { kind: None, built: false, by_refs: true, items }));
            }
        }
    }
    Ok(out)
}

/// 调用 `c` 的第 `arg` 个参数（0 = 最后压的）是从内存读出的指针：从调用往前（直线代码）数压栈，找到那一条 `push r`，
/// 再往前找写 r 的 `mov r,[… + 数据地址]`，返回那条指令的下标。压的立即数必须和执行器算出的同位置参数一致，否则不认。
fn desc_load(img: &Image, range: &std::ops::Range<usize>, c: &Call, arg: usize) -> Option<usize> {
    let kc = img.index(c.at)?;
    let mut pushes = 0usize;
    let mut reg: Option<Register> = None;
    let mut j = kc;
    while j > range.start && kc - j < 32 {
        j -= 1;
        let i = &img.ins[j];
        if matches!(i.flow_control(), FlowControl::ConditionalBranch | FlowControl::UnconditionalBranch | FlowControl::Return | FlowControl::IndirectBranch) {
            return None;
        }
        match reg {
            None => {
                if i.mnemonic() != Mnemonic::Push {
                    continue;
                }
                if matches!(i.op0_kind(), OpKind::Immediate32 | OpKind::Immediate8to32 | OpKind::Immediate8)
                    && c.args.get(pushes).and_then(|a| a.k()).is_some_and(|v| v != i.immediate32())
                {
                    return None;
                }
                if pushes == arg {
                    if i.op0_kind() != OpKind::Register {
                        return None;
                    }
                    reg = Some(i.op0_register().full_register32());
                }
                pushes += 1;
            }
            Some(r) => {
                if i.op0_kind() == OpKind::Register && i.op0_register().full_register32() == r {
                    let load = i.mnemonic() == Mnemonic::Mov && i.op1_kind() == OpKind::Memory && img.is_data(i.memory_displacement32());
                    return load.then_some(j);
                }
                if i.flow_control() == FlowControl::Call && matches!(r, Register::EAX | Register::ECX | Register::EDX) {
                    return None;
                }
            }
        }
    }
    None
}

/// 代码里直接用名字的资源：名字、在类的哪个函数里（`ctor` = 写这个类虚表的构造 / 析构，`v<N>` = 虚表第 N 项、只属于这个类的方法）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Resource {
    pub name: String,
    pub method: String,
}

/// 类的代码按下标读的结构数组（`[r×步长 + 表 + 字段]`，步长 ≥ 8）：读到的每个字段（偏移、宽度）和每条记录的值。
/// 启动画面的等待标记（BB07 CWaitMark 55BD28：{名字, +4 u8 读图参数, +5 u8 有没有位置, +8 x, +0C y}）这类坐标在这种表里。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StructTable {
    /// 在类的哪个函数里读（同 [`Resource::method`]）
    pub method: String,
    pub stride: u32,
    /// 代码读到的字段：[偏移, 字节数]，按偏移
    pub fields: Vec<[u32; 2]>,
    /// 每条记录各字段的值（顺序同 `fields`）；指向 CP932 字符串的 dword 写字符串
    pub records: Vec<Vec<Cell>>,
}

/// 结构数组里一个字段的值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum Cell {
    Int(i64),
    Name(String),
}

/// 资源名的扩展名（引擎读的图、声音、动画）。
pub const RESOURCE_EXT: [&str; 10] = [".vrm", ".alp", ".bgm", ".sed", ".wav", ".ogg", ".png", ".bmp", ".anm", ".plt"];

/// 每个 GUI 类（RTTI 在 `GuiControl` 命名空间里）的代码里直接引用的资源名：构造 / 析构（写它虚表的函数）和只属于它的虚函数里，
/// 操作数指向的 CP932 字符串、扩展名是资源的。按函数、再按指令次序，不重复。
pub fn class_resources_with(img: &Image, analysis: &super::Analysis) -> (BTreeMap<String, Vec<Resource>>, BTreeMap<String, Vec<StructTable>>) {
    class_resources_inner(img, &analysis.data_refs, &analysis.targets, &analysis.callers_of, |f| analysis.thunk_of(img, f))
}

fn class_resources_inner(
    img: &Image, refs: &BTreeSet<u32>, targets: &HashSet<u32>, callers: &HashMap<u32, BTreeSet<u32>>, resolve_thunk: impl Fn(u32) -> u32,
) -> (BTreeMap<String, Vec<Resource>>, BTreeMap<String, Vec<StructTable>>) {
    let inits = cstring_inits(img);
    let mut tabs: BTreeMap<String, Vec<StructTable>> = BTreeMap::new();
    let vts = img.all_vtables();
    // 虚函数 → 出现在哪些类的虚表里
    let mut owners: HashMap<u32, BTreeSet<&str>> = HashMap::new();
    let mut slots: Vec<(&str, u32, u32)> = Vec::new();
    for &(vt, class) in &vts {
        let mut at = vt;
        let mut n = 0;
        while let Some(f) = img.u32(at).filter(|&f| img.is_code(f) && img.starts().binary_search(&f).is_ok()) {
            owners.entry(f).or_default().insert(class);
            slots.push((class, f, n));
            at += 4;
            n += 1;
        }
    }
    let mut out: BTreeMap<String, Vec<Resource>> = BTreeMap::new();
    let mut seen_fn: BTreeSet<(String, u32)> = BTreeSet::new();
    let mut scan = |class: &str, f: u32, method: String, out: &mut BTreeMap<String, Vec<Resource>>| {
        let key = class_path(class);
        if !seen_fn.insert((key.clone(), f)) {
            return;
        }
        let Some(r) = img.function_at(resolve_thunk(f)) else { return };
        // 结构数组：记录里的名字也是这个类的资源
        let list = tabs.entry(key.clone()).or_default();
        let before = list.len();
        struct_tables(img, refs, targets, r.clone(), &method, list);
        let names: Vec<String> = list[before..]
            .iter()
            .flat_map(|t| t.records.iter().flatten())
            .filter_map(|c| match c {
                Cell::Name(n) => Some(n.clone()),
                Cell::Int(_) => None,
            })
            .collect();
        for s in names {
            let low = s.to_ascii_lowercase();
            let list = out.entry(key.clone()).or_default();
            if RESOURCE_EXT.iter().any(|e| low.ends_with(e)) && !list.iter().any(|x| x.name == s) {
                list.push(Resource { name: s, method: method.clone() });
            }
        }
        for k in r.clone() {
            let i = &img.ins[k];
            // 操作数本身是名字；是指向名字的指针变量（`mov eax,[名字指针]`）；或是按下标取名字的指针表（`[r*4+表]`，到引用边界为止）
            let mut cands: Vec<u32> = Vec::new();
            for v in super::image::operands(i) {
                // 全局 CString（常在没有初值的 .bss 里）：初始化时赋的字面量
                if let Some(&s) = inits.get(&v) {
                    cands.push(s);
                }
                if !img.is_data(v) {
                    continue;
                }
                cands.push(v);
                let mem = (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) && i.memory_displacement32() == v;
                // 带下标 / 基址的：名字指针表或结构数组（`[r*4+表]`、`[eax+表]`、`[eax+ecx*4+表]`），到引用边界为止取每个 dword
                if mem && (i.memory_index() != Register::None || i.memory_base() != Register::None) && !matches!(i.memory_base(), Register::EBP | Register::ESP)
                {
                    // 下标有代码界限（`cmp edi,9; jae`，BB06 4D9190 的 561B34）用界限，没有才按引用边界
                    let bound = super::table::resolve_with(img, targets, &r, k, v, true)
                        .filter(|ix| ix.dims.len() == 1 && ix.dims[0].0 == 4)
                        .and_then(|ix| ix.dims[0].1);
                    let end = match bound {
                        Some(n) => v + 4 * n.min(256),
                        None => refs.range(v + 1..).next().copied().unwrap_or(v + 4).min(v + 4 * 256),
                    };
                    cands.extend((v..end).step_by(4).filter_map(|a| img.u32(a)));
                } else if mem && let Some(p) = img.u32(v) {
                    cands.push(p);
                }
            }
            for v in cands {
                let Some(b) = img.c_string(v) else { continue };
                if b.is_empty() || text::undecodable(b, Codepage::Cp932) != 0 {
                    continue;
                }
                let s = text::decode(b, Codepage::Cp932);
                let low = s.to_ascii_lowercase();
                if !RESOURCE_EXT.iter().any(|e| low.ends_with(e)) {
                    continue;
                }
                let list = out.entry(key.clone()).or_default();
                if !list.iter().any(|x| x.name == s) {
                    list.push(Resource { name: s, method: method.clone() });
                }
            }
        }
    };
    // 类的根函数：构造 / 析构、只属于它的虚函数
    let skip = |c: &str| c.starts_with('?') || c.ends_with("@std") || c.ends_with("@ATL");
    let mut owner: HashMap<u32, (&str, String)> = HashMap::new();
    for &(vt, class) in &vts {
        if skip(class) {
            continue;
        }
        for k in img.vtable_writes(vt) {
            if let Some(r) = img.function(img.ins[k].ip32()) {
                owner.entry(img.ins[r.start].ip32()).or_insert((class, "ctor".into()));
            }
        }
    }
    for &(class, f, n) in &slots {
        if !skip(class) && owners.get(&f).is_some_and(|o| o.len() == 1) {
            owner.entry(f).or_insert((class, format!("v{n}")));
        }
    }
    let bases_of: HashMap<&str, Vec<String>> = vts.iter().map(|&(vt, c)| (c, img.vtable_bases(vt))).collect();
    // 只被同一个类的函数调用的函数（帮助函数，不是任何虚表的项）也归这个类：反复到不再变（最多 4 轮）
    // 调用者分属几个互不派生的类的共用帮助函数：归到每个调用者的类（只扫它自己，不再往下传）
    let mut shared: Vec<(u32, &str, String)> = Vec::new();
    for _ in 0..4 {
        let mut add = Vec::new();
        for (&f, cs) in callers {
            if owner.contains_key(&f) || owners.contains_key(&f) {
                continue;
            }
            // 调用者都属于类；它们的类都派生自其中一个类（RTTI 类层次）就归那个类（共用的基类方法、帮助函数）
            let cls: Option<Vec<&str>> = cs.iter().map(|c| owner.get(c).map(|o| o.0)).collect();
            let common = cls
                .as_ref()
                .and_then(|v| v.iter().copied().find(|cand| v.iter().all(|c| c == cand || bases_of.get(c).is_some_and(|b| b.iter().any(|x| x == cand)))));
            if let Some(first) = common {
                let m = owner.get(cs.iter().next().unwrap_or(&0)).map(|o| o.1.clone()).unwrap_or_default();
                add.push((f, first, format!("{m}>call")));
            } else if cls.is_some() {
                // BB06 4D9190（恋爱值图）由 MapSelectDialog02 的构造和 MapSelectDialog020～022 的虚函数调用
                for c in cs {
                    if let Some((class, m)) = owner.get(c)
                        && !shared.iter().any(|x| x.0 == f && x.1 == *class)
                    {
                        shared.push((f, class, format!("{m}>call")));
                    }
                }
            }
        }
        if add.is_empty() {
            break;
        }
        for (f, c, m) in add {
            owner.insert(f, (c, m));
        }
    }
    let mut list: Vec<(u32, &str, String)> = owner.into_iter().map(|(f, (c, m))| (f, c, m)).chain(shared).collect();
    list.sort_by_key(|x| x.0);
    for (f, class, m) in list {
        scan(class, f, m, &mut out);
    }
    tabs.retain(|_, v| !v.is_empty());
    (out, tabs)
}

/// 函数里按下标读的结构数组（步长 8～256）：表头 = 同一步长（或看不出步长）访问到的、往下不到一个步长的最小字段；
/// 字段 = 表头起一个步长里被读到的偏移（宽度取指令的内存操作数大小）；记录数 = 到表头 + 步长之后第一个被引用的地址（引用边界）。
fn struct_tables(
    img: &Image, refs: &BTreeSet<u32>, targets: &std::collections::HashSet<u32>, r: std::ops::Range<usize>, method: &str, out: &mut Vec<StructTable>,
) {
    // (地址, 宽度, 步长；看不出是 1)
    let mut fields: Vec<(u32, u32, u32)> = Vec::new();
    for k in r.clone() {
        let i = &img.ins[k];
        let v = i.memory_displacement32();
        let mem = (0..i.op_count()).any(|n| i.op_kind(n) == OpKind::Memory) && i.mnemonic() != Mnemonic::Lea;
        if !mem
            || !img.is_data(v)
            || (i.memory_index() == Register::None && i.memory_base() == Register::None)
            || matches!(i.memory_base(), Register::EBP | Register::ESP)
        {
            continue;
        }
        let w = i.memory_size().size() as u32;
        if !matches!(w, 1 | 2 | 4) {
            continue;
        }
        let s = super::table::resolve_with(img, targets, &r, k, v, true).and_then(|ix| ix.dims.first().map(|d| d.0)).unwrap_or(1);
        fields.push((v, w, s));
    }
    for &(v, _, s) in &fields {
        if !(8..=0x100).contains(&s) {
            continue;
        }
        let same = |f: &&(u32, u32, u32)| f.2 == 1 || f.2 == s;
        let mut h = v;
        while let Some(d) = fields.iter().filter(same).map(|f| f.0).filter(|&d| d < h && d + s > h).min() {
            h = d;
        }
        let mut fs: Vec<[u32; 2]> = Vec::new();
        for f in fields.iter().filter(same).filter(|f| f.0 >= h && f.0 < h + s) {
            if !fs.iter().any(|x| x[0] == f.0 - h) {
                fs.push([f.0 - h, f.1]);
            }
        }
        fs.sort_unstable();
        push_table(img, refs, h, s, fs, method, out);
    }
    // 指针走表：`mov [ebp+d], 表` 起，循环里 `add r, 步长` 后写回 `[ebp+d]`；字段 = 读出这个指针后 6 条内经它访问的偏移
    // （BB06 4DB8F0：`mov [ebp-10h],562F80h`，`mov eax,[ebp-10h]; mov ebx,[eax-4]`、`[ebx]`、`[ebx+4]`，`add ebx,0Ch; mov [ebp-10h],ebx`）
    // 单遍收集初始化、步长与字段访问，将 O(|r|²) 降为 O(|r|)。
    let ebp_slot = |i: &iced_x86::Instruction, n: u32| i.op_kind(n) == OpKind::Memory && i.memory_base() == Register::EBP && i.memory_index() == Register::None;
    let mut inits: Vec<(u32, u32)> = Vec::new();
    for k in r.clone() {
        let i = &img.ins[k];
        if i.mnemonic() == Mnemonic::Mov && ebp_slot(i, 0) && i.op1_kind() == OpKind::Immediate32 && img.is_data(i.immediate32()) {
            inits.push((i.memory_displacement32(), i.immediate32()));
        }
    }
    if inits.is_empty() {
        return;
    }
    let init_slots: HashSet<u32> = inits.iter().map(|&(d, _)| d).collect();
    let mut strides: HashMap<u32, u32> = HashMap::new();
    let mut raw_offs: HashMap<u32, Vec<(i32, u32)>> = HashMap::new();
    for j in r.clone() {
        let x = &img.ins[j];
        // 步长：`add r, s` 之后 3 条内 `mov [ebp+d], r`
        if x.mnemonic() == Mnemonic::Add && x.op0_kind() == OpKind::Register && matches!(x.op1_kind(), OpKind::Immediate8to32 | OpKind::Immediate32) {
            let reg = x.op0_register().full_register32();
            for y in &img.ins[j + 1..(j + 4).min(r.end)] {
                if y.mnemonic() == Mnemonic::Mov && ebp_slot(y, 0) && y.op1_kind() == OpKind::Register && y.op1_register().full_register32() == reg {
                    let d = y.memory_displacement32();
                    if init_slots.contains(&d) {
                        strides.insert(d, x.immediate32());
                    }
                }
            }
        }
        // 字段：读出指针（`mov r,[ebp+d]`）后 6 条内 `[r+o]` 的访问
        if x.mnemonic() == Mnemonic::Mov && x.op0_kind() == OpKind::Register && ebp_slot(x, 1) {
            let d = x.memory_displacement32();
            if init_slots.contains(&d) {
                let reg = x.op0_register().full_register32();
                let entry = raw_offs.entry(d).or_default();
                for y in &img.ins[j + 1..(j + 7).min(r.end)] {
                    if (0..y.op_count()).any(|n| y.op_kind(n) == OpKind::Memory)
                        && y.memory_base() == reg
                        && y.memory_index() == Register::None
                        && y.mnemonic() != Mnemonic::Lea
                    {
                        let w = y.memory_size().size() as u32;
                        let o = y.memory_displacement32() as i32;
                        if matches!(w, 1 | 2 | 4) {
                            entry.push((o, w));
                        }
                    }
                    if y.op0_kind() == OpKind::Register && y.op0_register().full_register32() == reg {
                        break;
                    }
                }
            }
        }
    }
    for (d, a) in inits {
        let Some(&s) = strides.get(&d).filter(|&&s| (8..=0x100).contains(&s)) else { continue };
        let Some(raw) = raw_offs.get(&d) else { continue };
        let mut offs: Vec<(i32, u32)> = Vec::new();
        for &(o, w) in raw {
            if o.unsigned_abs() < s && !offs.iter().any(|f| f.0 == o) {
                offs.push((o, w));
            }
        }
        let Some(lo) = offs.iter().map(|f| f.0).min() else { continue };
        let h = a.wrapping_add(lo as u32);
        let mut fs: Vec<[u32; 2]> = offs.iter().map(|&(o, w)| [(o - lo) as u32, w]).collect();
        fs.sort_unstable();
        push_table(img, refs, h, s, fs, method, out);
    }
}

/// 一张结构数组：从表头到“表头 + 步长”之后第一个被引用的地址，按字段读每条记录。
fn push_table(img: &Image, refs: &BTreeSet<u32>, h: u32, s: u32, fs: Vec<[u32; 2]>, method: &str, out: &mut Vec<StructTable>) {
    let end = refs.range(h + s..).next().copied().unwrap_or(h + s);
    let n = ((end - h) / s).clamp(1, 256);
    let records = (0..n)
        .map(|x| {
            fs.iter()
                .map(|&[o, w]| {
                    let raw = img.read(h + x * s + o, w as usize).unwrap_or(0);
                    match (w, img.c_string(raw)) {
                        (4, Some(b)) if !b.is_empty() && text::undecodable(b, Codepage::Cp932) == 0 => Cell::Name(text::decode(b, Codepage::Cp932)),
                        (4, _) => Cell::Int(i64::from(raw as i32)),
                        _ => Cell::Int(i64::from(raw)),
                    }
                })
                .collect()
        })
        .collect();
    let t = StructTable { method: method.to_owned(), stride: s, fields: fs, records };
    if !out.iter().any(|o| o.stride == t.stride && o.fields == t.fields && o.records == t.records) {
        out.push(t);
    }
}

/// 全局 CString 的动态初始化：`push 字面量` 和 `mov ecx, 全局变量` 后紧跟 `call`（三条以内，次序不限）→ 变量地址 → 字面量地址。
/// 标题的背景 / BGM / 音效名这类在场景代码里经全局变量用（复刻注的 BB03 CString 581754 ← 初始化 52E473）。
pub fn cstring_inits(img: &Image) -> HashMap<u32, u32> {
    let mut out = HashMap::new();
    for k in 2..img.ins.len() {
        let c = &img.ins[k];
        if c.flow_control() != FlowControl::Call {
            continue;
        }
        let (mut lit, mut var) = (None, None);
        for p in &img.ins[k.saturating_sub(3)..k] {
            if p.mnemonic() == Mnemonic::Push && p.op0_kind() == OpKind::Immediate32 && img.c_string(p.immediate32()).is_some() {
                lit = Some(p.immediate32());
            }
            if p.mnemonic() == Mnemonic::Mov
                && p.op0_kind() == OpKind::Register
                && p.op0_register() == Register::ECX
                && p.op1_kind() == OpKind::Immediate32
                && img.writable(p.immediate32())
            {
                var = Some(p.immediate32());
            }
        }
        if let (Some(l), Some(v)) = (lit, var) {
            out.entry(v).or_insert(l);
        }
    }
    out
}

/// GUI 以外的类：代码里直接用名字的资源（标题的背景、BGM、点击 / 选择音效，启动画面……）。扩展名说明种类：.vrm / .alp 图、.bgm 曲、.sed 音效。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Scene {
    pub class: String,
    pub resources: Vec<Resource>,
    /// 按下标读的结构数组（坐标、读图参数等）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tables: Vec<StructTable>,
}

/// 名字加载函数：创建函数里把“描述符 + 4”（7 个图片名）压栈后调用的那个（`lea r,[desc+4]; push r; …; call L`）。
/// 各创建函数里找到的必须是同一个，否则不认。
pub fn name_loader(img: &Image, creators: &[u32]) -> Option<u32> {
    let mut found: BTreeSet<u32> = BTreeSet::new();
    for &c in creators {
        let Some(r) = img.function_at(thunk(img, c)) else { continue };
        let ins = &img.ins[r];
        for (k, i) in ins.iter().enumerate() {
            if i.mnemonic() != Mnemonic::Lea || i.memory_displacement32() != 4 || i.memory_index() != Register::None {
                continue;
            }
            let r0 = i.op0_register();
            let pushed = ins[k + 1..].iter().take(3).any(|p| p.mnemonic() == Mnemonic::Push && p.op0_kind() == OpKind::Register && p.op0_register() == r0);
            if !pushed {
                continue;
            }
            if let Some(call) = ins[k + 1..].iter().take(6).find(|p| p.flow_control() == FlowControl::Call && p.op0_kind() == OpKind::NearBranch32) {
                found.insert(thunk(img, call.near_branch32()));
            }
            break;
        }
    }
    match found.len() {
        1 => found.into_iter().next(),
        _ => None,
    }
}

/// 名字加载到分配、分配到写虚表各看多少条指令。
const INLINE_WINDOW: usize = 64;

/// 不经创建函数、就地建的控件（调名字加载函数之后 `new` + 构造，或在构造函数里内联）：调用名字加载函数那条之后，
/// 同一函数里最先写的控件类虚表（直接写，或调用的函数自己写的最派生的那个）。
fn inline_class(img: &Image, at: u32, loader: u32, allocs: &std::collections::HashSet<u32>) -> Option<String> {
    let k0 = alloc_after(img, at, loader, allocs)?;
    let f = img.function(at)?;
    // 控件类 → 它的全部基类
    let mut seen: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut note = |vt: u32| {
        if let Some(n) = img.vtable_class(vt) {
            let b = img.vtable_bases(vt);
            if !n.starts_with('?') && b.iter().any(|x| x == "Control@GuiControl" || x == "GUIBase@GuiControl") {
                seen.insert(n.to_owned(), b);
            }
        }
    };
    // 到下一次调用名字加载函数为止（最多 150 条）：直接写的虚表、调用的函数自己写的虚表
    for i in &img.ins[k0 + 1..f.end.min(k0 + INLINE_WINDOW)] {
        if i.flow_control() == FlowControl::Call && i.op0_kind() == OpKind::NearBranch32 {
            let t = thunk(img, i.near_branch32());
            // 紧接着的第二次调用（CheckBox 的选中 7 图，描述符 +20h）不算下一个控件
            if t == loader && img.index(i.ip32()).is_some_and(|k| k > k0 + 12) {
                break;
            }
            if let Some(r) = img.function_at(t) {
                for j in &img.ins[r] {
                    if j.mnemonic() == Mnemonic::Mov && j.op0_kind() == OpKind::Memory && j.op1_kind() == OpKind::Immediate32 {
                        note(j.immediate32());
                    }
                }
            }
        }
        if i.mnemonic() == Mnemonic::Mov && i.op0_kind() == OpKind::Memory && i.op1_kind() == OpKind::Immediate32 {
            note(i.immediate32());
        }
    }
    // 最派生的（其余都是它的基类）
    let top: Vec<&String> = seen.iter().filter(|(_, b)| seen.keys().all(|o| b.contains(o))).map(|(n, _)| n).collect();
    match top.as_slice() {
        [one] => Some(one.trim_end_matches("@GuiControl").to_owned()),
        _ => None,
    }
}

/// 名字加载调用之后的分配（operator new）那条指令的下标；没有就是 None（只换图，不建新控件）。
fn alloc_after(img: &Image, at: u32, loader: u32, allocs: &std::collections::HashSet<u32>) -> Option<usize> {
    let k0 = img.index(at)?;
    let f = img.function(at)?;
    // 就地建：名字加载之后 INLINE_WINDOW 条以内（下一次加载之前）有分配（operator new），从分配起看构造写的虚表
    // （BB17 MessWinDialog 4C5F40 的 CheckBox：两次加载后先按图设命中区再 `new`，分配在第一次加载后 46 条）
    let alloc = img.ins[k0 + 1..f.end.min(k0 + INLINE_WINDOW)]
        .iter()
        .take_while(|i| {
            !(i.flow_control() == FlowControl::Call
                && i.op0_kind() == OpKind::NearBranch32
                && thunk(img, i.near_branch32()) == loader
                && img.index(i.ip32()).is_some_and(|k| k > k0 + 12))
        })
        .position(|i| i.flow_control() == FlowControl::Call && i.op0_kind() == OpKind::NearBranch32 && allocs.contains(&i.near_branch32()))?;
    Some(k0 + 1 + alloc)
}

/// 描述符来源里的那次调用（读写过的全局变量用）。
fn call_of<'a>(src: &Src<'a>) -> &'a Call {
    match src {
        Src::File(_, c) | Src::Built(c, _) => c,
    }
}
