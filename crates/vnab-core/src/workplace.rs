//! 工作目录（workplace）的结构：所有引擎、宿主共享同一套路径契约。
//! 工作目录里的路径只从这里取（常量、[`Text`]、[`gallery`]……），引擎和宿主都不自己拼目录名
//! （守卫测试 `crates/vnab-core/tests/architecture.rs` 的 `workplace_paths_come_from_one_place`）。
//!
//! ```text
//! workplace\
//! ├─ archive\unpack\<封包>\<成员>        原样解包
//! ├─ archive\out\<封包>                  回封的封包、要放回游戏目录的散文件（唯一出口）
//! ├─ scr\{txt,wk,src,out}               反汇编原稿 / 工作稿 / 反编译源码 / 编回的单个脚本
//! ├─ msg\{txt,wk}                       双行文本（◇◆）原稿 / 翻译工作稿
//! ├─ data\{txt,wk}                      数据表文本原稿 / 工作稿
//! ├─ cfg\{txt,wk,out}                   配置文本原稿 / 工作稿 / 编回的配置
//! ├─ pic\{png,fix_pre,fix_do,fix_finish,new,layers}
//! ├─ gallery\{sprite,cg,other}          查看器导出，对应查看器三页
//! ├─ save\{txt,wk,out}                  存档文本原稿 / 工作稿 / 压回的存档
//! ├─ model\{unpack,txt,wk,out,flow}     模型包原样拆开 / TOML 原稿 / 工作稿 / 编回的包 / 信息流
//! ├─ port\                              移植数据包
//! └─ analysis\{exe.toml,natives.toml,names.txt}
//! ```
//!
//! 文本类（[`Text`]）的规矩：导出写 `txt`（覆盖）；回编、回注、压回读 `wk`；`wk` 里没有的文件先从 `txt` 复制一份
//! （[`wk_dir`]、[`wk_file`]，控制台记一条），`wk` 里已有的绝不覆盖；两边都没有报错。旧的目录名一律不读。

use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::Task;
use crate::engine::Shelf;
use crate::log::{Cat, Line, items};

/// 游戏的默认工作目录：`<游戏目录>\workplace`（游戏目录里唯一能写的地方）。
#[must_use]
pub fn default_for(root: &Path) -> PathBuf {
    root.join("workplace")
}

/// 工作目录里的一个位置（相对工作目录的几段名字）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Dir(&'static [&'static str]);

impl Dir {
    /// 在工作目录 `work` 下的完整路径。
    #[must_use]
    pub fn under(self, work: &Path) -> PathBuf {
        let mut p = work.to_path_buf();
        p.extend(self.0);
        p
    }

    /// 相对工作目录的写法：`archive\out`。
    #[must_use]
    pub fn rel(self) -> String {
        self.0.join("\\")
    }

    /// 菜单、帮助里的写法：`workplace\archive\out`。
    #[must_use]
    pub fn note(self) -> String {
        format!("workplace\\{}", self.rel())
    }

    /// 各段名字。
    #[must_use]
    pub fn parts(self) -> &'static [&'static str] {
        self.0
    }
}

