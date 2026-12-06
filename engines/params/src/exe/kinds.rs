//! 每种表怎么找、怎么读。地址一律不写死：先用 RTTI 类名或代码引用的字符串找到用这张表的函数，再在函数里找
//! `表 + i*步长` 的下标访问和 i 的上限（[`super::table`]）；一个函数里找不到、找到几处不同的、表里的指针不是字符串，都报错。
//!
//! 含静态配置表代际的主程序判定：RTTI 里有 `MesWin::CMesWin::config_type1`（文本窗的两种设置）。动态配置代际的主程序不含它，
//! 文本窗设置在运行时的 `CMesWin::config` 数组里（HTP10 431440 一带按 12 字节一项下标），这些表都不是写死的，整个不做。

use std::collections::HashSet;
use std::ops::Range;

use anyhow::{Context, Result, bail};
use serde::Serialize;

use super::image::{Image, operands};
use super::table::{self, Indexed};
use crate::text::{self, Codepage};

/// 这一代主程序的标志类。
pub const GENERATION_CLASS: &str = "config_type1@CMesWin@MesWin";

/// 一张表在这个程序里的位置（只作核对用，各构建都不一样）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    pub kind: &'static str,
    /// 用这张表的函数（首地址，十六进制）。
    pub function: String,
    /// 表的地址（十六进制）。
    pub table: String,
    pub count: u32,
}

/// 文本窗的一种设置（64 字节一项，按脚本变量 `mess_win_type` 选）。字段语义由引擎反编译核对
/// （名字对齐逻辑见 `0x41FB60` 一带）；原样写数值，不换算。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TextWindow {
    /// 正文字体：[字号, 粗细, 字距, 行距]（+00）
    pub body_font: [i32; 4],
    /// 正文的位置（+10）
    pub body: [i32; 2],
    /// 名字字体（+18）
    pub name_font: [i32; 4],
    /// 名字的位置（+28）
    pub name: [i32; 2],
    /// 名字的对齐（+30，原值）
    pub name_align: i32,
    /// 名字里的换行（+34：0 去掉，1 保留，其他保留并上移）
    pub name_newline: i32,
    /// 名字框跟着名字变宽（+38，一个字节；+39～+3B 是补齐）
    pub expand_name: u8,
    /// 名字框至少多少个半角字宽（+3C）
    pub min_half_chars: i32,
}

/// 40 字节的按钮记录：7 个图片名（空指针写成空字符串）、位置、+24 的值。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Button {
    /// 7 种状态的图片名（下标 = 引擎的状态号），没有图片的是 `""`
    pub images: Vec<String>,
    /// +1C 的位置 [x, y]
    pub pos: [i32; 2],
    /// +24 的值（复刻叫 timelineAt24）
    pub timeline: i32,
}

/// 这一代程序里没有的表和依据。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Absent {
    pub kind: &'static str,
    pub reason: String,
}

/// 读一个程序的结果（不含变量名表，那个在 [`crate::vars`]）。
#[derive(Debug, Clone, Default)]
pub struct Tables {
    pub text_window: Vec<TextWindow>,
    pub title_button: Vec<Button>,
    pub music_button: Vec<Button>,
    /// 模式选择按钮：每个模式一组（`CModeSelectButton`）
    pub mode_select: Vec<Vec<Button>>,
    /// 选项人物按钮（`CCharSelectButton`）
    pub option_char: Vec<Button>,
    pub absent: Vec<Absent>,
    pub found: Vec<Found>,
}

/// 读一个主程序。不是这一代的程序报错。
pub fn read(img: &Image) -> Result<Tables> {
    let targets = table::branch_targets(img);
    let refs = img.data_refs();
    read_tables(img, &targets, &refs)
}

/// 同 [`read`]，复用已预计算的分支目标与数据引用集合。
pub fn read_with(img: &Image, analysis: &super::Analysis) -> Result<Tables> {
    read_tables(img, &analysis.targets, &analysis.data_refs)
}

