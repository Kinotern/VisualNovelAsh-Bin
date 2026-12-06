//! 主程序（Start.exe）里写死的每游戏数据：静态提取，不运行、不加载。
//!
//! - [`image`]：PE、反汇编、函数边界、RTTI（公共件 [`vnab_kit::exe::image`]）。
//! - [`table`]：代码怎么下标一张静态表（`表 + i*步长`、`cmp i, N`）。
//! - [`kinds`]：每种表的定位规则和读法。
//!
//! 游戏目录里的主程序 = 含 `[SCR-PARAMS]`、`[SCR-MESSAGE]` 的 `.exe`（与 [`crate::vars`] 相同，不看文件名）。
//! 原版和本地化版各读一遍，内容必须一致（只有表的地址不同）；不一致则报错，让用户移走多余的主程序。

pub mod exec;
pub mod gui;
pub use vnab_kit::exe::image;
pub mod kinds;
pub mod table;
#[cfg(test)]
mod tests;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use anyhow::{Context, Result, bail};
use iced_x86::{FlowControl, Mnemonic, OpKind, Register};
use serde::Serialize;

pub use kinds::{Absent, Button, Found, TextWindow};

use crate::vars::{self, Variables};

/// 对单个主程序只预计算一次、在 `kinds` / `exec` / `gui` 之间共用的索引与反向调用图。
pub struct Analysis {
    pub targets: HashSet<u32>,
    pub data_refs: BTreeSet<u32>,
    pub allocators: HashSet<u32>,
    pub throwers: HashSet<u32>,
    /// 代码里直接按绝对地址写过的数据地址。
    pub stored: HashSet<u32>,
    /// 函数起点 → 增量链接转跳目标（不是转跳则等于自身）。
    pub thunk_map: HashMap<u32, u32>,
    /// 目标函数起点 → 经单条 `jmp rel32` 转跳到它的所有入口（不含自身）。
    pub thunks_to: HashMap<u32, Vec<u32>>,
    /// 未解转跳的直接调用目标 → 调用者函数起点集合（指令不属于任何函数时记 0）。
    pub direct_callers_of: HashMap<u32, BTreeSet<u32>>,
    /// 解转跳后的目标函数起点 → 调用者函数起点集合（仅含属于已知函数的调用者）。
    pub callers_of: HashMap<u32, BTreeSet<u32>>,
}

impl Analysis {
    pub fn new(img: &image::Image) -> Self {
        let targets = table::branch_targets(img);
        let data_refs = img.data_refs();
        let allocators = exec::allocators(img);
        let throwers = exec::throwers(img);
        let mut thunk_map = HashMap::with_capacity(img.starts().len());
        let mut thunks_to: HashMap<u32, Vec<u32>> = HashMap::new();
        for &s in img.starts() {
            let t = gui::thunk(img, s);
            thunk_map.insert(s, t);
            if t != s {
                thunks_to.entry(t).or_default().push(s);
            }
        }
        let mut stored = HashSet::new();
        let mut direct_callers_of: HashMap<u32, BTreeSet<u32>> = HashMap::new();
        let mut callers_of: HashMap<u32, BTreeSet<u32>> = HashMap::new();
        for i in &img.ins {
            if i.op_count() > 0
                && i.op0_kind() == OpKind::Memory
                && i.memory_base() == Register::None
                && i.memory_index() == Register::None
                && !matches!(i.mnemonic(), Mnemonic::Cmp | Mnemonic::Test | Mnemonic::Push)
            {
                stored.insert(i.memory_displacement32());
            }
            if i.flow_control() == FlowControl::Call && i.op0_kind() == OpKind::NearBranch32 {
                let raw = i.near_branch32();
                match img.function(i.ip32()) {
                    Some(r) => {
                        let caller = img.ins[r.start].ip32();
                        direct_callers_of.entry(raw).or_default().insert(caller);
                        let resolved = thunk_map.get(&raw).copied().unwrap_or_else(|| gui::thunk(img, raw));
                        callers_of.entry(resolved).or_default().insert(caller);
                    }
                    None => {
                        direct_callers_of.entry(raw).or_default().insert(0);
                    }
                }
            }
        }
        Self { targets, data_refs, allocators, throwers, stored, thunk_map, thunks_to, direct_callers_of, callers_of }
    }