/// 原样解包：`archive\unpack\<封包>\<成员>`。
pub const ARCHIVE_UNPACK: Dir = Dir(&["archive", "unpack"]);
/// 最终产物：`archive\out\<封包>`（回封的封包，以及要放回游戏目录的散文件）。
pub const ARCHIVE_OUT: Dir = Dir(&["archive", "out"]);
/// 反编译源码（只供阅读）：`scr\src\<封包>\<成员>`。
pub const SCR_SRC: Dir = Dir(&["scr", "src"]);
/// 编回的单个脚本（未封包）：`scr\out\<封包>\<成员>`。
pub const SCR_OUT: Dir = Dir(&["scr", "out"]);
/// 编回的配置：`cfg\out\<文件>`。
pub const CFG_OUT: Dir = Dir(&["cfg", "out"]);
/// 压回的存档：`save\out\<存档>`。
pub const SAVE_OUT: Dir = Dir(&["save", "out"]);
/// ① 转换出来的 PNG（全部）：`pic\png\<封包>\<成员>.png`。
pub const PIC_PNG: Dir = Dir(&["pic", "png"]);
/// ② 挑出来要修的图（用户从 png 复制；工具只建目录）。
pub const PIC_FIX_PRE: Dir = Dir(&["pic", "fix_pre"]);
/// ③ 修图的工作文件（PSD 等，用户自己的；工具只建目录，不读）。
pub const PIC_FIX_DO: Dir = Dir(&["pic", "fix_do"]);
/// ④ 修好后导出的 PNG（用户放）：`pic\fix_finish\<封包>\<成员>.png`。
pub const PIC_FIX_FINISH: Dir = Dir(&["pic", "fix_finish"]);
/// ⑤ fix_finish 转回引擎格式的图：`pic\new\<封包>\<成员>`；回封读这里，查看器、预览优先显示它。
pub const PIC_NEW: Dir = Dir(&["pic", "new"]);
/// 分层图的单层和合成（只供查看）：`pic\layers\<成员>\`。
pub const PIC_LAYERS: Dir = Dir(&["pic", "layers"]);
/// 修图预览输出：`pic\preview\<封包>\<成员>`。
pub const PIC_PREVIEW: Dir = Dir(&["pic", "preview"]);
/// 导出的音频原稿：`audio\raw\<封包>\<成员>`。
pub const AUDIO_RAW: Dir = Dir(&["audio", "raw"]);
/// 替换用的音频：`audio\new\<封包>\<成员>`。
pub const AUDIO_NEW: Dir = Dir(&["audio", "new"]);
/// 动态模型（Live2D 的包）原样拆开：`model\unpack\<封包>\<成员>\<包里的文件>`。
pub const MODEL_UNPACK: Dir = Dir(&["model", "unpack"]);
/// 编回的模型包（未封包）：`model\out\<封包>\<成员>`；回封写 `archive\out`。
pub const MODEL_OUT: Dir = Dir(&["model", "out"]);
/// 模型的信息流（参数 → 变形器 → 网格……，只供查看）：`model\flow\<封包>\<成员>.toml`。
pub const MODEL_FLOW: Dir = Dir(&["model", "flow"]);
/// 移植数据包。
pub const PORT: Dir = Dir(&["port"]);
/// 主程序里写死的数据。
pub const ANALYSIS_EXE: Dir = Dir(&["analysis", "exe.toml"]);
/// 宿主函数表。
pub const ANALYSIS_NATIVES: Dir = Dir(&["analysis", "natives.toml"]);
/// 封包文件名名单（每行 `哈希:名字`）。
pub const ANALYSIS_NAMES: Dir = Dir(&["analysis", "names.txt"]);

/// 查看器导出的根：`gallery`（下面按页分，见 [`gallery`]）。
pub const GALLERY: Dir = Dir(&["gallery"]);

/// 查看器导出：`gallery\{sprite,cg,other}`，对应查看器三页（[`Shelf`]）。
#[must_use]
pub fn gallery(shelf: Shelf) -> Dir {
    match shelf {
        Shelf::Sprite => Dir(&["gallery", "sprite"]),
        Shelf::Cg => Dir(&["gallery", "cg"]),
        Shelf::Other => Dir(&["gallery", "other"]),
    }
}

/// 六类文本：各有 `txt`（导出的原稿，重新导出会覆盖）和 `wk`（工作稿，回编 / 回注 / 压回读这里）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Text {
    /// 模型（Live2D 的 moc3、各种 JSON）：`model\txt\<封包>\<成员>\<包里的文件>.toml`。
    Model,
    /// 反汇编：`scr\txt\<封包>\<成员>.txt`。
    Scr,
    /// 双行文本（◇◆）：`msg\txt\<封包>\<成员>.txt`。
    Msg,
    /// 数据表：`data\txt\<封包>\<成员>.toml`。
    Data,
    /// 配置：`cfg\txt\<文件>.toml`。
    Cfg,
    /// 存档：`save\txt\<存档>.toml`。
    Save,
}

impl Text {
    pub const ALL: [Self; 6] = [Self::Scr, Self::Msg, Self::Data, Self::Cfg, Self::Save, Self::Model];