fn read_tables(img: &Image, targets: &HashSet<u32>, refs: &std::collections::BTreeSet<u32>) -> Result<Tables> {
    let runtime_config = img.class_vtables(GENERATION_CLASS).is_empty();
    let mut t = Tables::default();
    if runtime_config {
        // 动态配置代际：文本窗设置位于运行时的 `CMesWin::config` 数组（构造时由代码逐项写入），
        // 没有写死的静态表；标题 / 音乐鉴赏也不是按钮记录表。GUI 对话框照常读（`dialog`）。
        let reason = |k: &'static str| {
            Absent {
            kind: k,
            reason: tr!(
                "该代际主程序（不含 MesWin::CMesWin::config_type1）无静态文本窗设置表：配置在运行时的 CMesWin::config 数组中由代码逐项写入",
                "this engine generation (without MesWin::CMesWin::config_type1) has no static text window table: settings live in the runtime CMesWin::config array, written by code at construction"
            )
            .into(),
        }
        };
        t.absent.push(reason("text_window"));
    } else {
        // 文本窗：引用字符串 "mess_win_type" 的函数里，64 字节一项、有上限的那张表。
        let funcs = functions_using(img, b"mess_win_type")?;
        let (f, ix) = one(img, targets, &funcs, "text_window", |ix| ix.dims.len() == 1 && ix.dims[0].0 == 64)?;
        let n = count(&ix, "text_window")?;
        t.text_window = (0..n).map(|i| text_window(img, ix.base + i * 64)).collect::<Result<_>>()?;
        t.found.push(found(img, &f, &ix, "text_window", n));
    }

    // 标题按钮：有 GuiControl::GuiTitleDialog::TitleDialog 的程序用 GUI 对话框做标题（BB14～18），没有这张表。
    if !img.class_vtables("TitleDialog@GuiTitleDialog@GuiControl").is_empty() {
        t.absent.push(Absent {
            kind: "title_button",
            reason: tr!(
                "标题画面是 GuiTitleDialog（GUI 对话框），没有按钮记录表；它的控件见 dialog（GuiControl::GuiTitleDialog::TitleDialog）",
                "the title is a GuiTitleDialog (GUI dialog); no button record table; its controls are under dialog (GuiControl::GuiTitleDialog::TitleDialog)"
            )
            .into(),
        });
    } else {
        let funcs = img.class_writers("CTitleBtn@TitleScene");
        let (f, ix) = one(img, targets, &funcs, "title_button", |ix| ix.dims.len() == 1 && ix.dims[0].0 == 40)?;
        let n = count(&ix, "title_button")?;
        t.title_button = (0..n).map(|i| button(img, ix.base + i * 40)).collect::<Result<_>>()?;
        t.found.push(found(img, &f, &ix, "title_button", n));
    }

    // 音乐鉴赏的按钮：有 GuiControl::GuiModeSoundDialog::ModeSoundDialog 的程序用 GUI 对话框（BB11～18），没有这张表。
    if !img.class_vtables("ModeSoundDialog@GuiModeSoundDialog@GuiControl").is_empty() {
        t.absent.push(Absent {
            kind: "music_button",
            reason: tr!(
                "音乐鉴赏是 ModeSoundDialog（GUI 对话框），没有按钮记录表；它的控件见 dialog（GuiControl::GuiModeSoundDialog::ModeSoundDialog）",
                "the music room is a ModeSoundDialog (GUI dialog); no button record table; its controls are under dialog (GuiControl::GuiModeSoundDialog::ModeSoundDialog)"
            )
            .into(),
        });
    } else {
        let funcs = img.class_writers("CSoundBtn@ModeSoundScene");
        let (f, ix) = one(img, targets, &funcs, "music_button", |ix| ix.dims.len() == 1 && ix.dims[0].0 == 40)?;
        let n = count(&ix, "music_button")?;
        t.music_button = (0..n).map(|i| button(img, ix.base + i * 40)).collect::<Result<_>>()?;
        t.found.push(found(img, &f, &ix, "music_button", n));
    }
    // 模式选择、选项人物：40 字节记录，表按引用边界定范围
    if let Some((f, ix, n)) = by_refs(img, targets, refs, "CModeSelectButton", 40)? {
        // 模式那一维的步长（每模式多少字节）/ 40 = 每模式几项
        let per = ix
            .dims
            .iter()
            .map(|d| d.0)
            .find(|&s| s != 40 && s % 40 == 0)
            .map(|s| s / 40)
            .with_context(|| trf!("模式选择表 {:08X} 缺少模式维度", "mode select table {:08X}: missing mode dimension", ix.base))?;
        // 引用边界前不满一个模式的尾巴必须全是 0（节里的对齐 / 零初值空隙，HTP10 60C640～60C6A0），否则报错
        let full = n - n % per;
        let end = refs.range(ix.base + 1..).next().copied().unwrap_or(ix.base + n * 40);
        let tail_zero = (ix.base + full * 40..end).all(|a| img.read(a, 1) == Some(0));
        let n = if tail_zero { full } else { n };
        if n % per != 0 {
            bail!(
                "{}",
                tr!(
                    format!("模式选择表 {:08X} 的 {n} 项不是每模式 {per} 项的整数倍", ix.base),
                    format!("mode select table {:08X}: {n} {} is not a multiple of {per} per mode", ix.base, vnab_core::log::noun(n, "records"))
                )
            );
        }
        let all = (0..n).map(|i| button(img, ix.base + i * 40)).collect::<Result<Vec<_>>>()?;
        t.mode_select = all.chunks(per as usize).map(<[Button]>::to_vec).collect();
        t.found.push(found(img, &f, &ix, "mode_select", n));
    }
    if let Some((f, ix, n)) = by_refs(img, targets, refs, "CCharSelectButton", 40)? {
        t.option_char = (0..n).map(|i| button(img, ix.base + i * 40)).collect::<Result<Vec<_>>>()?;
        t.found.push(found(img, &f, &ix, "option_char", n));
    }
    Ok(t)
}