    pub fn thunk_of(&self, img: &image::Image, f: u32) -> u32 {
        self.thunk_map.get(&f).copied().unwrap_or_else(|| gui::thunk(img, f))
    }
}

/// 一个主程序：文件名和各表的位置。
#[derive(Debug, Clone, Serialize)]
pub struct Program {
    pub file: String,
    pub size: u64,
    pub table: Vec<Found>,
    /// 各对话框的构造函数与用到的描述符数组（`组表记录=数组:项数`，运行时拼出的写 `built@调用处:个数`）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dialog: Vec<gui::DialogFound>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VariableNames {
    /// 前多少个是引擎的系统变量（其余是本作的）。
    pub system: usize,
    /// 编号 → 名字。
    pub names: Vec<String>,
}

/// 游戏目录里主程序写死的数据。
#[derive(Debug, Clone, Serialize)]
pub struct ExeData {
    pub program: Vec<Program>,
    pub variables: VariableNames,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub text_window: Vec<TextWindow>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub title_button: Vec<Button>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub music_button: Vec<Button>,
    /// 模式选择按钮：每个模式一组（40 字节记录，同 title_button；表的范围按引用边界）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mode_select: Vec<Vec<Button>>,
    /// 选项人物按钮（早期代际；后续代际位于 dialog 的 OptionCharSelectDialog）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub option_char: Vec<Button>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub absent: Vec<Absent>,
    /// GUI 对话框的控件（见 [`gui`]）
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dialog: Vec<gui::Dialog>,
    /// 描述符算不出的对话框
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unresolved: Vec<gui::Unresolved>,
    /// GUI 以外的类（标题、启动、各场景）的代码里直接用名字的资源
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub scene: Vec<gui::Scene>,
}

impl ExeData {
    /// 内容（不含各程序的位置）一样。
    fn same(&self, o: &ExeData) -> bool {
        self.variables == o.variables
            && self.text_window == o.text_window
            && self.title_button == o.title_button
            && self.music_button == o.music_button
            && self.mode_select == o.mode_select
            && self.option_char == o.option_char
            && self.absent == o.absent
            && self.dialog == o.dialog
            && self.unresolved == o.unresolved
            && self.scene == o.scene
    }

    /// 读一个主程序。
    pub fn from_exe(file: &str, bytes: Vec<u8>) -> Result<Self> {
        let size = bytes.len() as u64;
        let v = Variables::from_exe(&bytes)?;
        let img = image::Image::parse(bytes)?;
        let analysis = Analysis::new(&img);
        let t = kinds::read_with(&img, &analysis)?;
        let facs = gui::factories_with(&img, &analysis)?;
        let g = gui::collect_with(&img, &facs, &analysis)?;
        Ok(ExeData {
            program: vec![Program { file: file.to_owned(), size, table: t.found, dialog: g.found }],
            variables: VariableNames { system: v.system, names: v.names },
            text_window: t.text_window,
            title_button: t.title_button,
            music_button: t.music_button,
            mode_select: t.mode_select,
            option_char: t.option_char,
            absent: t.absent,
            dialog: g.dialogs,
            unresolved: g.unresolved,
            scene: g.scenes,
        })
    }

    /// 从已读入的主程序列表提取写死的数据（避免重复读 exe）。
    pub fn from_programs(root: &Path, programs: Vec<vars::Exe>) -> Result<Self> {
        let mut out: Option<ExeData> = None;
        for exe in programs {
            let file = exe.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let d = Self::from_exe(&file, exe.bytes).with_context(|| exe.path.display().to_string())?;
            match &mut out {
                None => out = Some(d),
                Some(o) if o.same(&d) => o.program.extend(d.program),
                Some(o) => bail!(
                    "{}",
                    trf!(
                        "{} 和 {} 都是这个引擎的主程序，但写死的数据不一样；把不用的那个移走",
                        "{} and {} are both main programs of this engine but their built-in data differ; move the unused one away",
                        o.program[0].file,
                        file
                    )
                ),
            }
        }
        out.with_context(|| {
            trf!(
                "{} 里没有这个引擎的主程序（含 [SCR-PARAMS]、[SCR-MESSAGE] 的 .exe）",
                "{} has no main program of this engine (an .exe containing [SCR-PARAMS] and [SCR-MESSAGE])",
                root.display()
            )
        })
    }