    /// 导出的原稿。
    #[must_use]
    pub fn txt(self) -> Dir {
        match self {
            Self::Model => Dir(&["model", "txt"]),
            Self::Scr => Dir(&["scr", "txt"]),
            Self::Msg => Dir(&["msg", "txt"]),
            Self::Data => Dir(&["data", "txt"]),
            Self::Cfg => Dir(&["cfg", "txt"]),
            Self::Save => Dir(&["save", "txt"]),
        }
    }

    /// 工作稿。
    #[must_use]
    pub fn wk(self) -> Dir {
        match self {
            Self::Model => Dir(&["model", "wk"]),
            Self::Scr => Dir(&["scr", "wk"]),
            Self::Msg => Dir(&["msg", "wk"]),
            Self::Data => Dir(&["data", "wk"]),
            Self::Cfg => Dir(&["cfg", "wk"]),
            Self::Save => Dir(&["save", "wk"]),
        }
    }
}

/// 相对路径接到 `base` 下；绝对路径、`..`、Windows 非法字符与保留设备名段报错（成员名不能写到目录外面）。
pub fn join_rel(base: &Path, rel: impl AsRef<Path>) -> Result<PathBuf> {
    let rel = rel.as_ref();
    let mut out = base.to_path_buf();
    for c in rel.components() {
        match c {
            Component::Normal(n) => {
                crate::fsx::check_path_part(&n.to_string_lossy()).with_context(|| crate::trf!("路径 {} 不能用", "the path {} is not usable", rel.display()))?;
                out.push(n);
            }
            Component::CurDir => {}
            _ => bail!("{}", crate::trf!("{} 会写到 {} 外面", "{} would leave {}", rel.display(), base.display())),
        }
    }
    Ok(out)
}

/// `/` 或 `\` 分隔的成员名接到 `base` 下（见 [`join_rel`]）。
pub fn join_member(base: &Path, member: &str) -> Result<PathBuf> {
    join_rel(base, member.split(['/', '\\']).filter(|s| !s.is_empty()).collect::<PathBuf>())
}