/// 写类 `class` 虚表的函数里、步长 `size` 的下标表：项数取不到界限（个数是 `new[]` 的个数经 std::vector 传给循环 `j < size()`、
/// 模式号来自脚本命令），按引用边界定：从表头到下一个被引用的数据地址（代码操作数或数据里的指针）。没有这个类就是 None。
fn by_refs(
    img: &Image, targets: &HashSet<u32>, refs: &std::collections::BTreeSet<u32>, class: &str, size: u32,
) -> Result<Option<(Range<usize>, Indexed, u32)>> {
    let funcs = img.class_writers(class);
    if funcs.is_empty() {
        return Ok(None);
    }
    let (f, ix) = one(img, targets, &funcs, class, |ix| ix.dims.iter().any(|d| d.0 == size))?;
    let end = refs
        .range(ix.base + 1..)
        .next()
        .copied()
        .with_context(|| trf!("{} 的表 {:08X} 后面没有被引用的地址", "{}: no referenced address after table {:08X}", class, ix.base))?;
    let n = (end - ix.base) / size;
    if n == 0 || n > 4096 {
        bail!(
            "{}",
            tr!(
                format!("{class} 的表 {:08X} 按引用边界是 {n} 项", ix.base),
                format!("{class}: table {:08X} has {n} {} by reference boundary", ix.base, vnab_core::log::noun(n, "records"))
            )
        );
    }
    Ok(Some((f, ix, n)))
}

/// 引用某个字符串的函数（不重复）。
fn functions_using(img: &Image, s: &[u8]) -> Result<Vec<Range<usize>>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for k in img.string_users(s) {
        let f = img
            .function(img.ins[k].ip32())
            .with_context(|| trf!("无法定位引用地址 {:08X} 所属函数", "cannot locate enclosing function for {:08X}", img.ins[k].ip32()))?;
        if !out.contains(&f) {
            out.push(f);
        }
    }
    Ok(out)
}

