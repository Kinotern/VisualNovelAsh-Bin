//! `env.ini`：环境设置（Start.exe 48B150；v05.4 及以前的分类声音段在那一代 Start.exe 的 458B60）。
//!
//! 字段按落盘顺序列在 [`FIELDS`] 里。布局有两处随引擎版本不同（params.dat 文件头的版本号）：
//! - 声音段：v05.4 及以前是“分类”布局（纯位置，没有名字），v05.5 起是“分组”布局（带名字）；
//! - 已读文字变色开关（1 字节）：v05.6 起才有。
//!
//! 核实过的版本（[`Profile::for_params_version`]，BB 01～18 的主程序和存档核对过）只按版本号定，读不通就报错；
//! 别的版本逐个布局试，正好读完、编得回原样的唯一一种才认（[`Env::parse_for`]）。引擎写这个文件时不截断旧的，末尾的残留原样保留。
//!
//! 有几个填充字节是原程序没初始化的内存（内容随机），原样保留。字符串是 exe 当时的代码页
//! （原版 cp932，汉化版 gbk），按字节原样保存。

use std::fmt::Write as _;

use anyhow::{Context, Result, bail};

use super::{Doc, check_table_keys, cstr, encode_str, hex, int, quote, ranged, show, tail_line};
use crate::io::{Reader, Writer};
use crate::text::Codepage;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoundLayout {
    /// 引擎 v05.5 起：主音量 / 按角色 / 按种类，都带名字。
    Grouped,
    /// 引擎 v05.4 及以前：按位置排列的分类表。
    Categorized,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Profile {
    pub sound: SoundLayout,
    /// 有没有“已读文字变色”开关字节。
    pub read_color: bool,
}

impl Profile {
    /// 引擎版本（params.dat 文件头 `[SCR-PARAMS]v05.6` 里的版本号）对应的布局：
    /// v05.4 是分类布局、没有已读变色字节；v05.5 改成分组布局；v05.6～v05.8 加了已读变色字节。别的版本没有核实过，报错。
    pub fn for_params_version(header: &str) -> Result<Self> {
        Ok(match crate::params::Version::from_header(header)?.0 {
            54 => Self { sound: SoundLayout::Categorized, read_color: false },
            55 => Self { sound: SoundLayout::Grouped, read_color: false },
            56..=58 => Self { sound: SoundLayout::Grouped, read_color: true },
            _ => bail!(
                "{}",
                trf!(
                    "{header} 的 env.ini 是哪种布局没有核实过（只有 v05.4～v05.8）",
                    "the env.ini layout of {header} has not been verified (only v05.4–v05.8)"
                )
            ),
        })
    }

    fn describe(self) -> &'static str {
        match (self.sound, self.read_color) {
            (SoundLayout::Categorized, false) => tr!("声音分类布局（引擎 v05.4 及以前）", "the categorized sound layout (engine v05.4 and earlier)"),
            (SoundLayout::Categorized, true) => tr!("声音分类布局、带已读变色字节", "the categorized sound layout with the read-color byte"),
            (SoundLayout::Grouped, false) => {
                tr!("声音分组布局、没有已读变色字节（引擎 v05.5）", "the grouped sound layout without the read-color byte (engine v05.5)")
            }
            (SoundLayout::Grouped, true) => tr!("声音分组布局（引擎 v05.6 起）", "the grouped sound layout (engine v05.6 onward)"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum F {
    U8,
    U32,
    /// 以十六进制显示的 u32（颜色）。
    Color,
    /// 2 个未初始化的填充字节。
    Pad,
    Str,
    /// u32 n + n × {宽, 高, 色深, 刷新率}。
    Modes,
    Sound,
    /// 只在 `read_color` 布局里存在的 u8。
    ReadColorFlag,
}

struct Field {
    section: &'static str,
    key: &'static str,
    f: F,
    note: &'static str,
    note_en: &'static str,
}

impl Field {
    fn note(&self) -> &'static str {
        tr!(self.note, self.note_en)
    }
}

const fn fd(section: &'static str, key: &'static str, f: F, note: &'static str, note_en: &'static str) -> Field {
    Field { section, key, f, note, note_en }
}

const PAD_NOTE: (&str, &str) = ("未初始化的填充字节（随机），原样保留", "uninitialized padding bytes (random), kept as is");

/// 落盘顺序（与对象内的偏移顺序不同）。
const FIELDS: &[Field] = &[
    fd(
        "display",
        "skip_startup",
        F::U8,
        "不显示启动设置对话框（起動設定ダイアログを表示しない）",
        "don't show the startup settings dialog (起動設定ダイアログを表示しない)",
    ),
    fd("display", "window", F::U8, "1 = 窗口，0 = 全屏", "1 = windowed, 0 = fullscreen"),
    fd("display", "pad", F::Pad, PAD_NOTE.0, PAD_NOTE.1),
    fd("display", "renderer", F::U32, "描画方式：1 = DirectX，2 = OpenGL，0 = API", "renderer: 1 = DirectX, 2 = OpenGL, 0 = API"),
    fd("display", "scale", F::U32, "缩放（引擎 v05.5 及以前用）", "scaling (used by engine v05.5 and earlier)"),
    fd(
        "display",
        "modes",
        F::Modes,
        "显示模式表 [宽, 高, 色深, 刷新率]（引擎 v05.5 及以前用）",
        "display mode table [width, height, color depth, refresh rate] (used by engine v05.5 and earlier)",
    ),
    fd("sound", "", F::Sound, "", ""),
    fd(
        "text",
        "speed",
        F::U32,
        "文字显示速度：0 = 一下全出，1 = 每帧 2 字，2 = 每帧 1 字，3 = 每 3 帧 1 字，4 = 每 5 帧 1 字",
        "text speed: 0 = instant, 1 = 2 chars per frame, 2 = 1 char per frame, 3 = 1 char per 3 frames, 4 = 1 char per 5 frames",
    ),
    fd(
        "text",
        "flags",
        F::U32,
        "按位相加：1 = 只跳过已读（未読文章をスキップする 关），2 = 跳过中消除语音，4 = 进到下一句时消除语音，8 = 选项 / 地图选择后继续跳过，16 = 播放语音时隐藏文字框，32 = 跳过中消除音效",
        "bit flags, add together: 1 = skip read text only (未読文章をスキップする off), 2 = stop voice while skipping, 4 = stop voice on next line, 8 = keep skipping after choices / map selection, 16 = hide the text box while voice plays, 32 = stop sound effects while skipping",
    ),
    fd(
        "text",
        "auto_speed",
        F::U32,
        "自动模式等待：每句等 字数（不足 30 按 30）× 这个数 帧",
        "auto mode wait: each line waits (character count, at least 30) × this many frames",
    ),
    fd(
        "name",
        "skip_input",
        F::U8,
        "开始新游戏时不弹出改名对话框（名前変更ダイアログを表示しない）",
        "don't show the name entry dialog when starting a new game (名前変更ダイアログを表示しない)",
    ),
    fd("name", "given", F::Str, "主角名", "protagonist's given name"),
    fd("name", "family", F::Str, "主角姓", "protagonist's family name"),
    fd("window", "color1", F::Color, "文字框 1 背景色（0xBBGGRR；0xFFFFFFFF = 未设置）", "text box 1 background color (0xBBGGRR; 0xFFFFFFFF = unset)"),
    fd("window", "alpha1", F::U32, "文字框 1 不透明度 0～255", "text box 1 opacity 0-255"),
    fd("window", "color2", F::Color, "文字框 2 背景色", "text box 2 background color"),
    fd("window", "alpha2", F::U32, "文字框 2 不透明度 0～255", "text box 2 opacity 0-255"),
    fd("font", "shadow", F::U8, "文字阴影", "text shadow"),
    fd("font", "antialias", F::U8, "抗锯齿", "antialiasing"),
    fd("font", "pad", F::Pad, PAD_NOTE.0, PAD_NOTE.1),
    fd("font", "color", F::Color, "文字颜色（0xBBGGRR）", "text color (0xBBGGRR)"),
    fd("font", "read_color", F::Color, "已读文字颜色（0xBBGGRR）", "read text color (0xBBGGRR)"),
    fd("font", "read_color_on", F::ReadColorFlag, "已读文字变色", "color read text differently"),
    fd("misc", "animation", F::U8, "播放动画演出（0 = アニメーションを停止する）", "play animations (0 = アニメーションを停止する)"),
    fd(
        "misc",
        "choice_animation",
        F::U8,
        "显示选项时也播放动画（0 = 選択肢表示中のアニメーションを停止する）",
        "keep animations playing while choices are shown (0 = 選択肢表示中のアニメーションを停止する)",
    ),
    fd("misc", "effects", F::U8, "使用画面效果（0 = 画面エフェクトを使用しない）", "use screen effects (0 = 画面エフェクトを使用しない)"),
    fd(
        "misc",
        "effect_speed",
        F::U32,
        "画面效果速度 0～3（每步移动 4 / 8 / 16 / 32，越大越快）",
        "screen effect speed 0-3 (4 / 8 / 16 / 32 per step; higher is faster)",
    ),
    fd("misc", "voice_loop", F::U8, "语音循环播放（音声をループして再生する）", "loop voice playback (音声をループして再生する)"),
    fd("save", "thumbnail", F::U8, "存档时生成缩略图（セーブする時サムネイルを作成する）", "create a thumbnail when saving (セーブする時サムネイルを作成する)"),
    fd("save", "history", F::U8, "存档时保存履历（メッセージ履歴をセーブする）", "save the message history with saves (メッセージ履歴をセーブする)"),
    fd(
        "save",
        "auto_save",
        F::U8,
        "出现选项时自动存档（選択肢が表示する時に自動でセーブする）",
        "auto-save when choices appear (選択肢が表示する時に自動でセーブする)",
    ),
    fd("confirm", "save", F::U8, "保存前确认", "confirm before saving"),
    fd("confirm", "load", F::U8, "读取前确认", "confirm before loading"),
    fd("confirm", "quick_save", F::U8, "快速保存前确认", "confirm before quick save"),
    fd("confirm", "quick_load", F::U8, "快速读取前确认", "confirm before quick load"),
    fd("confirm", "overwrite", F::U8, "覆盖存档前确认", "confirm before overwriting a save"),
    fd("confirm", "exit", F::U8, "退出游戏前确认", "confirm before exiting the game"),
    fd("confirm", "title", F::U8, "回到标题前确认", "confirm before returning to title"),
    fd("confirm", "reset", F::U8, "恢复默认设置前确认", "confirm before restoring default settings"),
    fd("confirm", "delete", F::U8, "删除存档前确认", "confirm before deleting a save"),
    fd("confirm", "delete_all", F::U8, "全部删除前确认", "confirm before deleting all"),
    fd(
        "misc",
        "reserved",
        F::U8,
        "保留：引擎不读这个字节，设置界面也不改它（新建时为 0）",
        "reserved: the engine never reads this byte and the settings screen never changes it (0 when created)",
    ),
    fd(
        "movie",
        "off",
        F::U8,
        "不播放动画影片（1 = 動画を再生する 关；脚本 program 8 据此跳过影片）",
        "don't play movies (1 = 動画を再生する off; script program 8 skips movies based on this)",
    ),
    fd("movie", "mute", F::U8, "影片静音（1 = “動画”音量关）", "mute movies (1 = \"動画\" volume off)"),
    fd("movie", "pad", F::Pad, PAD_NOTE.0, PAD_NOTE.1),
    fd("movie", "volume", F::U32, "影片音量 0～100", "movie volume 0-100"),
    fd("misc", "right_click", F::U32, "右键：0 = 显示菜单，1 = 隐藏文字框", "right click: 0 = show menu, 1 = hide text box"),
];

/// 输出时各节的顺序和说明：(节名, 中文, 英文)。
const SECTIONS: &[(&str, &str, &str)] = &[
    ("display", "画面", "display"),
    ("sound", "声音", "sound"),
    ("text", "文字与跳过", "text and skipping"),
    ("name", "主角名字", "protagonist name"),
    ("window", "文字框", "text box"),
    ("font", "文字", "text"),
    ("misc", "其他", "miscellaneous"),
    ("save", "存档", "saving"),
    ("confirm", "确认对话框（1 = 弹出确认）", "confirmation dialogs (1 = ask for confirmation)"),
    ("movie", "影片（开场动画等）", "movies (opening movie, etc.)"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Se {
    pub name: Vec<u8>,
    pub mute: u8,
    pub volume: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Character {
    pub using: u8,
    pub name: Vec<u8>,
    pub display: u8,
    pub se: Vec<Se>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Child {
    pub mute: u8,
    pub volume: u32,
    pub disp: u8,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub kind: u32,
    pub mute: u8,
    pub volume: u32,
    /// 只有 kind = 2（分类）有。
    pub children: Vec<Child>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Sound {
    Grouped { master: Vec<Se>, character_using: u8, characters: Vec<Character>, types: Vec<Se> },
    Categorized(Vec<Entry>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum V {
    Int(u32),
    Bytes(Vec<u8>),
    Modes(Vec<[u32; 4]>),
    None,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Env {
    pub profile: Profile,
    values: Vec<V>,
    pub sound: Sound,
    pub tail: Vec<u8>,
}

fn count(r: &mut Reader<'_>, each: usize, what: &str) -> Result<usize> {
    let n = r.u32()? as usize;
    if n.saturating_mul(each) > r.remaining() {
        bail!("{}", trf!("{what}个数 {n} 不合理", "{what} count {n} is implausible"));
    }
    Ok(n)
}

fn se(r: &mut Reader<'_>) -> Result<Se> {
    Ok(Se { name: cstr(r)?, mute: r.u8()?, volume: r.u32()? })
}

fn put_se(w: &mut Writer, s: &Se) {
    w.bytes(&s.name);
    w.u8(0);
    w.u8(s.mute);
    w.u32(s.volume);
}

fn sound(r: &mut Reader<'_>, layout: SoundLayout) -> Result<Sound> {
    Ok(match layout {
        SoundLayout::Grouped => {
            let n = count(r, 6, tr!("主音量", "master volume"))?;
            let master = (0..n).map(|_| se(r)).collect::<Result<_>>()?;
            let character_using = r.u8()?;
            let n = count(r, 7, tr!("角色", "character"))?;
            let mut characters = Vec::with_capacity(n);
            for _ in 0..n {
                let using = r.u8()?;
                let name = cstr(r)?;
                let display = r.u8()?;
                let m = count(r, 6, tr!("角色音效", "character sound"))?;
                let se = (0..m).map(|_| se(r)).collect::<Result<_>>()?;
                characters.push(Character { using, name, display, se });
            }
            let n = count(r, 6, tr!("音效种类", "sound type"))?;
            let types = (0..n).map(|_| se(r)).collect::<Result<_>>()?;
            Sound::Grouped { master, character_using, characters, types }
        }
        SoundLayout::Categorized => {
            let n = count(r, 9, tr!("声音分类", "sound category"))?;
            let mut entries = Vec::with_capacity(n);
            for _ in 0..n {
                let kind = r.u32()?;
                let mute = r.u8()?;
                let volume = r.u32()?;
                let children = if kind == 2 {
                    let c = count(r, 6, tr!("子项", "child entry"))?;
                    (0..c).map(|_| Ok(Child { mute: r.u8()?, volume: r.u32()?, disp: r.u8()? })).collect::<Result<_>>()?
                } else {
                    Vec::new()
                };
                entries.push(Entry { kind, mute, volume, children });
            }
            Sound::Categorized(entries)
        }
    })
}

fn put_sound(w: &mut Writer, s: &Sound) {
    match s {
        Sound::Grouped { master, character_using, characters, types } => {
            w.u32(master.len() as u32);
            master.iter().for_each(|s| put_se(w, s));
            w.u8(*character_using);
            w.u32(characters.len() as u32);
            for c in characters {
                w.u8(c.using);
                w.bytes(&c.name);
                w.u8(0);
                w.u8(c.display);
                w.u32(c.se.len() as u32);
                c.se.iter().for_each(|s| put_se(w, s));
            }
            w.u32(types.len() as u32);
            types.iter().for_each(|s| put_se(w, s));
        }
        Sound::Categorized(entries) => {
            w.u32(entries.len() as u32);
            for e in entries {
                w.u32(e.kind);
                w.u8(e.mute);
                w.u32(e.volume);
                if e.kind == 2 {
                    w.u32(e.children.len() as u32);
                    for c in &e.children {
                        w.u8(c.mute);
                        w.u32(c.volume);
                        w.u8(c.disp);
                    }
                }
            }
        }
    }
}

impl Env {
    fn parse_with(bytes: &[u8], profile: Profile) -> Result<Self> {
        let mut r = Reader::new(bytes);
        let mut values = Vec::with_capacity(FIELDS.len());
        let mut snd = None;
        for f in FIELDS {
            let v = (|| -> Result<V> {
                Ok(match f.f {
                    F::U8 => V::Int(u32::from(r.u8()?)),
                    F::U32 | F::Color => V::Int(r.u32()?),
                    F::Pad => V::Bytes(r.take(2)?.to_vec()),
                    F::Str => V::Bytes(cstr(&mut r)?),
                    F::Modes => {
                        let n = count(&mut r, 16, tr!("显示模式", "display mode"))?;
                        V::Modes((0..n).map(|_| Ok([r.u32()?, r.u32()?, r.u32()?, r.u32()?])).collect::<Result<_>>()?)
                    }
                    F::Sound => {
                        snd = Some(sound(&mut r, profile.sound)?);
                        V::None
                    }
                    F::ReadColorFlag if profile.read_color => V::Int(u32::from(r.u8()?)),
                    F::ReadColorFlag => V::None,
                })
            })()
            .with_context(|| {
                let (s, k, at) = (f.section, f.key, r.pos());
                trf!("{s}.{k}（0x{at:X} 附近）", "{s}.{k} (near 0x{at:X})")
            })?;
            values.push(v);
        }
        Ok(Self { profile, values, sound: snd.context(tr!("缺少声音段", "missing sound section"))?, tail: r.rest().to_vec() })
    }

    /// 按 `profile` 读；读不通报错（带读到哪个字段）。
    pub fn parse(bytes: &[u8], profile: Profile) -> Result<Self> {
        Self::parse_with(bytes, profile).with_context(|| trf!("env.ini 按{}解析失败", "failed to parse env.ini with {}", profile.describe()))
    }

    /// 按 params.dat 的版本读：核实过的版本（v05.4～v05.8，[`Profile::for_params_version`]）只按版本；别的版本逐个布局试，
    /// 读得通、正好读完（没有剩下的字节）、编得回原样的唯一一种才认，几种都行或都不行报错。
    pub fn parse_for(bytes: &[u8], header: &str) -> Result<Self> {
        if let Ok(p) = Profile::for_params_version(header) {
            return Self::parse(bytes, p);
        }
        let mut fits = Vec::new();
        for sound in [SoundLayout::Grouped, SoundLayout::Categorized] {
            for read_color in [true, false] {
                let p = Profile { sound, read_color };
                if let Some(e) = Self::parse_with(bytes, p).ok().filter(|e| e.tail.is_empty() && e.build() == bytes) {
                    fits.push(e);
                }
            }
        }
        match fits.len() {
            1 => Ok(fits.remove(0)),
            n => bail!(
                "{}",
                trf!(
                    "{header} 的 env.ini 布局没有核实过；逐个布局试，正好读完的有 {n} 种，定不下来",
                    "the env.ini layout of {header} is not verified; trying each layout, {n} read the file exactly, so it cannot be decided"
                )
            ),
        }
    }

    pub fn build(&self) -> Vec<u8> {
        let mut w = Writer::new();
        for (f, v) in FIELDS.iter().zip(&self.values) {
            match (f.f, v) {
                (F::U8 | F::ReadColorFlag, V::Int(x)) => w.u8(*x as u8),
                (F::U32 | F::Color, V::Int(x)) => w.u32(*x),
                (F::Pad, V::Bytes(b)) => w.bytes(b),
                (F::Str, V::Bytes(b)) => {
                    w.bytes(b);
                    w.u8(0);
                }
                (F::Modes, V::Modes(m)) => {
                    w.u32(m.len() as u32);
                    m.iter().flatten().for_each(|x| w.u32(*x));
                }
                (F::Sound, _) => put_sound(&mut w, &self.sound),
                _ => {}
            }
        }
        w.bytes(&self.tail);
        w.finish()
    }

    /// 主角名字的原始字节（玩家输入的名字按运行时的代码页存，声音名来自 params，两者编码可能不同）。
    pub fn strings(&self) -> Vec<&[u8]> {
        FIELDS
            .iter()
            .zip(&self.values)
            .filter(|(f, _)| f.f == F::Str)
            .filter_map(|(_, v)| match v {
                V::Bytes(b) => Some(b.as_slice()),
                _ => None,
            })
            .collect()
    }

    /// 声音设置里的名字（来自 params）。
    pub fn sound_strings(&self) -> Vec<&[u8]> {
        let mut out: Vec<&[u8]> = Vec::new();
        if let Sound::Grouped { master, characters, types, .. } = &self.sound {
            out.extend(master.iter().chain(types).map(|s| s.name.as_slice()));
            out.extend(characters.iter().map(|c| c.name.as_slice()));
            out.extend(characters.iter().flat_map(|c| &c.se).map(|s| s.name.as_slice()));
        }
        out
    }

    /// 主角名字（显示用）。
    pub fn names(&self, cp: Codepage) -> (String, String) {
        // 字段表里先名后姓。
        let mut names = self.strings().into_iter().map(|b| show(b, cp));
        let given = names.next().unwrap_or_default();
        (names.next().unwrap_or_default(), given)
    }

    /// `scp`：声音设置里名字的编码（见 `cmd::save` 的试法）。
    pub fn to_toml(&self, source: &str, cp: Codepage, scp: Codepage) -> String {
        let mut out = String::new();
        let _ = writeln!(
            out,
            "{}",
            trf!(
                "#! {source} —— 环境设置（vnab 导出，改完用 vnab params save import 写回）",
                "#! {source} — environment settings (exported by vnab; write back with vnab params save import after editing)"
            )
        );
        let _ = writeln!(
            out,
            "{}",
            tr!(
                "#! 标“推测”的含义来自引擎代码的推断，字节位置是确定的。\n",
                "#! Meanings marked \"guess\" are inferred from the engine code; the byte positions are certain.\n"
            )
        );
        let _ = writeln!(out, "[file]\nkind = \"env\"  # {}", tr!("文件种类，回写时据此识别", "file kind, used to identify it on write-back"));
        let sound = match self.profile.sound {
            SoundLayout::Grouped => "grouped",
            SoundLayout::Categorized => "categorized",
        };
        let _ = writeln!(
            out,
            "layout = \"{sound}\"  # {}",
            tr!(
                "声音段布局：grouped（引擎 v05.5 起）/ categorized（v05.4 及以前）",
                "sound section layout: grouped (engine v05.5 onward) / categorized (v05.4 and earlier)"
            )
        );
        let _ = writeln!(
            out,
            "read_color = {}  # {}",
            self.profile.read_color,
            tr!("有没有“已读文字变色”字节（引擎 v05.5 及以前没有）", "whether the \"color read text\" byte exists (absent in engine v05.5 and earlier)")
        );
        let _ = writeln!(
            out,
            "encoding = {}  # {}",
            quote(cp.name()),
            tr!("名字的编码（原版 cp932，汉化版 gbk）", "encoding of names (cp932 for the original, gbk for the Chinese patch)")
        );
        let _ = writeln!(
            out,
            "sound_encoding = {}  # {}",
            quote(scp.name()),
            tr!(
                "声音设置里名字的编码（主程序把 params.dat 里的名字转成的）",
                "encoding of names in the sound settings (converted by the main program from params.dat)"
            )
        );
        out.push_str(&tail_line(&self.tail));
        for (section, zh, en) in SECTIONS {
            let _ = writeln!(out, "\n[{section}]  # {}", tr!(*zh, *en));
            if *section == "sound" {
                self.sound_toml(&mut out, scp);
                continue;
            }
            for (f, v) in FIELDS.iter().zip(&self.values).filter(|(f, _)| f.section == *section) {
                let value = match (f.f, v) {
                    (_, V::None) => continue,
                    (F::Color, V::Int(x)) => format!("0x{x:08X}"),
                    (_, V::Int(x)) => x.to_string(),
                    (F::Str, V::Bytes(b)) => quote(&show(b, cp)),
                    (_, V::Bytes(b)) => quote(&hex(b)),
                    (_, V::Modes(m)) => format!("[{}]", m.iter().map(|x| format!("[{}, {}, {}, {}]", x[0], x[1], x[2], x[3])).collect::<Vec<_>>().join(", ")),
                };
                let _ = writeln!(out, "{} = {value}  # {}", f.key, f.note());
            }
        }
        out
    }

    fn sound_toml(&self, out: &mut String, cp: Codepage) {
        let se = |s: &Se| format!("{{ name = {}, mute = {}, volume = {} }}", quote(&show(&s.name, cp)), s.mute, s.volume);
        match &self.sound {
            Sound::Grouped { master, character_using, characters, types } => {
                let _ = writeln!(
                    out,
                    "{}",
                    tr!(
                        "#! mute：1 = 静音；volume：0～100。游戏按名字匹配，名字别改。",
                        "#! mute: 1 = muted; volume: 0-100. The game matches entries by name, so don't change the names."
                    )
                );
                let _ = writeln!(out, "master = [  # {}", tr!("主音量", "master volume"));
                master.iter().for_each(|s| {
                    let _ = writeln!(out, "  {},", se(s));
                });
                let _ = writeln!(out, "]");
                let _ = writeln!(out, "character_using = {character_using}  # {}", tr!("按角色调语音音量", "per-character voice volume"));
                let _ = writeln!(
                    out,
                    "characters = [  # {}",
                    tr!("各角色（using 启用、display 显示在设置页）", "characters (using = enabled, display = shown on the settings page)")
                );
                for c in characters {
                    let list: Vec<String> = c.se.iter().map(se).collect();
                    let _ = writeln!(
                        out,
                        "  {{ name = {}, using = {}, display = {}, se = [{}] }},",
                        quote(&show(&c.name, cp)),
                        c.using,
                        c.display,
                        list.join(", ")
                    );
                }
                let _ = writeln!(out, "]");
                let _ = writeln!(out, "types = [  # {}", tr!("按种类的音效音量", "sound effect volume by type"));
                types.iter().for_each(|s| {
                    let _ = writeln!(out, "  {},", se(s));
                });
                let _ = writeln!(out, "]");
            }
            Sound::Categorized(entries) => {
                let _ = writeln!(
                    out,
                    "{}",
                    tr!(
                        "#! 按位置对应：BGM、効果音、ループ効果音、音声（游戏里没有的分类跳过）。",
                        "#! Matched by position: BGM, 効果音, ループ効果音, 音声 (categories the game lacks are skipped)."
                    )
                );
                let _ = writeln!(
                    out,
                    "{}",
                    tr!(
                        "#! kind：0 基本、1 BGM、2 分类（带子项）；mute：1 = 静音；volume：0～100；disp：子项显示在设置页。",
                        "#! kind: 0 basic, 1 BGM, 2 category (with children); mute: 1 = muted; volume: 0-100; disp: child shown on the settings page."
                    )
                );
                let _ = writeln!(out, "entries = [");
                for e in entries {
                    let children = if e.kind == 2 {
                        let list: Vec<String> =
                            e.children.iter().map(|c| format!("{{ mute = {}, volume = {}, disp = {} }}", c.mute, c.volume, c.disp)).collect();
                        format!(", children = [{}]", list.join(", "))
                    } else {
                        String::new()
                    };
                    let _ = writeln!(out, "  {{ kind = {}, mute = {}, volume = {}{children} }},", e.kind, e.mute, e.volume);
                }
                let _ = writeln!(out, "]");
            }
        }
    }

    pub fn from_toml(text: &str) -> Result<Self> {
        Self::from_toml_with(text, None)
    }

    pub fn from_toml_with(text: &str, forced: Option<Codepage>) -> Result<Self> {
        let doc = Doc::parse(text)?;
        let allowed_sections: Vec<&str> = std::iter::once("file").chain(SECTIONS.iter().map(|(s, ..)| *s)).collect();
        doc.check_sections(&allowed_sections)?;
        doc.check_keys("file", &["kind", "layout", "read_color", "encoding", "sound_encoding", "tail"])?;
        let from_cp = doc.opt_encoding("encoding")?;
        let cp = match forced.or(from_cp) {
            Some(c) => c,
            None => {
                bail!("{}", tr!("缺少 [file] encoding（用 --encoding 指定写入编码）", "missing [file] encoding (give the output encoding with --encoding)"))
            }
        };
        let sound_layout = match doc.string("file", "layout")? {
            "grouped" => SoundLayout::Grouped,
            "categorized" => SoundLayout::Categorized,
            other => bail!(
                "{}",
                trf!("未知的 [file] layout = \"{other}\"（仅支持 grouped / categorized）", "[file] layout = \"{other}\" is unknown (grouped / categorized)")
            ),
        };
        let read_color =
            doc.value("file", "read_color")?.as_bool().context(tr!("[file] read_color 应为 true / false", "[file] read_color should be true / false"))?;
        let profile = Profile { sound: sound_layout, read_color };
        for (section, ..) in SECTIONS {
            if *section == "sound" {
                continue;
            }
            let allowed: Vec<&str> = FIELDS.iter().filter(|f| f.section == *section && (f.f != F::ReadColorFlag || read_color)).map(|f| f.key).collect();
            doc.check_keys(section, &allowed)?;
        }
        let mut values = Vec::with_capacity(FIELDS.len());
        for f in FIELDS {
            let at = format!("[{}] {}", f.section, f.key);
            values.push(match f.f {
                F::Sound => V::None,
                F::ReadColorFlag if !read_color => V::None,
                F::U8 | F::ReadColorFlag => V::Int(u32::from(ranged::<u8>(doc.int(f.section, f.key)?, &at)?)),
                F::U32 | F::Color => V::Int(ranged(doc.int(f.section, f.key)?, &at)?),
                F::Pad => {
                    let b = crate::io::unhex(doc.string(f.section, f.key)?).with_context(|| trf!("{at} 不是十六进制", "{at} is not hexadecimal"))?;
                    if b.len() != 2 {
                        bail!("{}", trf!("{at} 应为 2 字节", "{at} should be 2 bytes"));
                    }
                    V::Bytes(b)
                }
                F::Str => V::Bytes(encode_str(doc.string(f.section, f.key)?, from_cp, cp, true, &at)?),
                F::Modes => {
                    let list = doc.value(f.section, f.key)?.as_array().with_context(|| trf!("{at} 应为数组", "{at} should be an array"))?;
                    V::Modes(
                        list.iter()
                            .map(|m| {
                                let m = m
                                    .as_array()
                                    .filter(|m| m.len() == 4)
                                    .with_context(|| trf!("{at} 每项应为 4 个数", "{at}: each item should have 4 numbers"))?;
                                let mut x = [0u32; 4];
                                for (d, s) in x.iter_mut().zip(m) {
                                    *d = ranged(int(s, &at)?, &at)?;
                                }
                                Ok(x)
                            })
                            .collect::<Result<_>>()?,
                    )
                }
            });
        }
        let scp = doc.encoding("sound_encoding")?;
        let sound = read_sound(&doc, sound_layout, scp)?;
        Ok(Self { profile, values, sound, tail: doc.tail()? })
    }
}

fn read_sound(doc: &Doc, layout: SoundLayout, cp: Codepage) -> Result<Sound> {
    let field = |t: &toml::Table, k: &str, at: &str| -> Result<i64> {
        int(t.get(k).with_context(|| trf!("{at} 缺少 {k}", "{at} is missing {k}"))?, &format!("{at} {k}"))
    };
    let name = |t: &toml::Table, at: &str| -> Result<Vec<u8>> {
        let s = t.get("name").and_then(|v| v.as_str()).with_context(|| trf!("{at} 缺少 name", "{at} is missing name"))?;
        encode_str(s, Some(cp), cp, true, &format!("{at} name"))
    };
    let se_list = |v: &toml::Value, at: &str| -> Result<Vec<Se>> {
        v.as_array()
            .with_context(|| trf!("{at} 应为数组", "{at} should be an array"))?
            .iter()
            .map(|item| {
                let t = item.as_table().with_context(|| trf!("{at} 每项应为表", "{at}: each item should be a table"))?;
                check_table_keys(t, &["name", "mute", "volume"], at)?;
                Ok(Se { name: name(t, at)?, mute: ranged(field(t, "mute", at)?, at)?, volume: ranged(field(t, "volume", at)?, at)? })
            })
            .collect()
    };
    Ok(match layout {
        SoundLayout::Grouped => {
            doc.check_keys("sound", &["master", "character_using", "characters", "types"])?;
            let master = se_list(doc.value("sound", "master")?, "[sound] master")?;
            let character_using = ranged(doc.int("sound", "character_using")?, "[sound] character_using")?;
            let at = "[sound] characters";
            let characters = doc
                .value("sound", "characters")?
                .as_array()
                .with_context(|| trf!("{at} 应为数组", "{at} should be an array"))?
                .iter()
                .map(|item| {
                    let t = item.as_table().with_context(|| trf!("{at} 每项应为表", "{at}: each item should be a table"))?;
                    check_table_keys(t, &["name", "using", "display", "se"], at)?;
                    Ok(Character {
                        using: ranged(field(t, "using", at)?, at)?,
                        name: name(t, at)?,
                        display: ranged(field(t, "display", at)?, at)?,
                        se: se_list(t.get("se").with_context(|| trf!("{at} 缺少 se", "{at} is missing se"))?, at)?,
                    })
                })
                .collect::<Result<_>>()?;
            let types = se_list(doc.value("sound", "types")?, "[sound] types")?;
            Sound::Grouped { master, character_using, characters, types }
        }
        SoundLayout::Categorized => {
            doc.check_keys("sound", &["entries"])?;
            let at = "[sound] entries";
            let entries = doc
                .value("sound", "entries")?
                .as_array()
                .with_context(|| trf!("{at} 应为数组", "{at} should be an array"))?
                .iter()
                .map(|item| {
                    let t = item.as_table().with_context(|| trf!("{at} 每项应为表", "{at}: each item should be a table"))?;
                    let kind = ranged(field(t, "kind", at)?, at)?;
                    check_table_keys(t, if kind == 2 { &["kind", "mute", "volume", "children"] } else { &["kind", "mute", "volume"] }, at)?;
                    let children = match t.get("children") {
                        Some(list) => list
                            .as_array()
                            .with_context(|| trf!("{at} 的 children 应为数组", "{at} children should be an array"))?
                            .iter()
                            .map(|c| {
                                let ct = c.as_table().with_context(|| trf!("{at} children 每项应为表", "{at} children: each item should be a table"))?;
                                check_table_keys(ct, &["mute", "volume", "disp"], at)?;
                                Ok(Child {
                                    mute: ranged(field(ct, "mute", at)?, at)?,
                                    volume: ranged(field(ct, "volume", at)?, at)?,
                                    disp: ranged(field(ct, "disp", at)?, at)?,
                                })
                            })
                            .collect::<Result<_>>()?,
                        None if kind == 2 => bail!("{}", trf!("{at}：kind = 2 的分类缺少 children", "{at}: a kind = 2 category is missing children")),
                        None => Vec::new(),
                    };
                    Ok(Entry { kind, mute: ranged(field(t, "mute", at)?, at)?, volume: ranged(field(t, "volume", at)?, at)?, children })
                })
                .collect::<Result<_>>()?;
            Sound::Categorized(entries)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 样本里的 env.ini（游戏目录下任意一层的存档目录里）：按引擎版本的布局读得通，写回逐字节一致。
    #[test]
    #[ignore = "需要样本游戏目录（VNAB_PARAMS_SAMPLES）"]
    fn sample_layouts() {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            for p in std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()) {
                if p.is_dir() {
                    walk(&p, out);
                } else if p.file_name().is_some_and(|n| n.eq_ignore_ascii_case("env.ini")) {
                    out.push(p);
                }
            }
        }
        for g in crate::samples::games() {
            let mut files = Vec::new();
            walk(&g, &mut files);
            let profile = Profile::for_params_version(&crate::params::Params::load(&g).unwrap().header).unwrap();
            for f in files {
                let bytes = std::fs::read(&f).unwrap();
                let e = Env::parse(&bytes, profile).unwrap_or_else(|e| panic!("{}: {e:#}", f.display()));
                assert_eq!(e.build(), bytes, "{}", f.display());
                eprintln!("{} {} → {:?}，余 {}", crate::samples::short(&g), f.strip_prefix(&g).unwrap().display(), profile, e.tail.len());
            }
        }
    }

    /// 按字段表造一份最简单的 env.ini。
    fn sample(profile: Profile) -> Vec<u8> {
        let mut w = Writer::new();
        for f in FIELDS {
            match f.f {
                F::U8 => w.u8(1),
                F::U32 => w.u32(2),
                F::Color => w.u32(0x00FF_FFFF),
                F::Pad => w.bytes(&[0x8C, 0x00]),
                F::Str => w.bytes(b"\x93\xFA\x96\xEC\0"),
                F::Modes => {
                    w.u32(1);
                    [1024u32, 768, 32, 60].iter().for_each(|x| w.u32(*x));
                }
                F::Sound => put_sound(
                    &mut w,
                    &match profile.sound {
                        SoundLayout::Grouped => Sound::Grouped {
                            master: vec![Se { name: b"BGM".to_vec(), mute: 0, volume: 40 }],
                            character_using: 1,
                            characters: vec![Character {
                                using: 1,
                                name: b"A".to_vec(),
                                display: 1,
                                se: vec![Se { name: b"x".to_vec(), mute: 0, volume: 100 }],
                            }],
                            types: vec![],
                        },
                        SoundLayout::Categorized => Sound::Categorized(vec![
                            Entry { kind: 1, mute: 0, volume: 40, children: vec![] },
                            Entry { kind: 2, mute: 1, volume: 70, children: vec![Child { mute: 0, volume: 100, disp: 1 }] },
                        ]),
                    },
                ),
                F::ReadColorFlag if profile.read_color => w.u8(1),
                F::ReadColorFlag => {}
            }
        }
        w.finish()
    }

    const LAYOUTS: [Profile; 3] = [
        Profile { sound: SoundLayout::Categorized, read_color: false },
        Profile { sound: SoundLayout::Grouped, read_color: false },
        Profile { sound: SoundLayout::Grouped, read_color: true },
    ];

    /// 每种布局往返；末尾的残留原样保留；按别的布局读不通就报错，不换着试。
    #[test]
    fn round_trip_all_layouts() {
        for p in LAYOUTS {
            let mut bytes = sample(p);
            assert_eq!(Env::parse(&bytes, p).unwrap().profile, p);
            assert!(Env::parse(&bytes[..bytes.len() - 1], p).is_err());
            bytes.extend([0xAB, 0xCD]);
            let e = Env::parse(&bytes, p).unwrap();
            assert_eq!((e.tail.len(), e.build()), (2, bytes.clone()));
            let text = e.to_toml("env.ini", Codepage::Cp932, Codepage::Cp932);
            assert_eq!(Env::from_toml(&text).unwrap().build(), bytes, "{p:?}");
            for key in ["encoding", "sound_encoding", "layout", "read_color"] {
                let without: String = text.lines().filter(|l| !l.starts_with(&format!("{key} = "))).map(|l| format!("{l}\n")).collect();
                assert!(Env::from_toml(&without).is_err(), "{key}");
            }
        }
        // 新布局的文件按旧布局（少一个字节）读：后面的字段会错位，长度不够时报错。
        assert!(Env::parse(&sample(LAYOUTS[0]), LAYOUTS[2]).is_err());
    }

    /// 核实过的版本只按版本读（读不通报错）；没核实过的版本逐个布局试，正好读完、编得回原样的唯一一种才认。
    #[test]
    fn layout_probed_for_unverified_versions() {
        for p in LAYOUTS {
            let bytes = sample(p);
            assert_eq!(Env::parse_for(&bytes, "[SCR-PARAMS]v05.3").unwrap().profile, p);
        }
        assert_eq!(Env::parse_for(&sample(LAYOUTS[2]), "[SCR-PARAMS]v05.8").unwrap().profile, LAYOUTS[2]);
        assert!(Env::parse_for(&sample(LAYOUTS[0]), "[SCR-PARAMS]v05.8").is_err());
    }

    /// 引擎版本号 → 布局：v05.4 分类布局，v05.5 分组、没有已读变色，v05.6～v05.8 都有；没核实过的版本报错。
    #[test]
    fn layout_by_engine_version() {
        let p = |h: &str| Profile::for_params_version(h).map(|p| (p.sound, p.read_color)).ok();
        assert_eq!(p("[SCR-PARAMS]v05.4"), Some((SoundLayout::Categorized, false)));
        assert_eq!(p("[SCR-PARAMS]v05.5"), Some((SoundLayout::Grouped, false)));
        assert_eq!(p("[SCR-PARAMS]v05.6"), Some((SoundLayout::Grouped, true)));
        assert_eq!(p("[SCR-PARAMS]v05.8"), Some((SoundLayout::Grouped, true)));
        for bad in ["[SCR-PARAMS]v02", "[SCR-PARAMS]v05.3", "[SCR-PARAMS]v05.9", "[SCR-PARAMS]"] {
            assert_eq!(p(bad), None, "{bad}");
        }
    }
}