/// 目录下的文件（递归），相对路径；目录不存在时没有，读不了报错。
pub fn files_under(dir: &Path) -> Result<Vec<PathBuf>> {
    fn go(root: &Path, dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
        let rd = match std::fs::read_dir(dir) {
            Ok(rd) => rd,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(anyhow::Error::from(e).context(crate::trf!("无法读取目录 {}", "cannot read the folder {}", dir.display()))),
        };
        let mut list = Vec::new();
        for e in rd {
            let e = e.with_context(|| crate::trf!("无法读取目录 {}", "cannot read the folder {}", dir.display()))?;
            list.push((e.path(), e.file_type().with_context(|| e.path().display().to_string())?.is_dir()));
        }
        list.sort();
        for (p, is_dir) in list {
            if is_dir {
                go(root, &p, out)?;
            } else {
                out.push(p.strip_prefix(root)?.to_path_buf());
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    go(dir, dir, &mut out)?;
    Ok(out)
}

/// 回读前准备工作稿：`<txt>\<sub>` 里有、`<wk>\<sub>` 里没有的文件复制过去（已有的不动），复制了的在控制台记一条；
/// 返回 `<wk>\<sub>`。`sub` 空 = 整个目录。txt 和 wk 里都没有文件时报错。
pub fn wk_dir(work: &Path, text: Text, sub: &Path, task: &Task) -> Result<PathBuf> {
    let (txt, wk) = (join_rel(&text.txt().under(work), sub)?, join_rel(&text.wk().under(work), sub)?);
    let mut copied = 0;
    for rel in files_under(&txt)? {
        task.check()?;
        let dst = wk.join(&rel);
        if is_file(&dst)? {
            continue;
        }
        if copy_new(&txt.join(&rel), &dst)? {
            copied += 1;
        } else {
            anyhow::ensure!(is_file(&dst)?, "{}", crate::trf!("{} 不是普通文件", "{} is not a regular file", dst.display()));
        }
    }
    if copied > 0 {
        let line = crate::trf!(
            "工作稿里没有的 {} 从 {} 复制过来",
            "{} missing from the working copy copied from {}",
            items(copied, "个文件", "files"),
            text.txt().parts().join("/")
        );
        task.put(Line::info(Cat::Note, line).to(&wk, &[work]));
    }
    if files_under(&wk)?.is_empty() {
        bail!("{}", missing(work, text, sub));
    }
    Ok(wk)
}

/// 回读一个文件：`<wk>\<rel>`；wk 里没有时先从 `<txt>\<rel>` 复制一份（控制台记一条）。两边都没有报错。
pub fn wk_file(work: &Path, text: Text, rel: &Path, task: &Task) -> Result<PathBuf> {
    let (txt, wk) = (join_rel(&text.txt().under(work), rel)?, join_rel(&text.wk().under(work), rel)?);
    if is_file(&wk)? {
        return Ok(wk);
    }
    if !is_file(&txt)? {
        bail!("{}", missing(work, text, rel));
    }
    if copy_new(&txt, &wk)? {
        let line = crate::trf!("工作稿里没有，从 {} 复制过来", "Not in the working copy; copied from {}", text.txt().parts().join("/"));
        task.put(Line::info(Cat::Note, line).to(&wk, &[work]));
    } else {
        anyhow::ensure!(is_file(&wk)?, "{}", crate::trf!("{} 不是普通文件", "{} is not a regular file", wk.display()));
    }
    Ok(wk)
}

fn missing(work: &Path, text: Text, rel: &Path) -> String {
    let at = |d: Dir| {
        let p = d.under(work).join(rel);
        crate::log::path(&p, &[work])
    };
    crate::trf!("{} 和 {} 里都没有，先导出", "neither {} nor {} has it; export first", at(text.txt()), at(text.wk()))
}

/// 存在且是普通文件：只有“不存在”算没有，存在但不是普通文件（例如目录）或其他 IO 错误都报错。
fn is_file(p: &Path) -> Result<bool> {
    match std::fs::metadata(p) {
        Ok(m) if m.is_file() => Ok(true),
        Ok(_) => bail!("{}", crate::trf!("{} 不是普通文件", "{} is not a regular file", p.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(anyhow::Error::from(e).context(crate::trf!("无法读取 {}", "cannot read {}", p.display()))),
    }
}

fn copy_new(from: &Path, to: &Path) -> Result<bool> {
    crate::fsx::write_new(to, &crate::fsx::read(from)?)
}

/// 一张图在 `pic\png`、`pic\fix_finish` 里的文件名：`<成员>.png`（成员名整个保留，含扩展名，所以不会重名）。
#[must_use]
pub fn png_name(member: &str) -> String {
    format!("{member}.png")
}

/// `pic\png\<封包>\<成员>.png`。
pub fn pic_png(work: &Path, archive: &str, member: &str) -> Result<PathBuf> {
    join_member(&join_member(&PIC_PNG.under(work), archive)?, &png_name(member))
}

/// 多张一组的图（动画帧、包里的图层）在 `pic\png` 里的目录：`pic\png\<封包>\<成员>\`。
pub fn pic_png_dir(work: &Path, archive: &str, member: &str) -> Result<PathBuf> {
    join_member(&join_member(&PIC_PNG.under(work), archive)?, member)
}

/// `pic\new\<封包>\<成员>`。
pub fn pic_new(work: &Path, archive: &str, member: &str) -> Result<PathBuf> {
    join_member(&join_member(&PIC_NEW.under(work), archive)?, member)
}

/// 建好 `pic` 下用户要用的目录（png、fix_pre、fix_do、fix_finish、new）；工具不往 fix_pre、fix_do、fix_finish 里写。
pub fn make_pic_dirs(work: &Path) -> Result<()> {
    for d in [PIC_PNG, PIC_FIX_PRE, PIC_FIX_DO, PIC_FIX_FINISH, PIC_NEW] {
        crate::fsx::create_dir(&d.under(work))?;
    }
    Ok(())
}

/// 只看原图：查看器以 `pic viewer --orig` 启动时设的环境变量（值 `1`），只对那个查看器进程有效。
pub const ORIG_ENV: &str = "VNAB_VIEWER_ORIG";

/// 这个进程只看原图（[`ORIG_ENV`]）。
#[must_use]
pub fn originals_only() -> bool {
    std::env::var_os(ORIG_ENV).is_some_and(|v| v == "1")
}

/// 汉化后的图：`pic\new\<封包>\<成员>` 在就读出来（预览、查看器显示它）；没有、或只看原图（[`originals_only`]）时 None。
/// 读不了（不是“不存在”）报错。
pub fn localized(work: &Path, archive: &str, member: &str) -> Result<Option<Vec<u8>>> {
    if originals_only() {
        return Ok(None);
    }
    let p = pic_new(work, archive, member)?;
    match std::fs::read(&p) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(anyhow::Error::from(e).context(crate::trf!("无法读取 {}", "cannot read {}", p.display()))),
    }
}

/// 预览属性：显示的是 pic\new 里的汉化图。
#[must_use]
pub fn localized_note() -> String {
    crate::browse::prop(crate::tr!("显示", "Shown"), crate::trf!("{} 里的图", "the picture in {}", PIC_NEW.rel()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tmp(PathBuf);

    impl Tmp {
        fn new(tag: &str) -> Self {
            let p = std::env::temp_dir().join(format!("vnab-workplace-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&p);
            std::fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn paths() {
        let w = Path::new("W");
        assert_eq!(ARCHIVE_UNPACK.under(w), w.join("archive").join("unpack"));
        assert_eq!(ARCHIVE_OUT.rel(), r"archive\out");
        assert_eq!(ARCHIVE_OUT.note(), r"workplace\archive\out");
        assert_eq!(Text::Scr.txt().rel(), r"scr\txt");
        assert_eq!(Text::Msg.wk().rel(), r"msg\wk");
        assert_eq!(Text::Data.txt().rel(), r"data\txt");
        assert_eq!(Text::Cfg.wk().rel(), r"cfg\wk");
        assert_eq!(Text::Save.txt().rel(), r"save\txt");
        assert_eq!([Text::Model.txt().rel(), Text::Model.wk().rel()], [r"model\txt", r"model\wk"]);
        assert_eq!([MODEL_UNPACK.rel(), MODEL_OUT.rel(), MODEL_FLOW.rel()], [r"model\unpack", r"model\out", r"model\flow"]);
        assert_eq!([SCR_SRC.rel(), SCR_OUT.rel(), CFG_OUT.rel(), SAVE_OUT.rel()], [r"scr\src", r"scr\out", r"cfg\out", r"save\out"]);
        let pics = [PIC_PNG, PIC_FIX_PRE, PIC_FIX_DO, PIC_FIX_FINISH, PIC_NEW, PIC_LAYERS, PIC_PREVIEW].map(Dir::rel);
        assert_eq!(pics, [r"pic\png", r"pic\fix_pre", r"pic\fix_do", r"pic\fix_finish", r"pic\new", r"pic\layers", r"pic\preview"]);
        assert_eq!([AUDIO_RAW.rel(), AUDIO_NEW.rel()], [r"audio\raw", r"audio\new"]);
        assert_eq!(Shelf::ALL.map(|s| gallery(s).rel()), [r"gallery\sprite", r"gallery\cg", r"gallery\other"]);
        assert_eq!(
            [ANALYSIS_EXE.rel(), ANALYSIS_NATIVES.rel(), ANALYSIS_NAMES.rel(), PORT.rel()],
            [r"analysis\exe.toml", r"analysis\natives.toml", r"analysis\names.txt", "port"]
        );
        assert_eq!(pic_png(w, "data", "bg/a.tlg").unwrap(), PIC_PNG.under(w).join("data").join("bg").join("a.tlg.png"));
        assert_eq!(pic_new(w, "data", r"bg\a.tlg").unwrap(), PIC_NEW.under(w).join("data").join("bg").join("a.tlg"));
        assert!(pic_new(w, "data", "../x").is_err());
        assert!(join_rel(w, Path::new("/abs")).is_err());
    }

    /// txt → wk：wk 里没有的复制过去，已有的不覆盖；之后一直读 wk。
    #[test]
    fn wk_copies_missing_and_keeps_existing() {
        let t = Tmp::new("copy");
        let w = &t.0;
        let txt = Text::Msg.txt().under(w);
        crate::fsx::write(&txt.join("a").join("x.txt"), b"orig x").unwrap();
        crate::fsx::write(&txt.join("a").join("y.txt"), b"orig y").unwrap();
        let wk = Text::Msg.wk().under(w);
        crate::fsx::write(&wk.join("a").join("x.txt"), b"translated").unwrap();
        let got = wk_dir(w, Text::Msg, Path::new(""), &Task::silent()).unwrap();
        assert_eq!(got, wk);
        assert_eq!(std::fs::read(wk.join("a").join("x.txt")).unwrap(), b"translated");
        assert_eq!(std::fs::read(wk.join("a").join("y.txt")).unwrap(), b"orig y");
        // 重新导出（覆盖 txt）不影响 wk。
        crate::fsx::write(&txt.join("a").join("y.txt"), b"exported again").unwrap();
        wk_dir(w, Text::Msg, Path::new("a"), &Task::silent()).unwrap();
        assert_eq!(std::fs::read(wk.join("a").join("y.txt")).unwrap(), b"orig y");
    }

    /// 单个文件：wk 优先；没有就复制；两边都没有报错。
    #[test]
    fn wk_file_prefers_wk_and_errors_when_both_missing() {
        let t = Tmp::new("file");
        let w = &t.0;
        let rel = Path::new("sys.toml");
        assert!(wk_file(w, Text::Cfg, rel, &Task::silent()).is_err());
        assert!(wk_dir(w, Text::Cfg, Path::new(""), &Task::silent()).is_err());
        crate::fsx::write(&Text::Cfg.txt().under(w).join(rel), b"txt").unwrap();
        let p = wk_file(w, Text::Cfg, rel, &Task::silent()).unwrap();
        assert_eq!(p, Text::Cfg.wk().under(w).join(rel));
        assert_eq!(std::fs::read(&p).unwrap(), b"txt");
        std::fs::write(&p, b"edited").unwrap();
        crate::fsx::write(&Text::Cfg.txt().under(w).join(rel), b"txt 2").unwrap();
        assert_eq!(std::fs::read(wk_file(w, Text::Cfg, rel, &Task::silent()).unwrap()).unwrap(), b"edited");
        // 只有 wk（txt 删了）也能用。
        std::fs::remove_dir_all(Text::Cfg.txt().under(w)).unwrap();
        assert!(wk_file(w, Text::Cfg, rel, &Task::silent()).is_ok());
        assert!(wk_dir(w, Text::Cfg, Path::new(""), &Task::silent()).is_ok());
    }

    #[test]
    fn localized_reads_pic_new() {
        let t = Tmp::new("new");
        let w = &t.0;
        assert!(localized(w, "bg", "a.tlg").unwrap().is_none());
        crate::fsx::write(&pic_new(w, "bg", "a.tlg").unwrap(), b"zh").unwrap();
        assert_eq!(localized(w, "bg", "a.tlg").unwrap().as_deref(), Some(&b"zh"[..]));
        make_pic_dirs(w).unwrap();
        assert!(PIC_FIX_DO.under(w).is_dir() && PIC_FIX_FINISH.under(w).is_dir());
    }

    #[test]
    fn join_rel_rejects_windows_invalid_and_wk_checks_dir_and_cancel() {
        let t = Tmp::new("edge");
        let w = &t.0;
        for bad in ["con.txt", "a:b.txt", "bad*name", "sub/aux.png"] {
            assert!(join_rel(w, Path::new(bad)).is_err(), "{bad}");
        }
        // 目标 wk 路径已存在同名目录时，按非普通文件拒绝。
        let rel = Path::new("dir_collision.txt");
        crate::fsx::write(&Text::Msg.txt().under(w).join(rel), b"txt").unwrap();
        std::fs::create_dir_all(Text::Msg.wk().under(w).join(rel)).unwrap();
        assert!(wk_file(w, Text::Msg, rel, &Task::silent()).is_err());
        assert!(wk_dir(w, Text::Msg, Path::new(""), &Task::silent()).is_err());
        // 任务取消时 `wk_dir` 应在复制前中止。
        let t2 = Tmp::new("cancel");
        crate::fsx::write(&Text::Msg.txt().under(&t2.0).join("a.txt"), b"x").unwrap();
        let task = Task::silent();
        task.cancel();
        let err = wk_dir(&t2.0, Text::Msg, Path::new(""), &task).unwrap_err();
        assert!(crate::task::is_cancelled(&err));
    }
}