/// 这些函数里合 `want` 的下标访问：只能有一张表（同一张表被引用几次算一张）。
fn one(img: &Image, targets: &HashSet<u32>, funcs: &[Range<usize>], kind: &str, want: impl Fn(&Indexed) -> bool) -> Result<(Range<usize>, Indexed)> {
    let mut hits: Vec<(Range<usize>, Indexed)> = Vec::new();
    for f in funcs {
        for k in f.clone() {
            for v in operands(&img.ins[k]) {
                if !img.is_data(v) {
                    continue;
                }
                if let Some(ix) = table::resolve(img, targets, f, k, v).filter(|ix| want(ix))
                    && !hits.iter().any(|(_, h)| h.base == ix.base && h.dims == ix.dims)
                {
                    hits.push((f.clone(), ix));
                }
            }
        }
    }
    match hits.len() {
        1 => Ok(hits.remove(0)),
        0 => bail!(
            "{}",
            tr!(
                format!("{kind}：在用它的函数（{} 个）里没找到这张表的下标访问", funcs.len()),
                format!(
                    "{kind}: no indexed access to the table in the {} {} that {} it",
                    funcs.len(),
                    vnab_core::log::noun(funcs.len(), "functions"),
                    vnab_core::log::verb(funcs.len(), "uses", "use")
                )
            )
        ),
        _ => {
            let list = hits.iter().map(|(_, h)| format!("{:08X}@{:08X}", h.base, h.at)).collect::<Vec<_>>().join(", ");
            bail!(
                "{}",
                tr!(
                    format!("{kind}：找到 {} 张可能的表（{list}），定不下来", hits.len()),
                    format!("{kind}: {} {} ({list}), cannot decide", hits.len(), vnab_core::log::noun(hits.len(), "candidate tables"))
                )
            )
        }
    }
}

fn count(ix: &Indexed, kind: &str) -> Result<u32> {
    match ix.dims[0].1 {
        Some(n) if n <= 4096 => Ok(n),
        Some(n) => bail!("{}", trf!("{}：上限 {} 太大，不像表的项数", "{}: bound {} is too large for a table", kind, n)),
        None => bail!("{}", trf!("{}：{:08X} 处的下标没有找到上限", "{}: no bound for the index at {:08X}", kind, ix.at)),
    }
}

fn found(img: &Image, f: &Range<usize>, ix: &Indexed, kind: &'static str, n: u32) -> Found {
    Found { kind, function: format!("{:08X}", img.ins[f.start].ip32()), table: format!("{:08X}", ix.base), count: n }
}

fn i32_at(img: &Image, va: u32) -> Result<i32> {
    img.i32(va).with_context(|| trf!("{:08X} 不在文件里", "{:08X} is not in the file", va))
}

fn text_window(img: &Image, at: u32) -> Result<TextWindow> {
    let d = |o: u32| i32_at(img, at + o);
    let expand = d(0x38)?;
    if expand as u32 & 0xFFFF_FF00 != 0 {
        bail!("{}", trf!("文本窗设置 {:08X}+38 的补齐字节不是 0（{:08X}）", "text window record {:08X}+38 has non-zero padding ({:08X})", at, expand));
    }
    Ok(TextWindow {
        body_font: [d(0)?, d(4)?, d(8)?, d(0xC)?],
        body: [d(0x10)?, d(0x14)?],
        name_font: [d(0x18)?, d(0x1C)?, d(0x20)?, d(0x24)?],
        name: [d(0x28)?, d(0x2C)?],
        name_align: d(0x30)?,
        name_newline: d(0x34)?,
        expand_name: expand as u8,
        min_half_chars: d(0x3C)?,
    })
}

fn button(img: &Image, at: u32) -> Result<Button> {
    let mut images = Vec::with_capacity(7);
    for s in 0..7 {
        let p = img.u32(at + s * 4).with_context(|| trf!("{:08X} 不在文件里", "{:08X} is not in the file", at))?;
        images.push(if p == 0 { String::new() } else { name(img, p, at)? });
    }
    Ok(Button { images, pos: [i32_at(img, at + 0x1C)?, i32_at(img, at + 0x20)?], timeline: i32_at(img, at + 0x24)? })
}

/// 表里指向的名字：数据节里的 CP932 字符串，空字符串报错（空指针才是没有）。
fn name(img: &Image, p: u32, at: u32) -> Result<String> {
    let b = img.c_string(p).with_context(|| {
        trf!("记录 {:08X} 里的 {:08X} 不指向数据节里的字符串", "{:08X} in record {:08X} does not point to a string in a data section", p, at)
    })?;
    if b.is_empty() || text::undecodable(b, Codepage::Cp932) != 0 {
        bail!("{}", trf!("记录 {:08X} 里的 {:08X} 是空字符串或不是 CP932", "{:08X} in record {:08X} is empty or not CP932", p, at));
    }
    Ok(text::decode(b, Codepage::Cp932))
}