    /// 游戏目录里的全部主程序；没有主程序、读不出、几个不一致都报错。
    pub fn from_game(root: &Path) -> Result<Self> {
        Self::from_programs(root, vars::programs(root)?)
    }

    /// 移植包用：复用已读入的主程序列表，避免重复读磁盘上的 exe。
    pub fn for_port_programs(root: &Path, programs: Vec<vars::Exe>) -> Result<Option<Self>> {
        let mut ours = 0;
        for exe in &programs {
            if image::has_class(&exe.bytes, kinds::GENERATION_CLASS) {
                ours += 1;
            }
        }
        match ours {
            _ if programs.is_empty() => Ok(None),
            0 => Self::from_programs(root, programs).map(Some),
            n if n == programs.len() => Self::from_programs(root, programs).map(Some),
            _ => bail!(
                "{}",
                tr!(
                    "游戏目录里的主程序属于不同引擎代际，请移走不使用的可执行文件",
                    "the main programs in the game directory are of different engine generations; move the unused ones away"
                )
            ),
        }
    }

    /// 移植包用：没有主程序、或主程序不含静态配置表（RTTI 里没有 [`kinds::GENERATION_CLASS`]）时返回 None；
    /// 那些程序的界面数据没有核对过，不写；这一代的程序读不出、几个不一致都报错。一个目录里几代混在一起也报错。
    pub fn for_port(root: &Path) -> Result<Option<Self>> {
        Self::for_port_programs(root, vars::programs(root)?)
    }

    pub fn to_toml(&self) -> Result<String> {
        vnab_kit::tomlfmt::to_string(
            self,
            "vnab params：主程序里写死的数据（静态提取）\n\
             program.table 是各表在这个程序里的位置，只供核对；图片名空字符串 = 空指针（没有图片）",
        )
    }
}

#[cfg(test)]
mod survey {
    use super::image::Image;
    use super::table;

    /// 普查：每个类的构造函数里下标访问的静态表（找新表用）。
    #[test]
    #[ignore = "普查，需要 VNAB_EXE_SURVEY 指向 exe"]
    fn survey() {
        let path = std::env::var("VNAB_EXE_SURVEY").unwrap();
        let classes = std::env::var("VNAB_EXE_CLASSES").unwrap_or_default();
        for p in path.split(';') {
            let img = Image::parse(std::fs::read(p).unwrap()).unwrap();
            let targets = table::branch_targets(&img);
            println!("##### {p}");
            for class in classes.split(',').filter(|c| !c.is_empty()) {
                for f in img.class_writers(class) {
                    println!("-- {class} fn {:08X}", img.ins[f.start].ip32());
                    for k in f.clone() {
                        for v in super::image::operands(&img.ins[k]) {
                            if img.is_data(v)
                                && let Some(t) = table::resolve(&img, &targets, &f, k, v)
                            {
                                println!("   {:08X} table {:08X} {:?}", t.at, t.base, t.dims);
                            }
                        }
                    }
                }
            }
        }
    }

    /// 普查：GUI 控件工厂与各对话框的控件。
    #[test]
    #[ignore = "普查，需要 VNAB_EXE_SURVEY 指向 exe"]
    fn gui_survey() {
        let path = std::env::var("VNAB_EXE_SURVEY").unwrap();
        let verbose = std::env::var("VNAB_EXE_VERBOSE").is_ok();
        for p in path.split(';') {
            let img = Image::parse(std::fs::read(p).unwrap()).unwrap();
            println!("##### {p}");
            let facs = super::gui::factories(&img).unwrap();
            if std::env::var("VNAB_THROWERS").is_ok() {
                let mut t: Vec<u32> = super::exec::throwers(&img).into_iter().collect();
                t.sort_unstable();
                println!("throwers {:X?}", t);
            }
            if let Ok(x) = std::env::var("VNAB_EXTENT") {
                let e = super::exec::Exec::new(&img);
                for f in x.split(',') {
                    let (a, p) = f.split_once(':').unwrap();
                    println!("extent {a}:{p} = {}", e.extent(u32::from_str_radix(a, 16).unwrap(), p.parse().unwrap()));
                }
            }
            for f in &facs {
                println!("factory {:08X}: {}", f.at, f.kinds.iter().map(|c| format!("{}@{:08X}", c.class, c.at)).collect::<Vec<_>>().join(" "));
            }
            let t = std::time::Instant::now();
            match super::gui::collect(&img, &facs) {
                Ok(c) => {
                    for (d, f) in c.dialogs.iter().zip(&c.found) {
                        println!(
                            "  {} {:?} @{} groups {} [{}]",
                            d.class,
                            d.args,
                            f.function,
                            d.groups.iter().map(|g| format!("{:?}x{}", g.kind, g.items.len())).collect::<Vec<_>>().join(" "),
                            f.tables.join(" ")
                        );
                        if verbose {
                            for g in &d.groups {
                                for it in &g.items {
                                    println!("      {it:?}");
                                }
                            }
                        }
                    }
                    let mut un: std::collections::BTreeMap<(u32, u32), (usize, String)> = Default::default();
                    for (f, at, a) in &c.calls {
                        let e = un.entry((*f, *at)).or_insert((0, a.clone()));
                        e.0 += 1;
                    }
                    for ((f, at), (n, a)) in un {
                        println!("  unresolved {f:08X} call {at:08X} x{n} e.g. {a}");
                    }
                }
                Err(e) => println!("  ERROR {e:#}"),
            }
            println!("  ({:?})", t.elapsed());
        }
    }

    /// 每个样本游戏的主程序都读得出，原版和汉化版一致。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn samples_exe() {
        let mut bad = Vec::new();
        for g in crate::samples::games() {
            match super::ExeData::for_port(&g) {
                Ok(None) => println!("{}：没有主程序", crate::samples::short(&g)),
                Ok(Some(d)) => {
                    // 写出来的 TOML 能读回，项数对得上。
                    let back: toml::Table = d.to_toml().unwrap().parse().unwrap();
                    assert_eq!(back["variables"]["names"].as_array().unwrap().len(), d.variables.names.len());
                    assert_eq!(back.get("text_window").and_then(|v| v.as_array()).map_or(0, |a| a.len()), d.text_window.len());
                    println!(
                        "{:<6} 程序 {} 变量 {}/{} 文本窗 {} 标题 {} 音乐 {} 没有 {:?} 对话框 {} 控件 {} 无法求值 {:?}",
                        crate::samples::short(&g).chars().take(2).collect::<String>(),
                        d.program.iter().map(|p| p.file.as_str()).collect::<Vec<_>>().join("+"),
                        d.variables.system,
                        d.variables.names.len(),
                        d.text_window.len(),
                        d.title_button.len(),
                        d.music_button.len(),
                        d.absent.iter().map(|a| a.kind).collect::<Vec<_>>(),
                        d.dialog.len(),
                        d.dialog.iter().flat_map(|x| &x.groups).map(|g| g.items.len()).sum::<usize>(),
                        d.unresolved.iter().map(|u| u.class.rsplit("::").next().unwrap_or_default()).collect::<Vec<_>>()
                    );
                    if let Some(dir) = std::env::var_os("VNAB_EXE_DUMP") {
                        let name = format!("{}.toml", crate::samples::short(&g).chars().take(2).collect::<String>());
                        std::fs::write(std::path::Path::new(&dir).join(name), d.to_toml().unwrap()).unwrap();
                    }
                }
                Err(e) => {
                    println!("{}: {e:#}", g.display());
                    bad.push(g);
                }
            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    }
}
